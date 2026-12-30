// SPDX-License-Identifier: GPL-3.0-or-later
//! Parked-only Live SSH Debug session orchestration and ADB-style OpenSSH key/CA prompt routing
//! backed by [`Wlan0RadioState::StaLiveSsh`] (single-radio) or [`AuxWlan1Job::LiveSsh`] (USB STA).

use super::env::push_ssh_failed;
use super::radio_fsm::{
    AuxWlan1Job, InteractiveStaKind, LiveSshTrack, StaLeaseCheck, Wlan0RadioState,
    check_interactive_sta_lease,
};
use super::ssh_worker::{LiveSshHandle, LiveSshSpec, SshWorkerCmd, SshWorkerEvent};
use super::{DevSyncController, DevSyncOutputs, DevSyncVehicleCtx};
use greenlight_kodo::state::{
    DevLiveSshState, DevLiveSshUi, KodoInput, SshAuthDecision as KodoSshAuthDecision, StackStr,
};
use greenlight_sync::{SshAuthDecision, SshAuthPrompt, select_sta_iface};
use std::time::Duration;

impl DevSyncController {
    fn active_live_ssh(&self) -> Option<&LiveSshTrack> {
        match (&self.wlan0, &self.aux_wlan1) {
            (Wlan0RadioState::StaLiveSsh(ssh), _) | (_, AuxWlan1Job::LiveSsh(ssh)) => Some(ssh),
            _ => None,
        }
    }

    fn active_live_ssh_mut(&mut self) -> Option<&mut LiveSshTrack> {
        match (&mut self.wlan0, &mut self.aux_wlan1) {
            (Wlan0RadioState::StaLiveSsh(ssh), _) | (_, AuxWlan1Job::LiveSsh(ssh)) => Some(ssh),
            _ => None,
        }
    }

    pub(super) fn start_live_ssh(&mut self, vctx: DevSyncVehicleCtx, out: &mut DevSyncOutputs) {
        if !vctx.is_parked_awake() {
            push_ssh_failed(out, "Shift to Park for SSH Debug");
            return;
        }
        let ifaces = self.env.available_wlan_ifaces();
        let target_iface = select_sta_iface(&self.env.ap_iface, &ifaces, false);
        let on_wlan0 = target_iface == self.env.ap_iface;

        match check_interactive_sta_lease(
            &self.wlan0,
            &self.aux_wlan1,
            on_wlan0,
            InteractiveStaKind::LiveSsh,
        ) {
            StaLeaseCheck::Ready => {}
            StaLeaseCheck::AlreadyActive => return,
            StaLeaseCheck::Blocked(msg) => {
                push_ssh_failed(out, msg);
                return;
            }
        }

        if self.config.networks_for_park_auto().is_empty() {
            push_ssh_failed(out, "Add an Auto on Park Wi-Fi slot first");
            return;
        }
        if on_wlan0 && matches!(self.wlan0, Wlan0RadioState::ApCompanion(_)) {
            self.stop_qr_setup(true, out);
        }

        match LiveSshHandle::spawn(LiveSshSpec {
            sta_iface: target_iface,
            env: self.env.clone(),
            state_dir: self.state_dir.clone(),
            config: self.config.clone(),
            live_usb: vctx.is_live_usb(),
        }) {
            Ok(handle) => {
                let track = Box::new(LiveSshTrack {
                    handle,
                    active_ip: None,
                    auth_window_s: 0,
                    pending_prompt: None,
                });
                if on_wlan0 {
                    self.wlan0 = Wlan0RadioState::StaLiveSsh(track);
                } else {
                    self.aux_wlan1 = AuxWlan1Job::LiveSsh(track);
                }
                out.kodo_inputs
                    .push(KodoInput::DevLiveSshUpdate(DevLiveSshUi {
                        state: DevLiveSshState::Connecting,
                        trusted_ssh_count: Some(self.trusted_ssh_count()),
                        ..DevLiveSshUi::default()
                    }));
            }
            Err(e) => {
                gl_warn!("DEV_SYNC_LIVE_SSH_SPAWN_ERR: {e}");
                push_ssh_failed(out, "Unable to start Live SSH");
            }
        }
    }

