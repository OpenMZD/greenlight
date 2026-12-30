// SPDX-License-Identifier: GPL-3.0-or-later
//! Zero-subprocess active IPv4 discovery (`libc::getifaddrs`), concise SSH IP list formatting,
//! and Developer-Mode-gated non-blocking USB Ethernet (`eth0`) DHCP bring-up.

use greenlight_sync::{
    DEFAULT_EROFS_RESOLV_CONF_PATH, DEFAULT_SNTP_TOTAL_TIMEOUT, SntpError, SntpSyncOutcome,
    current_wall_clock_unix_secs, ensure_secure_dir, is_clock_unsynced, remove_wpa_config_secure,
    render_erofs_eth0_udhcpc_script, sync_clock_if_unsynced, write_wpa_config_secure,
};
use std::ffi::CStr;
use std::fs;
use std::net::Ipv4Addr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const ETH0_RETRY_BACKOFF_SECS: [u64; 3] = [10, 30, 60];
const ETH0_CARRIER_WAIT: Duration = Duration::from_millis(600);
const ETH0_DHCP_TIMEOUT: Duration = Duration::from_secs(6);
const ETH0_POLL_SLICE: Duration = Duration::from_millis(25);
const SYS_ETH0_DIR: &str = "/sys/class/net/eth0";

/// Enumerate active non-loopback, non-link-local IPv4 addresses across all UP interfaces using
/// `libc::getifaddrs` (zero subprocesses, `< 0.1 ms`).
pub(in crate::supervisor) fn list_active_ipv4_addrs() -> Vec<(String, Ipv4Addr)> {
    struct IfAddrsGuard(*mut libc::ifaddrs);
    impl Drop for IfAddrsGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: pointer was returned by `libc::getifaddrs`.
                unsafe { libc::freeifaddrs(self.0) };
            }
        }
    }

    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `head` is a valid out-pointer for `libc::getifaddrs`.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Vec::new();
    }
    let _guard = IfAddrsGuard(head);

    let mut out = Vec::new();
    let mut cur = head;
    while !cur.is_null() {
        // SAFETY: `cur` is a valid node in the linked list owned by `_guard`.
        let ifa = unsafe { &*cur };
        cur = ifa.ifa_next;

        let flags = ifa.ifa_flags;
        let is_up = (flags & (libc::IFF_UP as u32)) != 0;
        let is_lo = (flags & (libc::IFF_LOOPBACK as u32)) != 0;
        if !is_up || is_lo || ifa.ifa_name.is_null() || ifa.ifa_addr.is_null() {
            continue;
        }
        // SAFETY: `ifa_addr` is non-null; reading `sa_family` from `sockaddr` is valid.
        let family = libc::c_int::from(unsafe { (*ifa.ifa_addr).sa_family });
        if family != libc::AF_INET {
            continue;
        }
        // SAFETY: `sa_family == AF_INET` guarantees `ifa_addr` points to a `sockaddr_in`.
        let sin = unsafe { std::ptr::read_unaligned(ifa.ifa_addr.cast::<libc::sockaddr_in>()) };
        let ip = Ipv4Addr::from(sin.sin_addr.s_addr.to_ne_bytes());
        if ip.is_unspecified() || ip.is_loopback() || ip.is_link_local() || ip.is_multicast() {
            continue;
        }
        // SAFETY: `ifa_name` is a non-null NUL-terminated C string from `getifaddrs`.
        let name = unsafe { CStr::from_ptr(ifa.ifa_name) }
            .to_string_lossy()
            .into_owned();
        if !out.iter().any(|(n, a)| n == &name && a == &ip) {
            out.push((name, ip));
        }
    }
    out
}

/// Format up to 2 prioritized, distinct reachable IPv4 addresses for Kodo Developer Options UI
/// (e.g. `"10.20.30.40 · 192.168.100.1"`), fitting strictly inside `StackStr<48>` (`<= 34 B`).
///
/// Priority order: active Home Wi-Fi STA IP -> USB Ethernet (`eth*`/`enx*`/`usb*`) -> secondary
/// Wi-Fi (`wlan1` / non-`ap_iface` `wl*`) -> CarPlay AP (`ap_iface`, `192.168.100.1`) -> other.
pub(in crate::supervisor) fn format_reachable_ssh_ips(
    ifaces: &[(String, Ipv4Addr)],
    ap_iface: &str,
    active_home_sta_ip: Option<&str>,
) -> String {
    let mut ranked: Vec<(u8, String)> = Vec::new();
    if let Some(sta_ip) = active_home_sta_ip
        && let Ok(ip) = sta_ip.parse::<Ipv4Addr>()
        && !ip.is_unspecified()
        && !ip.is_loopback()
        && !ip.is_link_local()
    {
        ranked.push((0, ip.to_string()));
    }

    for (name, ip) in ifaces {
        if ip.is_unspecified() || ip.is_loopback() || ip.is_link_local() || ip.is_multicast() {
            continue;
        }
        let prio = if name.starts_with("eth") || name.starts_with("enx") || name.starts_with("usb")
        {
            1
        } else if name != ap_iface && (name.starts_with("wlan") || name.starts_with("wl")) {
            2
        } else if name == ap_iface {
            3
        } else {
            4
        };
        ranked.push((prio, ip.to_string()));
    }

    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut picked: Vec<String> = Vec::with_capacity(2);
    for (_, ip) in ranked {
        if !picked.contains(&ip) {
            picked.push(ip);
            if picked.len() == 2 {
                break;
            }
        }
    }
    picked.join(" · ")
}

