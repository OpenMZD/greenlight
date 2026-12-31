// SPDX-License-Identifier: GPL-3.0-or-later
//! Layer-2 Developer Sync, Quiet Kodo Companion QR Server, Multi-Slot Wi-Fi Diagnostics Uploader,
//! ACC-OFF `PowerHold` Orchestrator, and Parked ADB-Style Live SSH Debug Controller.

pub(super) mod env;
pub(super) mod net_ifaces;
mod platform;
mod qr_session;
mod radio_fsm;
mod ssh_session;
mod ssh_standing_ctrl;
mod ssh_worker;
mod sta_helpers;
mod standing_ssh;
mod upload_hold;
mod upload_worker;

use env::{DevSyncEnv, build_config_ui, load_config_logged, read_live_ap_ssid};
use greenlight_kodo::state::{
    DevSyncConfigUi, KodoInput, ManualUploadTransport, SshAuthDecision as KodoSshAuthDecision,
};
use greenlight_sync::{DevSyncConfig, SetupServerHandle};
use mzd_protocol::{HalCommand, PowerPhase, ShutdownReason};
pub(in crate::supervisor) use qr_session::{ApplyStagedReplyTx, ApplyStagedUpdateRequest};
#[cfg(not(test))]
use radio_fsm::PostDriveHoldState;
use radio_fsm::{AuxWlan1Job, Wlan0RadioState};
#[cfg(test)]
pub(super) use radio_fsm::{AuxWlan1Tag, PostDriveHoldState, Wlan0RadioTag};
use standing_ssh::StandingSshState;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

pub(super) const DIAG_MARKER_RETRY_INTERVAL: Duration = Duration::from_secs(2);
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

    /// True when cancelling an active STA lease should restore CarPlay AP rather than sleeping.
    #[inline]
    pub(super) fn should_restore_ap_on_cancel(self) -> bool {
        self.awake
            && !matches!(
                self.power_phase,
                PowerPhase::PowerHold | PowerPhase::Quiescing | PowerPhase::PoweringDown
            )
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
    pub(super) apply_staged_update: Option<ApplyStagedUpdateRequest>,
}

