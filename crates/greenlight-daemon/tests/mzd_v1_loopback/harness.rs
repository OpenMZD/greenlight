// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared process guards, binary discovery, HAL command helpers, and frame metrics.

use greenlight_daemon::mzd_adapter::MzdGuestClient;
use mzd_protocol::{
    AckStatus, CarKey, DisplayShmHost, HalCommand, HalEvent, HalFrame, MzdInputEvent, RotaryId,
    SimInject, UsbBundleInfo,
};
use std::fs;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static SEQ: AtomicU64 = AtomicU64::new(1);

pub struct TempDirGuard(PathBuf);

impl TempDirGuard {
    pub fn new(tag: &str) -> Self {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
            % 1_000_000;
        let leaf = format!("gl-v1-{tag}-{}-{seq}-{ns}", std::process::id());
        // On Linux CI runners `/tmp` often lives on root ext4 where `mzdd-core`'s `syncfs(2)`
        // flushes the entire root dirty page cache. Prefer `/dev/shm` tmpfs (matching real
        // `/run/mzd`) when writable, falling back cleanly to `std::env::temp_dir()`.
        #[cfg(target_os = "linux")]
        {
            let shm = Path::new("/dev/shm");
            if shm.is_dir() {
                let shm_dir = shm.join(&leaf);
                let _ = fs::remove_dir_all(&shm_dir);
                if fs::create_dir_all(&shm_dir).is_ok() {
                    return Self(shm_dir);
                }
            }
        }
        let dir = std::env::temp_dir().join(&leaf);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub struct ChildGuard {
    pub child: Child,
    pgid: libc::pid_t,
}

impl ChildGuard {
    /// Spawns `cmd` as leader of its own process group (`setpgid(0, 0)`) so `Drop` can tear down
    /// the entire process tree (`mzd-vm` plus any guest grandchild such as `greenlightd --cmu`),
    /// preventing orphaned background daemons and inherited-pipe deadlocks across parallel tests.
    pub fn spawn_in_process_group(cmd: &mut Command) -> std::io::Result<Self> {
        cmd.process_group(0);
        let child = cmd.spawn()?;
        let pgid = child.id() as libc::pid_t;
        Ok(Self { child, pgid })
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if self.pgid > 0 {
            // SAFETY: `self.pgid` is the dedicated process-group leader created via
            // `CommandExt::process_group(0)` and has not been reaped yet, so its PGID cannot
            // have been recycled. `SIGKILL` to `-pgid` atomically terminates both `mzd-vm` and
            // any guest grandchild.
            unsafe {
                libc::kill(-self.pgid, libc::SIGKILL);
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        if self.pgid > 0 {
            // Wait briefly for kernel exit/FD teardown of any killed grandchild in the group.
            let deadline = Instant::now() + Duration::from_millis(200);
            while Instant::now() < deadline {
                // SAFETY: signal 0 only probes process-group existence without delivering a signal.
                if unsafe { libc::kill(-self.pgid, 0) } != 0 {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

pub fn is_host_native_executable(path: &Path) -> bool {
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    if f.read_exact(&mut magic).is_err() {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        magic == [0x7F, b'E', b'L', b'F']
    }
    #[cfg(target_os = "macos")]
    {
        matches!(
            magic,
            [0xFE, 0xED, 0xFA, 0xCE]
                | [0xFE, 0xED, 0xFA, 0xCF]
                | [0xCE, 0xFA, 0xED, 0xFE]
                | [0xCF, 0xFA, 0xED, 0xFE]
                | [0xCA, 0xFE, 0xBA, 0xBE]
                | [0xBE, 0xBA, 0xFE, 0xCA]
        )
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = magic;
        true
    }
}

fn find_executable_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(name);
        if cand.is_file() && is_host_native_executable(&cand) {
            return Some(cand);
        }
    }
    None
}

pub fn find_mzd_vm_bin() -> Option<(PathBuf, bool)> {
    if let Some(p) = std::env::var_os("MZD_VM_BIN").filter(|v| !v.is_empty()) {
        return Some((PathBuf::from(p), true));
    }
    if let Some(p) = find_executable_in_path("mzd-vm") {
        return Some((p, false));
    }
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    for rel in [
        "../../../mzd-kit/target/debug/mzd-vm",
        "../../../mzd-kit/target/release/mzd-vm",
    ] {
        let cand = manifest_dir.join(rel);
        if cand.is_file() && is_host_native_executable(&cand) {
            return Some((cand, false));
        }
    }
    None
}

pub fn find_cprxd_sim_bin() -> Option<(PathBuf, bool)> {
    if let Some(p) = std::env::var_os("CPRXD_SIM_BIN").filter(|v| !v.is_empty()) {
        return Some((PathBuf::from(p), true));
    }
    if let Some(p) = find_executable_in_path("cprxd") {
        return Some((p, false));
    }
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    for rel in [
        "../../../cprxd/target/debug/cprxd",
        "../../../cprxd/target/release/cprxd",
    ] {
        let cand = manifest_dir.join(rel);
        if cand.is_file() && is_host_native_executable(&cand) {
            return Some((cand, false));
        }
    }
    None
}

pub fn require_real_3proc_test() -> bool {
    std::env::var("MZD_REQUIRE_REAL_3PROC_TEST")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

pub fn is_skippable_foreign_arch_enoexec(explicit_env: bool, err: &std::io::Error) -> bool {
    !explicit_env && !require_real_3proc_test() && err.raw_os_error() == Some(libc::ENOEXEC)
}

pub fn resolve_mzd_vm_bin(test_name: &str) -> Option<(PathBuf, bool)> {
    match find_mzd_vm_bin() {
        Some(found) => Some(found),
        None if require_real_3proc_test() => panic!(
            "MZD_REQUIRE_REAL_3PROC_TEST=1 set, but mzd-vm binary not found for {test_name} ($MZD_VM_BIN, PATH, or sibling mzd-kit)"
        ),
        None => {
            eprintln!(
                "skipping {test_name} (MZD_VM_BIN not set and host-native mzd-vm absent; set MZD_REQUIRE_REAL_3PROC_TEST=1 to fail closed)"
            );
            None
        }
    }
}

pub fn send_cmd_expect_ack(
    client: &mut MzdGuestClient,
    cmd: HalCommand,
    expected: AckStatus,
    collected_events: &mut Vec<HalEvent>,
) {
    let id = client.send_cmd_ack(cmd).expect("send hal cmd");
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut frames = Vec::new();
    while Instant::now() < deadline {
        client.drain_hal(&mut frames);
        let mut ack_matched = false;
        for f in frames.drain(..) {
            match f {
                HalFrame::Ack { id: got, ack } if got == id => {
                    assert_eq!(ack.status, expected, "unexpected ack detail={}", ack.detail);
                    ack_matched = true;
                }
                HalFrame::Event(ev) => collected_events.push(ev),
                _ => {}
            }
        }
        if ack_matched {
            return;
        }
        client.wait_readable(20);
    }
    panic!(
        "timed out waiting for HAL Ack id={id} (connected={}, events={})",
        client.is_connected(),
        collected_events.len()
    );
}

pub fn wait_guest_ready(injector: &mut MzdGuestClient, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline && !injector.read_state().is_guest_ready() {
        thread::sleep(Duration::from_millis(15));
    }
    assert!(
        injector.read_state().is_guest_ready(),
        "greenlightd did not signal GUEST_READY in time"
    );
}

pub fn spawn_live_vm_greenlightd(
    vm_bin: &Path,
    explicit_env: bool,
    run_dir: &Path,
    data_dir: &Path,
    log_path: Option<&Path>,
) -> Option<(ChildGuard, MzdGuestClient)> {
    fs::create_dir_all(run_dir).unwrap();
    fs::create_dir_all(data_dir).unwrap();
    let mut cmd = Command::new(vm_bin);
    cmd.args(["run", "--run-dir"])
        .arg(run_dir)
        .arg("--data-dir")
        .arg(data_dir)
        .args(["--guest-id", "greenlight", "--"])
        .arg(env!("CARGO_BIN_EXE_greenlightd"))
        .arg("--cmu");
    if let Some(lp) = log_path {
        let log_out = fs::File::create(lp).expect("create guest log");
        let log_err = log_out.try_clone().expect("clone guest log");
        cmd.stdout(Stdio::from(log_out))
            .stderr(Stdio::from(log_err));
    } else {
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
    }
    let guard = match ChildGuard::spawn_in_process_group(&mut cmd) {
        Ok(g) => g,
        Err(e) if is_skippable_foreign_arch_enoexec(explicit_env, &e) => {
            eprintln!("skipping auto-discovered foreign-arch mzd-vm ({e})");
            return None;
        }
        Err(e) => panic!("spawn mzd-vm + greenlightd ({}): {e}", vm_bin.display()),
    };
    let mut injector = MzdGuestClient::new(run_dir);
    assert!(
        injector.connect_with_wait(Duration::from_secs(3)),
        "failed to connect injector to mzd-vm under {}",
        run_dir.display()
    );
    wait_guest_ready(&mut injector, Duration::from_secs(15));
    Some((guard, injector))
}

pub fn inject_button_tap(
    injector: &mut MzdGuestClient,
    events: &mut Vec<HalEvent>,
    key: CarKey,
    ts_down: u32,
    ts_up: u32,
    seq_down: u32,
) {
    send_cmd_expect_ack(
        injector,
        HalCommand::SimInject(SimInject::Input(MzdInputEvent::button(
            ts_down, key, true, seq_down,
        ))),
        AckStatus::Ok,
        events,
    );
    send_cmd_expect_ack(
        injector,
        HalCommand::SimInject(SimInject::Input(MzdInputEvent::button(
            ts_up,
            key,
            false,
            seq_down + 1,
        ))),
        AckStatus::Ok,
        events,
    );
}

pub fn inject_rotary(
    injector: &mut MzdGuestClient,
    events: &mut Vec<HalEvent>,
    ts: u32,
    delta: i16,
    seq: u32,
) {
    send_cmd_expect_ack(
        injector,
        HalCommand::SimInject(SimInject::Input(MzdInputEvent::rotary(
            ts,
            RotaryId::Commander,
            delta,
            seq,
        ))),
        AckStatus::Ok,
        events,
    );
}

pub fn wait_file_contains(path: &Path, needle: &str, timeout: Duration) -> String {
    let dl = Instant::now() + timeout;
    while Instant::now() < dl {
        if let Ok(txt) = fs::read_to_string(path)
            && txt.contains(needle)
        {
            return txt;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let txt = fs::read_to_string(path).unwrap_or_default();
    panic!(
        "timed out waiting for {needle:?} in {}:\n{txt}",
        path.display()
    );
}

pub fn frame_xrgb_stats(pixels: &[u32]) -> (f64, f64, f64) {
    let n = pixels.len().max(1) as f64;
    let mut sum_luma = 0u64;
    let mut nonblack = 0u64;
    let mut colorful = 0u64;
    for &px in pixels {
        let r = (px >> 16) & 0xff;
        let g = (px >> 8) & 0xff;
        let b = px & 0xff;
        let luma = (r * 77 + g * 150 + b * 29) >> 8;
        sum_luma += u64::from(luma);
        if luma > 16 {
            nonblack += 1;
        }
        let mx = r.max(g).max(b);
        let mn = r.min(g).min(b);
        if mx - mn > 25 {
            colorful += 1;
        }
    }
    (
        sum_luma as f64 / n,
        (nonblack as f64 * 100.0) / n,
        (colorful as f64 * 100.0) / n,
    )
}

/// Measure percent changed pixels in the B3 confirm right-column action band
/// (`x = 440..720`, `y = 128..356`).
pub fn action_band_diff_pct(baseline: &[u32], current: &[u32]) -> f64 {
    let mut changed = 0usize;
    let mut total = 0usize;
    for y in 128..356 {
        let row = y * 800;
        if row + 720 > baseline.len() || row + 720 > current.len() {
            break;
        }
        for x in 440..720 {
            let p0 = baseline[row + x];
            let p1 = current[row + x];
            let l0 = 0.2126 * ((p0 >> 16) & 0xff) as f64
                + 0.7152 * ((p0 >> 8) & 0xff) as f64
                + 0.0722 * (p0 & 0xff) as f64;
            let l1 = 0.2126 * ((p1 >> 16) & 0xff) as f64
                + 0.7152 * ((p1 >> 8) & 0xff) as f64
                + 0.0722 * (p1 & 0xff) as f64;
            if (l1 - l0).abs() > 6.0 {
                changed += 1;
            }
            total += 1;
        }
    }
    if total == 0 {
        return 0.0;
    }
    (changed as f64) * 100.0 / (total as f64)
}

pub fn wait_action_band_diverged(
    dpy_shm: &DisplayShmHost,
    home_pixels: &[u32],
    pixels: &mut [u32],
    min_diff: f64,
    timeout: Duration,
) -> f64 {
    let deadline = Instant::now() + timeout;
    let mut band_diff = 0.0;
    while Instant::now() < deadline {
        if dpy_shm.read_latest_xrgb(pixels).is_some() {
            band_diff = action_band_diff_pct(home_pixels, pixels);
            if band_diff > min_diff {
                break;
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
    band_diff
}

pub fn wait_action_band_converged(
    dpy_shm: &DisplayShmHost,
    home_pixels: &[u32],
    pixels: &mut [u32],
    max_diff: f64,
    timeout: Duration,
) -> f64 {
    let deadline = Instant::now() + timeout;
    let mut band_diff = 100.0;
    while Instant::now() < deadline {
        if dpy_shm.read_latest_xrgb(pixels).is_some() {
            band_diff = action_band_diff_pct(home_pixels, pixels);
            if band_diff <= max_diff {
                break;
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
    band_diff
}

pub fn capture_mzd_vm_png(vm_bin: &Path, run_dir: &Path, out_png: &Path) -> (String, Vec<u8>) {
    let out = Command::new(vm_bin)
        .args(["screenshot", "--run-dir"])
        .arg(run_dir)
        .arg("--out")
        .arg(out_png)
        .output()
        .expect("run mzd-vm screenshot");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "mzd-vm screenshot failed ({:?}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status
    );
    let png_bytes = fs::read(out_png).expect("read captured PNG");
    assert!(
        png_bytes.len() > 2_000 && png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "expected valid PNG at {}, got {} bytes",
        out_png.display(),
        png_bytes.len()
    );
    (format!("{stdout}{stderr}"), png_bytes)
}

pub fn read_exact_until_stop(stream: &mut impl Read, buf: &mut [u8], stop: &AtomicBool) -> bool {
    let mut filled = 0usize;
    while filled < buf.len() && !stop.load(Ordering::Acquire) {
        match stream.read(&mut buf[filled..]) {
            Ok(0) => return false,
            Ok(n) => filled += n,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) => {}
            Err(_) => return false,
        }
    }
    filled == buf.len()
}

pub fn sample_usb_bundle(sha: &str, name: &str, version: &str) -> UsbBundleInfo {
    UsbBundleInfo {
        present: true,
        can_install: true,
        has_initramfs: true,
        schema: 1,
        kernel_bytes: 4 * 1024 * 1024,
        initramfs_bytes: 2 * 1024 * 1024,
        total_bytes: 6 * 1024 * 1024,
        name: name.into(),
        version: version.into(),
        board: "mazda-gen1-imx6q".into(),
        sha256: sha.into(),
        bundle_dir: "/run/mzd/usb-bundle/sda1".into(),
    }
}
