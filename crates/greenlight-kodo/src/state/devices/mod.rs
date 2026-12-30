//! Paired phone list management, connection predicates, and CarPlay auto-launch latch (#28).

mod horizon;
mod identity;

use super::{
    CARPLAY_PAIRED_START, CONNECT_HANDOFF_HOLD_SECS, CarPlaySessionIdentity, ConfirmKind,
    ConnectingHold, FRESH_PAIR_HANDOFF_HOLD_SECS, HOME_STOP_CARPLAY, KodoAction, KodoEngine,
    MAX_PAIRED_DEVICES_UI, PairedDeviceUi, STANDBY_RECONNECT_HINT_SECS, Screen, SettingCategoryId,
    StackStr, StandbyMode,
};

impl KodoEngine {
    /// Update the real paired phone list from BlueZ / `greenlight-persist` (#28).
    /// Rebuilds the dynamic `Settings -> Phones` paired rows in place with zero render-loop allocations.
    pub fn set_paired_devices(&mut self, devices: &[PairedDeviceUi]) {
        self.set_paired_devices_with_macs(devices, &[]);
    }

    /// Update the real paired phone list alongside parallel canonical Bluetooth MAC addresses so
    /// duplicate-named or renamed wireless iPhones match the authoritative active session MAC
    /// with zero heap allocations and without changing `PairedDeviceUi`'s public layout.
    pub fn set_paired_devices_with_macs(
        &mut self,
        devices: &[PairedDeviceUi],
        macs: &[StackStr<18>],
    ) {
        self.arm_acl_drop_connect_hold(devices, macs);
        self.paired_devices.clear();
        self.bt.paired_device_macs = [StackStr::new(); MAX_PAIRED_DEVICES_UI];
        for (slot, d) in devices.iter().take(MAX_PAIRED_DEVICES_UI).enumerate() {
            self.paired_devices.push(*d);
            if let Some(mac) = macs.get(slot) {
                self.bt.paired_device_macs[slot] = *mac;
            }
        }
        self.reconcile_hold_and_preferred_after_list_update();
        let max_dev_idx = self.paired_devices.len();
        if self.dev_idx > max_dev_idx {
            self.dev_idx = max_dev_idx;
            self.springs.dev_pos_s.target = self.dev_idx as f32;
        }
        if self.bt.standby_row_idx > max_dev_idx {
            self.bt.standby_row_idx = max_dev_idx;
        }
        let mut expanded_reordered_idx = None;
        if let Some(exp_idx) = self.bt.expanded_phone_idx {
            let still_matches = self
                .paired_devices
                .get(exp_idx)
                .is_some_and(|d| d.name == self.bt.expanded_phone_name);
            if !still_matches {
                if let Some(new_idx) = self
                    .paired_devices
                    .iter()
                    .position(|d| d.name == self.bt.expanded_phone_name)
                {
                    self.bt.expanded_phone_idx = Some(new_idx);
                    expanded_reordered_idx = Some(new_idx);
                } else {
                    self.collapse_expanded_phone(false);
                }
            }
        }
        self.rebuild_carplay_settings_rows();
        if self.paired_devices.is_empty() {
            self.boot_veil.disarm_wake_wait();
            if !self.carplay_live
                && !self.cp_launch.pending_foreground
                && self.boot_veil.is_active()
            {
                self.dismiss_boot_veil_to_home(false, false);
            }
        }
        if let Some(new_idx) = expanded_reordered_idx
            && (self.nav_stack.top() == super::NavRoute::SettingsCarPlayWifi
                || (!self.is_settings_subpage()
                    && self
                        .settings_cats()
                        .get(self.set_cat_idx)
                        .is_some_and(|c| c.id == SettingCategoryId::CarPlay)))
        {
            self.set_row_idx = CARPLAY_PAIRED_START + new_idx;
            self.sync_settings_scroll(false);
        }
        self.sync_frame_immediate();
    }

