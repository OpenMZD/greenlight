// SPDX-License-Identifier: GPL-3.0-or-later
//! i-ELOOP `0x0153` electrical topology, 12 V battery SOC, corroborated moving bypass regen,
//! capacitor voltage/charge, and i-stop readiness classifiers on [`KodoVehicleTelemetry`].

use mzd_protocol::{
    EEM_VALID_IELOOP_BARS, EEM_VALID_IELOOP_FLOW, EEM_VALID_IELOOP_TOTALS,
    EEM_VALID_ISTOP_READINESS, EEM_VALID_ISTOP_STATE, ISTOP_FLAG_DENY_AC, ISTOP_FLAG_DENY_BATT,
    ISTOP_FLAG_DENY_DPF, ISTOP_FLAG_LAMP_AMBER, ISTOP_FLAG_LAMP_GREEN, ISTOP_FLAG_PT_READY,
    ISTOP_FLAG_READY, IgnitionState, VehicleGear,
};

use super::super::types::OilLevelTone;
use super::{
    BATT_SOC_CHARGING_12V_MAX_X10, Direct12vSub, IeloopElectricalState, KodoVehicleTelemetry,
};

/// Minimum forward vehicle speed (`3.0 km/h` in `0.1 km/h` units) required before corroborated
/// regeneration can override closed-bypass `Charging12V` mode.
const BYPASS_REGEN_MIN_SPEED_KPH_X10: u16 = 30;
/// Equivalent high-resolution PCM speed floor (`3.00 km/h` in `0.01 km/h` units).
const BYPASS_REGEN_MIN_PCM_SPEED_KPH_X100: u16 = 300;

impl KodoVehicleTelemetry {
    /// Validated 12 V battery state-of-charge in `0.1%` units (`0..=1000` -> `0.0%..100.0%`),
    /// preferring live `EEM_VALID_BATT_SOC` from `EvtEnergyEconomy` (`0x015E`/`0x0123`) and
    /// falling back to `batt_soc_preview_pct_x10` for preview harnesses and unit tests.
    #[inline]
    pub const fn batt_soc_pct_x10(&self) -> Option<u16> {
        match self.eco.battery_soc_pct_x10() {
            Some(v) => Some(v),
            None => match self.batt_soc_preview_pct_x10 {
                Some(v) if v <= 1_000 => Some(v),
                _ => None,
            },
        }
    }

    /// Validated live 12 V battery state-of-charge percentage (`0.0..=100.0%`).
    #[inline]
    pub const fn batt_soc_pct(&self) -> Option<f32> {
        match self.batt_soc_pct_x10() {
            Some(v) => Some(v as f32 * 0.1),
            None => None,
        }
    }

    /// True when Mazda's `0x0153` recovery flag (`DcdcSocChrgOver_U_Rq == 17`) or live 12 V
    /// battery SOC (`<= 65.0%`) confirms 12 V battery recovery charging while bypass is closed.
    #[inline]
    fn is_charging_12v_recovery(&self) -> bool {
        self.eco.dcdc_charging_12v_recovery()
            || self
                .batt_soc_pct_x10()
                .is_some_and(|soc| soc <= BATT_SOC_CHARGING_12V_MAX_X10)
    }

    /// Raw validated `0x0112` `cap_soc_pct_warn` (`0..=100`, where Mazda3 real-car span is `[36..=94]`).
    #[inline]
    pub const fn cap_soc_raw_valid(&self) -> Option<u8> {
        self.eco.cap_soc_pct()
    }

    /// Capacitor charge bar count (`0..=6`), delegating to `EnergyEconomyEvent::cap_charge_bars`.
    #[inline]
    pub const fn cap_charge_bars(&self) -> Option<u8> {
        self.eco.cap_charge_bars()
    }

    /// Normalized usable EDLC capacitor charge fraction (`0.0..=1.0`), rescaling Mazda3 `0x0112`
    /// `[36..=94]` (`12.0 V..=25.0 V`) to `[0.0..=1.0]`, falling back to `0x0147` 6-bar count.
    pub fn usable_cap_frac(&self) -> Option<f32> {
        if let Some(raw) = self.cap_soc_raw_valid() {
            Some(((f32::from(raw) - 36.0) / 58.0).clamp(0.0, 1.0))
        } else {
            self.cap_charge_bars()
                .map(|bars| (f32::from(bars) / 6.0).clamp(0.0, 1.0))
        }
    }

