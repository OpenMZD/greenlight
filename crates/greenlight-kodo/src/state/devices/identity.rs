//! Paired phone identity resolution, sticky preferred-primary tracking, and CarPlay handoff predicates.

use super::{CarPlaySessionIdentity, KodoEngine, StackStr};

impl KodoEngine {
    /// Seed or update the sticky preferred primary wireless phone (used for cold-boot cache
    /// hydration so alphabetical BlueZ ordering never overrides the most-recently-used phone).
    pub fn set_preferred_primary_device(&mut self, mac: Option<&str>, name: Option<&str>) {
        let mac_s = mac
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(StackStr::from_str_trunc)
            .unwrap_or_default();
        let name_s = name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(StackStr::from_str_trunc)
            .unwrap_or_default();
        self.set_preferred_primary_stack(mac_s, name_s);
        if !self.carplay_live
            && let Some(p_idx) = self.primary_display_device_index()
        {
            self.bt.carplay_device_name = self.paired_devices[p_idx].name;
        }
        self.sync_frame_immediate();
    }

    /// Canonical Bluetooth MAC of the sticky preferred primary wireless phone, if tracked.
    #[inline]
    pub fn preferred_primary_mac(&self) -> Option<&str> {
        let mac = self.bt.preferred_primary_mac.as_str().trim();
        (!mac.is_empty()).then_some(mac)
    }

    /// Name of the sticky preferred primary wireless phone, if one is currently tracked.
    #[inline]
    pub fn preferred_primary_name(&self) -> Option<&str> {
        let name = self.bt.preferred_primary_name.as_str().trim();
        (!name.is_empty()).then_some(name)
    }

    #[inline]
    pub(super) fn has_any_paired_device_mac(&self) -> bool {
        self.bt.paired_device_macs[..self.paired_devices.len()]
            .iter()
            .any(|m| !m.is_empty())
    }

    #[inline]
    pub(super) fn set_preferred_primary_stack(&mut self, mac: StackStr<18>, name: StackStr<32>) {
        if mac.is_empty() && name.is_empty() {
            return;
        }
        self.bt.preferred_primary_mac = mac;
        self.bt.preferred_primary_name = name;
    }

    #[inline]
    pub(crate) fn clear_preferred_primary(&mut self) {
        self.bt.preferred_primary_mac.clear();
        self.bt.preferred_primary_name.clear();
    }

    /// Resolve a paired-device slot by canonical Bluetooth MAC (ASCII case-insensitive when both
    /// target MAC and paired MACs are present), falling back to folded display-name matching only
    /// when MACs are unavailable.
    pub(super) fn find_paired_device_slot(
        &self,
        mac: StackStr<18>,
        name: StackStr<32>,
    ) -> Option<usize> {
        if !mac.is_empty() && self.has_any_paired_device_mac() {
            return (0..self.paired_devices.len()).find(|&i| {
                self.bt.paired_device_macs[i]
                    .as_str()
                    .eq_ignore_ascii_case(mac.as_str())
            });
        }
        let trimmed = name.as_str().trim();
        if !trimmed.is_empty() {
            return self
                .paired_devices
                .iter()
                .position(|d| device_names_match(d.name.as_str(), trimmed));
        }
        None
    }

    #[inline]
    pub(super) fn find_preferred_primary_index(&self) -> Option<usize> {
        self.find_paired_device_slot(
            self.bt.preferred_primary_mac,
            self.bt.preferred_primary_name,
        )
    }

    #[inline]
    pub(super) fn matches_preferred_primary_slot(&self, idx: usize) -> bool {
        if idx >= self.paired_devices.len() {
            return false;
        }
        if !self.bt.preferred_primary_mac.is_empty() && self.has_any_paired_device_mac() {
            return self.bt.paired_device_macs[idx]
                .as_str()
                .eq_ignore_ascii_case(self.bt.preferred_primary_mac.as_str());
        }
        let pref_name = self.bt.preferred_primary_name.as_str().trim();
        !pref_name.is_empty()
            && device_names_match(self.paired_devices[idx].name.as_str(), pref_name)
    }

