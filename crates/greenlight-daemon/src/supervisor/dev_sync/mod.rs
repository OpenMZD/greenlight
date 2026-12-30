// SPDX-License-Identifier: GPL-3.0-or-later
//! Layer-2 Developer Sync, Quiet Kodo Companion QR Server, Multi-Slot Wi-Fi Diagnostics Uploader,
//! ACC-OFF `PowerHold` Orchestrator, and Parked ADB-Style Live SSH Debug Controller.

pub(super) mod env;
mod platform;
mod qr_session;
mod ssh_session;
mod ssh_worker;
mod sta_helpers;
mod upload_hold;
mod upload_worker;

use env::{
    DevSyncEnv, build_config_ui, load_config_logged, read_live_ap_ssid, sync_dev_diag_ram_marker,
};
use greenlight_kodo::state::{DevSyncConfigUi, KodoInput, SshAuthDecision as KodoSshAuthDecision};
use greenlight_sync::{DevSyncConfig, SetupServerHandle};
use mzd_protocol::{HalCommand, PowerPhase, ShutdownReason};
use ssh_worker::LiveSshHandle;
use sta_helpers::{ApRestoreHandle, DrainingPool};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use upload_worker::{UploadTrigger, UploadWorkerHandle};

const DIAG_MARKER_RETRY_INTERVAL: Duration = Duration::from_secs(2);
const SHUTDOWN_CANCEL_WAIT_BUDGET: Duration = Duration::from_millis(80);
pub(super) const POWER_HOLD_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// Parked / motion / Reverse interlock classification passed into [`DevSyncController`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VehicleInterlock {
    Parked,
    Unparked,
    Reverse,
}

/// Active persistence target for `p4` vs ephemeral Live-USB Try boots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StorageTarget {
    Installed,
    LiveUsbTry,
}

/// Snapshot of Layer-1 vehicle & power state evaluated by [`DevSyncController`] on every tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DevSyncVehicleCtx {
    pub(super) interlock: VehicleInterlock,
    pub(super) awake: bool,
    pub(super) storage: StorageTarget,
    pub(super) hal_connected: bool,
    pub(super) power_phase: PowerPhase,
}

impl DevSyncVehicleCtx {
    #[inline]
    pub(super) fn is_parked_awake(self) -> bool {
        self.interlock == VehicleInterlock::Parked && self.awake
    }

    #[inline]
    pub(super) fn is_reverse(self) -> bool {
        self.interlock == VehicleInterlock::Reverse
    }

    #[inline]
    pub(super) fn is_live_usb(self) -> bool {
        self.storage == StorageTarget::LiveUsbTry
    }
}

/// Exhaustive subset of `KodoAction` variants routed into [`DevSyncController`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DevSyncAction {
    SetDeveloperMode {
        enabled: bool,
    },
    SetAutoDownloadUpdates {
        enabled: bool,
    },
    SetDevAutoUploadLogs {
        enabled: bool,
    },
    StartDevWifiSetup,
    StopDevWifiSetup,
    TriggerDevUploadNow,
    SetDevLiveSshDebug {
        enabled: bool,
    },
    OpenDevSshAuthWindow {
        duration_secs: u16,
    },
    RespondDevSshAuth {
        request_id: u64,
        decision: KodoSshAuthDecision,
    },
    ForgetDevHomeWifi,
}

