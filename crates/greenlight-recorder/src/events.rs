//! Flight-recorder event types, monotonic microsecond clock, and zero-stall Unix datagram client.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};

pub const FLIGHTREC_SOCK_PATH: &str = "/run/mzd/flightrec.sock";

/// Monotonic clock in microseconds (shared across `greenlightd`, `greenlight-vpu`,
/// `greenlight-carplay-rx`, and `greenlight-recorder`).
pub fn mono_us() -> u64 {
    #[cfg(target_os = "linux")]
    // SAFETY: `ts` is a valid stack-allocated `libc::timespec` passed to `clock_gettime`.
    unsafe {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
        (ts.tv_sec as u64)
            .saturating_mul(1_000_000)
            .saturating_add((ts.tv_nsec as u64) / 1_000)
    }
    #[cfg(not(target_os = "linux"))]
    {
        use std::sync::OnceLock;
        use std::time::Instant;
        static T0: OnceLock<Instant> = OnceLock::new();
        T0.get_or_init(Instant::now).elapsed().as_micros() as u64
    }
}

/// Unified flight-recorder event record stamped with `CLOCK_MONOTONIC` microseconds.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FlightRecord {
    pub ts_us: u64,
    pub src: String,
    #[serde(flatten)]
    pub ev: FlightEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum FlightEvent {
    /// Manual bookmark (`glctl mark` or Commander long-press Mute) or auto-incident trigger.
    Mark { reason: String, manual: bool },
    /// Monotonic boot / fast-connect waterfall milestone (`greenlight-boot-prof` compatible).
    BootStage {
        stage: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    /// Raw LVDS UART1 touch sample (`phase`: 0=Down, 1=Move, 2=Up).
    TouchRaw {
        slot: u8,
        phase: u8,
        x: u16,
        y: u16,
        poll_us: u32,
    },
    /// `input.rs` coalescing/pacing decision (`action`: "sent" | "held" | "flushed_pre_up").
    TouchHid {
        action: String,
        down: bool,
        x: u16,
        y: u16,
    },
    /// UART1 touch poll anomaly (timeout / slow poll).
    TouchPollAnomaly { reason: String, poll_us: u32 },
    /// Raw Mazda VIP SPI frame (Commander rotary/buttons, reverse, ACC).
    VipRaw { id: u16, data: Vec<u8> },
    /// Exact Commander HID packet sent to CarPlay (`K sel back home dx dy wheel`).
    KnobHid {
        sel: bool,
        back: bool,
        home: bool,
        dx: i8,
        dy: i8,
        wheel: i8,
    },
    /// `greenlightd` DRM plane presentation event.
    DrmFlip {
        seq: u32,
        plane: u32,
        fb: u32,
        flip_us: u32,
        gap_us: u32,
        view: String,
        live: bool,
        dmabuf: bool,
    },
    /// Native UI view / focus / reverse-camera transition.
    UiState { view: String, reason: String },
    /// VPU SPS/PPS codec parameter update.
    VpuSps { bytes: u32, w: u16, h: u16 },
    /// VPU decoded frame timing & lag.
    VpuFrame {
        seq: u32,
        in_seq: u32,
        lag: i32,
        bytes: u32,
        idr: bool,
        read_gap_us: u32,
        vpu_us: u32,
        present_us: u32,
    },
    /// VPU / V4L2 error or fallback.
    VpuErr { msg: String },
    /// CarPlay RTSP / session lifecycle event.
    CpLifecycle { stage: String, detail: String },
    /// CarPlay receiver UDP HID ingress.
    CpHidUdp { kind: String, detail: String },
    /// CarPlay `EventsClient` outbound TCP send.
    CpEvTx {
        req_seq: u32,
        kind: String,
        bytes: u32,
        queue_us: u32,
    },
    /// CarPlay `EventsClient` TCP response received.
    CpEvRx {
        req_seq: u32,
        status: u16,
        rtt_us: u32,
    },
    /// CarPlay `ScreenReceiverSession` frame ingress & pipe write latency.
    CpScRx {
        seq: u32,
        bytes: u32,
        idr: bool,
        gap_us: u32,
        pipe_us: u32,
    },
    /// iPhone `ScreenSenderStats` periodic telemetry (`loss_x10000` = `loss_avg * 10000`).
    CpStats {
        tx_bps: u64,
        enc_fps: u16,
        sent_fps: u16,
        queued_fps: u16,
        loss_x10000: u32,
    },
    /// Kernel `/dev/kmsg` line.
    Kmsg { seq: u64, level: u8, msg: String },
    /// 1 Hz system / RF / UART / thermal telemetry sample.
    Telem {
        cpu0_pct: u8,
        cpu1_pct: u8,
        mem_avail_mb: u32,
        temp_mc: i32,
        uart_rx: u64,
        uart_fe: u64,
        uart_pe: u64,
        uart_brk: u64,
        rssi_dbm: i32,
        rx_mbps_x10: u32,
        tx_retries: u64,
        tx_failed: u64,
        bt_coex: i8,
        sleep_auth: i8,
        beacon_int: u16,
    },
    /// Process panic, signal crash, or unexpected supervisor exit.
    Crash { proc_name: String, detail: String },
}

impl FlightRecord {
    pub fn now(src: impl Into<String>, ev: FlightEvent) -> Self {
        Self {
            ts_us: mono_us(),
            src: src.into(),
            ev,
        }
    }

    /// Returns `Some((reason, bypass_cooldown))` if this record should automatically pin an incident.
    pub fn anomaly_trigger(&self) -> Option<(String, bool)> {
        match &self.ev {
            FlightEvent::Mark { reason, manual } => Some((reason.clone(), *manual)),
            FlightEvent::Crash { proc_name, detail } => {
                Some((format!("crash:{proc_name}:{detail}"), true))
            }
            FlightEvent::VpuErr { msg } => Some((format!("vpu_err:{msg}"), false)),
            FlightEvent::CpStats { loss_x10000, .. } if *loss_x10000 >= 2000 => Some((
                format!("carplay_loss_{:.1}pct", f64::from(*loss_x10000) / 100.0),
                false,
            )),
            FlightEvent::CpScRx { pipe_us, .. } if *pipe_us >= 10_000 => {
                Some((format!("pipe_stall_{}ms", pipe_us / 1000), false))
            }
            FlightEvent::CpEvRx { rtt_us, .. } if *rtt_us >= 80_000 => {
                Some((format!("ev_rtt_{}ms", rtt_us / 1000), false))
            }
            FlightEvent::VpuFrame { seq, vpu_us, .. } if *seq > 2 && *vpu_us >= 25_000 => {
                Some((format!("vpu_slow_{}ms", vpu_us / 1000), false))
            }
            FlightEvent::DrmFlip { flip_us, .. } if *flip_us >= 25_000 => {
                Some((format!("drm_flip_slow_{}ms", flip_us / 1000), false))
            }
            FlightEvent::Kmsg { msg, .. }
                if msg.contains("Oops:")
                    || msg.contains("BUG:")
                    || msg.contains("Kernel panic")
                    || msg.contains("RX flood")
                    || msg.contains("ELP wakeup") =>
            {
                Some((
                    format!("kmsg:{}", msg.chars().take(48).collect::<String>()),
                    false,
                ))
            }
            _ => None,
        }
    }
}

/// Zero-overhead non-blocking Unix datagram flight-recorder client.
/// Never blocks, never panics, and degrades cleanly to a no-op if `greenlight-recorder` is absent.
pub struct FlightEmitter {
    src: String,
    #[cfg(unix)]
    sock: Option<std::os::unix::net::UnixDatagram>,
    dropped: AtomicU64,
}

impl FlightEmitter {
    pub fn new(src: impl Into<String>) -> Self {
        #[cfg(unix)]
        let sock = {
            let s = std::os::unix::net::UnixDatagram::unbound().ok();
            if let Some(ref ud) = s {
                let _ = ud.set_nonblocking(true);
                #[cfg(target_os = "linux")]
                // SAFETY: `ud.as_raw_fd()` is a live socket FD and `sz` is a valid `c_int`.
                unsafe {
                    use std::os::unix::io::AsRawFd;
                    let sz: libc::c_int = 512 * 1024;
                    libc::setsockopt(
                        ud.as_raw_fd(),
                        libc::SOL_SOCKET,
                        libc::SO_SNDBUF,
                        &sz as *const _ as *const libc::c_void,
                        std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                    );
                }
            }
            s
        };
        Self {
            src: src.into(),
            #[cfg(unix)]
            sock,
            dropped: AtomicU64::new(0),
        }
    }

    #[inline]
    pub fn emit(&self, ev: FlightEvent) {
        self.emit_at(mono_us(), ev);
    }

    #[inline]
    pub fn emit_at(&self, ts_us: u64, ev: FlightEvent) {
        #[cfg(unix)]
        if let Some(ref sock) = self.sock {
            let rec = FlightRecord {
                ts_us,
                src: self.src.clone(),
                ev,
            };
            if let Ok(bytes) = serde_json::to_vec(&rec)
                && sock.send_to(&bytes, FLIGHTREC_SOCK_PATH).is_err()
            {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
        #[cfg(not(unix))]
        let _ = (ts_us, ev);
    }

    pub fn dropped_count(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}
