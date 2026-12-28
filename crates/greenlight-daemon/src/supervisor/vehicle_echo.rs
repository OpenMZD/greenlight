// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded HAL ACK diagnostics tracker and optimistic BCM/EQ/HUD vehicle-setting echo guard.

use crate::mzd_adapter::{MzdGuestClient, hal_command_label};
use greenlight_kodo::state::KodoVehicleState;
use mzd_protocol::{
    AckStatus, AudioEqParam, HalCommand, VehicleSettingKey as MzdVehicleSettingKey,
    VehicleSettingValue,
};
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

/// Bounded tracker mapping in-flight HAL command IDs to static command names so every non-OK
/// `HalFrame::Ack` is surfaced loudly with exact `(id, cmd, status, detail)` diagnostics.
pub(super) const MAX_PENDING_HAL_ACKS: usize = 128;

#[derive(Debug, Default)]
pub(super) struct PendingHalAckTracker {
    pub(super) entries: VecDeque<(u32, &'static str)>,
}

impl PendingHalAckTracker {
    pub(super) fn track(&mut self, id: u32, label: &'static str) {
        if self.entries.len() >= MAX_PENDING_HAL_ACKS {
            let _ = self.entries.pop_front();
        }
        self.entries.push_back((id, label));
    }

    pub(super) fn take(&mut self, id: u32) -> Option<&'static str> {
        let pos = self.entries.iter().position(|(k, _)| *k == id)?;
        self.entries.remove(pos).map(|(_, label)| label)
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Dispatch a state-changing or user-triggered `HalCommand` with `want_ack: true` and register its
/// command ID in `tracker` so any non-OK `HalAck` from `mzdd` / `mzd-vm` fails loudly in logs.
pub(super) fn send_hal_cmd_tracked(
    mzd: &mut MzdGuestClient,
    tracker: &mut PendingHalAckTracker,
    cmd: HalCommand,
) -> Option<u32> {
    let label = hal_command_label(&cmd);
    let id = mzd.send_cmd_ack(cmd)?;
    tracker.track(id, label);
    Some(id)
}

pub(super) fn signal_guest_ready_tracked(
    mzd: &mut MzdGuestClient,
    tracker: &mut PendingHalAckTracker,
    caps: u32,
) -> bool {
    if let Some(id) = mzd.signal_guest_ready_id(caps) {
        tracker.track(id, "GuestReady");
        true
    } else {
        false
    }
}

/// Grace window suppressing stale in-flight `HalEvent::Audio` / `HalEvent::VehicleSetting`
/// hardware echoes after a local user EQ, BCM setting, or HUD brightness mutation.
pub(super) const VEHICLE_ECHO_GRACE: Duration = Duration::from_millis(600);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InFlightBcmWrite {
    key: MzdVehicleSettingKey,
    prev_value: VehicleSettingValue,
    prev_hud_pct: u8,
    attempted_value: VehicleSettingValue,
}

/// Optimistic local mirror + per-key echo-suppression guard for `KodoVehicleState` mutations.
///
/// Prevents delayed TAU/BCM hardware readback echoes (e.g., `0x019C` carrying step `N-1` while
/// the user is already at step `N+1`) from snapping EQ/Vehicle/HUD sliders backwards under the
/// driver's knob or finger, while immediately confirming matching echoes and accepting hardware's
/// authoritative value once [`VEHICLE_ECHO_GRACE`] elapses or `mzdd` reconnects.
#[derive(Debug, Default)]
pub(super) struct VehicleStateEchoGuard {
    pending_eq: HashMap<AudioEqParam, (i8, Instant)>,
    pending_bcm: HashMap<MzdVehicleSettingKey, (VehicleSettingValue, Instant)>,
    pending_hud_brightness: Option<(u8, Instant)>,
    in_flight_bcm_cmds: HashMap<u32, InFlightBcmWrite>,
}

/// Convert `0..=100%` ADD HUD brightness onto Mazda's signed `-20..=+20` step range.
#[inline]
pub(super) const fn hud_percent_to_step(percent: u8) -> i32 {
    let pct = if percent > 100 { 100 } else { percent };
    (((pct as u16 * 40 + 50) / 100) as i32) - 20
}

/// Convert Mazda's signed `-20..=+20` ADD HUD brightness step onto `0..=100%`.
#[inline]
pub(super) const fn hud_step_to_percent(step: i32) -> u8 {
    let s = if step < -20 {
        -20
    } else if step > 20 {
        20
    } else {
        step
    };
    (((s + 20) * 100 + 20) / 40) as u8
}

impl VehicleStateEchoGuard {
    pub(super) fn on_local_eq(
        &mut self,
        vehicle_state: &mut KodoVehicleState,
        param: AudioEqParam,
        value: i8,
        now: Instant,
    ) {
        vehicle_state.set_eq_value(param, value);
        let target = vehicle_state.eq_value(param);
        self.pending_eq
            .insert(param, (target, now + VEHICLE_ECHO_GRACE));
    }

