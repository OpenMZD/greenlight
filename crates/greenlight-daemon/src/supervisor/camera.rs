// SPDX-License-Identifier: GPL-3.0-or-later
//! Next-boot camera selection. The HAL owns both negotiation and persistence.

use super::ctx::SupervisorCtx;
use greenlight_kodo::state::{CameraModeUi, KodoEngine, SettingRowId};
use mzd_display::DisplayBackendKind;
use mzd_protocol::{
    AckStatus, CameraMode, CameraModeAccess, CameraModeStatus, HalAck, HalCommand, MzdFlags,
    StateSnapshot, VehicleGear,
};
use std::time::{Duration, Instant};

struct PendingSelection {
    id: u32,
    mode: CameraMode,
    sent: Instant,
}

#[derive(Default)]
pub(super) struct CameraControls {
    status: Option<CameraModeStatus>,
    last_logged: Option<CameraModeStatus>,
    pending: Option<PendingSelection>,
}

#[derive(Clone, Copy)]
pub(super) struct CameraUiContext<D: std::fmt::Display> {
    pub(super) backend: Option<DisplayBackendKind>,
    pub(super) display_mode_log: D,
}

#[derive(Clone, Copy)]
pub(super) struct CameraSelectGate {
    pub(super) camera_ready: bool,
    pub(super) backend: Option<DisplayBackendKind>,
    pub(super) snap: StateSnapshot,
}

pub(super) fn active_camera_mode_display_label(
    backend: Option<DisplayBackendKind>,
    status: CameraModeStatus,
) -> &'static str {
    if backend == Some(DisplayBackendKind::SimShm) {
        return "Simulated";
    }
    match (status.boot, status.actual) {
        (CameraMode::Progressive, Some(CameraMode::Standard)) => "Standard 30i (Fallback)",
        (_, Some(mode)) => CameraModeUi::LABELS[CameraModeUi::index(mode)],
        (_, None) => "Unknown",
    }
}

pub(super) fn capture_mode_log_label(
    backend: Option<DisplayBackendKind>,
    status: Option<CameraModeStatus>,
) -> &'static str {
    if backend == Some(DisplayBackendKind::SimShm) {
        return "sim";
    }
    match status {
        Some(CameraModeStatus {
            boot: CameraMode::Progressive,
            actual: Some(CameraMode::Standard),
            ..
        }) => "weave_30i_fallback",
        Some(CameraModeStatus {
            actual: Some(CameraMode::Standard),
            ..
        }) => "weave_30i",
        Some(CameraModeStatus {
            actual: Some(CameraMode::Progressive),
            ..
        }) => "vdic_60p",
        Some(CameraModeStatus {
            actual: Some(CameraMode::Auto),
            ..
        }) => "auto",
        Some(CameraModeStatus { actual: None, .. }) | None => "unknown",
    }
}

/// True only when the active Reverse camera capture pipeline is verified interlaced-BT (`30i`)
/// or booted in `Standard` awaiting its first frame (fails closed to passthrough on `vdic_60p`,
/// `boot == Progressive`/`Auto` before `actual`, `None` after HAL disconnect, and `SimShm`).
pub(super) const fn camera_capture_is_interlaced(
    backend: Option<DisplayBackendKind>,
    status: Option<CameraModeStatus>,
) -> bool {
    if matches!(backend, Some(DisplayBackendKind::SimShm)) {
        return false;
    }
    matches!(
        status,
        Some(CameraModeStatus {
            actual: Some(CameraMode::Standard),
            ..
        }) | Some(CameraModeStatus {
            boot: CameraMode::Standard,
            actual: None,
            ..
        })
    )
}

fn show_camera_notice(engine: &mut KodoEngine, message: &'static str) {
    if !engine.hw_reverse_engaged() {
        engine.set_status_notice_for(message, 3.0);
    }
}

impl CameraControls {
    #[cfg(test)]
    pub(super) const fn status(&self) -> Option<CameraModeStatus> {
        self.status
    }

    #[cfg(test)]
    pub(super) const fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn reset(&mut self, engine: &mut KodoEngine) {
        if self.pending.take().is_some() {
            gl_warn!("CAMERA_MODE_INTERRUPTED: HAL session ended before confirmation");
            show_camera_notice(engine, "Camera mode unconfirmed");
        }
        self.last_logged = None;
        if self.status.take().is_some() {
            engine.set_camera_mode(None);
        }
    }

    pub(super) fn refresh_ui(&self, backend: Option<DisplayBackendKind>, engine: &mut KodoEngine) {
        let ui = self.status.map(|status| {
            let current = active_camera_mode_display_label(backend, status);
            let next = (status.access == CameraModeAccess::Persistent)
                .then(|| self.pending.as_ref().map_or(status.next, |p| p.mode));
            CameraModeUi { current, next }
        });
        engine.set_camera_mode(ui);
    }

    /// Observe a `HalEvent::CameraMode` snapshot. Returns `true` when this snapshot emitted a new
    /// `CAMERA_MODE:` log line (including after `handle_ack` already updated `status.next`).
    pub(super) fn observe<D: std::fmt::Display>(
        &mut self,
        status: CameraModeStatus,
        camera_ready: bool,
        ui: CameraUiContext<D>,
        engine: &mut KodoEngine,
    ) -> bool {
        if !camera_ready {
            return false;
        }
        let changed = self.status != Some(status);
        let unlogged = self.last_logged != Some(status);
        if !changed && !unlogged {
            return false;
        }
        self.status = Some(status);
        if unlogged {
            self.last_logged = Some(status);
            gl_log!(
                "CAMERA_MODE: display={} capture={} boot={:?} actual={:?} next={:?} access={:?}",
                ui.display_mode_log,
                capture_mode_log_label(ui.backend, self.status),
                status.boot,
                status.actual,
                status.next,
                status.access,
            );
        }
        if changed {
            self.refresh_ui(ui.backend, engine);
        }
        unlogged
    }

