// SPDX-License-Identifier: GPL-3.0-or-later
//! Standing all-interface Developer SSH (`0.0.0.0:<port>`) reconciliation, parked-only ADB
//! key/CA authorization window routing, 1 Hz active IPv4 discovery, and `eth0` DHCP polling.

use super::env::short_err;
use super::net_ifaces::{Eth0PollCtx, format_reachable_ssh_ips};
use super::standing_ssh::{
    StandingSshCmd, StandingSshEvent, StandingSshHandle, StandingSshSpec, StandingSshTrack,
    ssh_prompt_to_kodo_input,
};
use super::{DIAG_MARKER_RETRY_INTERVAL, DevSyncController, DevSyncOutputs, DevSyncVehicleCtx};
use greenlight_kodo::state::{
    DevLiveSshState, DevLiveSshUi, KodoInput, SshAuthDecision as KodoSshAuthDecision,
};
use greenlight_sync::{
    DEFAULT_ALLOW_ONCE_GRACE_SECS, SshAuthDecision, count_authorized_keys_in_dir,
    migrate_legacy_ssh_keys_in_dir,
};
use mzd_protocol::PowerPhase;
use std::time::{Duration, Instant};

const STANDING_SSH_RETRY_INTERVAL: Duration = Duration::from_secs(2);
const SSH_IP_REFRESH_INTERVAL: Duration = Duration::from_secs(1);

impl DevSyncController {
    fn should_run_standing_ssh(&self, vctx: DevSyncVehicleCtx, now: Instant) -> bool {
        if !self.config.developer_mode_enabled
            || self.ssh.shutdown_inhibited
            || matches!(
                vctx.power_phase,
                PowerPhase::PowerHold | PowerPhase::Quiescing | PowerPhase::PoweringDown
            )
        {
            return false;
        }
        let has_trusted = self.effective_trusted_ssh_count(vctx) > 0;
        let has_home_sta = self.active_live_ssh().is_some();
        let has_pending_window = self.ssh.pending_auth_window_secs.is_some();
        let has_active_window = self
            .ssh
            .active
            .as_ref()
            .is_some_and(|t| t.auth_window_s > 0 || t.pending_prompt.is_some());
        let has_allow_once_grace = self.ssh.allow_once_hold_until.is_some_and(|dl| now < dl);
        has_trusted
            || has_home_sta
            || has_pending_window
            || has_active_window
            || has_allow_once_grace
    }

    pub(super) fn stop_standing_ssh_async(&mut self, out: &mut DevSyncOutputs) {
        self.ssh.pending_auth_window_secs = None;
        self.ssh.allow_once_hold_until = None;
        let Some(track) = self.ssh.active.take() else {
            return;
        };
        let had_ui_prompt_or_window = track.auth_window_s > 0 || track.pending_prompt.is_some();
        if let Some((req_id, _)) = track.pending_prompt {
            out.kodo_inputs
                .push(KodoInput::DevSshAuthPromptDismissed { request_id: req_id });
        }
        track.handle.stop_async();
        if let Some(h) = track.handle.into_join_handle()
            && let Some(prev) = self.ssh.draining.replace(h)
        {
            let _ = prev.join();
        }
        if had_ui_prompt_or_window && self.active_live_ssh().is_none() {
            out.kodo_inputs
                .push(KodoInput::DevLiveSshUpdate(DevLiveSshUi {
                    state: DevLiveSshState::Off,
                    trusted_ssh_count: Some(self.trusted_ssh_count_for_ui()),
                    ..DevLiveSshUi::default()
                }));
        }
        gl_log!("DEV_SYNC_STANDING_SSH_STOP_REQUESTED");
    }