    /// Detect BT ACL `connected: true -> false` handoff drop while `!carplay_live` (Apple iOS
    /// drops BT ACL once Wi-Fi credentials are sent and spins up Wireless CarPlay over Wi-Fi)
    /// and arm the calm 10 s UI handoff hold without shortening an active 30 s fresh-pair hold
    /// or letting another phone's lingering ACL drop hijack the targeted phone.
    fn arm_acl_drop_connect_hold(&mut self, devices: &[PairedDeviceUi], macs: &[StackStr<18>]) {
        if self.carplay_live || self.bt.carplay_fault.is_some() {
            return;
        }
        let has_next_macs = macs.iter().any(|m| !m.is_empty());
        for (prev_idx, prev) in self.paired_devices.iter().enumerate() {
            if !prev.connected {
                continue;
            }
            let prev_mac = self.bt.paired_device_macs[prev_idx];
            let dropped_next = if !prev_mac.is_empty() && has_next_macs {
                macs.iter()
                    .enumerate()
                    .find(|(_, m)| m.as_str().eq_ignore_ascii_case(prev_mac.as_str()))
                    .and_then(|(j, _)| devices.get(j))
            } else {
                devices.iter().find(|d| d.name == prev.name)
            };
            let Some(next) = dropped_next else {
                continue;
            };
            if next.connected {
                continue;
            }
            let allow_arm =
                self.bt.connecting_hold.is_none() || self.is_device_in_connect_hold(prev_idx);
            if allow_arm {
                let hold_secs = self
                    .bt
                    .connecting_hold
                    .map_or(CONNECT_HANDOFF_HOLD_SECS, |h| {
                        h.remaining_s.max(CONNECT_HANDOFF_HOLD_SECS)
                    });
                self.bt.connecting_hold =
                    Some(ConnectingHold::new(prev_mac, prev.name, hold_secs, true));
                break;
            }
        }
    }

    /// Synchronize timed 120 s Bluetooth discoverability state & real advertised BT adapter name (#28).
    pub fn set_pairing_state(
        &mut self,
        active: bool,
        remaining_s: f32,
        expired: bool,
        bt_name: &str,
    ) {
        self.bt.pairing.sync_external(active, remaining_s, expired);
        if active {
            self.bt.pairing_dismiss = super::PairingDismissHold::None;
            if self.screen == Screen::CarPlayStandby {
                self.bt.standby_mode = StandbyMode::Pairing;
            }
        }
        let trimmed = bt_name.trim();
        if !trimmed.is_empty() {
            self.bt.adapter_name.set_trunc(trimmed);
        }
        self.sync_frame_immediate();
    }

    /// Exit an active Bluetooth pairing flow cleanly after a transient pairing-start failure
    /// (for example BlueZ `Error.Busy` while the adapter is ready), displaying an optional bounded
    /// bottom status notice without poisoning Home with a sticky amber `"CarPlay Unavailable"`
    /// fault, emitting a duplicate `CancelBtPairing` action, or interrupting FMVSS 111 Reverse.
    pub fn on_bt_pairing_failed(&mut self, notice: &str) {
        let in_reverse = self.reverse.hw_engaged || self.screen == Screen::Reverse;
        let had_active_ssp = matches!(self.modals.active(), Some(ConfirmKind::SspPasskey { .. }));
        self.modals
            .dismiss_matching(|k| matches!(k, ConfirmKind::SspPasskey { .. }));
        if had_active_ssp {
            self.sync_critical_warning_modal();
        }
        if self.horizon.is_pairing_open() {
            if in_reverse {
                self.bt.pairing.clear_silently();
                self.bt.pairing_origin_screen = Screen::Home;
                self.horizon.close();
                self.clear_pairing_dismiss_immediate();
            } else {
                self.exit_pairing_horizon_inner(false);
            }
        } else {
            self.bt.pairing.clear_silently();
            let on_standby_pairing = self.bt.standby_mode == StandbyMode::Pairing
                && (self.screen == Screen::CarPlayStandby
                    || (in_reverse && self.prev_screen == Screen::CarPlayStandby));
            if on_standby_pairing {
                if self.paired_devices.is_empty() {
                    self.bt.pairing.sync_external(false, 0.0, true);
                } else {
                    self.bt.standby_mode = StandbyMode::DeviceList;
                }
            }
        }
        let trimmed = notice.trim();
        if !trimmed.is_empty() && !in_reverse {
            self.set_status_notice_for(trimmed, 4.5);
        }
        self.sync_frame_immediate();
    }