/// Cohesive Layer-2 controller uniting `greenlight-sync` with `greenlight-kodo` and `mzdd`.
///
/// Radio hardware ownership is enforced statically via [`Wlan0RadioState`] (exclusive lease over
/// internal WL1285Q `wlan0`) and [`AuxWlan1Job`] (independent optional USB dongle `wlan1`).
pub(super) struct DevSyncController {
    env: DevSyncEnv,
    state_dir: PathBuf,
    config: DevSyncConfig,
    wlan0: Wlan0RadioState,
    aux_wlan1: AuxWlan1Job,
    ssh: StandingSshState,
    draining_qr: Vec<SetupServerHandle>,
    hold_state: PostDriveHoldState,
    last_sent_power_hold: Option<bool>,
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
        let ssh = StandingSshState::new(&state_dir);
        Self {
            env,
            state_dir,
            config,
            wlan0: Wlan0RadioState::ApIdle,
            aux_wlan1: AuxWlan1Job::Idle,
            ssh,
            draining_qr: Vec::new(),
            hold_state: PostDriveHoldState::Idle,
            last_sent_power_hold: None,
            last_upload_at: None,
            diag_marker_dirty: true,
            last_diag_marker_attempt: None,
        }
    }

    /// Verified Wi-Fi topology reported to Kodo for parked manual diagnostic uploads.
    pub(super) fn manual_upload_transport(&self) -> ManualUploadTransport {
        let ifaces = self.env.available_wlan_ifaces();
        if greenlight_sync::select_sta_iface(&self.env.ap_iface, &ifaces, false)
            != self.env.ap_iface
        {
            ManualUploadTransport::DedicatedSecondaryWifi
        } else {
            ManualUploadTransport::CompanionRelayOnly
        }
    }

    /// True when `wlan0` is leased for Home Wi-Fi STA sync/SSH, tearing down/restoring SoftAP,
    /// or post-drive `PowerHold` is in progress (so `CmdEvictWifiSta` must be suppressed).
    pub(super) fn is_sta_sync_or_power_hold_active(&self) -> bool {
        !matches!(
            self.wlan0,
            Wlan0RadioState::ApIdle | Wlan0RadioState::ApCompanion(_)
        ) || !matches!(self.hold_state, PostDriveHoldState::Idle)
    }

    /// Build Kodo's initial or refreshed [`DevSyncConfigUi`] snapshot.
    pub(super) fn config_snapshot(&self) -> DevSyncConfigUi {
        let queued = self.queued_drives_count();
        let ap_ssid = read_live_ap_ssid(&self.env.hostapd_conf_path);
        build_config_ui(
            &self.config,
            queued,
            &ap_ssid,
            self.trusted_ssh_count_for_ui(),
            self.manual_upload_transport(),
        )
    }

    /// Clear latched PowerHold arm state and Companion HAL live flag when `/run/mzd/hal.sock` drops.
    pub(super) fn on_hal_disconnected(&mut self) {
        self.last_sent_power_hold = None;
        self.notify_qr_hal_disconnected();
    }

    /// Reload config from a newly adopted `EvtHello.guest_storage.path` directory and return the
    /// refreshed UI + PowerHold outputs.
    pub(super) fn adopt_state_dir(
        &mut self,
        state_dir: PathBuf,
        reverse_active: bool,
    ) -> DevSyncOutputs {
        let mut out = DevSyncOutputs::default();
        let changed_dir = self.state_dir != state_dir;
        self.state_dir = state_dir;
        self.config = load_config_logged(&self.state_dir);
        self.ssh.refresh_disk_state(&self.state_dir);
        self.diag_marker_dirty = true;
        self.last_sent_power_hold = None;
        self.ssh.last_start_failure_at = None;
        if changed_dir && self.ssh.active.is_some() {
            self.stop_standing_ssh_async(&mut out);
        }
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
        self.ssh.last_live_usb = vctx.is_live_usb();
        self.reap_draining();
        match action {
            DevSyncAction::SetDeveloperMode { enabled } => {
                self.config.developer_mode_enabled = enabled;
                if !enabled {
                    self.ssh.last_sta_error = None;
                    self.ssh.last_auth_error = None;
                    self.ssh.last_reachable_ips.clear();
                    self.ssh.last_ip_poll_at = None;
                    self.ssh.eth0_dhcp.cancel_async();
                    self.stop_live_ssh_async(vctx.should_restore_ap_on_cancel(), &mut out);
                    self.stop_standing_ssh_async(&mut out);
                } else {
                    self.ssh.last_start_failure_at = None;
                    if !vctx.is_live_usb() {
                        self.ssh.refresh_disk_state(&self.state_dir);
                        self.maybe_migrate_legacy_ssh_keys(vctx, now, &mut out);
                    }
                    self.reconcile_standing_ssh(vctx, now, &mut out);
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
                    self.start_live_ssh(vctx, now, &mut out);
                } else {
                    self.stop_live_ssh_async(vctx.should_restore_ap_on_cancel(), &mut out);
                    self.reconcile_standing_ssh(vctx, now, &mut out);
                }
            }
            DevSyncAction::OpenDevSshAuthWindow { duration_secs } => {
                self.open_ssh_auth_window(vctx, duration_secs, now, &mut out);
            }
            DevSyncAction::RespondDevSshAuth {
                request_id,
                decision,
            } => {
                self.respond_ssh_auth(request_id, decision, now);
            }
            DevSyncAction::ForgetDevHomeWifi => self.forget_home_wifi(vctx, &mut out),
        }
        out
    }

    /// Non-blocking per-tick supervisor poll enforcing safety interlocks, Companion QR events,
    /// upload/SSH worker updates, deferred `dev-diag-ram` sync, and `PowerPhase::PowerHold`.
    pub(super) fn poll(&mut self, vctx: DevSyncVehicleCtx, now: Instant) -> DevSyncOutputs {
        let mut out = DevSyncOutputs::default();
        self.ssh.last_live_usb = vctx.is_live_usb();
        self.reap_draining();
        self.poll_wlan0_ap_restore();
        self.maybe_sync_diag_marker(vctx, now);

        if vctx.power_phase == PowerPhase::Running && vctx.awake {
            self.ssh.shutdown_inhibited = false;
        }
        if !vctx.is_parked_awake() {
            self.enforce_unparked_or_sleep_interlock(vctx, &mut out);
        }

        self.poll_qr_setup(vctx, now, &mut out);
        self.poll_live_ssh(vctx, now, &mut out);
        self.poll_standing_ssh(vctx, now, &mut out);
        self.poll_upload(vctx, now, &mut out);
        self.step_power_hold(vctx, now, &mut out);
        out
    }

    fn enforce_unparked_or_sleep_interlock(
        &mut self,
        vctx: DevSyncVehicleCtx,
        out: &mut DevSyncOutputs,
    ) {
        let restore_ap = vctx.should_restore_ap_on_cancel();
        self.close_standing_ssh_auth_window(vctx, out);
        match &self.wlan0 {
            Wlan0RadioState::ApCompanion(_) => self.stop_qr_setup(true, out),
            Wlan0RadioState::StaLiveSsh(_) => self.stop_live_ssh_async(restore_ap, out),
            Wlan0RadioState::ApIdle
            | Wlan0RadioState::StaPowerHoldUpload(_)
            | Wlan0RadioState::Draining(_)
            | Wlan0RadioState::PausedForSleep
            | Wlan0RadioState::RestoringAp(_) => {}
        }
        match &self.aux_wlan1 {
            AuxWlan1Job::LiveSsh(_) => self.stop_live_ssh_async(restore_ap, out),
            AuxWlan1Job::ManualUpload(_) => self.cancel_active_upload(restore_ap, out),
            AuxWlan1Job::Idle | AuxWlan1Job::Draining(_) => {}
        }
    }

    /// Exhaustively preempt every active interactive or AP-restore radio lease for sleep/PowerHold
    /// (`restore_ap = false`), preserving `Draining` and `PausedForSleep` cleanly.
    pub(super) fn preempt_radios_for_sleep(&mut self, out: &mut DevSyncOutputs) {
        match &self.wlan0 {
            Wlan0RadioState::ApCompanion(_) => self.stop_qr_setup(true, out),
            Wlan0RadioState::StaPowerHoldUpload(_) => {
                self.cancel_active_upload(false, out);
            }
            Wlan0RadioState::StaLiveSsh(_) => self.stop_live_ssh_async(false, out),
            Wlan0RadioState::RestoringAp(_) => {
                if let Wlan0RadioState::RestoringAp(ap_r) =
                    std::mem::replace(&mut self.wlan0, Wlan0RadioState::PausedForSleep)
                {
                    ap_r.cancel();
                    self.wlan0 =
                        Wlan0RadioState::from_draining_worker(ap_r.into_join_handle(), None, true);
                }
            }
            Wlan0RadioState::ApIdle
            | Wlan0RadioState::Draining(_)
            | Wlan0RadioState::PausedForSleep => {}
        }
        match &self.aux_wlan1 {
            AuxWlan1Job::ManualUpload(_) => self.cancel_active_upload(false, out),
            AuxWlan1Job::LiveSsh(_) => self.stop_live_ssh_async(false, out),
            AuxWlan1Job::Idle | AuxWlan1Job::Draining(_) => {}
        }
    }

    /// Fail-closed immediate cancellation on `HalEvent::ShutdownRequested` (`AccOff`, `LowVoltage`,
    /// `Thermal`, `Reboot`), strictly bounded so `CmdPowerdownReady` stays inside Mazda's 250 ms
    /// budget, while returning UI reset inputs so cancelled shutdowns never leave Kodo stuck.
    pub(super) fn on_shutdown_requested(&mut self, reason: ShutdownReason) -> DevSyncOutputs {
        gl_log!("DEV_SYNC_SHUTDOWN_CANCEL: reason={reason:?}");
        let mut out = DevSyncOutputs::default();
        self.ssh.shutdown_inhibited = true;
        self.ssh.eth0_dhcp.cancel_async();
        self.preempt_radios_for_sleep(&mut out);
        self.stop_standing_ssh_async(&mut out);
        if matches!(
            self.hold_state,
            PostDriveHoldState::Active | PostDriveHoldState::WaitingDrain { .. }
        ) {
            self.hold_state = PostDriveHoldState::ReleasedAwaitingShutdown;
        }
        self.wait_draining_bounded(SHUTDOWN_CANCEL_WAIT_BUDGET);
        out
    }

    /// Blocking teardown invoked on daemon exit (`SupervisorCtx::shutdown_cleanup`) so zero
    /// worker threads or temporary runtime sockets/configs leak.
    pub(super) fn shutdown_all(&mut self) {
        self.ssh.shutdown_blocking();
        self.wlan0.shutdown_blocking();
        self.aux_wlan1.shutdown_blocking();
        for qr in self.draining_qr.drain(..) {
            qr.shutdown();
        }
    }

    #[cfg(test)]
    pub(super) fn config(&self) -> &DevSyncConfig {
        &self.config
    }

    #[cfg(test)]
    pub(super) fn setup_url(&self) -> Option<String> {
        match &self.wlan0 {
            Wlan0RadioState::ApCompanion(qr) => Some(qr.handle.setup_url()),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(super) fn is_qr_running(&self) -> bool {
        matches!(self.wlan0, Wlan0RadioState::ApCompanion(_))
    }

    #[cfg(test)]
    pub(super) fn is_upload_running(&self) -> bool {
        matches!(self.wlan0, Wlan0RadioState::StaPowerHoldUpload(_))
            || matches!(self.aux_wlan1, AuxWlan1Job::ManualUpload(_))
    }

    #[cfg(test)]
    pub(super) fn is_live_ssh_running(&self) -> bool {
        matches!(self.wlan0, Wlan0RadioState::StaLiveSsh(_))
            || matches!(self.aux_wlan1, AuxWlan1Job::LiveSsh(_))
    }

    #[cfg(test)]
    pub(super) fn is_standing_ssh_running(&self) -> bool {
        self.ssh.active.is_some()
    }

    #[cfg(test)]
    pub(super) fn is_standing_ssh_ready(&self) -> bool {
        self.ssh.active.as_ref().is_some_and(|t| t.ready)
    }

    #[cfg(test)]
    pub(super) fn last_sent_power_hold(&self) -> Option<bool> {
        self.last_sent_power_hold
    }

    #[cfg(test)]
    pub(super) fn wlan0_state(&self) -> Wlan0RadioTag {
        self.wlan0.tag()
    }

    #[cfg(test)]
    pub(super) fn aux_wlan1_state(&self) -> AuxWlan1Tag {
        self.aux_wlan1.tag()
    }

    #[cfg(test)]
    pub(super) fn hold_state(&self) -> PostDriveHoldState {
        self.hold_state
    }

    pub(super) fn persist_config_and_sync_markers(
        &mut self,
        vctx: DevSyncVehicleCtx,
        out: &mut DevSyncOutputs,
    ) {
        if !vctx.is_live_usb() {
            match self.config.save_to_dir(&self.state_dir) {
                Ok(()) => self.sync_disk_auth_keys_after_config_save(),
                Err(e) => gl_warn!("DEV_SYNC_CONFIG_SAVE_ERR: {e}"),
            }
        }
        self.sync_diag_marker_now(vctx);
        if self.hold_state == PostDriveHoldState::Idle {
            self.sync_power_hold_arming(vctx.hal_connected, vctx.is_reverse(), out);
        }
        out.kodo_inputs
            .push(KodoInput::DevSyncConfigSnapshot(self.config_snapshot()));
    }

    pub(super) fn sync_disk_auth_keys_after_config_save(&mut self) {
        if self.ssh.legacy_ssh_migration_pending {
            self.ssh.legacy_ssh_migration_pending = false;
            self.ssh.cached_disk_authorized_keys_count =
                greenlight_sync::count_authorized_keys_in_dir(&self.state_dir)
                    .min(u16::MAX as usize) as u16;
        }
    }

    /// Strictly Wi-Fi-only forget: removes saved Wi-Fi networks, 802.1X certs, and upload URL/token,
    /// stops parked Home Wi-Fi STA / Companion / Upload leases, and preserves native
    /// `<state_dir>/authorized_keys` and standing all-interface SSH untouched.
    fn forget_home_wifi(&mut self, vctx: DevSyncVehicleCtx, out: &mut DevSyncOutputs) {
        let restore_ap = vctx.should_restore_ap_on_cancel();
        self.stop_qr_setup(true, out);
        self.stop_live_ssh_async(restore_ap, out);
        self.cancel_active_upload(restore_ap, out);
        self.ssh.last_sta_error = None;
        if vctx.is_live_usb() {
            self.config.forget_wifi();
        } else {
            match self.config.forget_wifi_in_dir(&self.state_dir) {
                Ok(()) => self.sync_disk_auth_keys_after_config_save(),
                Err(e) => {
                    gl_warn!("DEV_SYNC_FORGET_WIFI_ERR: {e}");
                    self.config.forget_wifi();
                }
            }
        }
        self.sync_diag_marker_now(vctx);
        match self.hold_state {
            PostDriveHoldState::Idle => {
                self.sync_power_hold_arming(vctx.hal_connected, vctx.is_reverse(), out);
            }
            PostDriveHoldState::Active | PostDriveHoldState::WaitingDrain { .. } => {
                self.release_power_hold(vctx, out);
            }
            PostDriveHoldState::PendingReleaseAfterReverse
            | PostDriveHoldState::ReleasedAwaitingShutdown => {}
        }
        out.kodo_inputs
            .push(KodoInput::DevSyncConfigSnapshot(self.config_snapshot()));
        self.emit_ssh_ui_update(vctx, out);
    }

    pub(super) fn ensure_persisted_device_id(&mut self, vctx: DevSyncVehicleCtx) {
        if self.config.device_id.is_some() {
            return;
        }
        if let Err(e) = self.config.ensure_device_id() {
            gl_warn!("DEV_SYNC_DEVICE_ID_ERR: {e}");
            return;
        }
        if !vctx.is_live_usb() {
            match self.config.save_to_dir(&self.state_dir) {
                Ok(()) => self.sync_disk_auth_keys_after_config_save(),
                Err(e) => gl_warn!("DEV_SYNC_DEVICE_ID_SAVE_ERR: {e}"),
            }
        }
    }

    pub(super) fn trusted_ssh_count(&self) -> u16 {
        self.ssh.cached_disk_authorized_keys_count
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

    #[cfg(test)]
    pub(super) fn is_sta_draining(&self) -> bool {
        matches!(
            self.wlan0,
            Wlan0RadioState::Draining(_) | Wlan0RadioState::RestoringAp(_)
        ) || self.aux_wlan1.is_draining()
    }

    pub(super) fn reap_draining(&mut self) {
        self.wlan0.reap_if_finished();
        self.aux_wlan1.reap_if_finished();
        self.ssh.reap_draining();
        let mut idx = 0;
        while idx < self.draining_qr.len() {
            if self.draining_qr[idx].is_finished() {
                let qr = self.draining_qr.swap_remove(idx);
                qr.shutdown();
            } else {
                idx += 1;
            }
        }
    }

    fn wait_draining_bounded(&mut self, budget: Duration) {
        let deadline = Instant::now() + budget;
        loop {
            self.reap_draining();
            if (!self.wlan0.is_draining()
                && !self.aux_wlan1.is_draining()
                && !self.ssh.is_draining()
                && self.draining_qr.is_empty())
                || Instant::now() >= deadline
            {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
}