/// Side-effect batch returned by [`DevSyncController`] for `SupervisorCtx` to apply cleanly.
#[derive(Debug, Default)]
pub(super) struct DevSyncOutputs {
    pub(super) kodo_inputs: Vec<KodoInput>,
    pub(super) hal_cmds: Vec<HalCommand>,
    pub(super) disconnect_carplay: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PostDriveHoldState {
    Idle,
    WaitingDrain,
    Active,
    PendingReleaseAfterReverse,
    ReleasedAwaitingShutdown,
}

struct QrSetupTrack {
    handle: SetupServerHandle,
    started_at: Instant,
    host_port: String,
    short_code: String,
    ap_ssid: String,
}

struct LiveSshTrack {
    handle: LiveSshHandle,
    active_ip: Option<String>,
    auth_window_s: u16,
    pending_prompt: Option<(u64, bool)>,
}

/// Cohesive Layer-2 controller uniting `greenlight-sync` with `greenlight-kodo` and `mzdd`.
pub(super) struct DevSyncController {
    env: DevSyncEnv,
    state_dir: PathBuf,
    config: DevSyncConfig,
    qr_setup: Option<QrSetupTrack>,
    upload: Option<UploadWorkerHandle>,
    live_ssh: Option<LiveSshTrack>,
    ap_restore: Option<ApRestoreHandle>,
    draining: DrainingPool,
    hold_state: PostDriveHoldState,
    hold_drain_started_at: Option<Instant>,
    last_sent_power_hold: Option<bool>,
    ap_needs_restore_on_wake: bool,
    last_upload_at: Option<Instant>,
    diag_marker_dirty: bool,
    last_diag_marker_attempt: Option<Instant>,
}

impl DevSyncController {
    /// Construct a production controller reading `<state_dir>/dev-sync.json` strictly read-only
    /// (zero eMMC writes during cold boot).
    pub(super) fn for_runtime(state_dir: PathBuf) -> Self {
        Self::with_env(state_dir, DevSyncEnv::for_runtime())
    }

    pub(super) fn with_env(state_dir: PathBuf, env: DevSyncEnv) -> Self {
        let config = load_config_logged(&state_dir);
        Self {
            env,
            state_dir,
            config,
            qr_setup: None,
            upload: None,
            live_ssh: None,
            ap_restore: None,
            draining: DrainingPool::default(),
            hold_state: PostDriveHoldState::Idle,
            hold_drain_started_at: None,
            last_sent_power_hold: None,
            ap_needs_restore_on_wake: false,
            last_upload_at: None,
            diag_marker_dirty: true,
            last_diag_marker_attempt: None,
        }
    }

    /// Build Kodo's initial or refreshed [`DevSyncConfigUi`] snapshot.
    pub(super) fn config_snapshot(&self) -> DevSyncConfigUi {
        let queued = self.queued_drives_count();
        let ap_ssid = read_live_ap_ssid(&self.env.hostapd_conf_path);
        build_config_ui(&self.config, queued, &ap_ssid)
    }

    /// True when Layer-1 `CmdPowerHold(true)` should be pre-armed so ACC-OFF transitions through
    /// `PowerPhase::PowerHold` for bounded post-drive diagnostics sync.
    pub(super) fn is_power_hold_eligible(&self) -> bool {
        self.config.share_diagnostics && !self.config.networks_for_park_auto().is_empty()
    }

    /// Emit initial `CmdPowerHold { hold: true }` on cold boot (only when eligible) and record
    /// `last_sent_power_hold` so Tick 1 sends zero redundant HAL frames.
    pub(super) fn take_initial_power_hold_cmd(&mut self) -> Option<HalCommand> {
        let desired = self.is_power_hold_eligible();
        self.last_sent_power_hold = Some(desired);
        desired.then_some(HalCommand::PowerHold { hold: true })
    }

    /// Clear latched PowerHold arm state when `/run/mzd/hal.sock` drops so reconnect re-syncs.
    pub(super) fn on_hal_disconnected(&mut self) {
        self.last_sent_power_hold = None;
    }

    /// Reload config from a newly adopted `EvtHello.guest_storage.path` directory and return the
    /// refreshed UI + PowerHold outputs.
    pub(super) fn adopt_state_dir(
        &mut self,
        state_dir: PathBuf,
        reverse_active: bool,
    ) -> DevSyncOutputs {
        let mut out = DevSyncOutputs::default();
        self.state_dir = state_dir;
        self.config = load_config_logged(&self.state_dir);
        self.diag_marker_dirty = true;
        self.last_sent_power_hold = None;
        out.kodo_inputs
            .push(KodoInput::DevSyncConfigSnapshot(self.config_snapshot()));
        if self.hold_state == PostDriveHoldState::Idle {
            self.sync_power_hold_arming(true, reverse_active, &mut out);
        }
        out
    }

    /// Reset PowerHold sync state on `HalFrame::Hello` reconnect so `mzdd` always converges to
    /// our current desired hold eligibility.
    pub(super) fn on_hal_hello_reconnected(&mut self, reverse_active: bool) -> DevSyncOutputs {
        let mut out = DevSyncOutputs::default();
        self.last_sent_power_hold = None;
        if self.hold_state == PostDriveHoldState::Idle {
            self.sync_power_hold_arming(true, reverse_active, &mut out);
        }
        out
    }

