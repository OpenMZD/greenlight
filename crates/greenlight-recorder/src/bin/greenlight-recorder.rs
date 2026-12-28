//! `greenlight-recorder` — Greenlight OS Black-Box Flight Recorder Daemon
//!
//! Runs at low priority (`nice +10`) so hot paths (`greenlightd`, `greenlight-vpu`,
//! `greenlight-carplay-rx`) never stall by even 1 us:
//! - Listens on `/run/mzd/flightrec.sock` (`AF_UNIX`, `SOCK_DGRAM`, 2 MiB rcvbuf)
//! - Tails `/dev/kmsg` live for kernel warnings, `wlcore`, `coda`, `imx-uart`, `imx-drm`
//! - Samples 1 Hz system/RF/UART/CPU/thermal telemetry
//! - Persists CRC32-framed `.glrec` sessions onto removable USB/SD (`/mnt/recorder/greenlight-recorder`)
//!   with strict auto-pruning quotas (ZERO internal flash writes!)
//! - Automatically pins ±30s incident bundles (events + raw H.264 `.glvid` from `/dev/shm/greenlight-h264-ring`
//!   + full system snapshot) on any hitch/crash/anomaly OR manual `glctl mark` / Commander hold-Mute!
//! - Optionally mirrors events & pinned incident bundles to a bench collector (`GL_COLLECTOR_HOST`,
//!   unset/disabled by default; UDP `:5514` + TCP `:5515` when explicitly configured).

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("greenlight-recorder daemon targets Linux CMU; use greenlight-replay on host.");
}

#[cfg(target_os = "linux")]
mod recorder_daemon;

#[cfg(target_os = "linux")]
fn main() {
    recorder_daemon::run();
}
