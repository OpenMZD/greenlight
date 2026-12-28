// SPDX-License-Identifier: GPL-3.0-or-later
//! Coalescing off-thread `$MZD_GUEST_DIR/settings.json` flusher (`gl-storage`).

use super::GuestStorage;
use super::io::write_settings_atomic;
use super::schema::GuestSettings;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

struct PendingSettingsWrite {
    seq: u64,
    dir: PathBuf,
    quota_bytes: usize,
    settings: GuestSettings,
}

#[derive(Default)]
struct AsyncFlushState {
    pending: Option<PendingSettingsWrite>,
    in_flight: bool,
    completed_seq: u64,
    last_err: Option<(u64, String)>,
    shutdown: bool,
}

/// Coalescing off-thread `$MZD_GUEST_DIR/settings.json` flusher (`gl-storage`).
///
/// Eliminates synchronous `f.sync_all()` + `dir_f.sync_all()` eMMC stalls (25-150+ ms on
/// Toshiba `MMC04G`) from the 60 Hz compositor render thread while serializing all periodic and
/// lifecycle-barrier writes through one worker so two threads never touch `.settings.json.tmp`
/// concurrently. Cleanly drains and joins on [`Drop`].
pub struct AsyncGuestStorageFlusher {
    shared: Arc<(Mutex<AsyncFlushState>, Condvar)>,
    succeeded_seq: Arc<AtomicU64>,
    retry_pending: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    last_submitted_seq: u64,
    last_notified_sync_seq: u64,
    fallback_sync_pending: bool,
}

impl AsyncGuestStorageFlusher {
    pub fn spawn() -> Self {
        let shared = Arc::new((Mutex::new(AsyncFlushState::default()), Condvar::new()));
        let succeeded_seq = Arc::new(AtomicU64::new(0));
        let retry_pending = Arc::new(AtomicBool::new(false));
        let worker_shared = Arc::clone(&shared);
        let worker_ok = Arc::clone(&succeeded_seq);
        let worker_retry = Arc::clone(&retry_pending);

        let worker = match thread::Builder::new()
            .name("gl-storage".into())
            .spawn(move || {
                #[cfg(target_os = "linux")]
                unsafe {
                    // Best-effort lower priority so background eMMC fsync never preempts rendering.
                    let _ = libc::setpriority(libc::PRIO_PROCESS, 0, 5);
                }
                let (lock, cvar) = &*worker_shared;
                loop {
                    let job = {
                        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while st.pending.is_none() && !st.shutdown {
                            st = cvar.wait(st).unwrap_or_else(|e| e.into_inner());
                        }
                        if let Some(job) = st.pending.take() {
                            st.in_flight = true;
                            job
                        } else {
                            break;
                        }
                    };
                    let res = write_settings_atomic(&job.dir, job.quota_bytes, &job.settings);
                    let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                    st.in_flight = false;
                    st.completed_seq = job.seq;
                    match res {
                        Ok(()) => {
                            if st.last_err.as_ref().is_some_and(|(s, _)| *s <= job.seq) {
                                st.last_err = None;
                            }
                            worker_retry.store(false, Ordering::Release);
                            worker_ok.store(job.seq, Ordering::Release);
                        }
                        Err(e) => {
                            gl_warn!(
                                "GREENLIGHT_GUEST_STORAGE_ASYNC_FLUSH_ERR(seq={}): {e}",
                                job.seq
                            );
                            st.last_err = Some((job.seq, e.to_string()));
                            if st.pending.is_none() {
                                worker_retry.store(true, Ordering::Release);
                            }
                        }
                    }
                    cvar.notify_all();
                }
            }) {
            Ok(handle) => Some(handle),
            Err(e) => {
                gl_warn!("GREENLIGHT_GUEST_STORAGE_THREAD_ERR: {e} (falling back to sync flush)");
                None
            }
        };

        Self {
            shared,
            succeeded_seq,
            retry_pending,
            worker,
            last_submitted_seq: 0,
            last_notified_sync_seq: 0,
            fallback_sync_pending: false,
        }
    }