    /// Handle one of the 10 Wi-Fi / Updates / Developer / SSH actions emitted by `KodoEngine`.
    pub(super) fn handle_action(
        &mut self,
        action: DevSyncAction,
        vctx: DevSyncVehicleCtx,
        now: Instant,
    ) -> DevSyncOutputs {
        let mut out = DevSyncOutputs::default();
        self.reap_draining_threads();
        match action {
            DevSyncAction::SetDeveloperMode { enabled } => {
                self.config.developer_mode_enabled = enabled;
                if !enabled && self.live_ssh.is_some() {
                    self.stop_live_ssh_async(vctx.awake, &mut out);
                }
                self.persist_config_and_sync_markers(vctx, &mut out);
            }
            DevSyncAction::SetAutoDownloadUpdates { enabled } => {
                self.config.auto_download_updates = enabled;
                self.persist_config_and_sync_markers(vctx, &mut out);
            }
            DevSyncAction::SetDevAutoUploadLogs { enabled } => {
                self.config.share_diagnostics = enabled;
                self.config.auto_upload_on_park = enabled;
                self.persist_config_and_sync_markers(vctx, &mut out);
            }
            DevSyncAction::StartDevWifiSetup => self.start_qr_setup(vctx, now, &mut out),
            DevSyncAction::StopDevWifiSetup => self.stop_qr_setup(false, &mut out),
            DevSyncAction::TriggerDevUploadNow => self.start_manual_upload(vctx, &mut out),
            DevSyncAction::SetDevLiveSshDebug { enabled } => {
                if enabled {
                    self.start_live_ssh(vctx, &mut out);
                } else {
                    self.stop_live_ssh_async(vctx.awake, &mut out);
                }
            }
            DevSyncAction::OpenDevSshAuthWindow { duration_secs } => {
                self.open_ssh_auth_window(vctx, duration_secs, &mut out);
            }
            DevSyncAction::RespondDevSshAuth {
                request_id,
                decision,
            } => {
                self.respond_ssh_auth(request_id, decision);
            }
            DevSyncAction::ForgetDevHomeWifi => self.forget_wifi_and_ssh(vctx, &mut out),
        }
        out
    }

    /// Non-blocking per-tick supervisor poll enforcing safety interlocks, Companion QR events,
    /// upload/SSH worker updates, deferred `dev-diag-ram` sync, and `PowerPhase::PowerHold`.
    pub(super) fn poll(&mut self, vctx: DevSyncVehicleCtx, now: Instant) -> DevSyncOutputs {
        let mut out = DevSyncOutputs::default();
        self.reap_draining_threads();
        self.poll_ap_restore();
        self.maybe_sync_diag_marker(vctx, now);

        if !vctx.is_parked_awake() {
            let restore_ap = vctx.awake
                && !matches!(
                    vctx.power_phase,
                    PowerPhase::PowerHold | PowerPhase::Quiescing | PowerPhase::PoweringDown
                );
            if self.qr_setup.is_some() {
                self.stop_qr_setup(true, &mut out);
            }
            if self.live_ssh.is_some() {
                self.stop_live_ssh_async(restore_ap, &mut out);
            }
            if self
                .upload
                .as_ref()
                .is_some_and(|u| u.trigger() == UploadTrigger::ManualOnDemand)
            {
                self.cancel_active_upload(restore_ap, &mut out);
            }
        }

        self.poll_qr_setup(vctx, now, &mut out);
        self.poll_live_ssh(vctx, &mut out);
        self.poll_upload(vctx, now, &mut out);
        self.step_power_hold(vctx, now, &mut out);
        out
    }