    pub(super) fn close_standing_ssh_auth_window(
        &mut self,
        vctx: DevSyncVehicleCtx,
        out: &mut DevSyncOutputs,
    ) {
        let mut changed = self.ssh.pending_auth_window_secs.take().is_some();
        self.ssh.allow_once_hold_until = None;
        if let Some(ref mut track) = self.ssh.active {
            if let Some((req_id, _)) = track.pending_prompt.take() {
                out.kodo_inputs
                    .push(KodoInput::DevSshAuthPromptDismissed { request_id: req_id });
                changed = true;
            }
            if track.auth_window_s > 0 {
                track.auth_window_s = 0;
                track.handle.send_cmd(StandingSshCmd::CloseAuthWindow);
                changed = true;
            }
        }
        if changed {
            self.emit_ssh_ui_update(vctx, out);
        }
    }

    pub(super) fn open_ssh_auth_window(
        &mut self,
        vctx: DevSyncVehicleCtx,
        duration_secs: u16,
        now: Instant,
        out: &mut DevSyncOutputs,
    ) {
        self.ssh.last_live_usb = vctx.is_live_usb();
        let clamped = duration_secs.clamp(10, 120);
        if !self.config.developer_mode_enabled || !vctx.is_parked_awake() {
            self.emit_ssh_ui_update(vctx, out);
            return;
        }
        self.ssh.last_start_failure_at = None;
        self.ssh.last_error = None;
        self.ssh.last_auth_error = None;
        if let Some(ref mut track) = self.ssh.active {
            track.auth_window_s = clamped;
            track
                .handle
                .send_cmd(StandingSshCmd::OpenAuthWindow(Duration::from_secs(
                    u64::from(clamped),
                )));
            self.emit_ssh_ui_update(vctx, out);
            return;
        }
        self.ssh.pending_auth_window_secs = Some(clamped);
        self.reconcile_standing_ssh(vctx, now, out);
        self.emit_ssh_ui_update(vctx, out);
    }

    pub(super) fn respond_ssh_auth(
        &mut self,
        request_id: u64,
        kodo_decision: KodoSshAuthDecision,
        now: Instant,
    ) {
        let Some(ref mut track) = self.ssh.active else {
            return;
        };
        let is_ca_cert = track
            .pending_prompt
            .filter(|(id, _)| *id == request_id)
            .map(|(_, is_ca)| is_ca)
            .unwrap_or(false);
        if track.pending_prompt.is_some_and(|(id, _)| id == request_id) {
            track.pending_prompt = None;
        }
        // Kodo `ApproveSshKey` emits `AlwaysAllow` for button 2 ("Trust This CA") on OpenSSH certs;
        // translate `(AlwaysAllow, is_ca_cert == true)` into `greenlight_sync::SshAuthDecision::TrustCa`.
        let decision = match (kodo_decision, is_ca_cert) {
            (KodoSshAuthDecision::Deny, _) => {
                self.ssh.allow_once_hold_until = None;
                SshAuthDecision::Deny
            }
            (KodoSshAuthDecision::AllowOnce, _) => {
                // Keep standing sshd + broker alive through OpenSSH's phase-2 signed auth call
                // even when 0 keys are saved and the authorize window closes immediately.
                self.ssh.allow_once_hold_until =
                    Some(now + Duration::from_secs(DEFAULT_ALLOW_ONCE_GRACE_SECS));
                SshAuthDecision::AllowOnce
            }
            (KodoSshAuthDecision::AlwaysAllow, true) => SshAuthDecision::TrustCa,
            (KodoSshAuthDecision::AlwaysAllow, false) => SshAuthDecision::AlwaysAllow,
        };
        track.handle.send_cmd(StandingSshCmd::Respond {
            request_id,
            decision,
        });
    }