    pub(super) fn stop_live_ssh_async(&mut self, restore_ap: bool, out: &mut DevSyncOutputs) {
        if matches!(self.wlan0, Wlan0RadioState::StaLiveSsh(_))
            && let Wlan0RadioState::StaLiveSsh(ssh) =
                std::mem::replace(&mut self.wlan0, Wlan0RadioState::ApIdle)
        {
            if let Some((req_id, _)) = ssh.pending_prompt {
                out.kodo_inputs
                    .push(KodoInput::DevSshAuthPromptDismissed { request_id: req_id });
            }
            ssh.handle.stop_async(restore_ap);
            let (handle, ap_paused) = ssh.handle.into_draining_parts();
            self.wlan0 = Wlan0RadioState::from_draining_worker(handle, Some(ap_paused), false);
            out.kodo_inputs
                .push(KodoInput::DevLiveSshUpdate(DevLiveSshUi {
                    state: DevLiveSshState::Off,
                    trusted_ssh_count: Some(self.trusted_ssh_count()),
                    ..DevLiveSshUi::default()
                }));
            gl_log!("DEV_SYNC_LIVE_SSH_STOP_REQUESTED: radio=wlan0 restore_ap={restore_ap}");
            return;
        }
        if matches!(self.aux_wlan1, AuxWlan1Job::LiveSsh(_))
            && let AuxWlan1Job::LiveSsh(ssh) =
                std::mem::replace(&mut self.aux_wlan1, AuxWlan1Job::Idle)
        {
            if let Some((req_id, _)) = ssh.pending_prompt {
                out.kodo_inputs
                    .push(KodoInput::DevSshAuthPromptDismissed { request_id: req_id });
            }
            ssh.handle.stop_async(false);
            let (handle, _) = ssh.handle.into_draining_parts();
            self.aux_wlan1 = AuxWlan1Job::from_draining(handle);
            out.kodo_inputs
                .push(KodoInput::DevLiveSshUpdate(DevLiveSshUi {
                    state: DevLiveSshState::Off,
                    trusted_ssh_count: Some(self.trusted_ssh_count()),
                    ..DevLiveSshUi::default()
                }));
            gl_log!("DEV_SYNC_LIVE_SSH_STOP_REQUESTED: radio=aux_wlan1");
        }
    }

    pub(super) fn open_ssh_auth_window(
        &mut self,
        vctx: DevSyncVehicleCtx,
        duration_secs: u16,
        out: &mut DevSyncOutputs,
    ) {
        let clamped = duration_secs.clamp(10, 120);
        let trusted = self.trusted_ssh_count();
        if !vctx.is_parked_awake() {
            if let Some(ssh) = self.active_live_ssh() {
                out.kodo_inputs
                    .push(KodoInput::DevLiveSshUpdate(DevLiveSshUi {
                        state: if ssh.active_ip.is_some() {
                            DevLiveSshState::Active
                        } else {
                            DevLiveSshState::Off
                        },
                        ip_addr: StackStr::from_str_trunc(ssh.active_ip.as_deref().unwrap_or("")),
                        auth_window_remaining_s: 0,
                        trusted_ssh_count: Some(trusted),
                        ..DevLiveSshUi::default()
                    }));
            }
            return;
        }
        let Some(ssh) = self.active_live_ssh_mut() else {
            out.kodo_inputs
                .push(KodoInput::DevLiveSshUpdate(DevLiveSshUi {
                    state: DevLiveSshState::Off,
                    trusted_ssh_count: Some(trusted),
                    ..DevLiveSshUi::default()
                }));
            return;
        };
        let Some(ip) = ssh.active_ip.clone() else {
            return;
        };
        ssh.auth_window_s = clamped;
        ssh.handle
            .send_cmd(SshWorkerCmd::OpenAuthWindow(Duration::from_secs(
                u64::from(clamped),
            )));
        out.kodo_inputs
            .push(KodoInput::DevLiveSshUpdate(DevLiveSshUi {
                state: DevLiveSshState::Active,
                ip_addr: StackStr::from_str_trunc(&ip),
                auth_window_remaining_s: clamped,
                trusted_ssh_count: Some(trusted),
                ..DevLiveSshUi::default()
            }));
    }