    /// Exit active Bluetooth pairing UI cleanly after a brand-new or re-paired phone completes
    /// pairing, without emitting a duplicate `CancelBtPairing` action or interrupting active Reverse.
    /// Arms `explicit_launch_pending` and a 30 s fresh-pair handoff hold so Home Stop 0 holds steady
    /// `"Starting CarPlay…"` across iOS consent prompts and initial Wi-Fi join.
    pub fn on_new_bt_device_paired(&mut self) {
        self.on_new_bt_device_paired_with_mac(None, None);
    }

    /// Exit active Bluetooth pairing UI cleanly after a brand-new or re-paired phone completes
    /// pairing, locking the sticky primary target and 30 s fresh-pair handoff hold onto `paired_name`.
    pub fn on_new_bt_device_paired_named(&mut self, paired_name: Option<&str>) {
        self.on_new_bt_device_paired_with_mac(None, paired_name);
    }

    /// Exit active Bluetooth pairing UI cleanly after a brand-new or re-paired phone completes
    /// pairing, locking the sticky primary phone and 30 s fresh-pair handoff hold onto `paired_mac`
    /// and `paired_name` so alphabetically earlier paired phones never steal Home Stop 0.
    pub fn on_new_bt_device_paired_with_mac(
        &mut self,
        paired_mac: Option<&str>,
        paired_name: Option<&str>,
    ) {
        let latched = self.bt.pairing;
        self.bt.pairing.clear_silently();
        self.bt.standby_wait_elapsed_s = 0.0;
        self.cp_launch.explicit_launch_pending = true;
        self.bt.just_paired_hint = true;

        let mut hold_mac = paired_mac
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(StackStr::from_str_trunc)
            .unwrap_or_default();
        let mut hold_name = paired_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(StackStr::from_str_trunc)
            .unwrap_or_default();
        if !hold_mac.is_empty() || !hold_name.is_empty() {
            let matched_slot = self.find_paired_device_slot(hold_mac, hold_name);
            if let Some(slot) = matched_slot {
                if hold_mac.is_empty() && self.has_unique_name_match(hold_name.as_str()) {
                    hold_mac = self.bt.paired_device_macs[slot];
                }
                if hold_name.is_empty() {
                    hold_name = self.paired_devices[slot].name;
                }
            }
            self.set_preferred_primary_stack(hold_mac, hold_name);
            self.bt.connecting_hold = Some(ConnectingHold::new(
                hold_mac,
                hold_name,
                FRESH_PAIR_HANDOFF_HOLD_SECS,
                matched_slot.is_some(),
            ));
            if !hold_name.is_empty() {
                self.bt.carplay_device_name = hold_name;
            }
        } else if let Some(p_idx) = self.primary_display_device_index()
            && let Some(dev) = self.paired_devices.get(p_idx)
        {
            let p_name = dev.name;
            let p_mac = self.bt.paired_device_macs[p_idx];
            self.set_preferred_primary_stack(p_mac, p_name);
            self.bt.connecting_hold = Some(ConnectingHold::new(
                p_mac,
                p_name,
                FRESH_PAIR_HANDOFF_HOLD_SECS,
                true,
            ));
            self.bt.carplay_device_name = p_name;
        }
        let had_active_ssp = matches!(self.modals.active(), Some(ConfirmKind::SspPasskey { .. }));
        self.modals
            .dismiss_matching(|k| matches!(k, ConfirmKind::SspPasskey { .. }));
        if had_active_ssp {
            self.sync_critical_warning_modal();
        }
        if self.horizon.is_pairing_open() {
            self.home_idx = HOME_STOP_CARPLAY;
            self.dismiss_pairing_to_home(latched);
        }
        if self.bt.standby_mode == StandbyMode::Pairing && !self.paired_devices.is_empty() {
            self.bt.standby_mode = StandbyMode::DeviceList;
        }
        self.rebuild_carplay_settings_rows();
        self.sync_frame_immediate();
    }

