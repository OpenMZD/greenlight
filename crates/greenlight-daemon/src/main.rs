// SPDX-License-Identifier: GPL-3.0-or-later
//! `greenlightd` — Greenlight OS Pure Layer-2 Infotainment Guest for `mzd-kit` (`PROTOCOL_V1.md`).
//!
//! Modes:
//! - `--cmu [--exit-on-shutdown]`: 60 FPS Kodo Obsidian GLES2/GL compositor via
//!   `mzd-display::GlDisplay` (runs identically on Mazda Connect Gen-1 hardware AND locally inside
//!   `mzd-vm --gui` / `mzd-vm screenshot`), consuming `/run/mzd/state.shm`, `/run/mzd/input.sock`,
//!   `/run/mzd/hal.sock`, and zero-copy DMABUF `/run/mzd/camera.sock` + `/run/mzd/video.sock`.
//! - `--mzd-smoke [run_dir]`: Headless `/run/mzd/*` protocol smoke test against `mzd-vm` / `mzdd`.
//! - `ssh-auth [--sock <path>] <user> <key_type> <base64_blob> <fingerprint>`: Fast-path OpenSSH
//!   `AuthorizedKeysCommand` helper for ADB-style parked SSH approval (native `AuthorizedKeysFile`
//!   handles pre-approved keys/CAs first; this helper queries only the bounded broker socket,
//!   zero HAL or GLES2 initialization).

#[allow(unused_macros)]
macro_rules! gl_log {
    ($($arg:tt)*) => {
        greenlight_daemon::gl_log!($($arg)*)
    };
}

#[allow(unused_macros)]
macro_rules! gl_warn {
    ($($arg:tt)*) => {
        greenlight_daemon::gl_warn!($($arg)*)
    };
}

use greenlight_daemon::{
    camera_shm, carplay_hid, clock_sync, guest_storage, log_ts, mzd_adapter, subsystems,
};
use std::path::PathBuf;

mod input;
mod kodo_host;
mod maps;
mod media;
mod pairing;
mod supervisor;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    // Fast-path OpenSSH `AuthorizedKeysCommand` helper: zero HAL/GLES2/flight-recorder startup.
    if args.get(1).map(String::as_str) == Some("ssh-auth") {
        std::process::exit(greenlight_sync::run_ssh_auth_cli(&args[2..]));
    }
    std::panic::set_hook(Box::new(|info| {
        let msg = info.to_string();
        gl_warn!("GREENLIGHTD_PANIC: {msg}");
        let em = greenlight_recorder::FlightEmitter::new("daemon");
        em.emit(greenlight_recorder::FlightEvent::Crash {
            proc_name: "greenlightd".into(),
            detail: msg,
        });
    }));
    if let Some(pos) = args.iter().position(|a| a == "--mzd-smoke") {
        let run_dir = args
            .get(pos + 1)
            .filter(|a| !a.starts_with('-'))
            .map(PathBuf::from)
            .unwrap_or_else(mzd_protocol::runtime_dir);
        if let Err(e) = mzd_adapter::run_mzd_smoke(&run_dir) {
            eprintln!("GREENLIGHT_MZD_SMOKE_FAIL: {e}");
            std::process::exit(1);
        }
        return;
    }
    if args.iter().any(|a| a == "--cmu") {
        let exit_on_shutdown = args.iter().any(|a| a == "--exit-on-shutdown");
        if let Err(e) = supervisor::run_cmu_supervisor(exit_on_shutdown) {
            gl_warn!("GREENLIGHT_CMU_FATAL: {e}");
            std::process::exit(1);
        }
        return;
    }
    eprintln!(
        "Usage: greenlightd --cmu [--exit-on-shutdown] | --mzd-smoke [run_dir] | ssh-auth <u t k f>"
    );
    std::process::exit(2);
}