    /// Fail-closed immediate cancellation on `HalEvent::ShutdownRequested` (`AccOff`, `LowVoltage`,
    /// `Thermal`, `Reboot`), strictly bounded so `CmdPowerdownReady` stays inside Mazda's 250 ms
    /// budget, while returning UI reset inputs so cancelled shutdowns never leave Kodo stuck.
    pub(super) fn on_shutdown_requested(&mut self, reason: ShutdownReason) -> DevSyncOutputs {
        gl_log!("DEV_SYNC_SHUTDOWN_CANCEL: reason={reason:?}");
        let mut out = DevSyncOutputs::default();
        self.stop_qr_setup(true, &mut out);
        self.stop_live_ssh_async(false, &mut out);
        if self.upload.is_some() {
            self.cancel_active_upload(false, &mut out);
        }
        if let Some(ap_r) = self.ap_restore.take() {
            ap_r.cancel();
            self.ap_needs_restore_on_wake = true;
            self.push_draining_worker(ap_r.into_join_handle(), None);
        }
        if matches!(
            self.hold_state,
            PostDriveHoldState::Active | PostDriveHoldState::WaitingDrain
        ) {
            self.hold_drain_started_at = None;
            self.hold_state = PostDriveHoldState::ReleasedAwaitingShutdown;
        }
        self.wait_draining_bounded(SHUTDOWN_CANCEL_WAIT_BUDGET);
        out
    }

    /// Blocking teardown invoked on daemon exit (`SupervisorCtx::shutdown_cleanup`) so zero
    /// worker threads or temporary runtime sockets/configs leak.
    pub(super) fn shutdown_all(&mut self) {
        if let Some(qr) = self.qr_setup.take() {
            qr.handle.shutdown();
        }
        if let Some(ssh) = self.live_ssh.take() {
            ssh.handle.join_blocking(true);
        }
        if let Some(up) = self.upload.take() {
            let restore = up.trigger() == UploadTrigger::ManualOnDemand;
            up.cancel(restore);
            up.join_blocking();
        }
        if let Some(ap_r) = self.ap_restore.take() {
            ap_r.join_blocking();
        }
        self.draining.shutdown_all();
    }

    #[cfg(test)]
    pub(super) fn config(&self) -> &DevSyncConfig {
        &self.config
    }

    #[cfg(test)]
    pub(super) fn setup_url(&self) -> Option<String> {
        self.qr_setup.as_ref().map(|q| q.handle.setup_url())
    }

    #[cfg(test)]
    pub(super) fn is_qr_running(&self) -> bool {
        self.qr_setup.is_some()
    }

    #[cfg(test)]
    pub(super) fn is_upload_running(&self) -> bool {
        self.upload.is_some()
    }

    #[cfg(test)]
    pub(super) fn is_live_ssh_running(&self) -> bool {
        self.live_ssh.is_some()
    }

    #[cfg(test)]
    pub(super) fn last_sent_power_hold(&self) -> Option<bool> {
        self.last_sent_power_hold
    }

    pub(super) fn persist_config_and_sync_markers(
        &mut self,
        vctx: DevSyncVehicleCtx,
        out: &mut DevSyncOutputs,
    ) {
        if !vctx.is_live_usb()
            && let Err(e) = self.config.save_to_dir(&self.state_dir)
        {
            gl_warn!("DEV_SYNC_CONFIG_SAVE_ERR: {e}");
        }
        self.sync_diag_marker_now(vctx);
        if self.hold_state == PostDriveHoldState::Idle {
            self.sync_power_hold_arming(vctx.hal_connected, vctx.is_reverse(), out);
        }
        out.kodo_inputs
            .push(KodoInput::DevSyncConfigSnapshot(self.config_snapshot()));
    }

    pub(super) fn sync_power_hold_arming(
        &mut self,
        hal_connected: bool,
        reverse_active: bool,
        out: &mut DevSyncOutputs,
    ) {
        if !hal_connected {
            return;
        }
        let desired = self.is_power_hold_eligible();
        if !desired && reverse_active {
            // Avoid Layer-1 `AckStatus::InhibitedByReverse`; disarm cleanly once Reverse clears.
            return;
        }
        if self.last_sent_power_hold != Some(desired) {
            self.last_sent_power_hold = Some(desired);
            out.hal_cmds.push(HalCommand::PowerHold { hold: desired });
            gl_log!("DEV_SYNC_POWER_HOLD_ARM: hold={desired}");
        }
    }