    pub(super) fn reconcile_standing_ssh(
        &mut self,
        vctx: DevSyncVehicleCtx,
        now: Instant,
        out: &mut DevSyncOutputs,
    ) {
        self.ssh.last_live_usb = vctx.is_live_usb();
        if !self.should_run_standing_ssh(vctx, now) {
            if self.ssh.active.is_some() {
                self.stop_standing_ssh_async(out);
                self.emit_ssh_ui_update(vctx, out);
            }
            return;
        }
        if let Some(ref track) = self.ssh.active {
            if track.state_dir != self.state_dir || track.live_usb != vctx.is_live_usb() {
                self.stop_standing_ssh_async(out);
            } else {
                return;
            }
        }
        if self.ssh.draining.is_some() {
            return;
        }
        if self
            .ssh
            .last_start_failure_at
            .is_some_and(|t| now.saturating_duration_since(t) < STANDING_SSH_RETRY_INTERVAL)
        {
            return;
        }

        let initial_window_s = if vctx.is_parked_awake() {
            self.ssh.pending_auth_window_secs.take()
        } else {
            self.ssh.pending_auth_window_secs = None;
            None
        };
        let spec = StandingSshSpec {
            env: self.env.clone(),
            state_dir: self.state_dir.clone(),
            live_usb: vctx.is_live_usb(),
            initial_auth_window: initial_window_s.map(|s| Duration::from_secs(u64::from(s))),
            seed_authorized_lines: if vctx.is_live_usb() {
                self.ssh.ephemeral_authorized_lines.clone()
            } else {
                Vec::new()
            },
        };
        match StandingSshHandle::spawn(spec) {
            Ok(handle) => {
                self.ssh.active = Some(StandingSshTrack {
                    handle,
                    state_dir: self.state_dir.clone(),
                    live_usb: vctx.is_live_usb(),
                    ready: false,
                    auth_window_s: initial_window_s.unwrap_or(0),
                    pending_prompt: None,
                });
            }
            Err(e) => {
                gl_warn!("DEV_SYNC_STANDING_SSH_SPAWN_ERR: {e}");
                self.ssh.last_start_failure_at = Some(now);
                self.ssh.last_error = Some(short_err(&e));
                let had_sta = self.active_live_ssh().is_some();
                if had_sta {
                    self.stop_live_ssh_async(vctx.should_restore_ap_on_cancel(), out);
                    self.ssh.last_sta_error = Some("Unable to start SSH service".to_string());
                }
                if initial_window_s.is_some() {
                    self.ssh.last_auth_error = Some("Unable to start SSH service".to_string());
                }
                if had_sta || initial_window_s.is_some() {
                    self.emit_ssh_ui_update(vctx, out);
                }
            }
        }
    }

    pub(super) fn poll_standing_ssh(
        &mut self,
        vctx: DevSyncVehicleCtx,
        now: Instant,
        out: &mut DevSyncOutputs,
    ) {
        self.ssh.last_live_usb = vctx.is_live_usb();
        if self.ssh.allow_once_hold_until.is_some_and(|dl| now >= dl) {
            self.ssh.allow_once_hold_until = None;
        }

        let mut events = Vec::new();
        let mut finished = false;
        if let Some(ref track) = self.ssh.active {
            while let Ok(ev) = track.handle.try_recv() {
                events.push(ev);
            }
            finished = track.handle.is_finished();
        }

        let mut ended = false;
        for ev in events {
            if self.apply_standing_ssh_event(ev, vctx, now, out) {
                ended = true;
            }
        }

        if (ended || finished)
            && let Some(track) = self.ssh.active.take()
        {
            if let Some((req_id, _)) = track.pending_prompt {
                out.kodo_inputs
                    .push(KodoInput::DevSshAuthPromptDismissed { request_id: req_id });
            }
            let late_events = track.handle.join_and_drain();
            for ev in late_events {
                let _ = self.apply_standing_ssh_event(ev, vctx, now, out);
            }
        }

        let prev_displayed = self.displayed_reachable_ips(vctx).to_string();
        self.maybe_migrate_legacy_ssh_keys(vctx, now, out);
        self.poll_net_ifaces_and_eth0(vctx, now, out);
        self.reconcile_standing_ssh(vctx, now, out);
        if self.displayed_reachable_ips(vctx) != prev_displayed {
            self.emit_ssh_ui_update(vctx, out);
        }
    }