/// True when `eth0` already has an active non-link-local IPv4 address.
pub(in crate::supervisor) fn has_eth0_ipv4(ifaces: &[(String, Ipv4Addr)]) -> bool {
    ifaces.iter().any(|(name, ip)| {
        name == "eth0" && !ip.is_unspecified() && !ip.is_loopback() && !ip.is_link_local()
    })
}

/// Read Linux sysfs `flags` (`IFF_UP == 0x1`) without spawning a subprocess.
fn read_sysfs_iff_up(sys_dir: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(sys_dir.join("flags")) else {
        return false;
    };
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    u32::from_str_radix(hex, 16).is_ok_and(|f| (f & 0x1) != 0)
}

/// Read Linux sysfs `carrier` (`"1"` when Ethernet link is physically up).
fn read_sysfs_carrier(sys_dir: &Path) -> bool {
    fs::read_to_string(sys_dir.join("carrier"))
        .ok()
        .is_some_and(|s| s.trim() == "1")
}

/// Parameters evaluated on each 1 Hz poll of [`Eth0DhcpSupervisor`].
#[derive(Debug, Clone, Copy)]
pub(in crate::supervisor) struct Eth0PollCtx<'a> {
    pub(in crate::supervisor) enabled_by_env: bool,
    pub(in crate::supervisor) developer_mode: bool,
    pub(in crate::supervisor) shutting_down: bool,
    pub(in crate::supervisor) reverse_active: bool,
    pub(in crate::supervisor) ifaces: &'a [(String, Ipv4Addr)],
    pub(in crate::supervisor) now: Instant,
}

/// Action selected by [`Eth0DhcpSupervisor::evaluate_poll`] on a 1 Hz poll tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::supervisor) enum Eth0PollAction {
    None,
    /// Bring up `eth0`, run bounded `udhcpc`, and run bounded SNTP if bound with unsynced clock.
    DhcpAndMaybeSntp,
    /// `eth0` already holds an IPv4 lease and the clock is still `< 2025-01-01`: run bounded SNTP once.
    SntpOnly,
}

/// Bounded, non-blocking Developer-Mode-only USB Ethernet (`eth0`) DHCP + cold-boot SNTP helper.
///
/// Strictly inert when `developer_mode == false`, outside real Linux root runtime, during Reverse,
/// when `eth0` is absent, when `eth0` already has an IPv4 address (and clock is synced or SNTP was
/// already attempted for this lease), or when `eth0` is already `IFF_UP` with `carrier == 0`
/// (triggers immediately on `carrier` 0 -> 1 edge, and backs off 10 s -> 30 s -> 60 s when carrier
/// is up without a DHCP server).
pub(in crate::supervisor) struct Eth0DhcpSupervisor {
    worker: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
    link_brought_up: bool,
    last_carrier_up: bool,
    consecutive_failures: u8,
    last_attempt: Option<Instant>,
    sntp_attempted_for_lease: Arc<AtomicBool>,
}