    pub(super) fn sync_diag_marker_now(&mut self, vctx: DevSyncVehicleCtx) {
        if vctx.is_live_usb() {
            self.diag_marker_dirty = false;
            return;
        }
        let should_exist = self.config.share_diagnostics || self.config.developer_mode_enabled;
        match sync_dev_diag_ram_marker(&self.env.dev_diag_ram_marker, should_exist) {
            Ok(mutated) => {
                self.diag_marker_dirty = false;
                if mutated {
                    gl_log!(
                        "DEV_SYNC_DIAG_MARKER_SYNC: path={} armed={should_exist}",
                        self.env.dev_diag_ram_marker.display()
                    );
                }
            }
            Err(e) => {
                self.diag_marker_dirty = true;
                gl_warn!("DEV_SYNC_DIAG_MARKER_DEFER: {e}");
            }
        }
    }

    fn maybe_sync_diag_marker(&mut self, vctx: DevSyncVehicleCtx, now: Instant) {
        if !self.diag_marker_dirty {
            return;
        }
        if self
            .last_diag_marker_attempt
            .is_some_and(|t| now.saturating_duration_since(t) < DIAG_MARKER_RETRY_INTERVAL)
        {
            return;
        }
        self.last_diag_marker_attempt = Some(now);
        self.sync_diag_marker_now(vctx);
    }

    fn forget_wifi_and_ssh(&mut self, vctx: DevSyncVehicleCtx, out: &mut DevSyncOutputs) {
        self.stop_qr_setup(true, out);
        self.stop_live_ssh_async(vctx.awake, out);
        if self.upload.is_some() {
            self.cancel_active_upload(vctx.awake, out);
        }
        if vctx.is_live_usb() {
            self.config.forget_wifi_and_ssh();
        } else if let Err(e) = self.config.forget_wifi_and_ssh_in_dir(&self.state_dir) {
            gl_warn!("DEV_SYNC_FORGET_WIFI_ERR: {e}");
            self.config.forget_wifi_and_ssh();
        }
        self.sync_diag_marker_now(vctx);
        if self.hold_state == PostDriveHoldState::Idle {
            self.sync_power_hold_arming(vctx.hal_connected, vctx.is_reverse(), out);
        }
        out.kodo_inputs
            .push(KodoInput::DevSyncConfigSnapshot(self.config_snapshot()));
    }

    pub(super) fn ensure_persisted_device_id(&mut self, vctx: DevSyncVehicleCtx) {
        if self.config.device_id.is_some() {
            return;
        }
        if let Err(e) = self.config.ensure_device_id() {
            gl_warn!("DEV_SYNC_DEVICE_ID_ERR: {e}");
            return;
        }
        if !vctx.is_live_usb()
            && let Err(e) = self.config.save_to_dir(&self.state_dir)
        {
            gl_warn!("DEV_SYNC_DEVICE_ID_SAVE_ERR: {e}");
        }
    }

    pub(super) fn trusted_ssh_count(&self) -> u16 {
        self.config
            .ssh_authorized_keys
            .len()
            .saturating_add(self.config.ssh_trusted_user_ca_keys.len())
            .min(u16::MAX as usize) as u16
    }

    pub(super) fn queued_drives_count(&self) -> u8 {
        self.env
            .diag_queue()
            .list_queued()
            .map(|v| v.len().min(u8::MAX as usize) as u8)
            .unwrap_or(0)
    }

    pub(super) fn queued_stats(&self) -> (usize, u64) {
        let Ok(items) = self.env.diag_queue().list_queued() else {
            return (0, 0);
        };
        let bytes = items.iter().map(|i| i.size_bytes).sum();
        (items.len(), bytes)
    }

    pub(super) fn push_draining_worker(
        &mut self,
        handle: Option<JoinHandle<()>>,
        ap_left_paused: Option<Arc<AtomicBool>>,
    ) {
        if self.draining.push_worker(handle, ap_left_paused) {
            self.ap_needs_restore_on_wake = true;
        }
    }

    pub(super) fn is_sta_draining(&self) -> bool {
        self.draining.has_workers() || self.ap_restore.is_some()
    }

    pub(super) fn reap_draining_threads(&mut self) {
        if self.draining.reap() {
            self.ap_needs_restore_on_wake = true;
        }
    }

    pub(super) fn wait_draining_bounded(&mut self, budget: Duration) {
        if self.draining.wait_bounded(budget) {
            self.ap_needs_restore_on_wake = true;
        }
    }
}
