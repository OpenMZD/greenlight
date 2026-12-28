//! Kernel `/dev/kmsg` tailer and 1 Hz system/RF/UART/thermal telemetry collector threads.

use super::{STOP_FLAG, run_cmd_bounded, sleep_interruptible};
use greenlight_recorder::{FlightEvent, FlightRecord, mono_us};
use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub(super) fn spawn_kmsg_thread(internal_tx: Arc<Mutex<VecDeque<Vec<u8>>>>) -> JoinHandle<()> {
    thread::spawn(move || {
        let Ok(mut f) = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open("/dev/kmsg")
        else {
            return;
        };
        // Read from boot so early kernel boot warnings are captured too, without blocking SIGTERM!
        let mut buf = [0u8; 2048];
        while !STOP_FLAG.load(Ordering::Relaxed) {
            match f.read(&mut buf) {
                Ok(n) if n > 0 => {
                    let raw = String::from_utf8_lossy(&buf[..n]);
                    // /dev/kmsg format: "<prio>,<seq>,<ts_us>,<flags>;<message>\n"
                    if let Some((hdr, body)) = raw.split_once(';') {
                        let parts: Vec<&str> = hdr.split(',').collect();
                        let level = parts
                            .first()
                            .and_then(|s| s.parse::<u8>().ok())
                            .unwrap_or(6)
                            & 7;
                        let seq = parts
                            .get(1)
                            .and_then(|s| s.parse::<u64>().ok())
                            .unwrap_or(0);
                        let k_ts = parts
                            .get(2)
                            .and_then(|s| s.parse::<u64>().ok())
                            .unwrap_or_else(mono_us);
                        let msg = body.trim().to_string();
                        let rec = FlightRecord {
                            ts_us: k_ts,
                            src: "kmsg".into(),
                            ev: FlightEvent::Kmsg { seq, level, msg },
                        };
                        if let Ok(bytes) = serde_json::to_vec(&rec)
                            && let Ok(mut q) = internal_tx.lock()
                            && q.len() < 1024
                        {
                            q.push_back(bytes);
                        }
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    sleep_interruptible(Duration::from_millis(50));
                }
                _ => sleep_interruptible(Duration::from_millis(50)),
            }
        }
    })
}

fn parse_cpu_totals() -> Option<[(u64, u64); 2]> {
    let s = fs::read_to_string("/proc/stat").ok()?;
    let mut out = [(0u64, 0u64); 2];
    for (idx, prefix) in ["cpu0 ", "cpu1 "].iter().enumerate() {
        if let Some(line) = s.lines().find(|l| l.starts_with(prefix)) {
            let nums: Vec<u64> = line
                .split_whitespace()
                .skip(1)
                .filter_map(|v| v.parse::<u64>().ok())
                .collect();
            if nums.len() >= 4 {
                let idle = nums[3] + nums.get(4).copied().unwrap_or(0);
                let total: u64 = nums.iter().sum();
                out[idx] = (idle, total);
            }
        }
    }
    Some(out)
}

fn read_uart0_counters() -> (u64, u64, u64, u64) {
    let (mut uart_rx, mut uart_fe, mut uart_pe, mut uart_brk) = (0u64, 0u64, 0u64, 0u64);
    if let Ok(s) = fs::read_to_string("/proc/tty/driver/IMX-uart")
        && let Some(line) = s.lines().find(|l| l.starts_with("0:"))
    {
        for tok in line.split_whitespace() {
            if let Some(v) = tok.strip_prefix("rx:") {
                uart_rx = v.parse().unwrap_or(0);
            } else if let Some(v) = tok.strip_prefix("fe:") {
                uart_fe = v.parse().unwrap_or(0);
            } else if let Some(v) = tok.strip_prefix("pe:") {
                uart_pe = v.parse().unwrap_or(0);
            } else if let Some(v) = tok.strip_prefix("brk:") {
                uart_brk = v.parse().unwrap_or(0);
            }
        }
    }
    (uart_rx, uart_fe, uart_pe, uart_brk)
}

fn read_wlan_station_metrics() -> (i32, u32, u64, u64) {
    let (mut rssi_dbm, mut rx_mbps_x10, mut tx_retries, mut tx_failed) = (0i32, 0u32, 0u64, 0u64);
    if Path::new("/sys/class/net/wlan0").exists()
        && let Ok(res) = run_cmd_bounded(
            "/usr/bin/iw",
            &["dev", "wlan0", "station", "dump"],
            Duration::from_millis(800),
        )
        && res.success
    {
        let txt = String::from_utf8_lossy(&res.stdout);
        for line in txt.lines() {
            let t = line.trim();
            if let Some(rest) = t.strip_prefix("signal avg:") {
                rssi_dbm = rest
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
            } else if let Some(rest) = t.strip_prefix("rx bitrate:") {
                if let Some(v) = rest
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse::<f64>().ok())
                {
                    rx_mbps_x10 = (v * 10.0).round() as u32;
                }
            } else if let Some(rest) = t.strip_prefix("tx retries:") {
                tx_retries = rest.trim().parse().unwrap_or(0);
            } else if let Some(rest) = t.strip_prefix("tx failed:") {
                tx_failed = rest.trim().parse().unwrap_or(0);
            }
        }
    }
    (rssi_dbm, rx_mbps_x10, tx_retries, tx_failed)
}

