// SPDX-License-Identifier: GPL-3.0-or-later
//! Parked-only Home Wi-Fi STA SSH Debug lease orchestration (`Wlan0RadioState::StaLiveSsh` /
//! `AuxWlan1Job::LiveSsh`) and unified Kodo [`DevLiveSshUi`] status synthesis.

use super::env::short_err;
use super::radio_fsm::{
    AuxWlan1Job, InteractiveStaKind, LiveSshTrack, StaLeaseCheck, Wlan0RadioState,
    check_interactive_sta_lease,
};
use super::ssh_worker::{LiveSshHandle, LiveSshSpec, SshWorkerEvent};
use super::{DevSyncController, DevSyncOutputs, DevSyncVehicleCtx};
use greenlight_kodo::state::{DevLiveSshState, DevLiveSshUi, KodoInput, StackStr};
use greenlight_sync::select_sta_iface;
use std::time::Instant;

impl DevSyncController {
    pub(super) fn active_live_ssh(&self) -> Option<&LiveSshTrack> {
        match (&self.wlan0, &self.aux_wlan1) {
            (Wlan0RadioState::StaLiveSsh(ssh), _) | (_, AuxWlan1Job::LiveSsh(ssh)) => Some(ssh),
            _ => None,
        }
    }

    pub(super) fn active_live_ssh_mut(&mut self) -> Option<&mut LiveSshTrack> {
        match (&mut self.wlan0, &mut self.aux_wlan1) {
            (Wlan0RadioState::StaLiveSsh(ssh), _) | (_, AuxWlan1Job::LiveSsh(ssh)) => Some(ssh),
            _ => None,
        }
    }

    pub(super) fn effective_trusted_ssh_count(&self, vctx: DevSyncVehicleCtx) -> u16 {
        if vctx.is_live_usb() {
            self.ssh.ephemeral_trusted_count()
        } else {
            self.trusted_ssh_count()
        }
    }

    pub(super) fn trusted_ssh_count_for_ui(&self) -> u16 {
        if self
            .ssh
            .active
            .as_ref()
            .map(|t| t.live_usb)
            .unwrap_or(self.ssh.last_live_usb)
        {
            self.ssh.ephemeral_trusted_count()
        } else {
            self.trusted_ssh_count()
        }
    }

    pub(super) fn displayed_reachable_ips(&self, vctx: DevSyncVehicleCtx) -> &str {
        if !self.config.developer_mode_enabled {
            return "";
        }
        // Only advertise IPs as ready when sshd has confirmed `Ready` (or when idle with 0 keys
        // so the Authorize New SSH Key footer can preview where to connect once opened).
        let standing_ready = self.ssh.active.as_ref().is_some_and(|t| t.ready);
        let needs_listener = self.effective_trusted_ssh_count(vctx) > 0
            || self.active_live_ssh().is_some()
            || self.ssh.pending_auth_window_secs.is_some()
            || self
                .ssh
                .active
                .as_ref()
                .is_some_and(|t| t.auth_window_s > 0);
        if needs_listener && !standing_ready {
            return "";
        }
        self.ssh.last_reachable_ips.as_str()
    }

    pub(super) fn emit_ssh_ui_update(&self, vctx: DevSyncVehicleCtx, out: &mut DevSyncOutputs) {
        let standing_ready = self.ssh.active.as_ref().is_some_and(|t| t.ready);
        let (state, ip_addr, error) = match self.active_live_ssh() {
            Some(sta) => match sta.active_ip.as_deref() {
                Some(ip) if standing_ready => (DevLiveSshState::Active, ip, ""),
                _ => (DevLiveSshState::Connecting, "", ""),
            },
            None => match self.ssh.last_sta_error.as_deref() {
                Some(err) => (DevLiveSshState::Failed, "", err),
                None => (DevLiveSshState::Off, "", ""),
            },
        };
        let auth_window_remaining_s = self
            .ssh
            .active
            .as_ref()
            .map(|t| t.auth_window_s)
            .or(self.ssh.pending_auth_window_secs)
            .unwrap_or(0);
        let reachable = self.displayed_reachable_ips(vctx);
        let auth_err = self.ssh.last_auth_error.as_deref().unwrap_or("");
        out.kodo_inputs
            .push(KodoInput::DevLiveSshUpdate(DevLiveSshUi {
                state,
                ip_addr: StackStr::from_str_trunc(ip_addr),
                reachable_ips: StackStr::from_str_trunc(reachable),
                error: StackStr::from_str_trunc(error),
                ssh_auth_error: StackStr::from_str_trunc(auth_err),
                auth_window_remaining_s,
                trusted_ssh_count: Some(self.effective_trusted_ssh_count(vctx)),
            }));
    }

    pub(super) fn start_live_ssh(
        &mut self,
        vctx: DevSyncVehicleCtx,
        now: Instant,
        out: &mut DevSyncOutputs,
    ) {
        self.ssh.last_live_usb = vctx.is_live_usb();
        if !self.config.developer_mode_enabled {
            self.ssh.last_sta_error = Some("Enable Developer Mode first".to_string());
            self.emit_ssh_ui_update(vctx, out);
            return;
        }
        if !vctx.is_parked_awake() {
            self.ssh.last_sta_error = Some("Shift to Park for SSH Debug".to_string());
            self.emit_ssh_ui_update(vctx, out);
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
                self.ssh.last_sta_error = Some(msg.to_string());
                self.emit_ssh_ui_update(vctx, out);
                return;
            }
        }

        if self.config.networks_for_park_auto().is_empty() {
            self.ssh.last_sta_error = Some("Add an Auto on Park Wi-Fi slot first".to_string());
            self.emit_ssh_ui_update(vctx, out);
            return;
        }
        let pre_sta_qr_drain = if on_wlan0 {
            self.take_qr_handles_for_wlan0_sta(true, out)
        } else {
            Vec::new()
        };