    /// Mirror the authoritative CarPlay transport and wireless Bluetooth MAC from
    /// `greenlight-daemon` so Wired USB never claims any Bluetooth paired row and duplicate-named
    /// or renamed wireless iPhones resolve accurately without post-hoc UI workarounds.
    pub fn set_carplay_session_identity(&mut self, identity: CarPlaySessionIdentity) {
        self.bt.session_identity = identity;
        if matches!(identity, CarPlaySessionIdentity::Wireless { .. }) {
            self.record_active_wireless_carplay_as_preferred();
        }
        self.rebuild_carplay_settings_rows();
        self.sync_frame_immediate();
    }

    /// Restore live CarPlay UI status without arrival side effects (no screen hijack, no
    /// `cp_wave` shimmer, no `connecting_hold` clear, no SSP modal dismissal) if an optimistic
    /// local forget on an ambiguous duplicate-name row disagreed with the supervisor's plan.
    pub fn restore_live_carplay_state_silent(
        &mut self,
        video_ready: bool,
        device_name: Option<&str>,
    ) {
        self.carplay_live = true;
        self.cp_launch.video_ready = video_ready;
        if let Some(name) = device_name.map(str::trim).filter(|s| !s.is_empty()) {
            self.bt.carplay_device_name = StackStr::from_str_trunc(name);
        }
        self.rebuild_carplay_settings_rows();
        self.sync_frame_immediate();
    }

    /// True ONLY when 2+ phones are paired (`< 2` phones collapses the Down-Bump cue completely).
    pub fn can_down_bump_devices(&self) -> bool {
        self.paired_devices.len() >= 2
    }

    /// Permanently disarm the boot auto-launch latch for this drive (called on ANY user navigation
    /// or input off untouched Home Stop 0 so background auto-connect never hijacks the driver).
    pub fn disarm_boot_auto_launch(&mut self) {
        self.cp_launch.boot_auto_launch_armed = false;
        self.boot_veil.disarm_wake_wait();
        if self.boot_veil.is_active() && !self.cp_launch.pending_foreground {
            self.dismiss_boot_veil_to_home(false, false);
        }
    }

    /// Disarm pending explicit CarPlay auto-launch (e.g. when a previously-disconnected phone
    /// reconnects over mDNS while waiting for a different newly paired or user-selected phone).
    pub fn disarm_explicit_launch(&mut self) {
        self.cp_launch.explicit_launch_pending = false;
    }

    /// Initiate 1-step connection/switch to paired phone `idx` (sends `ConnectSession` to `cprxd`
    /// and arms a calm 10 s UI handoff hold so BT ACL transitions never strobe `Paired`).
    pub(crate) fn initiate_connect_device(&mut self, idx: usize, explicit_launch: bool) {
        if idx < self.paired_devices.len() && !self.is_device_carplay_connected(idx) {
            for d in &mut self.paired_devices {
                d.connecting = false;
            }
            self.paired_devices[idx].connecting = true;
            let name = self.paired_devices[idx].name;
            let mac = self.bt.paired_device_macs[idx];
            self.set_preferred_primary_stack(mac, name);
            self.bt.connecting_hold = Some(ConnectingHold::new(
                mac,
                name,
                CONNECT_HANDOFF_HOLD_SECS,
                true,
            ));
            if !self.carplay_live {
                self.bt.carplay_device_name = name;
            }
            self.bt.standby_wait_elapsed_s = 0.0;
            self.cp_launch.explicit_launch_pending = explicit_launch;
            self.rebuild_carplay_settings_rows();
            self.push_action(KodoAction::ConnectPairedDevice(idx));
        }
    }

    /// Disconnect active session for paired phone `idx` WITHOUT removing its pairing or shrinking vaults.
    pub(crate) fn disconnect_paired_device(&mut self, idx: usize) {
        let Some(&dev) = self.paired_devices.get(idx) else {
            return;
        };
        let name = dev.name;
        self.bt.connecting_hold = None;
        self.bt.just_paired_hint = false;
        self.cp_launch.pending_foreground = false;
        self.paired_devices[idx].connected = false;
        self.paired_devices[idx].connecting = false;
        self.cp_launch.explicit_launch_pending = false;
        if !self.paired_devices.iter().any(|d| d.connected) {
            self.carplay_live = false;
            self.cp_launch.video_ready = false;
        }
        // Settle Home status cleanly to "Paired" instead of immediately claiming "Starting CarPlay…".
        self.bt.standby_wait_elapsed_s = STANDBY_RECONNECT_HINT_SECS;
        self.rebuild_carplay_settings_rows();
        self.push_action(KodoAction::DisconnectPairedDevice { index: idx, name });
    }