    fn apply_standing_ssh_event(
        &mut self,
        ev: StandingSshEvent,
        vctx: DevSyncVehicleCtx,
        now: Instant,
        out: &mut DevSyncOutputs,
    ) -> bool {
        match ev {
            StandingSshEvent::Ready => {
                if let Some(ref mut track) = self.ssh.active {
                    track.ready = true;
                }
                self.ssh.last_start_failure_at = None;
                self.ssh.last_error = None;
                self.ssh.last_auth_error = None;
                self.refresh_reachable_ips_now(vctx, now);
                self.emit_ssh_ui_update(vctx, out);
                false
            }
            StandingSshEvent::AuthWindowChanged(rem_s) => {
                if let Some(ref mut track) = self.ssh.active {
                    track.auth_window_s = rem_s;
                }
                self.emit_ssh_ui_update(vctx, out);
                false
            }
            StandingSshEvent::AuthPrompt(prompt) => {
                if let Some(ref mut track) = self.ssh.active {
                    track.pending_prompt = Some((prompt.request_id, prompt.is_certificate));
                }
                out.kodo_inputs.push(ssh_prompt_to_kodo_input(&prompt));
                false
            }
            StandingSshEvent::AuthPromptDismissed { request_id } => {
                if let Some(ref mut track) = self.ssh.active
                    && track.pending_prompt.is_some_and(|(id, _)| id == request_id)
                {
                    track.pending_prompt = None;
                }
                out.kodo_inputs
                    .push(KodoInput::DevSshAuthPromptDismissed { request_id });
                false
            }
            StandingSshEvent::AuthorizedKeySaved(saved_line) => {
                if vctx.is_live_usb() {
                    if !self.ssh.ephemeral_authorized_lines.contains(&saved_line) {
                        self.ssh.ephemeral_authorized_lines.push(saved_line);
                    }
                } else {
                    self.ssh.cached_disk_authorized_keys_count =
                        count_authorized_keys_in_dir(&self.state_dir).min(u16::MAX as usize) as u16;
                }
                self.sync_diag_marker_now(vctx);
                out.kodo_inputs
                    .push(KodoInput::DevSyncConfigSnapshot(self.config_snapshot()));
                self.emit_ssh_ui_update(vctx, out);
                false
            }
            StandingSshEvent::Failed(reason) => {
                gl_warn!("DEV_SYNC_STANDING_SSH_ERR: {reason}");
                let short = short_err(&reason);
                self.ssh.last_start_failure_at = Some(now);
                self.ssh.last_error = Some(short.clone());
                let had_window = self.ssh.pending_auth_window_secs.take().is_some()
                    || self
                        .ssh
                        .active
                        .as_ref()
                        .is_some_and(|t| t.auth_window_s > 0);
                if let Some(ref mut track) = self.ssh.active {
                    track.ready = false;
                    track.auth_window_s = 0;
                }
                let had_sta = self.active_live_ssh().is_some();
                if had_sta {
                    self.stop_live_ssh_async(vctx.should_restore_ap_on_cancel(), out);
                    self.ssh.last_sta_error = Some(short.clone());
                }
                if had_window {
                    self.ssh.last_auth_error = Some(short);
                }
                if had_sta || had_window {
                    self.emit_ssh_ui_update(vctx, out);
                }
                true
            }
            StandingSshEvent::Stopped => true,
        }
    }

