// SPDX-License-Identifier: GPL-3.0-or-later
//! Low-level `poll()` worker loop and non-blocking self-pipes for `gl-input-rt`.

use super::SharedState;
use crate::carplay_hid::CarPlayHidState;
use crate::multitouch::same_ts_touch_batch_len;
use mzd_protocol::{
    CarKey, INPUT_FLAG_STEALTH_DARK, INPUT_FLAG_WAKE_CONSUMED, InputClient, InputKind,
    MzdInputEvent, RotaryId,
};
use std::io;
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

const RECONNECT_POLL_MS: i32 = 150;
const CONNECT_ERR_LOG_INTERVAL: Duration = Duration::from_secs(5);
const MAX_DRAIN_PER_WAKE: usize = 64;

fn should_skip_l1_input(flags: u8) -> bool {
    (flags & (INPUT_FLAG_WAKE_CONSUMED | INPUT_FLAG_STEALTH_DARK)) != 0
}

pub(super) fn create_nonblocking_cloexec_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as libc::c_int; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `pipe()` succeeded and returned two freshly owned file descriptors.
    let rd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    let wr = unsafe { OwnedFd::from_raw_fd(fds[1]) };
    for fd in [rd.as_raw_fd(), wr.as_raw_fd()] {
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok((rd, wr))
}

pub(super) fn signal_pipe(fd: RawFd) {
    let byte: [u8; 1] = [1];
    loop {
        let rc = unsafe { libc::write(fd, byte.as_ptr() as *const libc::c_void, 1) };
        if rc >= 0 {
            return;
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        // EAGAIN / EWOULDBLOCK simply means the pipe already has a pending wakeup byte.
        return;
    }
}

pub(super) fn drain_pipe(fd: RawFd) {
    let mut buf = [0u8; 64];
    loop {
        let rc = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        if rc > 0 {
            if (rc as usize) < buf.len() {
                return;
            }
            continue;
        }
        if rc == 0 {
            return;
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return;
    }
}

pub(super) fn run_rt_input_loop(
    sock_path: PathBuf,
    mut client: Option<InputClient>,
    shared: Arc<SharedState>,
    wake_wr: OwnedFd,
    stop_rd: OwnedFd,
) {
    let mut raw_batch: Vec<MzdInputEvent> = Vec::with_capacity(MAX_DRAIN_PER_WAKE);
    let wake_wr_fd = wake_wr.as_raw_fd();
    let stop_rd_fd = stop_rd.as_raw_fd();
    let mut last_connect_err_log: Option<Instant> = None;
    let mut suppressed_connect_errs: u64 = 0;

    while !shared.stop.load(Ordering::Acquire) {
        if client.is_none() {
            match InputClient::connect(&sock_path) {
                Ok(c) => {
                    if last_connect_err_log.is_some() {
                        crate::gl_log!(
                            "GL_RT_INPUT_RECONNECTED: path={} suppressed_errs={suppressed_connect_errs}",
                            sock_path.display()
                        );
                        last_connect_err_log = None;
                        suppressed_connect_errs = 0;
                    }
                    client = Some(c);
                }
                Err(e) => {
                    if !shared.stop.load(Ordering::Acquire) {
                        let now = Instant::now();
                        if last_connect_err_log.is_none_or(|prev| {
                            now.saturating_duration_since(prev) >= CONNECT_ERR_LOG_INTERVAL
                        }) {
                            crate::gl_warn!(
                                "GL_RT_INPUT_CONNECT_ERR: path={} err={e} suppressed={suppressed_connect_errs}",
                                sock_path.display()
                            );
                            last_connect_err_log = Some(now);
                            suppressed_connect_errs = 0;
                        } else {
                            suppressed_connect_errs = suppressed_connect_errs.saturating_add(1);
                        }
                    }
                    let mut pfd = [libc::pollfd {
                        fd: stop_rd_fd,
                        events: libc::POLLIN,
                        revents: 0,
                    }];
                    let _ = unsafe { libc::poll(pfd.as_mut_ptr(), 1, RECONNECT_POLL_MS) };
                    continue;
                }
            }
        }

        let Some(ref mut inp) = client else {
            continue;
        };

        // Drain any already-buffered packets first, then block in `poll()` until the next event
        // or shutdown signal (0% idle CPU, < 1 ms wake on LVDS touch arrival).
        raw_batch.clear();
        let mut disconnected = false;
        for _ in 0..MAX_DRAIN_PER_WAKE {
            match inp.try_recv() {
                Ok(Some(ev)) => raw_batch.push(ev),
                Ok(None) => break,
                Err(e) => {
                    if !shared.stop.load(Ordering::Acquire) {
                        crate::gl_warn!(
                            "GL_RT_INPUT_RECV_ERR: path={} err={e} (reconnecting)",
                            sock_path.display()
                        );
                    }
                    disconnected = true;
                    break;
                }
            }
        }

        if !raw_batch.is_empty() {
            dispatch_rt_batch(&raw_batch, &shared, wake_wr_fd);
            if !disconnected {
                // Immediately check if more packets arrived while dispatching before sleeping.
                continue;
            }
        }

        if disconnected {
            client = None;
            if shared.in_live_carplay.load(Ordering::Acquire) {
                let _ = shared.release_active_carplay_inputs(false);
            }
            continue;
        }

        let mut pfds = [
            libc::pollfd {
                fd: inp.raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: stop_rd_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, -1) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                thread::sleep(Duration::from_millis(5));
            }
            continue;
        }
        if (pfds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
            drain_pipe(stop_rd_fd);
            break;
        }
    }
}

fn dispatch_rt_batch(raw_batch: &[MzdInputEvent], shared: &SharedState, wake_wr_fd: RawFd) {
    let mut idx = 0;
    while idx < raw_batch.len() {
        let n = same_ts_touch_batch_len(&raw_batch[idx..]);
        let slice = &raw_batch[idx..idx + n];
        idx += n;

        if should_skip_l1_input(slice[0].flags) {
            continue;
        }
        if slice[0].kind == InputKind::Touch as u8 {
            shared.handle_touch_batch_or_queue(slice, wake_wr_fd);
        } else if slice[0].kind == InputKind::Rotary as u8
            && slice[0].code == RotaryId::Commander as u8
        {
            shared.handle_commander_rotary_or_queue(slice[0], wake_wr_fd);
        } else if slice[0].kind == InputKind::Button as u8
            && let Ok(key) = CarKey::try_from(slice[0].code)
            && CarPlayHidState::is_carplay_key(key)
        {
            shared.handle_carplay_button_or_queue(slice[0], key, wake_wr_fd);
        } else {
            shared.push_ui_events(slice, wake_wr_fd);
        }
    }
}
