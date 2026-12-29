//! Paired phone list management, connection predicates, and CarPlay auto-launch latch (#28).

mod horizon;

use super::{
    CARPLAY_PAIRED_START, CONNECT_HANDOFF_HOLD_SECS, CarPlaySessionIdentity, ConfirmKind,
    HOME_STOP_CARPLAY, KodoAction, KodoEngine, MAX_PAIRED_DEVICES_UI, PairedDeviceUi,
    STANDBY_RECONNECT_HINT_SECS, Screen, SettingCategoryId, StackStr, StandbyMode,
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
        // Detect BT ACL `connected: true -> false` handoff drop while `!carplay_live` (Apple iOS
        // drops BT ACL once Wi-Fi credentials are sent and spins up Wireless CarPlay over Wi-Fi)
        // and arm the calm 10 s UI handoff hold so status never strobes `Starting CarPlay… <-> Paired`.
        if !self.carplay_live && self.bt.carplay_fault.is_none() {
            for prev in &self.paired_devices {
                if prev.connected
                    && let Some(next) = devices.iter().find(|d| d.name == prev.name)
                    && !next.connected
                {
                    self.bt.connecting_hold = Some((prev.name, CONNECT_HANDOFF_HOLD_SECS));
                    break;
                }
            }
        }
        self.paired_devices.clear();
        self.bt.paired_device_macs = [StackStr::new(); MAX_PAIRED_DEVICES_UI];
        for (slot, d) in devices.iter().take(MAX_PAIRED_DEVICES_UI).enumerate() {
            self.paired_devices.push(*d);
            if let Some(mac) = macs.get(slot) {
                self.bt.paired_device_macs[slot] = *mac;
            }
        }
        if let Some((hold_name, _)) = self.bt.connecting_hold
            && !self.paired_devices.iter().any(|d| d.name == hold_name)
        {
            self.bt.connecting_hold = None;
        }
        if let Some(p_idx) = self.primary_display_device_index() {
            if !self.carplay_live
                || (self.is_device_carplay_connected(p_idx)
                    && (!self.live_mode || self.bt.carplay_device_name.is_empty()))
                || self.is_device_in_connect_hold(p_idx)
            {
                self.bt.carplay_device_name = self.paired_devices[p_idx].name;
            }
        } else if !self.carplay_live {
            self.bt.carplay_device_name.clear();
        }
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
            && self
                .settings_cats()
                .get(self.set_cat_idx)
                .is_some_and(|c| c.id == SettingCategoryId::CarPlay)
        {
            self.set_row_idx = CARPLAY_PAIRED_START + new_idx;
            self.sync_settings_scroll(false);
        }
        self.sync_frame_immediate();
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

    /// Exit active Bluetooth pairing UI cleanly after a brand-new or re-paired phone completes
    /// pairing, without emitting a duplicate `CancelBtPairing` action or interrupting active Reverse.
    /// Arms `explicit_launch_pending` and a calm 10 s handoff hold so Home Stop 0 shows steady
    /// `"Starting CarPlay…"` until Wireless CarPlay attaches over Wi-Fi.
    pub fn on_new_bt_device_paired(&mut self) {
        self.on_new_bt_device_paired_named(None);
    }

    /// Exit active Bluetooth pairing UI cleanly after a brand-new or re-paired phone completes
    /// pairing, locking the calm 10 s `"Starting CarPlay…"` handoff hold onto `paired_name` when
    /// known so multi-phone pairing never displays a previously-paired phone's name.
    pub fn on_new_bt_device_paired_named(&mut self, paired_name: Option<&str>) {
        let latched = self.bt.pairing;
        self.bt.pairing.clear_silently();
        self.bt.standby_wait_elapsed_s = 0.0;
        self.cp_launch.explicit_launch_pending = true;
        self.bt.just_paired_hint = true;
        if let Some(name) = paired_name.map(str::trim).filter(|s| !s.is_empty()) {
            let stack_name = StackStr::from_str_trunc(name);
            self.bt.connecting_hold = Some((stack_name, CONNECT_HANDOFF_HOLD_SECS));
            self.bt.carplay_device_name = stack_name;
        } else if let Some(p_idx) = self.primary_display_device_index()
            && let Some(dev) = self.paired_devices.get(p_idx)
        {
            self.bt.connecting_hold = Some((dev.name, CONNECT_HANDOFF_HOLD_SECS));
            self.bt.carplay_device_name = dev.name;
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

    #[inline]
    fn is_device_in_connect_hold(&self, idx: usize) -> bool {
        let Some((hold_name, rem)) = self.bt.connecting_hold else {
            return false;
        };
        if rem <= 0.0 {
            return false;
        }
        self.paired_devices
            .get(idx)
            .is_some_and(|d| d.name == hold_name)
    }

    /// Mirror the authoritative CarPlay transport and wireless Bluetooth MAC from
    /// `greenlight-daemon` so Wired USB never claims any Bluetooth paired row and duplicate-named
    /// or renamed wireless iPhones resolve accurately without post-hoc UI workarounds.
    pub fn set_carplay_session_identity(&mut self, identity: CarPlaySessionIdentity) {
        self.bt.session_identity = identity;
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

    /// Returns `true` iff paired phone `idx` is the active **live CarPlay** phone.
    ///
    /// Apple iOS sends `DISABLE_BLUETOOTH` once Wireless CarPlay brings up Wi-Fi RTSP, dropping
    /// BlueZ ACL (`dev.connected == false`) while `carplay_live == true`. Conversely, raw BlueZ ACL
    /// (`dev.connected == true`) while `!carplay_live` is only the pre-CarPlay BT handoff phase
    /// and MUST NEVER be labelled `"Connected"`!
    pub fn is_device_carplay_connected(&self, idx: usize) -> bool {
        if !self.carplay_live || idx >= self.paired_devices.len() {
            return false;
        }
        if self.bt.session_identity == CarPlaySessionIdentity::WiredUsb {
            return false;
        }
        if let CarPlaySessionIdentity::Wireless {
            bt_mac: Some(active_mac),
        } = self.bt.session_identity
            && !active_mac.is_empty()
            && self.bt.paired_device_macs[..self.paired_devices.len()]
                .iter()
                .any(|m| !m.is_empty())
        {
            return self.bt.paired_device_macs[idx]
                .as_str()
                .eq_ignore_ascii_case(active_mac.as_str());
        }
        let cp_name = self.bt.carplay_device_name.as_str().trim();
        if !cp_name.is_empty() && (!self.live_mode || cp_name != "Wireless CarPlay") {
            if let Some(bt_match) = self
                .paired_devices
                .iter()
                .position(|d| d.connected && device_names_match(d.name.as_str(), cp_name))
            {
                return idx == bt_match;
            }
            if let Some(first_match) = self
                .paired_devices
                .iter()
                .position(|d| device_names_match(d.name.as_str(), cp_name))
            {
                return idx == first_match;
            }
        }
        if self.paired_devices.len() == 1 {
            return true;
        }
        if let Some(bt_idx) = self.paired_devices.iter().position(|d| d.connected) {
            return idx == bt_idx;
        }
        idx == 0
    }

    /// Returns `true` iff paired phone `idx` is actively negotiating BT -> Wi-Fi CarPlay handoff:
    /// - Explicit `dev.connecting` or active 10 s `connecting_hold` stays visible even across
    ///   BT ACL drops (`DISABLE_BLUETOOTH`) or 2-phone hot-swaps.
    /// - Raw BlueZ ACL `dev.connected` counts as `"Connecting…"` strictly while `!carplay_live`
    ///   and no OTHER phone is explicitly targeted via `connecting_hold`/`d.connecting`
    ///   (prevents a previous phone's lingering BT ACL from overshadowing the hot-swap target).
    pub fn is_device_carplay_connecting(&self, idx: usize) -> bool {
        if self.is_device_carplay_connected(idx) {
            return false;
        }
        if self.is_device_in_connect_hold(idx)
            || self.paired_devices.get(idx).is_some_and(|d| d.connecting)
        {
            return true;
        }
        let other_explicit = (0..self.paired_devices.len()).any(|j| {
            j != idx && (self.is_device_in_connect_hold(j) || self.paired_devices[j].connecting)
        });
        !self.carplay_live
            && !other_explicit
            && self.paired_devices.get(idx).is_some_and(|d| d.connected)
    }

    /// Index of the primary displayed phone on Home Stop 0:
    /// Live CarPlay Connected -> Explicit connecting target -> Raw BT ACL handoff -> First paired.
    pub fn primary_display_device_index(&self) -> Option<usize> {
        (0..self.paired_devices.len())
            .find(|&i| self.is_device_carplay_connected(i))
            .or_else(|| {
                (0..self.paired_devices.len()).find(|&i| {
                    self.is_device_in_connect_hold(i) || self.paired_devices[i].connecting
                })
            })
            .or_else(|| {
                (0..self.paired_devices.len()).find(|&i| self.is_device_carplay_connecting(i))
            })
            .or_else(|| (!self.paired_devices.is_empty()).then_some(0))
    }

    /// True ONLY when 2+ phones are paired — `< 2` phones collapses the Down-Bump cue completely!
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
            self.bt.connecting_hold = Some((name, CONNECT_HANDOFF_HOLD_SECS));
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
        if self
            .bt
            .connecting_hold
            .is_some_and(|(hold_name, _)| hold_name == expected_name)
        {
            self.bt.connecting_hold = None;
            self.bt.just_paired_hint = false;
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
            let had_active_ssp =
                matches!(self.modals.active(), Some(ConfirmKind::SspPasskey { .. }));
            self.modals
                .dismiss_matching(|k| matches!(k, ConfirmKind::SspPasskey { .. }));
            if had_active_ssp {
                self.sync_critical_warning_modal();
            }
            // Zero-Hijack Boot Auto-Launch Latch:
            // Open live CarPlay automatically ONLY when:
            //   1. Driver explicitly requested connecting/pairing a phone (`explicit_launch_pending`), OR
            //   2. Driver is actively on the Pairing/Standby flow, OR
            //   3. Boot latch is still ARMED (`boot_auto_launch_armed == true`: untouched on Home Stop 0).
            // Once disarmed by ANY input/navigation, auto-connect completes silently in place!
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
            } else {
                self.cp_launch.pending_foreground = false;
                // Whisper-quiet emerald arrival shimmer without hijacking the active screen!
                self.cp_wave = -0.18;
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
            // During a 2-phone hot-swap teardown (`Phone A -> Phone B`), keep Home Stop 0
            // displaying the incoming connecting target (Phone B) with its 10 s handoff hold!
            if let Some(p_idx) = self.primary_display_device_index()
                && self.is_device_carplay_connecting(p_idx)
            {
                self.bt.carplay_device_name = self.paired_devices[p_idx].name;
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

/// Zero-allocation device display-name equality folding surrounding whitespace, Unicode curly
/// apostrophes (`\u{2018}`, `\u{2019}`, `\u{2032}` -> `'`), and ASCII case so BlueZ paired names
/// match iOS CarPlay `SessionState.device_name` strings reliably.
#[inline]
fn device_names_match(a: &str, b: &str) -> bool {
    let mut ai = a.trim().chars().map(fold_device_name_char);
    let mut bi = b.trim().chars().map(fold_device_name_char);
    loop {
        match (ai.next(), bi.next()) {
            (Some(ca), Some(cb)) if ca == cb => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

#[inline]
const fn fold_device_name_char(c: char) -> char {
    match c {
        '\u{2018}' | '\u{2019}' | '\u{2032}' => '\'',
        other => other.to_ascii_lowercase(),
    }
}