    /// Usable capacitor charge percentage (`0..=100`), rescaled from `[36..=94]` or 6-bar fallback.
    pub fn cap_soc_pct(&self) -> Option<u8> {
        self.usable_cap_frac()
            .map(|f| (f * 100.0).round().clamp(0.0, 100.0) as u8)
    }

    /// Normalized capacitor charge fraction (`0.0..=1.0`), alias of [`Self::usable_cap_frac`].
    #[inline]
    pub fn cap_charge_frac(&self) -> Option<f32> {
        self.usable_cap_frac()
    }

    /// Linear EDLC capacitor voltage (`12.0..=25.0 V`) mapped from usable charge fraction.
    /// Rendered cleanly as `{v:.1} V` (never prefixed with `~`).
    #[inline]
    pub fn cap_volts(&self) -> Option<f32> {
        self.usable_cap_frac().map(|u| 12.0 + u * 13.0)
    }

    /// Live 12 V cabin bus voltage in Volts:
    /// 1. Calibrated ATOD ADC rail (`battery_mv` from `state.shm` / `HalEvent::Power`)
    /// 2. Coarse CAN GCC rail (`powertrain.can_battery_mv`, `250 mV` steps)
    /// 3. `0x0153` DC-DC output target (`0.0368 * dcdc_out_u_rq + 8.11`, when not `0xFF` SNA)
    pub fn bus_volts(&self) -> Option<f32> {
        if let Some(mv) = self.battery_mv
            && mv > 0
        {
            return Some(f32::from(mv) / 1000.0);
        }
        if let Some(mv) = self.powertrain.can_battery_mv
            && mv > 0
        {
            return Some(f32::from(mv) / 1000.0);
        }
        if self.eco.dcdc_valid() && self.eco.dcdc_out_u_rq != 0xFF && self.eco.dcdc_out_u_rq > 0 {
            return Some(0.0368 * f32::from(self.eco.dcdc_out_u_rq) + 8.11);
        }
        None
    }

    /// True when a moving forward vehicle reports corroborated live regeneration across both
    /// `0x0149` (`regen_watts() > 0`, rejecting SNA) and `0x0147` (`regen_bar_lvl` in `1..=10`).
    ///
    /// Allows real deceleration energy harvest to display cyan `Regenerating` and live Regen Power
    /// even while Mazda's PCM keeps the `0x0153` Direct-Connect Bypass Relay closed for 12 V
    /// battery recovery (`Charging12V`), while failing closed on stationary/parked/reversing
    /// alternator surges and uncorroborated single-channel spikes.
    fn is_corroborated_moving_bypass_regen(&self) -> bool {
        if matches!(self.gear, VehicleGear::Park | VehicleGear::Reverse) {
            return false;
        }
        let moving_forward = self.speed_kph_x10 >= BYPASS_REGEN_MIN_SPEED_KPH_X10
            || self
                .powertrain
                .pcm_speed_kph_x100
                .is_some_and(|s| s >= BYPASS_REGEN_MIN_PCM_SPEED_KPH_X100);
        let has_live_watts = self.eco.regen_watts().is_some_and(|w| w > 0);
        let has_live_bars = (self.eco.valid_mask & EEM_VALID_IELOOP_BARS) != 0
            && (1..=10).contains(&self.eco.regen_bar_lvl);
        moving_forward && has_live_watts && has_live_bars
    }