impl Eth0DhcpSupervisor {
    pub(in crate::supervisor) fn new() -> Self {
        Self {
            worker: None,
            link_brought_up: false,
            last_carrier_up: false,
            consecutive_failures: 0,
            last_attempt: None,
            sntp_attempted_for_lease: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(super) fn is_running(&self) -> bool {
        self.worker.is_some()
    }

    pub(super) fn reap_if_finished(&mut self) {
        let finished = self.worker.as_ref().is_some_and(|(_, h)| h.is_finished());
        if finished && let Some((_, h)) = self.worker.take() {
            let _ = h.join();
        }
    }

    pub(super) fn cancel_async(&mut self) {
        if let Some((ref cancel, _)) = self.worker {
            cancel.store(true, Ordering::Release);
        }
    }

    pub(super) fn shutdown_blocking(&mut self) {
        if let Some((cancel, h)) = self.worker.take() {
            cancel.store(true, Ordering::Release);
            let _ = h.join();
        }
    }

    /// Evaluate whether a new bounded `eth0` bring-up / DHCP / cold-boot SNTP attempt should spawn
    /// right now, updating carrier-edge, hotplug, lease-scoped SNTP, and exponential backoff state.
    pub(in crate::supervisor) fn evaluate_poll(
        &mut self,
        ctx: Eth0PollCtx<'_>,
        sys_eth0: &Path,
        now_unix_secs: u64,
    ) -> Eth0PollAction {
        self.reap_if_finished();
        if !ctx.enabled_by_env || !ctx.developer_mode || ctx.shutting_down || ctx.reverse_active {
            self.cancel_async();
            return Eth0PollAction::None;
        }
        if self.worker.is_some() {
            return Eth0PollAction::None;
        }
        if !sys_eth0.exists() {
            self.link_brought_up = false;
            self.last_carrier_up = false;
            self.consecutive_failures = 0;
            self.last_attempt = None;
            self.sntp_attempted_for_lease
                .store(false, Ordering::Release);
            return Eth0PollAction::None;
        }
        if has_eth0_ipv4(ctx.ifaces) {
            self.link_brought_up = true;
            self.last_carrier_up = true;
            self.consecutive_failures = 0;
            if is_clock_unsynced(now_unix_secs)
                && !self.sntp_attempted_for_lease.swap(true, Ordering::AcqRel)
            {
                return Eth0PollAction::SntpOnly;
            }
            return Eth0PollAction::None;
        }

        self.sntp_attempted_for_lease
            .store(false, Ordering::Release);
        let iface_up = read_sysfs_iff_up(sys_eth0);
        let carrier_up = read_sysfs_carrier(sys_eth0);
        let carrier_rose = carrier_up && !self.last_carrier_up;
        self.last_carrier_up = carrier_up;
        if iface_up {
            self.link_brought_up = true;
        }
        if carrier_rose {
            self.consecutive_failures = 0;
            self.last_attempt = None;
        }
        // Once eth0 is UP with no cable plugged in, do ZERO subprocess polling until carrier rises.
        if self.link_brought_up && !carrier_up {
            return Eth0PollAction::None;
        }

        if let Some(last) = self.last_attempt {
            let idx = usize::from(self.consecutive_failures.saturating_sub(1))
                .min(ETH0_RETRY_BACKOFF_SECS.len() - 1);
            let backoff = Duration::from_secs(ETH0_RETRY_BACKOFF_SECS[idx]);
            if ctx.now.saturating_duration_since(last) < backoff {
                return Eth0PollAction::None;
            }
        }
        self.link_brought_up = true;
        self.last_attempt = Some(ctx.now);
        self.consecutive_failures = self.consecutive_failures.saturating_add(1).min(3);
        Eth0PollAction::DhcpAndMaybeSntp
    }

    pub(super) fn poll(&mut self, ctx: Eth0PollCtx<'_>, runtime_dir: &Path) {
        let action =
            self.evaluate_poll(ctx, Path::new(SYS_ETH0_DIR), current_wall_clock_unix_secs());
        match action {
            Eth0PollAction::None => {}
            Eth0PollAction::DhcpAndMaybeSntp => {
                let cancel = Arc::new(AtomicBool::new(false));
                let cancel_bg = Arc::clone(&cancel);
                let sntp_flag = Arc::clone(&self.sntp_attempted_for_lease);
                let run_dir = runtime_dir.to_path_buf();
                match thread::Builder::new()
                    .name("gl-eth0-dhcp".to_string())
                    .spawn(move || run_eth0_dhcp_once(&run_dir, &cancel_bg, &sntp_flag))
                {
                    Ok(handle) => self.worker = Some((cancel, handle)),
                    Err(e) => gl_warn!("DEV_SYNC_ETH0_DHCP_SPAWN_ERR: {e}"),
                }
            }
            Eth0PollAction::SntpOnly => {
                let cancel = Arc::new(AtomicBool::new(false));
                let cancel_bg = Arc::clone(&cancel);
                let sntp_flag = Arc::clone(&self.sntp_attempted_for_lease);
                match thread::Builder::new()
                    .name("gl-eth0-sntp".to_string())
                    .spawn(move || sync_eth0_clock_if_unsynced(&cancel_bg, &sntp_flag))
                {
                    Ok(handle) => self.worker = Some((cancel, handle)),
                    Err(e) => {
                        self.sntp_attempted_for_lease
                            .store(false, Ordering::Release);
                        gl_warn!("DEV_SYNC_ETH0_SNTP_SPAWN_ERR: {e}");
                    }
                }
            }
        }
    }
}

/// Default production gate for `Eth0DhcpSupervisor` (real Linux root outside `mzd-vm` simulator).
pub(super) fn default_eth0_dhcp_enabled() -> bool {
    #[cfg(all(target_os = "linux", not(test)))]
    {
        let in_sim = std::env::var_os("MZD_SIM_DISPLAY_SHM").is_some_and(|v| !v.is_empty());
        // SAFETY: `geteuid()` takes no pointers and has no preconditions.
        !in_sim && unsafe { libc::geteuid() } == 0
    }
    #[cfg(not(all(target_os = "linux", not(test))))]
    {
        false
    }
}

fn run_eth0_dhcp_once(runtime_dir: &Path, cancel: &AtomicBool, sntp_attempted: &AtomicBool) {
    if cancel.load(Ordering::Acquire) {
        return;
    }
    let sys_eth0 = Path::new(SYS_ETH0_DIR);
    if !read_sysfs_iff_up(sys_eth0) {
        let up_ok = Command::new("ip")
            .args(["link", "set", "dev", "eth0", "up"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !up_ok {
            return;
        }
    }

    let mut carrier_up = read_sysfs_carrier(sys_eth0);
    if !carrier_up {
        let carrier_deadline = Instant::now() + ETH0_CARRIER_WAIT;
        while Instant::now() < carrier_deadline {
            if cancel.load(Ordering::Acquire) {
                return;
            }
            if read_sysfs_carrier(sys_eth0) {
                carrier_up = true;
                break;
            }
            thread::sleep(ETH0_POLL_SLICE);
        }
    }
    if !carrier_up || cancel.load(Ordering::Acquire) {
        return;
    }

    if ensure_secure_dir(runtime_dir).is_err() {
        return;
    }
    let Ok(script_src) = render_erofs_eth0_udhcpc_script(DEFAULT_EROFS_RESOLV_CONF_PATH) else {
        return;
    };
    let script_path: PathBuf = runtime_dir.join("eth0-udhcpc.script");
    if write_wpa_config_secure(&script_path, &script_src).is_err() {
        return;
    }
    if fs::set_permissions(&script_path, fs::Permissions::from_mode(0o700)).is_err() {
        let _ = remove_wpa_config_secure(&script_path);
        return;
    }

    let child_res = Command::new("udhcpc")
        .args(["-i", "eth0", "-n", "-q", "-T", "2", "-t", "3", "-s"])
        .arg(&script_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let mut bound = false;
    if let Ok(mut child) = child_res {
        let deadline = Instant::now() + ETH0_DHCP_TIMEOUT;
        loop {
            match child.try_wait() {
                Ok(Some(st)) => {
                    if st.success() {
                        bound = true;
                        gl_log!("DEV_SYNC_ETH0_DHCP_BOUND: iface=eth0");
                    }
                    break;
                }
                Ok(None) => {
                    if cancel.load(Ordering::Acquire) || Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                    thread::sleep(ETH0_POLL_SLICE);
                }
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
            }
        }
    }
    let _ = remove_wpa_config_secure(&script_path);
    if bound && !cancel.load(Ordering::Acquire) {
        sntp_attempted.store(true, Ordering::Release);
        sync_eth0_clock_if_unsynced(cancel, sntp_attempted);
    }
}

/// Record the outcome of an `eth0` cold-boot SNTP attempt: clears `sntp_attempted` strictly on
/// cancellation (e.g. Reverse preemption) so a follow-up `SntpOnly` can run once clear, while
/// keeping the per-lease latch set on success or offline/timeout errors to prevent retry spam.
pub(in crate::supervisor) fn record_eth0_sntp_outcome(
    outcome: Result<SntpSyncOutcome, SntpError>,
    sntp_attempted: &AtomicBool,
) {
    match outcome {
        Ok(SntpSyncOutcome::Stepped(t)) => {
            gl_log!(
                "DEV_SYNC_ETH0_SNTP_SYNCED: unix_secs={} stratum={}",
                t.unix_secs,
                t.stratum
            );
        }
        Ok(SntpSyncOutcome::AlreadyValid) => {}
        Err(SntpError::Cancelled) => {
            sntp_attempted.store(false, Ordering::Release);
        }
        Err(e) => {
            gl_warn!("DEV_SYNC_ETH0_SNTP_SKIP: {e}");
        }
    }
}

/// Cold-boot 1970 RTC fallback on bench USB Ethernet (`eth0`): strictly no-op when
/// `CLOCK_REALTIME >= 2025-01-01`, otherwise runs bounded `<= 2 s` UDP SNTP so time-bounded
/// OpenSSH user certificates validate immediately after a cold bench reboot.
fn sync_eth0_clock_if_unsynced(cancel: &AtomicBool, sntp_attempted: &AtomicBool) {
    record_eth0_sntp_outcome(
        sync_clock_if_unsynced(DEFAULT_SNTP_TOTAL_TIMEOUT, cancel),
        sntp_attempted,
    );
}