    #[inline]
    pub(super) fn is_device_in_connect_hold(&self, idx: usize) -> bool {
        let Some(hold) = self.bt.connecting_hold else {
            return false;
        };
        if hold.remaining_s <= 0.0 || idx >= self.paired_devices.len() {
            return false;
        }
        if !hold.mac.is_empty() && self.has_any_paired_device_mac() {
            return self.bt.paired_device_macs[idx]
                .as_str()
                .eq_ignore_ascii_case(hold.mac.as_str());
        }
        let hold_name = hold.name.as_str().trim();
        !hold_name.is_empty()
            && device_names_match(self.paired_devices[idx].name.as_str(), hold_name)
    }

    #[inline]
    fn usable_carplay_device_name(&self) -> Option<&str> {
        let cp_name = self.bt.carplay_device_name.as_str().trim();
        (!cp_name.is_empty() && (!self.live_mode || cp_name != "Wireless CarPlay"))
            .then_some(cp_name)
    }

    /// Record the active wireless CarPlay phone as the sticky preferred primary phone.
    /// Wired USB sessions never clobber the preferred wireless phone.
    pub(crate) fn record_active_wireless_carplay_as_preferred(&mut self) {
        if self.bt.session_identity == CarPlaySessionIdentity::WiredUsb {
            return;
        }
        if let CarPlaySessionIdentity::Wireless {
            bt_mac: Some(active_mac),
        } = self.bt.session_identity
            && !active_mac.is_empty()
        {
            let matched_name = (0..self.paired_devices.len())
                .find(|&i| {
                    self.bt.paired_device_macs[i]
                        .as_str()
                        .eq_ignore_ascii_case(active_mac.as_str())
                })
                .map(|i| self.paired_devices[i].name)
                .or_else(|| {
                    self.carplay_live
                        .then(|| self.usable_carplay_device_name())
                        .flatten()
                        .map(StackStr::from_str_trunc)
                })
                .unwrap_or_default();
            self.set_preferred_primary_stack(active_mac, matched_name);
            return;
        }
        if !self.carplay_live {
            return;
        }
        if let Some(cp_name) = self.usable_carplay_device_name()
            && let Some(idx) = self
                .paired_devices
                .iter()
                .position(|d| d.connected && device_names_match(d.name.as_str(), cp_name))
                .or_else(|| {
                    self.paired_devices
                        .iter()
                        .position(|d| device_names_match(d.name.as_str(), cp_name))
                })
        {
            self.set_preferred_primary_stack(
                self.bt.paired_device_macs[idx],
                self.paired_devices[idx].name,
            );
            return;
        }
        if self.paired_devices.len() == 1 {
            self.set_preferred_primary_stack(
                self.bt.paired_device_macs[0],
                self.paired_devices[0].name,
            );
        } else if let Some(bt_idx) = self.paired_devices.iter().position(|d| d.connected) {
            self.set_preferred_primary_stack(
                self.bt.paired_device_macs[bt_idx],
                self.paired_devices[bt_idx].name,
            );
        }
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
            && self.has_any_paired_device_mac()
        {
            return self.bt.paired_device_macs[idx]
                .as_str()
                .eq_ignore_ascii_case(active_mac.as_str());
        }
        if let Some(cp_name) = self.usable_carplay_device_name() {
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
        if let Some(pref_idx) = self.find_preferred_primary_index() {
            return idx == pref_idx;
        }
        idx == 0
    }

    /// Returns `true` iff paired phone `idx` is actively negotiating BT -> Wi-Fi CarPlay handoff:
    /// - Explicit `dev.connecting` or active `connecting_hold` stays visible even across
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

    /// Returns `true` while any paired phone is actively negotiating BT -> Wi-Fi CarPlay handoff
    /// (live BT ACL, explicit connect/pair target, or active handoff hold).
    #[inline]
    pub(crate) fn has_active_carplay_handoff(&self) -> bool {
        !self.carplay_live
            && self.bt.carplay_fault.is_none()
            && ((0..self.paired_devices.len()).any(|i| self.is_device_carplay_connecting(i))
                || self.bt.connecting_hold.is_some_and(|h| h.remaining_s > 0.0))
    }

    pub(super) fn has_unique_name_match(&self, name: &str) -> bool {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return false;
        }
        let mut matches = self
            .paired_devices
            .iter()
            .filter(|d| device_names_match(d.name.as_str(), trimmed));
        matches.next().is_some() && matches.next().is_none()
    }