    /// Instant 1-push Forget from Settings -> Phones inline expanded row (zero modal, fail-closed name guard!).
    pub(crate) fn forget_paired_device_immediate(
        &mut self,
        idx: usize,
        expected_name: StackStr<32>,
    ) {
        if self
            .paired_devices
            .get(idx)
            .is_none_or(|d| d.name != expected_name)
        {
            self.collapse_expanded_phone(false);
            return;
        }
        let was_carplay_connected = self.is_device_carplay_connected(idx);
        let was_connecting = self.is_device_carplay_connecting(idx);
        let was_in_hold = self.is_device_in_connect_hold(idx);
        let was_preferred = self.matches_preferred_primary_slot(idx);
        if was_in_hold {
            self.bt.connecting_hold = None;
            self.bt.just_paired_hint = false;
        }
        if was_preferred {
            self.clear_preferred_primary();
        }
        self.paired_devices.remove(idx);
        for slot in idx..MAX_PAIRED_DEVICES_UI - 1 {
            self.bt.paired_device_macs[slot] = self.bt.paired_device_macs[slot + 1];
        }
        self.bt.paired_device_macs[MAX_PAIRED_DEVICES_UI - 1].clear();
        if was_carplay_connected {
            self.carplay_live = false;
            self.cp_launch.video_ready = false;
            self.bt.session_identity = CarPlaySessionIdentity::Unknown;
        }
        if was_carplay_connected || was_connecting {
            self.cp_launch.pending_foreground = false;
            self.cp_launch.explicit_launch_pending = false;
        }
        if !self.carplay_live {
            if let Some(p_idx) = self.primary_display_device_index() {
                self.bt.carplay_device_name = self.paired_devices[p_idx].name;
            } else {
                self.bt.carplay_device_name.clear();
            }
        }
        let max_dev_idx = self.paired_devices.len();
        if self.dev_idx > max_dev_idx {
            self.dev_idx = max_dev_idx;
            self.springs.dev_pos_s.target = self.dev_idx as f32;
        }
        if self.bt.standby_row_idx > max_dev_idx {
            self.bt.standby_row_idx = max_dev_idx;
        }
        self.collapse_expanded_phone(false);
        self.rebuild_carplay_settings_rows();
        self.push_action(KodoAction::ForgetPairedDevice {
            index: idx,
            name: expected_name,
        });
        self.sync_frame_immediate();
    }

    /// Cancel an in-flight connection attempt cleanly in place.
    /// Returns `true` if a connecting device (or active BT -> Wi-Fi handoff hold) was cancelled.
    pub(crate) fn cancel_connecting_device(&mut self) -> bool {
        let had_connecting = (0..self.paired_devices.len())
            .any(|i| self.is_device_carplay_connecting(i))
            || self.bt.connecting_hold.is_some();
        if !had_connecting {
            return false;
        }
        self.bt.connecting_hold = None;
        for i in 0..self.paired_devices.len() {
            self.paired_devices[i].connecting = false;
            if !self.is_device_carplay_connected(i) {
                self.paired_devices[i].connected = false;
            }
        }
        self.cp_launch.explicit_launch_pending = false;
        self.bt.just_paired_hint = false;
        self.cp_launch.pending_foreground = false;
        self.bt.standby_wait_elapsed_s = STANDBY_RECONNECT_HINT_SECS;
        self.rebuild_carplay_settings_rows();
        self.push_action(KodoAction::CancelBtConnect);
        self.sync_frame_immediate();
        true
    }