    pub(super) fn on_local_bcm(
        &mut self,
        vehicle_state: &mut KodoVehicleState,
        key: MzdVehicleSettingKey,
        value: VehicleSettingValue,
        now: Instant,
    ) {
        if key == MzdVehicleSettingKey::Custom {
            return;
        }
        vehicle_state.set_bcm_value(key, &value);
        if key == MzdVehicleSettingKey::HudBrightness {
            if let VehicleSettingValue::Int(step) = value {
                vehicle_state.hud_brightness_percent = if (-20..=20).contains(&step) {
                    hud_step_to_percent(step)
                } else {
                    step.clamp(0, 100) as u8
                };
            }
            self.pending_hud_brightness = None;
        }
        self.pending_bcm
            .insert(key, (value, now + VEHICLE_ECHO_GRACE));
    }

    pub(super) fn on_local_hud_brightness(
        &mut self,
        vehicle_state: &mut KodoVehicleState,
        percent: u8,
        now: Instant,
    ) {
        let clamped = percent.min(100);
        let expected_step = hud_percent_to_step(clamped);
        vehicle_state.hud_brightness_percent = clamped;
        vehicle_state.set_bcm_value(
            MzdVehicleSettingKey::HudBrightness,
            &VehicleSettingValue::Int(expected_step),
        );
        self.pending_hud_brightness = Some((clamped, now + VEHICLE_ECHO_GRACE));
        self.pending_bcm
            .remove(&MzdVehicleSettingKey::HudBrightness);
    }

    pub(super) fn apply_hal_audio(
        &mut self,
        vehicle_state: &mut KodoVehicleState,
        bose_amp: bool,
        eq: impl IntoIterator<Item = (AudioEqParam, i8)>,
        now: Instant,
    ) -> bool {
        let prev = *vehicle_state;
        vehicle_state.bose_amp_present = bose_amp;
        for (param, val) in eq {
            let clamped = param.clamp(val);
            if let Some(&(expected, deadline)) = self.pending_eq.get(&param) {
                if clamped == expected {
                    self.pending_eq.remove(&param);
                    vehicle_state.set_eq_value(param, clamped);
                } else if now < deadline {
                    continue;
                } else {
                    self.pending_eq.remove(&param);
                    vehicle_state.set_eq_value(param, clamped);
                }
            } else {
                vehicle_state.set_eq_value(param, clamped);
            }
        }
        *vehicle_state != prev
    }

    pub(super) fn apply_hal_vehicle_setting(
        &mut self,
        vehicle_state: &mut KodoVehicleState,
        resolved: MzdVehicleSettingKey,
        value: &VehicleSettingValue,
        now: Instant,
    ) -> bool {
        if resolved == MzdVehicleSettingKey::Custom {
            return false;
        }
        let prev = *vehicle_state;
        if let Some(&(expected, deadline)) = self.pending_bcm.get(&resolved) {
            if *value == expected {
                self.pending_bcm.remove(&resolved);
            } else if now < deadline {
                return false;
            } else {
                self.pending_bcm.remove(&resolved);
            }
        }
        if resolved == MzdVehicleSettingKey::HudBrightness
            && let Some((expected_pct, deadline)) = self.pending_hud_brightness
        {
            let expected_step = hud_percent_to_step(expected_pct);
            let matches = match *value {
                VehicleSettingValue::Int(v) if (-20..=20).contains(&v) => v == expected_step,
                VehicleSettingValue::Int(v) => v.clamp(0, 100) as u8 == expected_pct,
                _ => false,
            };
            if matches {
                self.pending_hud_brightness = None;
            } else if now < deadline {
                return false;
            } else {
                self.pending_hud_brightness = None;
            }
        }
        if resolved == MzdVehicleSettingKey::HudBrightness
            && let VehicleSettingValue::Int(v) = *value
        {
            if (-20..=20).contains(&v) {
                vehicle_state.set_bcm_value(resolved, value);
                vehicle_state.hud_brightness_percent = hud_step_to_percent(v);
            } else {
                let pct = v.clamp(0, 100) as u8;
                vehicle_state.hud_brightness_percent = pct;
                vehicle_state.set_bcm_value(
                    resolved,
                    &VehicleSettingValue::Int(hud_percent_to_step(pct)),
                );
            }
        } else {
            vehicle_state.set_bcm_value(resolved, value);
        }
        *vehicle_state != prev
    }