    pub(super) fn select(
        &mut self,
        mode: CameraMode,
        gate: CameraSelectGate,
        engine: &mut KodoEngine,
        now: Instant,
        send_cmd: impl FnOnce(HalCommand) -> Option<u32>,
    ) {
        if self.pending.is_some() {
            self.refresh_ui(gate.backend, engine);
            show_camera_notice(engine, "Saving camera mode");
            return;
        }
        // Recheck the live snapshot after the input batch. A manual gearbox
        // may have no Park signal. Layer 1 independently validates the request.
        let writable = self
            .status
            .is_some_and(|s| s.access == CameraModeAccess::Persistent);
        if !writable
            || !gate.camera_ready
            || !gate.snap.is_valid_header()
            || gate.snap.is_live_usb()
            || !gate.snap.is_acc_on()
            || gate.snap.has_flag(MzdFlags::QUIESCING)
            || gate.snap.is_reverse()
            || gate.snap.speed_kph_x10 != 0
            || !matches!(
                VehicleGear::try_from(gate.snap.gear),
                Ok(VehicleGear::Park | VehicleGear::Neutral | VehicleGear::Unknown)
            )
            || engine
                .setting_row_disabled_badge(SettingRowId::CameraMode)
                .is_some()
        {
            gl_warn!("CAMERA_MODE_REJECTED: unavailable or no longer parked");
            self.refresh_ui(gate.backend, engine);
            show_camera_notice(engine, "Camera mode unavailable");
            return;
        }
        if let Some(id) = send_cmd(HalCommand::SetCameraMode { mode }) {
            self.pending = Some(PendingSelection {
                id,
                mode,
                sent: now,
            });
        } else {
            gl_warn!("CAMERA_MODE_SEND_ERR: {mode:?}");
            self.refresh_ui(gate.backend, engine);
            show_camera_notice(engine, "Camera mode not saved");
        }
    }

    pub(super) fn handle_ack<D: std::fmt::Display>(
        &mut self,
        id: u32,
        ack: &HalAck,
        ui: CameraUiContext<D>,
        engine: &mut KodoEngine,
    ) {
        let Some(pending) = self.pending.take_if(|p| p.id == id) else {
            return;
        };
        if ack.status == AckStatus::Ok && ack.persisted {
            if let Some(status) = &mut self.status {
                status.next = pending.mode;
            }
            gl_log!(
                "CAMERA_MODE_SAVED: id={id} next={:?} display={} capture={}",
                pending.mode,
                ui.display_mode_log,
                capture_mode_log_label(ui.backend, self.status),
            );
            show_camera_notice(engine, "Camera mode saved for next boot");
        } else {
            gl_warn!(
                "CAMERA_MODE_SAVE_ERR: id={id} status={:?} persisted={} detail={}",
                ack.status,
                ack.persisted,
                ack.detail
            );
            show_camera_notice(engine, "Camera mode not saved");
        }
        self.refresh_ui(ui.backend, engine);
    }

    pub(super) fn expire_pending(
        &mut self,
        now: Instant,
        backend: Option<DisplayBackendKind>,
        engine: &mut KodoEngine,
    ) {
        if let Some(pending) = self
            .pending
            .take_if(|p| now.saturating_duration_since(p.sent) >= Duration::from_secs(5))
        {
            gl_warn!(
                "CAMERA_MODE_ACK_TIMEOUT: id={} mode={:?}",
                pending.id,
                pending.mode
            );
            self.refresh_ui(backend, engine);
            show_camera_notice(engine, "Camera mode unconfirmed");
        }
    }
}

impl SupervisorCtx {
    pub(super) fn active_capture_mode_label(&self) -> &'static str {
        capture_mode_log_label(self.video.display_backend(), self.camera_controls.status)
    }

    pub(super) fn is_camera_capture_interlaced(&self) -> bool {
        camera_capture_is_interlaced(self.video.display_backend(), self.camera_controls.status)
    }

    pub(super) fn reset_camera_mode(&mut self) {
        self.camera_controls.reset(&mut self.engine);
    }

    pub(super) fn camera_mode_observed(&mut self, status: CameraModeStatus) {
        let ui = CameraUiContext {
            backend: self.video.display_backend(),
            display_mode_log: self.video.display_mode_log(),
        };
        let _ = self
            .camera_controls
            .observe(status, self.hal.camera_ready(), ui, &mut self.engine);
    }

    pub(super) fn select_camera_mode(&mut self, mode: CameraMode, now: Instant) {
        let gate = CameraSelectGate {
            camera_ready: self.hal.camera_ready(),
            backend: self.video.display_backend(),
            snap: self.hal.read_state(),
        };
        self.camera_controls
            .select(mode, gate, &mut self.engine, now, |cmd| {
                self.hal.send_hal(cmd)
            });
    }

    pub(super) fn camera_mode_ack(&mut self, id: u32, ack: &HalAck) {
        let ui = CameraUiContext {
            backend: self.video.display_backend(),
            display_mode_log: self.video.display_mode_log(),
        };
        self.camera_controls
            .handle_ack(id, ack, ui, &mut self.engine);
    }

    pub(super) fn expire_camera_request(&mut self, now: Instant) {
        self.camera_controls
            .expire_pending(now, self.video.display_backend(), &mut self.engine);
    }
}