    /// Authoritative 4-state i-ELOOP electrical topology (`Regenerating`, `CapacitorSupply`,
    /// `Direct12V(Normal | DcDcStandby | DpfRegen | Charging12V | HighLoad)`, or `EngineOff`).
    pub fn electrical_state(&self) -> IeloopElectricalState {
        if matches!(self.ignition, IgnitionState::Off | IgnitionState::Acc) {
            return IeloopElectricalState::EngineOff;
        }
        if self.powertrain.engine_rpm == Some(0) {
            return IeloopElectricalState::EngineOff;
        }
        if self.eco.valid_mask == 0 && self.powertrain.engine_rpm.is_none() {
            return IeloopElectricalState::EngineOff;
        }

        // 1. Active deceleration regeneration via canonical `EnergyEconomyEvent::is_regen_active()`
        //    (strictly prioritizes live `0x0149` Watts over stale `0x0147` bars). While closed-bypass
        //    12 V battery recovery (`Charging12V`, `dir_rly == 1` with `DcdcSocChrgOver_U_Rq == 17`
        //    or live `battery_soc_pct_x10 <= 650`) is active, fail closed on stationary/idle
        //    alternator surges and single-channel spikes, but allow corroborated forward-moving
        //    deceleration regen (`0x0149 > 0` AND `0x0147 1..=10`) to enter `Regenerating` cleanly.
        //    Legacy `0x0179` fallback applies only when `0x0153`, `0x0147`, and `0x0149` are ALL
        //    absent so boot-time `0x0179 = [01, 00, 00]` never fakes active regen.
        let dcdc_valid = self.eco.dcdc_valid();
        let ctl_start = self.eco.dcdc_ctl_start().unwrap_or(false);
        let forced_term = self.eco.dcdc_forced_termination().unwrap_or(false);
        let dir_rly = self.eco.dcdc_direct_connect_relay().unwrap_or(false);
        let charging_12v_bypass = dcdc_valid && dir_rly && self.is_charging_12v_recovery();
        if !charging_12v_bypass {
            let totals_live = self.eco.regen_watts().is_some();
            let is_regen_live = if totals_live {
                self.eco.is_regen_active()
            } else {
                let legacy_flow_only = !dcdc_valid
                    && (self.eco.valid_mask & (EEM_VALID_IELOOP_BARS | EEM_VALID_IELOOP_TOTALS))
                        == 0;
                let has_legacy_regen = legacy_flow_only
                    && (self.eco.valid_mask & EEM_VALID_IELOOP_FLOW) != 0
                    && (self.eco.energy_flow_state == 1 || self.eco.energy_flow_state == 3);
                self.eco.is_regen_active() || has_legacy_regen
            };
            if is_regen_live {
                return IeloopElectricalState::Regenerating;
            }
        } else if ctl_start && !forced_term && self.is_corroborated_moving_bypass_regen() {
            return IeloopElectricalState::Regenerating;
        }

        // 2. Authoritative `0x0153` (`CAN 0x20A`) DC-DC & Direct-Connect Bypass Relay truth:
        if dcdc_valid {
            if !ctl_start || forced_term {
                return IeloopElectricalState::Direct12V(Direct12vSub::DcDcStandby);
            }
            if dir_rly {
                return IeloopElectricalState::Direct12V(self.classify_direct_12v_bypass());
            }
            return IeloopElectricalState::CapacitorSupply;
        }

        // 3. Fallback when `0x0153` has not arrived yet:
        if ((self.eco.valid_mask & EEM_VALID_IELOOP_BARS) != 0 && self.eco.cap_to_elec_active != 0)
            || ((self.eco.valid_mask & EEM_VALID_IELOOP_BARS) == 0
                && (self.eco.valid_mask & EEM_VALID_IELOOP_FLOW) != 0
                && (self.eco.energy_flow_state == 2 || self.eco.energy_flow_state == 3))
        {
            return IeloopElectricalState::CapacitorSupply;
        }

        IeloopElectricalState::Direct12V(Direct12vSub::Normal)
    }

    /// Classify Mazda's 4 documented Direct-12 V bypass triggers (`DirCnnctRlyCtl == 1` with
    /// DC-DC active and not force-terminated):
    /// 1. Diesel DPF regeneration (`ISTOP_FLAG_DENY_DPF`)
    /// 2. 12 V battery recovery charging (`DcdcSocChrgOver_U_Rq == 17` or live `battery_soc_pct_x10 <= 650`)
    /// 3. High cabin electrical load (`>= 50 A`, or `>= 650 W` fallback if bus voltage unknown)
    /// 4. Normal direct-12 V bypass
    fn classify_direct_12v_bypass(&self) -> Direct12vSub {
        let has_istop =
            (self.eco.valid_mask & (EEM_VALID_ISTOP_STATE | EEM_VALID_ISTOP_READINESS)) != 0;
        if has_istop && (self.eco.istop_flags & ISTOP_FLAG_DENY_DPF) != 0 {
            return Direct12vSub::DpfRegen;
        }
        if self.is_charging_12v_recovery() {
            return Direct12vSub::Charging12V;
        }
        let high_load = self
            .elec_load_watts()
            .is_some_and(|w| match self.bus_volts() {
                Some(v) if v >= 8.0 => (f32::from(w) / v) >= 50.0,
                _ => w >= 650,
            });
        if high_load {
            return Direct12vSub::HighLoad;
        }
        Direct12vSub::Normal
    }

