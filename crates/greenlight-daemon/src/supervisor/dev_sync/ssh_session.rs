// SPDX-License-Identifier: GPL-3.0-or-later
//! Parked-only Live SSH Debug session orchestration and ADB-style OpenSSH key/CA prompt routing.

use super::env::push_ssh_failed;
use super::ssh_worker::{LiveSshHandle, LiveSshSpec, SshWorkerCmd, SshWorkerEvent};
use super::{DevSyncController, DevSyncOutputs, DevSyncVehicleCtx, LiveSshTrack};
use greenlight_kodo::state::{
    DevLiveSshState, DevLiveSshUi, KodoInput, SshAuthDecision as KodoSshAuthDecision, StackStr,
};
use greenlight_sync::{SshAuthDecision, SshAuthPrompt, select_sta_iface};
use std::time::Duration;

impl DevSyncController {
    pub(super) fn start_live_ssh(&mut self, vctx: DevSyncVehicleCtx, out: &mut DevSyncOutputs) {
        if !vctx.is_parked_awake() {
            push_ssh_failed(out, "Shift to Park for SSH Debug");
            return;
        }
        if self.live_ssh.is_some() {
            return;
        }
        if self.upload.is_some() {
            push_ssh_failed(out, "Upload in progress");
            return;
        }
        if self.is_sta_draining() {
            push_ssh_failed(out, "Wi-Fi restoring, try again");
            return;
        }
        if self.config.networks_for_park_auto().is_empty() {
            push_ssh_failed(out, "Add an Auto on Park Wi-Fi slot first");
            return;
        }

        let ifaces = self.env.available_wlan_ifaces();
        let target_iface = select_sta_iface(&self.env.ap_iface, &ifaces, false);
        if target_iface == self.env.ap_iface && self.qr_setup.is_some() {
            self.stop_qr_setup(true, out);
        }

        match LiveSshHandle::spawn(LiveSshSpec {
            env: self.env.clone(),
            state_dir: self.state_dir.clone(),
            config: self.config.clone(),
            live_usb: vctx.is_live_usb(),
        }) {
            Ok(handle) => {
                self.live_ssh = Some(LiveSshTrack {
                    handle,
                    active_ip: None,
                    auth_window_s: 0,
                    pending_prompt: None,
                });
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
        if let Some(ssh) = self.live_ssh.take() {
            if let Some((req_id, _)) = ssh.pending_prompt {
                out.kodo_inputs
                    .push(KodoInput::DevSshAuthPromptDismissed { request_id: req_id });
            }
            ssh.handle.stop_async(restore_ap);
            let (handle, ap_paused) = ssh.handle.into_draining_parts();
            self.push_draining_worker(handle, Some(ap_paused));
            out.kodo_inputs
                .push(KodoInput::DevLiveSshUpdate(DevLiveSshUi {
                    state: DevLiveSshState::Off,
                    trusted_ssh_count: Some(self.trusted_ssh_count()),
                    ..DevLiveSshUi::default()
                }));
            gl_log!("DEV_SYNC_LIVE_SSH_STOP_REQUESTED: restore_ap={restore_ap}");
        }
    }

    pub(super) fn open_ssh_auth_window(
        &mut self,
        vctx: DevSyncVehicleCtx,
        duration_secs: u16,
        out: &mut DevSyncOutputs,
    ) {
        let clamped = duration_secs.clamp(10, 120);
        if !vctx.is_parked_awake() {
            if let Some(ref ssh) = self.live_ssh {
                out.kodo_inputs
                    .push(KodoInput::DevLiveSshUpdate(DevLiveSshUi {
                        state: if ssh.active_ip.is_some() {
                            DevLiveSshState::Active
                        } else {
                            DevLiveSshState::Off
                        },
                        ip_addr: StackStr::from_str_trunc(ssh.active_ip.as_deref().unwrap_or("")),
                        auth_window_remaining_s: 0,
                        trusted_ssh_count: Some(self.trusted_ssh_count()),
                        ..DevLiveSshUi::default()
                    }));
            }
            return;
        }
        let Some(ref mut ssh) = self.live_ssh else {
            out.kodo_inputs
                .push(KodoInput::DevLiveSshUpdate(DevLiveSshUi {
                    state: DevLiveSshState::Off,
                    trusted_ssh_count: Some(self.trusted_ssh_count()),
                    ..DevLiveSshUi::default()
                }));
            return;
        };
        if ssh.active_ip.is_none() {
            return;
        }
        ssh.auth_window_s = clamped;
        ssh.handle
            .send_cmd(SshWorkerCmd::OpenAuthWindow(Duration::from_secs(
                u64::from(clamped),
            )));
        out.kodo_inputs
            .push(KodoInput::DevLiveSshUpdate(DevLiveSshUi {
                state: DevLiveSshState::Active,
                ip_addr: StackStr::from_str_trunc(ssh.active_ip.as_deref().unwrap_or("")),
                auth_window_remaining_s: clamped,
                trusted_ssh_count: Some(self.trusted_ssh_count()),
                ..DevLiveSshUi::default()
            }));
    }

    pub(super) fn respond_ssh_auth(&mut self, request_id: u64, kodo_decision: KodoSshAuthDecision) {
        let Some(ref mut ssh) = self.live_ssh else {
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
        if let Some(ref ssh) = self.live_ssh {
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

        if (ended || finished)
            && let Some(ssh) = self.live_ssh.take()
        {
            if let Some((req_id, _)) = ssh.pending_prompt {
                out.kodo_inputs
                    .push(KodoInput::DevSshAuthPromptDismissed { request_id: req_id });
            }
            let (late_events, ap_left_paused) = ssh.handle.join_and_drain(vctx.awake);
            if ap_left_paused {
                self.ap_needs_restore_on_wake = true;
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
                if let Some(ref mut ssh) = self.live_ssh {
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
                if let Some(ref mut ssh) = self.live_ssh {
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
                if let Some(ref mut ssh) = self.live_ssh {
                    ssh.pending_prompt = Some((prompt.request_id, prompt.is_certificate));
                }
                out.kodo_inputs.push(ssh_prompt_to_kodo_input(&prompt));
                false
            }
            SshWorkerEvent::AuthPromptDismissed { request_id } => {
                if let Some(ref mut ssh) = self.live_ssh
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