    /// One-time transparent migration from legacy `dev-sync.json` SSH arrays into native
    /// `<state_dir>/authorized_keys` (skipped on Live-USB Try; retries at 2 s if `p4` is briefly RO).
    pub(super) fn maybe_migrate_legacy_ssh_keys(
        &mut self,
        vctx: DevSyncVehicleCtx,
        now: Instant,
        out: &mut DevSyncOutputs,
    ) {
        if !self.ssh.legacy_ssh_migration_pending || vctx.is_live_usb() {
            return;
        }
        if self
            .ssh
            .last_migration_attempt
            .is_some_and(|t| now.saturating_duration_since(t) < DIAG_MARKER_RETRY_INTERVAL)
        {
            return;
        }
        self.ssh.last_migration_attempt = Some(now);
        match migrate_legacy_ssh_keys_in_dir(&self.state_dir) {
            Ok(migrated) => {
                self.ssh.legacy_ssh_migration_pending = false;
                let fresh =
                    count_authorized_keys_in_dir(&self.state_dir).min(u16::MAX as usize) as u16;
                let changed = fresh != self.ssh.cached_disk_authorized_keys_count;
                self.ssh.cached_disk_authorized_keys_count = fresh;
                if migrated > 0 {
                    gl_log!(
                        "DEV_SYNC_SSH_LEGACY_MIGRATED: entries={migrated} total={fresh} dir={}",
                        self.state_dir.display()
                    );
                }
                if changed {
                    out.kodo_inputs
                        .push(KodoInput::DevSyncConfigSnapshot(self.config_snapshot()));
                    self.emit_ssh_ui_update(vctx, out);
                }
            }
            Err(e) => {
                gl_warn!("DEV_SYNC_SSH_LEGACY_MIGRATE_DEFER: {e}");
            }
        }
    }

    fn poll_net_ifaces_and_eth0(
        &mut self,
        vctx: DevSyncVehicleCtx,
        now: Instant,
        out: &mut DevSyncOutputs,
    ) {
        let shutting_down = self.ssh.shutdown_inhibited
            || matches!(
                vctx.power_phase,
                PowerPhase::PowerHold | PowerPhase::Quiescing | PowerPhase::PoweringDown
            );
        if !self.config.developer_mode_enabled || shutting_down {
            self.ssh.eth0_dhcp.cancel_async();
            if !self.config.developer_mode_enabled {
                self.ssh.last_reachable_ips.clear();
                self.ssh.last_ip_poll_at = None;
            }
            return;
        }
        if vctx.is_reverse() {
            self.ssh.eth0_dhcp.cancel_async();
        }
        let due = self
            .ssh
            .last_ip_poll_at
            .is_none_or(|t| now.saturating_duration_since(t) >= SSH_IP_REFRESH_INTERVAL);
        if !due {
            self.ssh.eth0_dhcp.reap_if_finished();
            return;
        }
        if !vctx.is_live_usb() {
            let fresh = count_authorized_keys_in_dir(&self.state_dir).min(u16::MAX as usize) as u16;
            if fresh != self.ssh.cached_disk_authorized_keys_count {
                self.ssh.cached_disk_authorized_keys_count = fresh;
                out.kodo_inputs
                    .push(KodoInput::DevSyncConfigSnapshot(self.config_snapshot()));
                self.emit_ssh_ui_update(vctx, out);
            }
        }
        self.refresh_reachable_ips_now(vctx, now);
    }

    pub(super) fn refresh_reachable_ips_now(&mut self, vctx: DevSyncVehicleCtx, now: Instant) {
        if !self.config.developer_mode_enabled {
            return;
        }
        self.ssh.last_ip_poll_at = Some(now);
        let ifaces = (self.env.net_ipv4_detector)();
        let shutting_down = self.ssh.shutdown_inhibited
            || matches!(
                vctx.power_phase,
                PowerPhase::PowerHold | PowerPhase::Quiescing | PowerPhase::PoweringDown
            );
        self.ssh.eth0_dhcp.poll(
            Eth0PollCtx {
                enabled_by_env: self.env.eth0_dhcp_enabled,
                developer_mode: self.config.developer_mode_enabled,
                shutting_down,
                reverse_active: vctx.is_reverse(),
                ifaces: &ifaces,
                now,
            },
            &self.env.ssh_runtime_dir,
        );
        let active_home_ip = self
            .active_live_ssh()
            .and_then(|sta| sta.active_ip.as_deref());
        self.ssh.last_reachable_ips =
            format_reachable_ssh_ips(&ifaces, &self.env.ap_iface, active_home_ip);
    }
}