        self.ssh.last_sta_error = None;
        self.ssh.last_start_failure_at = None;
        self.ssh.last_error = None;

        match LiveSshHandle::spawn(LiveSshSpec {
            sta_iface: target_iface,
            env: self.env.clone(),
            config: self.config.clone(),
            pre_sta_qr_drain,
        }) {
            Ok(handle) => {
                let track = Box::new(LiveSshTrack {
                    handle,
                    active_ip: None,
                });
                if on_wlan0 {
                    self.wlan0 = Wlan0RadioState::StaLiveSsh(track);
                } else {
                    self.aux_wlan1 = AuxWlan1Job::LiveSsh(track);
                }
                self.reconcile_standing_ssh(vctx, now, out);
                self.emit_ssh_ui_update(vctx, out);
            }
            Err((e, leftover_qr)) => {
                self.draining_qr.extend(leftover_qr);
                gl_warn!("DEV_SYNC_LIVE_SSH_SPAWN_ERR: {e}");
                self.ssh.last_sta_error = Some("Unable to start Live SSH".to_string());
                self.emit_ssh_ui_update(vctx, out);
            }
        }
    }

    pub(super) fn stop_live_ssh_async(&mut self, restore_ap: bool, out: &mut DevSyncOutputs) {
        let mut stopped = false;
        if matches!(self.wlan0, Wlan0RadioState::StaLiveSsh(_))
            && let Wlan0RadioState::StaLiveSsh(ssh) =
                std::mem::replace(&mut self.wlan0, Wlan0RadioState::ApIdle)
        {
            ssh.handle.stop_async(restore_ap);
            let (handle, ap_paused) = ssh.handle.into_draining_parts();
            self.wlan0 = Wlan0RadioState::from_draining_worker(handle, Some(ap_paused), false);
            stopped = true;
            gl_log!("DEV_SYNC_LIVE_SSH_STOP_REQUESTED: radio=wlan0 restore_ap={restore_ap}");
        } else if matches!(self.aux_wlan1, AuxWlan1Job::LiveSsh(_))
            && let AuxWlan1Job::LiveSsh(ssh) =
                std::mem::replace(&mut self.aux_wlan1, AuxWlan1Job::Idle)
        {
            ssh.handle.stop_async(false);
            let (handle, _) = ssh.handle.into_draining_parts();
            self.aux_wlan1 = AuxWlan1Job::from_draining(handle);
            stopped = true;
            gl_log!("DEV_SYNC_LIVE_SSH_STOP_REQUESTED: radio=aux_wlan1");
        }
        if !stopped {
            return;
        }
        self.ssh.last_sta_error = None;
        self.ssh.last_ip_poll_at = None;
        let reachable = if self.config.developer_mode_enabled
            && self.ssh.active.as_ref().is_some_and(|t| t.ready)
        {
            self.ssh.last_reachable_ips.as_str()
        } else {
            ""
        };
        let auth_err = self.ssh.last_auth_error.as_deref().unwrap_or("");
        out.kodo_inputs
            .push(KodoInput::DevLiveSshUpdate(DevLiveSshUi {
                state: DevLiveSshState::Off,
                reachable_ips: StackStr::from_str_trunc(reachable),
                ssh_auth_error: StackStr::from_str_trunc(auth_err),
                auth_window_remaining_s: self
                    .ssh
                    .active
                    .as_ref()
                    .map(|t| t.auth_window_s)
                    .unwrap_or(0),
                trusted_ssh_count: Some(self.trusted_ssh_count_for_ui()),
                ..DevLiveSshUi::default()
            }));
    }

    pub(super) fn poll_live_ssh(
        &mut self,
        vctx: DevSyncVehicleCtx,
        now: Instant,
        out: &mut DevSyncOutputs,
    ) {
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
            if self.apply_ssh_worker_event(ev, vctx, now, out) {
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
                let (late_events, ap_left_paused) = ssh
                    .handle
                    .join_and_drain(was_wlan0 && vctx.should_restore_ap_on_cancel());
                if was_wlan0 && ap_left_paused {
                    self.wlan0 = Wlan0RadioState::PausedForSleep;
                }
                self.ssh.last_ip_poll_at = None;
                for ev in late_events {
                    if self.apply_ssh_worker_event(ev, vctx, now, out) {
                        ended = true;
                    }
                }
                if !ended {
                    self.ssh.last_sta_error = None;
                    self.emit_ssh_ui_update(vctx, out);
                }
            }
        }
    }

    fn apply_ssh_worker_event(
        &mut self,
        ev: SshWorkerEvent,
        vctx: DevSyncVehicleCtx,
        now: Instant,
        out: &mut DevSyncOutputs,
    ) -> bool {
        match ev {
            SshWorkerEvent::Active { ip_addr } => {
                if let Some(ssh) = self.active_live_ssh_mut() {
                    ssh.active_ip = Some(ip_addr);
                }
                self.ssh.last_sta_error = None;
                self.refresh_reachable_ips_now(vctx, now);
                if self.ssh.active.as_ref().is_some_and(|t| t.ready) {
                    self.emit_ssh_ui_update(vctx, out);
                }
                false
            }
            SshWorkerEvent::Failed(reason) => {
                self.ssh.last_sta_error = Some(short_err(&reason));
                self.emit_ssh_ui_update(vctx, out);
                true
            }
            SshWorkerEvent::Stopped => {
                self.ssh.last_sta_error = None;
                self.emit_ssh_ui_update(vctx, out);
                true
            }
        }
    }
}