    pub(super) fn respond_ssh_auth(&mut self, request_id: u64, kodo_decision: KodoSshAuthDecision) {
        let Some(ssh) = self.active_live_ssh_mut() else {
            return;
        };
        let is_ca_cert = ssh
            .pending_prompt
            .filter(|(id, _)| *id == request_id)
            .map(|(_, is_ca)| is_ca)
            .unwrap_or(false);
        if ssh.pending_prompt.is_some_and(|(id, _)| id == request_id) {
            ssh.pending_prompt = None;
        }
        // Kodo `ApproveSshKey` emits `AlwaysAllow` for button 2 ("Trust This CA") on OpenSSH certs;
        // translate `(AlwaysAllow, is_ca_cert == true)` into `greenlight_sync::SshAuthDecision::TrustCa`.
        let decision = match (kodo_decision, is_ca_cert) {
            (KodoSshAuthDecision::Deny, _) => SshAuthDecision::Deny,
            (KodoSshAuthDecision::AllowOnce, _) => SshAuthDecision::AllowOnce,
            (KodoSshAuthDecision::AlwaysAllow, true) => SshAuthDecision::TrustCa,
            (KodoSshAuthDecision::AlwaysAllow, false) => SshAuthDecision::AlwaysAllow,
        };
        ssh.handle.send_cmd(SshWorkerCmd::Respond {
            request_id,
            decision,
        });
    }

    pub(super) fn poll_live_ssh(&mut self, vctx: DevSyncVehicleCtx, out: &mut DevSyncOutputs) {
        let mut events = Vec::new();
        let mut finished = false;
        if let Some(ssh) = self.active_live_ssh() {
            while let Ok(ev) = ssh.handle.try_recv() {
                events.push(ev);
            }
            finished = ssh.handle.is_finished();
        }

        let mut ended = false;
        for ev in events {
            if self.apply_ssh_worker_event(ev, vctx, out) {
                ended = true;
            }
        }

        if ended || finished {
            let taken = if matches!(self.wlan0, Wlan0RadioState::StaLiveSsh(_)) {
                if let Wlan0RadioState::StaLiveSsh(ssh) =
                    std::mem::replace(&mut self.wlan0, Wlan0RadioState::ApIdle)
                {
                    Some((ssh, true))
                } else {
                    None
                }
            } else if matches!(self.aux_wlan1, AuxWlan1Job::LiveSsh(_)) {
                if let AuxWlan1Job::LiveSsh(ssh) =
                    std::mem::replace(&mut self.aux_wlan1, AuxWlan1Job::Idle)
                {
                    Some((ssh, false))
                } else {
                    None
                }
            } else {
                None
            };

            if let Some((ssh, was_wlan0)) = taken {
                if let Some((req_id, _)) = ssh.pending_prompt {
                    out.kodo_inputs
                        .push(KodoInput::DevSshAuthPromptDismissed { request_id: req_id });
                }
                let (late_events, ap_left_paused) = ssh
                    .handle
                    .join_and_drain(was_wlan0 && vctx.should_restore_ap_on_cancel());
                if was_wlan0 && ap_left_paused {
                    self.wlan0 = Wlan0RadioState::PausedForSleep;
                }
                for ev in late_events {
                    if self.apply_ssh_worker_event(ev, vctx, out) {
                        ended = true;
                    }
                }
                if !ended {
                    out.kodo_inputs
                        .push(KodoInput::DevLiveSshUpdate(DevLiveSshUi {
                            state: DevLiveSshState::Off,
                            trusted_ssh_count: Some(self.trusted_ssh_count()),
                            ..DevLiveSshUi::default()
                        }));
                }
            }
        }
    }