    /// Calm display electrical state with responsive regen entry and calm 400 ms exit hysteresis.
    #[inline]
    pub fn display_electrical_state(&self) -> IeloopElectricalState {
        self.stability
            .elec_mode
            .held()
            .unwrap_or_else(|| self.electrical_state())
    }

    /// True when authoritative `0x0153` telemetry reports the Direct-Connect Bypass Relay closed
    /// (`dir_rly == 1`), routing alternator current around the bypassed EDLC capacitor.
    #[inline]
    pub const fn is_bypass_relay_closed(&self) -> bool {
        self.eco.dcdc_valid() && matches!(self.eco.dcdc_direct_connect_relay(), Some(true))
    }

    /// True when active regeneration flows over the closed Stage 1 bypass relay (`ALT -> 12 V -> Load`)
    /// rather than into the bypassed EDLC capacitor.
    #[inline]
    pub fn is_bypass_regen(&self) -> bool {
        self.electrical_state() == IeloopElectricalState::Regenerating
            && self.is_bypass_relay_closed()
    }

    /// Display-held Stage 1 bypass regeneration flag synchronized with [`Self::display_electrical_state`].
    #[inline]
    pub fn display_is_bypass_regen(&self) -> bool {
        self.stability
            .elec_mode
            .held_bypass_regen()
            .unwrap_or_else(|| self.is_bypass_regen())
    }

    /// True if the most recent committed regeneration used the Stage 1 bypass arch (`dir_rly == 1`),
    /// preventing residual `regen_glow` decay from flashing `ALT -> CAP` after bypass regen exits.
    #[inline]
    pub const fn display_last_regen_was_bypass(&self) -> bool {
        self.stability.elec_mode.last_regen_was_bypass()
    }

    /// True when `DcDcStandby` should show the subtle frosted Kodo snowflake inside the
    /// capacitor ring (coolant `< 12 °C` or coolant unobserved during cold-soak DC-DC standby).
    #[inline]
    pub fn is_cold_soak_snowflake(&self) -> bool {
        self.electrical_state() == IeloopElectricalState::Direct12V(Direct12vSub::DcDcStandby)
            && self.powertrain.coolant_temp_c.is_none_or(|c| c < 12)
    }

    /// Display-held cold-soak snowflake indicator matching [`Self::display_electrical_state`].
    #[inline]
    pub fn display_is_cold_soak_snowflake(&self) -> bool {
        self.display_electrical_state()
            == IeloopElectricalState::Direct12V(Direct12vSub::DcDcStandby)
            && self.powertrain.coolant_temp_c.is_none_or(|c| c < 12)
    }

    /// True while i-ELOOP regenerative charging is actively flowing from wheels/alternator.
    #[inline]
    pub fn is_regen_active(&self) -> bool {
        self.electrical_state() == IeloopElectricalState::Regenerating
    }

    /// True while the EDLC capacitor is actively powering cabin 12 V loads via the DC-DC converter.
    #[inline]
    pub fn is_supply_active(&self) -> bool {
        self.electrical_state() == IeloopElectricalState::CapacitorSupply
    }

    #[inline]
    pub const fn regen_watts(&self) -> Option<u16> {
        self.eco.regen_watts()
    }

    #[inline]
    pub const fn elec_load_watts(&self) -> Option<u16> {
        self.eco.elec_load_watts()
    }

    /// i-stop Engine readiness (`Some(true)` = ready, `Some(false)` = not ready, `None` = unobserved).
    pub const fn istop_engine_ready(&self) -> Option<bool> {
        if (self.eco.valid_mask & EEM_VALID_ISTOP_READINESS) != 0 {
            Some((self.eco.istop_flags & ISTOP_FLAG_PT_READY) != 0)
        } else {
            None
        }
    }

    /// i-stop Battery readiness (`Some(true)` when not denied by battery).
    pub const fn istop_battery_ready(&self) -> Option<bool> {
        if (self.eco.valid_mask & EEM_VALID_ISTOP_READINESS) != 0 {
            Some((self.eco.istop_flags & ISTOP_FLAG_DENY_BATT) == 0)
        } else {
            None
        }
    }

    /// i-stop A/C readiness (`Some(true)` when not denied by climate control).
    pub const fn istop_ac_ready(&self) -> Option<bool> {
        if (self.eco.valid_mask & EEM_VALID_ISTOP_READINESS) != 0 {
            Some((self.eco.istop_flags & ISTOP_FLAG_DENY_AC) == 0)
        } else {
            None
        }
    }