pub(super) fn spawn_telemetry_thread(internal_tx: Arc<Mutex<VecDeque<Vec<u8>>>>) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut prev_cpu = parse_cpu_totals().unwrap_or([(0, 0); 2]);
        while !STOP_FLAG.load(Ordering::Relaxed) {
            sleep_interruptible(Duration::from_secs(1));
            if STOP_FLAG.load(Ordering::Relaxed) {
                break;
            }
            let cur_cpu = parse_cpu_totals().unwrap_or(prev_cpu);
            let pct = |i: usize| -> u8 {
                let di = cur_cpu[i].0.saturating_sub(prev_cpu[i].0);
                let dt = cur_cpu[i].1.saturating_sub(prev_cpu[i].1);
                (dt.saturating_sub(di) * 100)
                    .checked_div(dt)
                    .map(|v| v.min(100) as u8)
                    .unwrap_or(0)
            };
            let cpu0_pct = pct(0);
            let cpu1_pct = pct(1);
            prev_cpu = cur_cpu;

            let mem_avail_mb = fs::read_to_string("/proc/meminfo")
                .ok()
                .and_then(|s| {
                    s.lines()
                        .find(|l| l.starts_with("MemAvailable:"))
                        .and_then(|l| l.split_whitespace().nth(1))
                        .and_then(|v| v.parse::<u32>().ok())
                        .map(|kb| kb / 1024)
                })
                .unwrap_or(0);

            let temp_mc = fs::read_to_string("/sys/class/thermal/thermal_zone0/temp")
                .ok()
                .and_then(|s| s.trim().parse::<i32>().ok())
                .unwrap_or(0);

            let (uart_rx, uart_fe, uart_pe, uart_brk) = read_uart0_counters();
            let (rssi_dbm, rx_mbps_x10, tx_retries, tx_failed) = read_wlan_station_metrics();

            let bt_coex =
                fs::read_to_string("/sys/bus/platform/devices/wl12xx.0.auto/bt_coex_state")
                    .ok()
                    .and_then(|s| s.lines().next().and_then(|l| l.trim().parse::<i8>().ok()))
                    .unwrap_or(-1);
            let sleep_auth =
                fs::read_to_string("/sys/kernel/debug/ieee80211/phy0/wlcore/sleep_auth")
                    .ok()
                    .and_then(|s| s.trim().parse::<i8>().ok())
                    .unwrap_or(-1);
            let beacon_int =
                fs::read_to_string("/sys/kernel/debug/ieee80211/phy0/wlcore/vifs_state")
                    .ok()
                    .and_then(|s| {
                        s.lines()
                            .find(|l| l.starts_with("beacon_int"))
                            .and_then(|l| l.split('=').nth(1))
                            .and_then(|v| v.trim().parse::<u16>().ok())
                    })
                    .unwrap_or(0);

            let rec = FlightRecord::now(
                "telem",
                FlightEvent::Telem {
                    cpu0_pct,
                    cpu1_pct,
                    mem_avail_mb,
                    temp_mc,
                    uart_rx,
                    uart_fe,
                    uart_pe,
                    uart_brk,
                    rssi_dbm,
                    rx_mbps_x10,
                    tx_retries,
                    tx_failed,
                    bt_coex,
                    sleep_auth,
                    beacon_int,
                },
            );
            if let Ok(bytes) = serde_json::to_vec(&rec)
                && let Ok(mut q) = internal_tx.lock()
                && q.len() < 1024
            {
                q.push_back(bytes);
            }
        }
    })
}