    pub(crate) fn handle_carplay_connected(&mut self, connected: bool) {
        let was_live = self.carplay_live;
        self.carplay_live = connected;
        if !self.live_mode {
            self.cp_launch.video_ready = connected;
        } else if !connected {
            self.cp_launch.video_ready = false;
        }
        if connected {
            self.boot_veil.consume();
            self.bt.carplay_fault = None;
            self.bt.connecting_hold = None;
            self.bt.just_paired_hint = false;
            for d in &mut self.paired_devices {
                d.connecting = false;
            }
            self.bt.standby_wait_elapsed_s = 0.0;
            self.record_active_wireless_carplay_as_preferred();
            let had_active_ssp =
                matches!(self.modals.active(), Some(ConfirmKind::SspPasskey { .. }));
            self.modals
                .dismiss_matching(|k| matches!(k, ConfirmKind::SspPasskey { .. }));
            if had_active_ssp {
                self.sync_critical_warning_modal();
            }
            if !was_live || self.cp_launch.explicit_launch_pending {
                // Zero-Hijack Boot Auto-Launch Latch:
                // Open live CarPlay automatically ONLY when:
                //   1. Driver explicitly requested connecting/pairing a phone (`explicit_launch_pending`), OR
                //   2. Driver is actively on the Pairing/Standby flow, OR
                //   3. Boot latch is still ARMED (`boot_auto_launch_armed == true`: untouched on Home Stop 0).
                // Once disarmed by ANY input/navigation, auto-connect completes silently in place!
                // Redundant in-session `CarPlayConnected(true)` refreshes (`was_live == true` without
                // a fresh `explicit_launch_pending`) preserve any armed `pending_foreground` latch
                // and active focus state while still refreshing preferred-primary identity above.
                let can_launch = self.sleep.is_awake()
                    && self.screen != Screen::Reverse
                    && !self.bt.pairing.is_active()
                    && !self.modals.is_open()
                    && !self.is_lifecycle_op_blocking_input()
                    && (self.cp_launch.explicit_launch_pending
                        || self.horizon.is_pairing_open()
                        || self.screen == Screen::CarPlayStandby
                        || (self.screen == Screen::Home
                            && self.home_idx == HOME_STOP_CARPLAY
                            && !self.horizon.is_device_horizon_open()
                            && self.cp_launch.boot_auto_launch_armed));
                if can_launch {
                    self.cp_launch.explicit_launch_pending = false;
                    self.cp_launch.boot_auto_launch_armed = false;
                    if self.live_mode && !self.cp_launch.video_ready {
                        // Hold Settings/Home completely crisp at 1.0 alpha until the first real
                        // CODA960 DMABUF IDR binds (`CarPlayVideoReady(true)`), eliminating the
                        // ~0.5-1.7 s blank/dim mid-animation pause!
                        self.cp_launch.pending_foreground = true;
                    } else {
                        self.cp_launch.pending_foreground = false;
                        if !(self.screen == Screen::Home && self.horizon.is_pairing_open()) {
                            self.stop_pairing_if_active();
                            self.close_device_horizon(false);
                        }
                        self.go_screen(Screen::CarPlay);
                    }
                } else if !was_live {
                    self.cp_launch.pending_foreground = false;
                    // Whisper-quiet emerald arrival shimmer without hijacking the active screen!
                    self.cp_wave = -0.18;
                }
            }
        } else {
            self.bt.session_identity = CarPlaySessionIdentity::Unknown;
            self.cp_launch.pending_foreground = false;
            // Only reset standby reconnect hint timer on a real live -> disconnected drop;
            // explicit `disconnect_paired_device()` already set `carplay_live = false` and
            // settled `standby_wait_elapsed_s` so Home Stop 0 shows calm "Paired" without
            // flashing "Connecting…" when same-frame `CarPlayConnected(false)` arrives!
            if was_live {
                self.bt.standby_wait_elapsed_s = 0.0;
            }
            // Sync Home Stop 0 label cleanly onto the sticky primary phone (whether an incoming
            // hot-swap target or the preferred wireless phone after a Wired USB or wireless drop).
            if let Some(p_idx) = self.primary_display_device_index() {
                self.bt.carplay_device_name = self.paired_devices[p_idx].name;
            } else if self.live_mode {
                self.bt.carplay_device_name.clear();
            }
            if self.screen == Screen::CarPlay {
                self.go_screen_silent(Screen::Home);
            } else if self.screen == Screen::Reverse && self.prev_screen == Screen::CarPlay {
                self.prev_screen = Screen::Home;
                self.home_idx = 0;
                self.nav_stack.reset_to(super::NavRoute::Home);
            }
        }
        self.rebuild_carplay_settings_rows();
    }
}
