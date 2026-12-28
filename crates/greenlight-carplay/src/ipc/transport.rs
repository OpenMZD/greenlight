// SPDX-License-Identifier: GPL-3.0-or-later
//! Unix domain socket NDJSON transport and VIP `0x00e0` night-mode synchronizer.

use super::{ContinuityCommand, ContinuityEnvelope, ContinuityIpcError, MAX_IPC_LINE_BYTES};
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(unix)]
use std::path::Path;
#[cfg(unix)]
use std::time::Duration;

// ── Transport Helpers (Unix Socket NDJSON) ───────────────────────────────────

/// Streaming NDJSON helper over a Unix domain socket (`/run/cprxd/control.sock`).
#[cfg(unix)]
pub struct ContinuityUnixServer {
    listener: UnixListener,
}

#[cfg(unix)]
impl ContinuityUnixServer {
    pub fn bind(path: &Path) -> Result<Self, ContinuityIpcError> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => {
                if !meta.file_type().is_socket() {
                    return Err(ContinuityIpcError::Io(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("refusing to unlink non-socket path: {}", path.display()),
                    )));
                }
                std::fs::remove_file(path)?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(ContinuityIpcError::Io(e)),
        }
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        Ok(Self { listener })
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        self.listener.set_nonblocking(nonblocking)
    }

    pub fn accept(&self) -> Result<ContinuityUnixConn, ContinuityIpcError> {
        let (stream, _) = self.listener.accept()?;
        Ok(ContinuityUnixConn::new(stream))
    }
}

/// Bounded, non-blocking-safe streaming NDJSON connection over a Unix domain socket.
///
/// Preserves partial lines across `WouldBlock` polls in a persistent internal buffer and
/// fails closed if any line exceeds [`MAX_IPC_LINE_BYTES`].
#[cfg(unix)]
pub struct ContinuityUnixConn {
    stream: UnixStream,
    read_buf: Vec<u8>,
}

#[cfg(unix)]
impl ContinuityUnixConn {
    pub fn connect(path: &Path) -> Result<Self, ContinuityIpcError> {
        let stream = UnixStream::connect(path)?;
        Ok(Self::new(stream))
    }

    pub fn new(stream: UnixStream) -> Self {
        Self {
            stream,
            read_buf: Vec::new(),
        }
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        self.stream.set_nonblocking(nonblocking)
    }

    pub fn set_read_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
        self.stream.set_read_timeout(dur)
    }

    pub fn set_write_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
        self.stream.set_write_timeout(dur)
    }

    pub fn send(&mut self, env: &ContinuityEnvelope) -> Result<(), ContinuityIpcError> {
        let line = env.to_ndjson_line()?;
        self.stream.write_all(line.as_bytes())?;
        self.stream.flush()?;
        Ok(())
    }

    pub fn recv(&mut self) -> Result<Option<ContinuityEnvelope>, ContinuityIpcError> {
        loop {
            if let Some(nl_pos) = self.read_buf.iter().position(|&b| b == b'\n') {
                let line_len = nl_pos + 1;
                if line_len > MAX_IPC_LINE_BYTES {
                    self.read_buf.clear();
                    return Err(ContinuityIpcError::MessageTooLarge {
                        max: MAX_IPC_LINE_BYTES,
                        actual: line_len,
                    });
                }
                let raw: Vec<u8> = self.read_buf.drain(..line_len).collect();
                let line = std::str::from_utf8(&raw)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                return Ok(Some(ContinuityEnvelope::from_ndjson_line(line)?));
            }

            if self.read_buf.len() >= MAX_IPC_LINE_BYTES {
                let actual = self.read_buf.len();
                self.read_buf.clear();
                return Err(ContinuityIpcError::MessageTooLarge {
                    max: MAX_IPC_LINE_BYTES,
                    actual,
                });
            }

            let mut tmp = [0u8; 4096];
            match self.stream.read(&mut tmp) {
                Ok(0) => {
                    if self.read_buf.is_empty() {
                        return Ok(None);
                    }
                    let raw = std::mem::take(&mut self.read_buf);
                    if raw.len() > MAX_IPC_LINE_BYTES {
                        return Err(ContinuityIpcError::MessageTooLarge {
                            max: MAX_IPC_LINE_BYTES,
                            actual: raw.len(),
                        });
                    }
                    let line = std::str::from_utf8(&raw)
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                    return Ok(Some(ContinuityEnvelope::from_ndjson_line(line)?));
                }
                Ok(n) => {
                    let chunk = &tmp[..n];
                    let nl_in_chunk = chunk.iter().position(|&b| b == b'\n');
                    let candidate_line_len = match nl_in_chunk {
                        Some(pos) => self.read_buf.len() + pos + 1,
                        None => self.read_buf.len() + n,
                    };
                    if candidate_line_len > MAX_IPC_LINE_BYTES {
                        self.read_buf.clear();
                        return Err(ContinuityIpcError::MessageTooLarge {
                            max: MAX_IPC_LINE_BYTES,
                            actual: candidate_line_len,
                        });
                    }
                    self.read_buf.extend_from_slice(chunk);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(ContinuityIpcError::Io(e)),
            }
        }
    }
}