    pub(super) fn reconcile_hold_and_preferred_after_list_update(&mut self) {
        if let Some(mut hold) = self.bt.connecting_hold {
            if let Some(slot) = self.find_paired_device_slot(hold.mac, hold.name) {
                hold.seen_in_paired_list = true;
                if hold.mac.is_empty()
                    && !self.bt.paired_device_macs[slot].is_empty()
                    && self.has_unique_name_match(hold.name.as_str())
                {
                    hold.mac = self.bt.paired_device_macs[slot];
                }
                if hold.name.is_empty() {
                    hold.name = self.paired_devices[slot].name;
                }
                self.bt.connecting_hold = Some(hold);
            } else if hold.seen_in_paired_list {
                self.bt.connecting_hold = None;
                self.bt.just_paired_hint = false;
            }
        }
        if !self.bt.preferred_primary_mac.is_empty() || !self.bt.preferred_primary_name.is_empty() {
            if let Some(slot) = self.find_preferred_primary_index() {
                if self.bt.preferred_primary_mac.is_empty()
                    && !self.bt.paired_device_macs[slot].is_empty()
                    && self.has_unique_name_match(self.bt.preferred_primary_name.as_str())
                {
                    self.bt.preferred_primary_mac = self.bt.paired_device_macs[slot];
                }
                self.bt.preferred_primary_name = self.paired_devices[slot].name;
            } else {
                let protected_by_unseen_hold = self.bt.connecting_hold.is_some_and(|h| {
                    !h.seen_in_paired_list
                        && ((!self.bt.preferred_primary_mac.is_empty()
                            && h.mac
                                .as_str()
                                .eq_ignore_ascii_case(self.bt.preferred_primary_mac.as_str()))
                            || (!self.bt.preferred_primary_name.is_empty()
                                && device_names_match(
                                    h.name.as_str(),
                                    self.bt.preferred_primary_name.as_str(),
                                )))
                });
                let protected_by_live_wireless = self.carplay_live
                    && self.bt.session_identity != CarPlaySessionIdentity::WiredUsb;
                if !protected_by_unseen_hold && !protected_by_live_wireless {
                    self.clear_preferred_primary();
                }
            }
        }
        if self.carplay_live
            && matches!(
                self.bt.session_identity,
                CarPlaySessionIdentity::Wireless { .. }
            )
        {
            self.record_active_wireless_carplay_as_preferred();
        }
        if !self.carplay_live
            && let Some(hold) = self.bt.connecting_hold
            && !hold.seen_in_paired_list
            && !hold.name.is_empty()
        {
            self.bt.carplay_device_name = hold.name;
        } else if let Some(p_idx) = self.primary_display_device_index() {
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
    }

    /// Index of the primary displayed phone on Home Stop 0:
    /// 1. Live CarPlay connected
    /// 2. Explicit connecting target (`connecting_hold` or `dev.connecting`)
    /// 3. Active BT ACL handoff (`is_device_carplay_connecting`)
    /// 4. Sticky preferred / MRU paired phone (MAC match first, else name match)
    /// 5. First paired phone (`Some(0)`) if non-empty.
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
            .or_else(|| self.find_preferred_primary_index())
            .or_else(|| (!self.paired_devices.is_empty()).then_some(0))
    }
}

/// Zero-allocation device display-name equality folding surrounding whitespace, Unicode curly
/// apostrophes (`\u{2018}`, `\u{2019}`, `\u{2032}` -> `'`), and ASCII case so BlueZ paired names
/// match iOS CarPlay `SessionState.device_name` strings reliably.
#[inline]
pub(super) fn device_names_match(a: &str, b: &str) -> bool {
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