    /// Non-blocking 60 Hz / 1 Hz handoff: if `storage` is dirty OR a prior async write failed
    /// transiently (e.g., early-boot `EROFS` before `p4 remount,rw`), coalesce the latest snapshot
    /// onto `gl-storage` without touching disk on the render thread.
    ///
    /// Lock-free `O(1)` fast path when clean with no failed write pending.
    pub fn enqueue_dirty(&mut self, storage: &mut GuestStorage) -> bool {
        if self.worker.is_none() {
            match storage.flush() {
                Ok(true) => {
                    self.fallback_sync_pending = true;
                    return true;
                }
                Ok(false) => return false,
                Err(e) => {
                    gl_warn!("GREENLIGHT_GUEST_STORAGE_FLUSH_ERR: {e}");
                    return false;
                }
            }
        }
        let needs_retry = self.retry_pending.load(Ordering::Acquire);
        if !storage.is_dirty() && !needs_retry {
            return false;
        }
        let (dir, quota_bytes, settings) = storage.snapshot_for_flush();
        let (lock, cvar) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        self.retry_pending.store(false, Ordering::Release);
        self.last_submitted_seq = self.last_submitted_seq.saturating_add(1);
        st.pending = Some(PendingSettingsWrite {
            seq: self.last_submitted_seq,
            dir,
            quota_bytes,
            settings,
        });
        cvar.notify_one();
        true
    }

    /// Lock-free (`AtomicU64`) check returning `true` once after one or more background writes
    /// have durably completed on disk, signalling the supervisor to emit `HalCommand::SyncGuestStorage`.
    pub fn take_sync_ready(&mut self) -> bool {
        if self.fallback_sync_pending {
            self.fallback_sync_pending = false;
            return true;
        }
        let ok_seq = self.succeeded_seq.load(Ordering::Acquire);
        if ok_seq > self.last_notified_sync_seq {
            self.last_notified_sync_seq = ok_seq;
            true
        } else {
            false
        }
    }

    /// Wait until any in-flight or queued background write finishes (zero disk-write race before
    /// `adopt_hello_storage()` or lifecycle barriers).
    pub fn wait_idle(&mut self) {
        if self.worker.is_none() {
            return;
        }
        let (lock, cvar) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        while st.in_flight || st.pending.is_some() {
            st = cvar.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Synchronous crash-safe barrier for `ShutdownRequested`, `EnterBootMenu`, `RebootStock`,
    /// `UsbUpdate`, and clean exit: flushes any dirty state, waits for any in-flight write, AND
    /// actively retries if the previous background write failed transiently (e.g. early `EROFS`).
    pub fn flush_sync(&mut self, storage: &mut GuestStorage) -> io::Result<bool> {
        if self.worker.is_none() {
            let wrote = storage.flush()?;
            if wrote {
                self.fallback_sync_pending = true;
            }
            return Ok(wrote);
        }
        let snap = storage.take_async_flush_snapshot();
        let (lock, cvar) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut target_seq = self.last_submitted_seq;
        let mut wrote = if let Some((dir, quota_bytes, settings)) = snap {
            self.retry_pending.store(false, Ordering::Release);
            self.last_submitted_seq = self.last_submitted_seq.saturating_add(1);
            target_seq = self.last_submitted_seq;
            st.pending = Some(PendingSettingsWrite {
                seq: target_seq,
                dir,
                quota_bytes,
                settings,
            });
            cvar.notify_one();
            true
        } else {
            false
        };
        while st.in_flight || st.pending.is_some() || st.completed_seq < target_seq {
            st = cvar.wait(st).unwrap_or_else(|e| e.into_inner());
        }
        // If no fresh dirty write was queued here, wait finished above, AND the previous async
        // write failed (e.g. transient early-boot EROFS), retry now before returning from the
        // lifecycle/shutdown barrier so the user's setting is never lost!
        if !wrote && st.last_err.is_some() {
            let (dir, quota_bytes, settings) = storage.snapshot_for_flush();
            self.retry_pending.store(false, Ordering::Release);
            self.last_submitted_seq = self.last_submitted_seq.saturating_add(1);
            target_seq = self.last_submitted_seq;
            st.pending = Some(PendingSettingsWrite {
                seq: target_seq,
                dir,
                quota_bytes,
                settings,
            });
            wrote = true;
            cvar.notify_one();
            while st.in_flight || st.pending.is_some() || st.completed_seq < target_seq {
                st = cvar.wait(st).unwrap_or_else(|e| e.into_inner());
            }
        }
        if let Some((err_seq, ref msg)) = st.last_err
            && err_seq == target_seq
            && target_seq > 0
        {
            return Err(io::Error::other(msg.clone()));
        }
        Ok(wrote)
    }
}

impl Drop for AsyncGuestStorageFlusher {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.shared;
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            st.shutdown = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}