    fn current_bcm_value(
        vehicle_state: &KodoVehicleState,
        key: MzdVehicleSettingKey,
    ) -> VehicleSettingValue {
        let raw = vehicle_state.bcm_value(key);
        if key.is_bool() {
            VehicleSettingValue::Bool(raw != 0)
        } else {
            VehicleSettingValue::Int(raw)
        }
    }

    /// Record an ACK-tracked `SetVehicleSetting` write so non-`Ok` ACKs roll back `vehicle_state`
    /// cleanly and tighten `DoorLockMode` `bcm_max_values` on AT5/MT `InvalidValue`.
    pub(super) fn on_local_bcm_tracked(
        &mut self,
        vehicle_state: &mut KodoVehicleState,
        cmd_id: u32,
        key: MzdVehicleSettingKey,
        value: VehicleSettingValue,
        now: Instant,
    ) {
        if key == MzdVehicleSettingKey::Custom {
            return;
        }
        let (prev_value, prev_hud_pct) = self
            .in_flight_bcm_cmds
            .values()
            .find(|e| e.key == key)
            .map(|e| (e.prev_value, e.prev_hud_pct))
            .unwrap_or_else(|| {
                (
                    Self::current_bcm_value(vehicle_state, key),
                    vehicle_state.hud_brightness_percent,
                )
            });
        self.on_local_bcm(vehicle_state, key, value, now);
        self.in_flight_bcm_cmds.insert(
            cmd_id,
            InFlightBcmWrite {
                key,
                prev_value,
                prev_hud_pct,
                attempted_value: value,
            },
        );
    }

    /// Reconcile a `HalFrame::Ack` against tracked in-flight `SetVehicleSetting` writes.
    pub(super) fn on_bcm_ack(
        &mut self,
        vehicle_state: &mut KodoVehicleState,
        cmd_id: u32,
        status: AckStatus,
    ) -> Option<(MzdVehicleSettingKey, AckStatus, bool)> {
        let entry = self.in_flight_bcm_cmds.remove(&cmd_id)?;
        if status == AckStatus::Ok {
            let accepted_hud_pct = if entry.key == MzdVehicleSettingKey::HudBrightness {
                match entry.attempted_value {
                    VehicleSettingValue::Int(step) if (-20..=20).contains(&step) => {
                        hud_step_to_percent(step)
                    }
                    VehicleSettingValue::Int(v) => v.clamp(0, 100) as u8,
                    _ => vehicle_state.hud_brightness_percent,
                }
            } else {
                entry.prev_hud_pct
            };
            for pending in self.in_flight_bcm_cmds.values_mut() {
                if pending.key == entry.key {
                    pending.prev_value = entry.attempted_value;
                    pending.prev_hud_pct = accepted_hud_pct;
                }
            }
            return Some((entry.key, status, false));
        }

        let mut state_changed = false;
        if entry.key == MzdVehicleSettingKey::DoorLockMode
            && status == AckStatus::InvalidValue
            && let VehicleSettingValue::Int(attempted_int) = entry.attempted_value
            && let Some(slot) =
                greenlight_kodo::state::vehicle_setting_key_slot(MzdVehicleSettingKey::DoorLockMode)
        {
            let cur_max = vehicle_state.bcm_max_values[slot];
            let tightened = (attempted_int - 1).clamp(0, cur_max);
            if tightened < cur_max {
                vehicle_state.bcm_max_values[slot] = tightened;
                state_changed = true;
            }
        }

        let has_newer_for_key = self
            .in_flight_bcm_cmds
            .values()
            .any(|other| other.key == entry.key);
        if !has_newer_for_key {
            self.pending_bcm.remove(&entry.key);
            if entry.key == MzdVehicleSettingKey::HudBrightness {
                self.pending_hud_brightness = None;
                vehicle_state.hud_brightness_percent = entry.prev_hud_pct;
            }
            vehicle_state.set_bcm_value(entry.key, &entry.prev_value);
            state_changed = true;
        }
        Some((entry.key, status, state_changed))
    }

    pub(super) fn clear_pending(&mut self) {
        self.pending_eq.clear();
        self.pending_bcm.clear();
        self.pending_hud_brightness = None;
        self.in_flight_bcm_cmds.clear();
    }
}

/// Concise Kodo Rule 05 status notice for rejected `HalCommand::SetVehicleSetting` ACKs.
pub(super) fn vehicle_setting_ack_error_notice(status: AckStatus, detail: &str) -> &'static str {
    match status {
        AckStatus::BlockedByInterlock => {
            if detail.to_ascii_lowercase().contains("ignition") {
                "Ignition required"
            } else {
                "Shift to Park to change"
            }
        }
        AckStatus::InhibitedByReverse => "Unavailable in Reverse",
        AckStatus::InvalidValue => "Option not supported on this trim",
        AckStatus::Unsupported | AckStatus::DisabledByPolicy => "Setting not available",
        _ => "Setting update failed",
    }
}
