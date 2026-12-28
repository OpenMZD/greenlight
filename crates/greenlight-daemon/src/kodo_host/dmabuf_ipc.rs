// SPDX-License-Identifier: GPL-3.0-or-later
//! 150 ms-paced auto-reconnecting Fork A DMABUF IPC client and background rebind gate.

use mzd_dmabuf_egl::{DmabufIpcClient, DmabufIpcEvent};
use std::os::unix::io::RawFd;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const DMABUF_RECONNECT_INTERVAL: Duration = Duration::from_millis(150);
const DMABUF_ERR_LOG_INTERVAL: Duration = Duration::from_secs(5);

/// 150 ms-paced auto-reconnecting Fork A client around [`mzd_dmabuf_egl::DmabufIpcClient`].
pub struct PacedDmabufClient {
    path: PathBuf,
    client: Option<DmabufIpcClient>,
    last_attempt: Option<Instant>,
    last_err_log: std::sync::Mutex<Option<Instant>>,
    suppressed_errs: std::sync::atomic::AtomicU32,
}

impl PacedDmabufClient {
    pub fn new(path: PathBuf) -> Self {
        let mut this = Self {
            path,
            client: None,
            last_attempt: None,
            last_err_log: std::sync::Mutex::new(None),
            suppressed_errs: std::sync::atomic::AtomicU32::new(0),
        };
        this.try_connect();
        this
    }

    fn log_err_rate_limited(&self, tag: &str, detail: &str) {
        let now = Instant::now();
        let mut guard = self.last_err_log.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none_or(|prev| now.saturating_duration_since(prev) >= DMABUF_ERR_LOG_INTERVAL) {
            let suppressed = self
                .suppressed_errs
                .swap(0, std::sync::atomic::Ordering::Relaxed);
            *guard = Some(now);
            drop(guard);
            gl_warn!(
                "{tag}: path={} err={detail} (suppressed={suppressed})",
                self.path.display()
            );
        } else {
            self.suppressed_errs
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub fn is_connected(&self) -> bool {
        self.client
            .as_ref()
            .is_some_and(DmabufIpcClient::is_connected)
    }

    /// Underlying non-blocking DMABUF socket FD for unified `poll()` waking on `PRESENT` frames.
    pub fn raw_fd(&self) -> Option<RawFd> {
        self.client.as_ref().and_then(DmabufIpcClient::raw_fd)
    }

    pub fn maybe_reconnect(&mut self) {
        if self.is_connected() {
            return;
        }
        if self
            .last_attempt
            .is_some_and(|t| t.elapsed() < DMABUF_RECONNECT_INTERVAL)
        {
            return;
        }
        self.try_connect();
    }

    fn try_connect(&mut self) {
        self.last_attempt = Some(Instant::now());
        match DmabufIpcClient::connect(&self.path) {
            Ok(client) => {
                #[cfg(target_os = "linux")]
                gl_log!("GREENLIGHT_DMABUF_IPC_CONNECTED: {}", self.path.display());
                self.client = Some(client);
            }
            Err(_) => {
                self.client = None;
            }
        }
    }

    /// Drain one queued [`DmabufIpcEvent`]; synthesizes [`DmabufIpcEvent::Stopped`] on peer
    /// EOF/error and marks disconnected so `maybe_reconnect()` retries cleanly in 150 ms.
    pub fn try_recv(&mut self) -> Option<DmabufIpcEvent> {
        let client = self.client.as_mut()?;
        match client.try_recv() {
            Ok(Some(ev)) => Some(ev),
            Ok(None) => None,
            Err(e) => {
                self.client = None;
                self.log_err_rate_limited("GREENLIGHT_DMABUF_RECV_ERR", &e.to_string());
                Some(DmabufIpcEvent::Stopped)
            }
        }
    }

    pub fn send_release(&self, buf_idx: u32) {
        if let Some(ref c) = self.client
            && let Err(e) = c.send_release(buf_idx)
        {
            self.log_err_rate_limited(
                "GREENLIGHT_DMABUF_RELEASE_ERR",
                &format!("buf_idx={buf_idx} err={e}"),
            );
        }
    }
}

/// Returns `true` when GL DMABUF rebinding can safely be skipped on a settled native screen
/// (`has_bound_frame && renderer_skip_bg_bind`), EXCEPT when `force_bind` is requested (e.g.,
/// once `engine.frame().screen == Screen::CarPlay`, where `renderer.should_skip_bg_carplay_bind()`
/// still reflects the previous native frame).
#[inline]
pub(super) const fn should_skip_dmabuf_rebind(
    has_bound_frame: bool,
    renderer_skip_bg_bind: bool,
    force_bind: bool,
) -> bool {
    has_bound_frame && renderer_skip_bg_bind && !force_bind
}