    /// Master i-stop status label and semantic tone.
    pub const fn istop_master_status(&self) -> (&'static str, OilLevelTone) {
        let has_state = (self.eco.valid_mask & EEM_VALID_ISTOP_STATE) != 0;
        let has_ready = (self.eco.valid_mask & EEM_VALID_ISTOP_READINESS) != 0;
        if !has_state && !has_ready {
            return ("i-stop  --", OilLevelTone::Muted);
        }
        if has_state && (self.eco.istop_flags & ISTOP_FLAG_LAMP_AMBER) != 0 {
            return ("i-stop  OFF", OilLevelTone::Warn);
        }
        if has_state
            && (self.eco.siss_status == 2 || (self.eco.istop_flags & ISTOP_FLAG_LAMP_GREEN) != 0)
        {
            return ("i-stop  ACTIVE", OilLevelTone::Good);
        }
        if has_ready && (self.eco.istop_flags & ISTOP_FLAG_READY) != 0 {
            return ("i-stop  READY", OilLevelTone::Good);
        }
        ("i-stop  STANDBY", OilLevelTone::Muted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mzd_protocol::{
        DCDC_FLAG_CTL_START, DCDC_FLAG_DIR_CNNCT_RLY, DCDC_FLAG_FORCED_TERM, EEM_VALID_DCDC,
        EnergyEconomyEvent,
    };

    #[test]
    fn direct_12v_bypass_classifies_all_four_mazda_triggers() {
        let mut tel = KodoVehicleTelemetry::default();
        tel.powertrain.engine_rpm = Some(1_800);
        tel.eco = EnergyEconomyEvent {
            valid_mask: EEM_VALID_DCDC | EEM_VALID_IELOOP_TOTALS,
            dcdc_flags: DCDC_FLAG_CTL_START | DCDC_FLAG_DIR_CNNCT_RLY,
            dcdc_soc_chrg_over_u_rq: 31,
            elec_load_iel_raw: 320,
            ..EnergyEconomyEvent::default()
        };
        tel.battery_mv = Some(14_000);

        // 4. Normal Direct 12V (o31, low load)
        assert_eq!(
            tel.electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::Normal)
        );

        // 3. High Load (`>= 50 A` at 14.0 V = 700 W; 690 W < 50 A stays Normal;
        //    `>= 650 W` fallback when voltage unknown)
        tel.eco.elec_load_iel_raw = 690;
        assert_eq!(
            tel.electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::Normal)
        );
        tel.eco.elec_load_iel_raw = 700;
        assert_eq!(
            tel.electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::HighLoad)
        );
        tel.battery_mv = None;
        tel.eco.elec_load_iel_raw = 650;
        assert_eq!(
            tel.electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::HighLoad)
        );
        tel.eco.elec_load_iel_raw = 640;
        assert_eq!(
            tel.electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::Normal)
        );
        // Corrupt low-voltage glitch (`1.001 V < 8.0 V` sanity floor) falls back to 650 W threshold
        tel.battery_mv = Some(1_001);
        tel.eco.elec_load_iel_raw = 100;
        assert_eq!(
            tel.electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::Normal)
        );
        tel.battery_mv = Some(14_000);

        // 2. Charging 12V (`o17`) takes precedence over High Load
        tel.eco.elec_load_iel_raw = 750;
        tel.eco.dcdc_soc_chrg_over_u_rq = 17;
        assert_eq!(
            tel.electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::Charging12V)
        );

        // 1. DPF Regen (`ISTOP_FLAG_DENY_DPF`) fails closed without i-stop valid mask,
        //    and takes top bypass priority when either i-stop validity bit is present
        tel.eco.istop_flags = ISTOP_FLAG_DENY_DPF;
        assert_eq!(
            tel.electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::Charging12V)
        );
        tel.eco.valid_mask |= EEM_VALID_ISTOP_STATE;
        assert_eq!(
            tel.electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::DpfRegen)
        );
        tel.eco.valid_mask =
            (tel.eco.valid_mask & !EEM_VALID_ISTOP_STATE) | EEM_VALID_ISTOP_READINESS;
        assert_eq!(
            tel.electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::DpfRegen)
        );

        // Forced termination / standby still takes precedence over bypass sub-states
        tel.eco.dcdc_flags |= DCDC_FLAG_FORCED_TERM;
        assert_eq!(
            tel.electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::DcDcStandby)
        );
    }
}