// ── VIP 0x00e0 Night-Mode Synchronizer (#1 + #10) ─────────────────────────────

/// Display illumination preference matching Kodo Settings -> Display -> Illumination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NightModeOverride {
    /// Follow Mazda VIP `0x00e0` headlight / cluster dimmer signal.
    #[default]
    AutoCarSync,
    /// Always force Night Mode regardless of headlights.
    ForceNight,
    /// Always force Day Mode regardless of headlights.
    ForceDay,
}

/// Deduplicated synchronizer translating Mazda VIP `0x00e0` illumination events into
/// `ContinuityCommand::SetNightMode` without redundant RTSP traffic.
#[derive(Debug, Clone)]
pub struct NightModeSync {
    car_night_mode: bool,
    override_mode: NightModeOverride,
    last_sent_to_carplay: Option<bool>,
}

impl Default for NightModeSync {
    fn default() -> Self {
        Self::new(true)
    }
}

impl NightModeSync {
    pub fn new(initial_car_night_mode: bool) -> Self {
        Self {
            car_night_mode: initial_car_night_mode,
            override_mode: NightModeOverride::AutoCarSync,
            last_sent_to_carplay: None,
        }
    }

    pub fn effective_night_mode(&self) -> bool {
        match self.override_mode {
            NightModeOverride::AutoCarSync => self.car_night_mode,
            NightModeOverride::ForceNight => true,
            NightModeOverride::ForceDay => false,
        }
    }

    /// Call when a new CarPlay session connects so CarPlay immediately syncs to current headlights.
    pub fn on_carplay_connected(&mut self) -> ContinuityCommand {
        let eff = self.effective_night_mode();
        self.last_sent_to_carplay = Some(eff);
        ContinuityCommand::SetNightMode { enabled: eff }
    }

    pub fn on_carplay_disconnected(&mut self) {
        self.last_sent_to_carplay = None;
    }

    /// Consumes a vehicle illumination change; emits `SetNightMode` only when effective mode changes.
    pub fn on_illumination_changed(&mut self, night_mode: bool) -> Option<ContinuityCommand> {
        self.car_night_mode = night_mode;
        self.maybe_emit()
    }

    /// Updates the user Illumination override (`Auto` / `Night` / `Day`).
    pub fn set_override(&mut self, mode: NightModeOverride) -> Option<ContinuityCommand> {
        self.override_mode = mode;
        self.maybe_emit()
    }

    fn maybe_emit(&mut self) -> Option<ContinuityCommand> {
        let eff = self.effective_night_mode();
        if self.last_sent_to_carplay == Some(eff) {
            return None;
        }
        self.last_sent_to_carplay = Some(eff);
        Some(ContinuityCommand::SetNightMode { enabled: eff })
    }
}