    fn apply_ssh_worker_event(
        &mut self,
        ev: SshWorkerEvent,
        vctx: DevSyncVehicleCtx,
        out: &mut DevSyncOutputs,
    ) -> bool {
        match ev {
            SshWorkerEvent::Active {
                ip_addr,
                trusted_ssh_count,
            } => {
                if let Some(ssh) = self.active_live_ssh_mut() {
                    ssh.active_ip = Some(ip_addr.clone());
                }
                out.kodo_inputs
                    .push(KodoInput::DevLiveSshUpdate(DevLiveSshUi {
                        state: DevLiveSshState::Active,
                        ip_addr: StackStr::from_str_trunc(&ip_addr),
                        error: StackStr::new(),
                        auth_window_remaining_s: 0,
                        trusted_ssh_count: Some(trusted_ssh_count),
                    }));
                false
            }
            SshWorkerEvent::AuthWindowChanged(rem_s) => {
                let trusted = self.trusted_ssh_count();
                if let Some(ssh) = self.active_live_ssh_mut() {
                    ssh.auth_window_s = rem_s;
                    if let Some(ref ip) = ssh.active_ip {
                        out.kodo_inputs
                            .push(KodoInput::DevLiveSshUpdate(DevLiveSshUi {
                                state: DevLiveSshState::Active,
                                ip_addr: StackStr::from_str_trunc(ip),
                                error: StackStr::new(),
                                auth_window_remaining_s: rem_s,
                                trusted_ssh_count: Some(trusted),
                            }));
                    }
                }
                false
            }
            SshWorkerEvent::AuthPrompt(prompt) => {
                if let Some(ssh) = self.active_live_ssh_mut() {
                    ssh.pending_prompt = Some((prompt.request_id, prompt.is_certificate));
                }
                out.kodo_inputs.push(ssh_prompt_to_kodo_input(&prompt));
                false
            }
            SshWorkerEvent::AuthPromptDismissed { request_id } => {
                if let Some(ssh) = self.active_live_ssh_mut()
                    && ssh.pending_prompt.is_some_and(|(id, _)| id == request_id)
                {
                    ssh.pending_prompt = None;
                }
                out.kodo_inputs
                    .push(KodoInput::DevSshAuthPromptDismissed { request_id });
                false
            }
            SshWorkerEvent::ConfigUpdated(updated_cfg) => {
                // Strictly merge newly approved SSH keys/CAs without clobbering live
                // `developer_mode_enabled`, `saved_networks`, or toggles (critical on Live-USB Try
                // and concurrent Kodo edits).
                for key in &updated_cfg.ssh_authorized_keys {
                    if !self.config.ssh_authorized_keys.contains(key) {
                        self.config.ssh_authorized_keys.push(key.clone());
                    }
                }
                for ca in &updated_cfg.ssh_trusted_user_ca_keys {
                    if !self.config.ssh_trusted_user_ca_keys.contains(ca) {
                        self.config.ssh_trusted_user_ca_keys.push(ca.clone());
                    }
                }
                self.sync_diag_marker_now(vctx);
                out.kodo_inputs
                    .push(KodoInput::DevSyncConfigSnapshot(self.config_snapshot()));
                false
            }
            SshWorkerEvent::Failed(reason) => {
                push_ssh_failed(out, &reason);
                true
            }
            SshWorkerEvent::Stopped => {
                out.kodo_inputs
                    .push(KodoInput::DevLiveSshUpdate(DevLiveSshUi {
                        state: DevLiveSshState::Off,
                        trusted_ssh_count: Some(self.trusted_ssh_count()),
                        ..DevLiveSshUi::default()
                    }));
                true
            }
        }
    }
}

fn ssh_prompt_to_kodo_input(prompt: &SshAuthPrompt) -> KodoInput {
    let display_fp = if prompt.is_certificate {
        prompt
            .ca_fingerprint
            .as_deref()
            .unwrap_or(&prompt.fingerprint)
    } else {
        prompt.fingerprint.as_str()
    };
    let principal_hint = if prompt.is_certificate {
        let key_id = prompt.cert_key_id.as_deref().unwrap_or("").trim();
        let principals = prompt.cert_principals.join(",");
        match (key_id.is_empty(), principals.is_empty()) {
            (false, false) => format!("{key_id} ({principals})"),
            (false, true) => key_id.to_string(),
            (true, false) => principals,
            (true, true) => prompt.user.clone(),
        }
    } else {
        prompt.user.clone()
    };
    KodoInput::DevSshAuthPrompt {
        request_id: prompt.request_id,
        is_ca_cert: prompt.is_certificate,
        key_type: StackStr::from_str_trunc(&prompt.key_type),
        fingerprint: StackStr::from_str_trunc(display_fp),
        principal_hint: StackStr::from_str_trunc(&principal_hint),
    }
}
