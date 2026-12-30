//! Automotive EMA + sample-and-hold stability filter for calm i-ELOOP readouts and mode transitions.
//!
//! Graphical indicators (`display_cap_frac`) glide smoothly at 60 fps while printed numeric readouts
//! (`Car Load`, `Bus V`, `Cap V`, `Cap %`, `Regen W`) low-pass filter incoming raw telemetry and
//! commit on a calm sample-and-hold cadence with Schmitt hysteresis and clean display steps so
//! digits never spin frame-by-frame.

use super::IeloopElectricalState;

/// Tuning constants for one [`StabilizedChannel`] readout filter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StabilizerConfig {
    /// Exponential moving-average time constant in seconds (`0.0` = no pre-EMA).
    pub ema_tau_s: f32,
    /// Minimum sample-and-hold interval between committed text updates (seconds).
    pub hold_s: f32,
    /// Display quantization step size (e.g. `10.0` W, `0.1` V, `50.0` W, `1.0` %).
    pub step_size: f32,
    /// Optional larger quantization step `(threshold, large_step)` (e.g. `0.1 kW` above `1000 W`).
    pub large_step: Option<(f32, f32)>,
    /// Hysteresis deadband around the currently committed value before updating.
    pub deadband: f32,
    /// Smooth 60 fps graphical glide rate in Hz (`0.0` = no glide; `display == committed`).
    pub glide_hz: f32,
    /// Optional endpoint latch `(lo, hi, depart_margin)` (e.g. `0%`/`100%` capacitor SOC).
    pub endpoint_latch: Option<(f32, f32, f32)>,
    /// Snap immediately to `0.0` when `raw <= 0.0` and snap cleanly on `0 -> >0` onset.
    pub snap_zero_immediately: bool,
}

const LOAD_W_CFG: StabilizerConfig = StabilizerConfig {
    ema_tau_s: 1.0,
    hold_s: 0.85,
    step_size: 10.0,
    large_step: None,
    deadband: 20.0,
    glide_hz: 0.0,
    endpoint_latch: None,
    snap_zero_immediately: false,
};

const CAP_PCT_CFG: StabilizerConfig = StabilizerConfig {
    ema_tau_s: 0.25,
    hold_s: 0.75,
    step_size: 1.0,
    large_step: None,
    // Raw 0x0112 spans [36..=94], so 1 LSB = 100/58 = 1.724%. Keep deadband > 1 LSB and
    // endpoint latch at 2.2% so parked/empty 35..=37 ADC jitter never flaps 0% <-> 2%,
    // while 97.5% (2.5% drop) and genuine capacitor regen unlatch cleanly.
    deadband: 2.0,
    glide_hz: 6.0,
    endpoint_latch: Some((0.0, 100.0, 2.2)),
    snap_zero_immediately: false,
};

const VOLT_CFG: StabilizerConfig = StabilizerConfig {
    ema_tau_s: 1.0,
    hold_s: 0.85,
    step_size: 0.1,
    large_step: None,
    deadband: 0.15,
    glide_hz: 0.0,
    endpoint_latch: None,
    snap_zero_immediately: false,
};

const REGEN_W_CFG: StabilizerConfig = StabilizerConfig {
    ema_tau_s: 0.22,
    hold_s: 0.25,
    step_size: 50.0,
    large_step: Some((100.0, 100.0)),
    deadband: 45.0,
    glide_hz: 0.0,
    endpoint_latch: None,
    snap_zero_immediately: true,
};

/// Calm integer-step stabilizer for 1 Hz 12 V battery SOC (`0.1%` sensor resolution -> calm `1%`
/// text with smooth graphical liquid-fill glide).
const BATT_SOC_CFG: StabilizerConfig = StabilizerConfig {
    ema_tau_s: 1.0,
    hold_s: 1.50,
    step_size: 1.0,
    large_step: None,
    deadband: 0.85,
    glide_hz: 3.0,
    endpoint_latch: Some((0.0, 100.0, 1.5)),
    snap_zero_immediately: false,
};

/// Minimum dwell time (seconds) before committing non-regen / exit electrical mode transitions.
const ELEC_MODE_HOLD_S: f32 = 0.40;
/// Responsive entry dwell (seconds) for corroborated `Regenerating` (rejects <= 67 ms spikes).
const ELEC_REGEN_ENTRY_HOLD_S: f32 = 0.10;

#[inline]
fn quantize(val: f32, cfg: &StabilizerConfig) -> f32 {
    let step = match cfg.large_step {
        Some((thresh, big)) if val.abs() >= thresh => big,
        _ => cfg.step_size,
    };
    if step > 0.0 {
        (val / step).round() * step
    } else {
        val
    }
}

#[inline]
fn effective_deadband(ref_val: f32, cfg: &StabilizerConfig) -> f32 {
    match cfg.large_step {
        Some((thresh, big)) if ref_val.abs() >= thresh => cfg.deadband.max(big * 0.8),
        _ => cfg.deadband,
    }
}

/// Single channel of the EMA + sample-and-hold stability filter.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StabilizedChannel {
    initialized: bool,
    ema: f32,
    committed: f32,
    display: f32,
    hold_elapsed_s: f32,
}

#[inline]
fn sanitize_dt(dt: f32) -> f32 {
    if dt.is_finite() {
        dt.clamp(0.0, 0.1)
    } else {
        0.0
    }
}

impl StabilizedChannel {
    #[inline]
    pub const fn new() -> Self {
        Self {
            initialized: false,
            ema: 0.0,
            committed: 0.0,
            display: 0.0,
            hold_elapsed_s: 0.0,
        }
    }

    #[inline]
    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    /// Graphical display value (smooth 60 fps glide when `glide_hz > 0.0`, else `committed`).
    #[inline]
    pub fn display(&self) -> Option<f32> {
        self.initialized.then_some(self.display)
    }

    /// Calm sample-and-hold committed readout value for printed numeric text.
    #[inline]
    pub fn committed(&self) -> Option<f32> {
        self.initialized.then_some(self.committed)
    }

    #[inline]
    pub fn snap(&mut self, val: f32) {
        if !val.is_finite() {
            return;
        }
        self.initialized = true;
        self.ema = val;
        self.committed = val;
        self.display = val;
        self.hold_elapsed_s = 0.0;
    }

    #[inline]
    fn snap_quantized(&mut self, val: f32, cfg: &StabilizerConfig) {
        if !val.is_finite() {
            return;
        }
        // If the first sample lands inside the lower endpoint noise band (e.g. raw 0x0112 = 37
        // -> 1.72% < 2.2% while parked/bypassed), initialize latched cleanly at `lo` (0%).
        let clamped_init = match cfg.endpoint_latch {
            Some((lo, _, margin)) if (val - lo) < margin => lo,
            _ => val,
        };
        let q = quantize(clamped_init, cfg);
        self.initialized = true;
        self.ema = clamped_init;
        self.committed = q;
        self.display = if cfg.glide_hz > 0.0 { clamped_init } else { q };
        self.hold_elapsed_s = 0.0;
    }

    #[inline]
    pub fn clear(&mut self) {
        *self = Self::new();
    }

    /// Update channel with raw reading using `cfg` EMA smoothing, sample-and-hold cadence,
    /// Schmitt deadband, endpoint latching, and optional graphical glide.
    pub fn update(&mut self, raw: f32, dt: f32, cfg: &StabilizerConfig) {
        if !raw.is_finite() {
            return;
        }
        let dt = sanitize_dt(dt);
        if !self.initialized {
            self.snap_quantized(raw, cfg);
            return;
        }
        if cfg.snap_zero_immediately {
            if raw <= 0.0 {
                self.ema = 0.0;
                self.committed = 0.0;
                self.display = 0.0;
                self.hold_elapsed_s = 0.0;
                return;
            }
            if self.committed <= 0.0 {
                self.snap_quantized(raw, cfg);
                return;
            }
        }

        if cfg.ema_tau_s > 0.0 {
            let alpha = 1.0 - (-dt / cfg.ema_tau_s).exp();
            self.ema += (raw - self.ema) * alpha;
        } else {
            self.ema = raw;
        }

        // Optional endpoint latch (require both raw and EMA to clear `margin` so 1-LSB idle
        // noise and single-frame 37->38 blips never trigger a 0% <-> 2% flap).
        let locked_at_endpoint = if let Some((lo, hi, margin)) = cfg.endpoint_latch {
            ((self.committed <= lo + 0.05) && ((raw - lo) < margin || (self.ema - lo) < margin))
                || ((self.committed >= hi - 0.05)
                    && ((hi - raw) < margin || (hi - self.ema) < margin))
        } else {
            false
        };

        self.hold_elapsed_s = (self.hold_elapsed_s + dt).min(cfg.hold_s);
        if !locked_at_endpoint && self.hold_elapsed_s >= cfg.hold_s {
            let eff_db = effective_deadband(self.ema.max(self.committed), cfg);
            let endpoint_snap = cfg.endpoint_latch.and_then(|(lo, hi, _)| {
                if raw <= lo + 0.05 && (self.ema - lo) <= 1.0 {
                    Some(lo)
                } else if raw >= hi - 0.05 && (hi - self.ema) <= 1.0 {
                    Some(hi)
                } else {
                    None
                }
            });
            if (self.ema - self.committed).abs() >= eff_db || endpoint_snap.is_some() {
                let next = endpoint_snap.unwrap_or_else(|| quantize(self.ema, cfg));
                if (next - self.committed).abs() > 1e-4 {
                    self.committed = next;
                    self.hold_elapsed_s = 0.0;
                }
            }
        }

        if cfg.glide_hz > 0.0 {
            let target = if locked_at_endpoint {
                self.committed
            } else {
                self.ema
            };
            let alpha = 1.0 - (-cfg.glide_hz * dt).exp();
            self.display += (target - self.display) * alpha;
            if (target - self.display).abs() < 0.015 {
                self.display = target;
            }
        } else {
            self.display = self.committed;
        }
    }
}

/// 400 ms dwell-hold filter preventing transient electrical mode flaps in `col1`,
/// while latching whether active `Regenerating` flows via the Stage 1 bypass relay (`dir_rly == 1`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ElectricalModeHold {
    initialized: bool,
    held: IeloopElectricalState,
    held_bypass_regen: bool,
    last_regen_was_bypass: bool,
    pending: Option<IeloopElectricalState>,
    pending_s: f32,
    pending_bypass_s: f32,
}

impl ElectricalModeHold {
    #[inline]
    pub const fn new() -> Self {
        Self {
            initialized: false,
            held: IeloopElectricalState::EngineOff,
            held_bypass_regen: false,
            last_regen_was_bypass: false,
            pending: None,
            pending_s: 0.0,
            pending_bypass_s: 0.0,
        }
    }

    #[inline]
    pub const fn held(&self) -> Option<IeloopElectricalState> {
        if self.initialized {
            Some(self.held)
        } else {
            None
        }
    }

    #[inline]
    pub const fn held_bypass_regen(&self) -> Option<bool> {
        if self.initialized {
            Some(self.held_bypass_regen)
        } else {
            None
        }
    }

    /// True if the most recent committed `Regenerating` session used the Stage 1 bypass arch.
    #[inline]
    pub const fn last_regen_was_bypass(&self) -> bool {
        self.last_regen_was_bypass
    }

    #[inline]
    pub fn snap(&mut self, state: IeloopElectricalState) {
        self.snap_with_bypass(state, false);
    }

    #[inline]
    pub fn snap_with_bypass(&mut self, state: IeloopElectricalState, bypass_closed: bool) {
        self.initialized = true;
        self.held = state;
        self.held_bypass_regen = state == IeloopElectricalState::Regenerating && bypass_closed;
        if state == IeloopElectricalState::Regenerating {
            self.last_regen_was_bypass = bypass_closed;
        }
        self.pending = None;
        self.pending_s = 0.0;
        self.pending_bypass_s = 0.0;
    }

    #[inline]
    pub fn update(&mut self, dt: f32, raw: IeloopElectricalState) -> IeloopElectricalState {
        self.update_with_bypass(dt, raw, false)
    }

    /// Advance mode hysteresis with `raw` state and live `0x0153` `dir_rly` closed status.
    /// Freezes `held_bypass_regen` across the 400 ms exit hold so Stage 2 regen never flashes
    /// the Stage 1 cyan bypass arch while winding down into `Direct12V`.
    pub fn update_with_bypass(
        &mut self,
        dt: f32,
        raw: IeloopElectricalState,
        raw_bypass_closed: bool,
    ) -> IeloopElectricalState {
        if !self.initialized
            || raw == IeloopElectricalState::EngineOff
            || self.held == IeloopElectricalState::EngineOff
        {
            self.snap_with_bypass(raw, raw_bypass_closed);
            return self.held;
        }
        let dt = sanitize_dt(dt);
        if raw == self.held {
            self.pending = None;
            self.pending_s = 0.0;
            if self.held == IeloopElectricalState::Regenerating {
                if raw_bypass_closed == self.held_bypass_regen {
                    self.pending_bypass_s = 0.0;
                } else {
                    self.pending_bypass_s += dt;
                    if self.pending_bypass_s >= ELEC_REGEN_ENTRY_HOLD_S {
                        self.held_bypass_regen = raw_bypass_closed;
                        self.last_regen_was_bypass = raw_bypass_closed;
                        self.pending_bypass_s = 0.0;
                    }
                }
            }
            return self.held;
        }
        self.pending_bypass_s = 0.0;
        let required_hold = if raw == IeloopElectricalState::Regenerating {
            ELEC_REGEN_ENTRY_HOLD_S
        } else {
            ELEC_MODE_HOLD_S
        };
        if self.pending == Some(raw) {
            self.pending_s += dt;
            if self.pending_s >= required_hold {
                self.snap_with_bypass(raw, raw_bypass_closed);
            }
        } else {
            self.pending = Some(raw);
            self.pending_s = dt;
        }
        self.held
    }
}

#[inline]
fn update_opt(ch: &mut StabilizedChannel, raw: Option<f32>, dt: f32, cfg: &StabilizerConfig) {
    match raw {
        Some(v) => ch.update(v, dt, cfg),
        None => ch.clear(),
    }
}

#[inline]
fn snap_opt(ch: &mut StabilizedChannel, raw: Option<f32>, cfg: &StabilizerConfig) {
    match raw {
        Some(v) => ch.snap_quantized(v, cfg),
        None => ch.clear(),
    }
}

/// Complete calm numeric & electrical-mode stability filter for i-ELOOP readouts.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct DisplayStabilityFilter {
    pub load_w: StabilizedChannel,
    pub cap_pct: StabilizedChannel,
    pub bus_v: StabilizedChannel,
    pub cap_v: StabilizedChannel,
    pub regen_w: StabilizedChannel,
    pub batt_soc_pct: StabilizedChannel,
    pub elec_mode: ElectricalModeHold,
}

impl DisplayStabilityFilter {
    /// Step all 5 i-ELOOP numeric stability channels at 60 fps (`dt` seconds).
    pub fn step(
        &mut self,
        dt: f32,
        load_w: Option<u16>,
        cap_pct: Option<f32>,
        bus_v: Option<f32>,
        cap_v: Option<f32>,
        regen_w: Option<u16>,
    ) {
        let dt = sanitize_dt(dt);
        update_opt(&mut self.load_w, load_w.map(f32::from), dt, &LOAD_W_CFG);
        update_opt(
            &mut self.cap_pct,
            cap_pct.map(|p| p.clamp(0.0, 100.0)),
            dt,
            &CAP_PCT_CFG,
        );
        update_opt(&mut self.bus_v, bus_v, dt, &VOLT_CFG);
        update_opt(&mut self.cap_v, cap_v, dt, &VOLT_CFG);
        update_opt(&mut self.regen_w, regen_w.map(f32::from), dt, &REGEN_W_CFG);
    }

    /// Step the 400 ms electrical mode hold filter and return the calm display mode.
    #[inline]
    pub fn step_electrical_state(
        &mut self,
        dt: f32,
        raw: IeloopElectricalState,
    ) -> IeloopElectricalState {
        self.elec_mode.update(dt, raw)
    }

    /// Step the electrical mode hold filter with live `0x0153` `dir_rly` closed state.
    #[inline]
    pub fn step_electrical_state_with_bypass(
        &mut self,
        dt: f32,
        raw: IeloopElectricalState,
        raw_bypass_closed: bool,
    ) -> IeloopElectricalState {
        self.elec_mode
            .update_with_bypass(dt, raw, raw_bypass_closed)
    }

    /// Snap all numeric channels cleanly to quantized raw telemetry (deterministic previews/tests).
    pub fn snap_all(
        &mut self,
        load_w: Option<u16>,
        cap_pct: Option<f32>,
        bus_v: Option<f32>,
        cap_v: Option<f32>,
        regen_w: Option<u16>,
    ) {
        snap_opt(&mut self.load_w, load_w.map(f32::from), &LOAD_W_CFG);
        snap_opt(
            &mut self.cap_pct,
            cap_pct.map(|p| p.clamp(0.0, 100.0)),
            &CAP_PCT_CFG,
        );
        snap_opt(&mut self.bus_v, bus_v, &VOLT_CFG);
        snap_opt(&mut self.cap_v, cap_v, &VOLT_CFG);
        snap_opt(&mut self.regen_w, regen_w.map(f32::from), &REGEN_W_CFG);
    }

    /// Calm `10 W`-stepped cabin load readout for printed text (zero 60 fps digit-spinning).
    #[inline]
    pub fn display_load_w(&self) -> Option<u16> {
        self.load_w.committed().map(|v| v.round().max(0.0) as u16)
    }

    /// Calm integer capacitor charge percentage for printed text (zero 60 fps digit-spinning).
    #[inline]
    pub fn display_cap_pct(&self) -> Option<u8> {
        self.cap_pct
            .committed()
            .map(|v| v.round().clamp(0.0, 100.0) as u8)
    }

    /// Smooth 60 fps gliding capacitor charge fraction (`0.0..=1.0`) strictly for the graphical ring.
    #[inline]
    pub fn display_cap_frac(&self) -> Option<f32> {
        self.cap_pct.display().map(|v| (v / 100.0).clamp(0.0, 1.0))
    }

    /// Calm `0.1 V`-stepped cabin 12 V bus voltage readout for printed text.
    #[inline]
    pub fn display_bus_v(&self) -> Option<f32> {
        self.bus_v.committed()
    }

    /// Calm `0.1 V`-stepped EDLC capacitor voltage readout for printed text.
    #[inline]
    pub fn display_cap_v(&self) -> Option<f32> {
        self.cap_v.committed()
    }

    /// Step the 12 V battery SOC stability channel (`0.0..=100.0%` or `None` when unobserved).
    #[inline]
    pub fn step_batt_soc(&mut self, dt: f32, batt_soc_pct: Option<f32>) {
        let dt = sanitize_dt(dt);
        match batt_soc_pct {
            Some(p) if p.is_finite() => {
                self.batt_soc_pct
                    .update(p.clamp(0.0, 100.0), dt, &BATT_SOC_CFG);
            }
            _ => self.batt_soc_pct.clear(),
        }
    }

    /// Snap the 12 V battery SOC stability channel immediately (for deterministic previews/tests).
    #[inline]
    pub fn snap_batt_soc(&mut self, batt_soc_pct: Option<f32>) {
        match batt_soc_pct {
            Some(p) if p.is_finite() => {
                self.batt_soc_pct
                    .snap_quantized(p.clamp(0.0, 100.0), &BATT_SOC_CFG);
            }
            _ => self.batt_soc_pct.clear(),
        }
    }

    /// Calm integer 12 V battery SOC percentage for Concept B battery node typography.
    #[inline]
    pub fn display_batt_soc_pct(&self) -> Option<u8> {
        self.batt_soc_pct
            .committed()
            .map(|v| v.round().clamp(0.0, 100.0) as u8)
    }

    /// Smooth gliding 12 V battery SOC fraction (`0.0..=1.0`) for Concept B bottom-up liquid fill.
    #[inline]
    pub fn display_batt_soc_frac(&self) -> Option<f32> {
        self.batt_soc_pct
            .display()
            .map(|v| (v / 100.0).clamp(0.0, 1.0))
    }

    /// Calm `50 W` / `0.1 kW`-stepped regen power readout for printed text (instant `0` snap).
    #[inline]
    pub fn display_regen_w(&self) -> Option<u16> {
        self.regen_w.committed().map(|v| v.round().max(0.0) as u16)
    }
}

/// Exact spoke count on the 18" Mazda3 alloy wheels rendered in `side_profile.rs`.
pub const IELOOP_WHEEL_SPOKES: usize = 10;
/// Asymptotic visual angular speed ceiling (`rad/s`) for the 10-spoke i-ELOOP wheels
/// (`~20%` spoke pitch/frame at 60 fps, below `25%` wagon-wheel Nyquist onset = `9.42 rad/s`).
pub const IELOOP_WHEEL_OMEGA_MAX_RAD_S: f32 = 7.6;

/// Smoothly capped visual wheel angular velocity (`rad/s`) from true ground speed (`m/s`).
#[inline]
pub fn ieloop_visual_wheel_omega(speed_mps: f32) -> f32 {
    if !speed_mps.is_finite() || speed_mps <= 0.05 {
        return 0.0;
    }
    // Mazda3 205/60R16 / 215/45R18 rolling radius ≈ 0.326 m
    let omega_phys = speed_mps / 0.326;
    IELOOP_WHEEL_OMEGA_MAX_RAD_S * (omega_phys / IELOOP_WHEEL_OMEGA_MAX_RAD_S).tanh()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ieloop_wheel_spin_cap_prevents_60fps_wagon_wheel_aliasing() {
        let spoke_pitch = core::f32::consts::TAU / (IELOOP_WHEEL_SPOKES as f32);
        let max_safe_omega = 0.25 * spoke_pitch * 60.0;

        // Stationary / sub-threshold creep stays at 0
        assert_eq!(ieloop_visual_wheel_omega(0.0), 0.0);
        assert_eq!(ieloop_visual_wheel_omega(0.04), 0.0);

        // Low parking speed (~3.6 km/h = 1.0 m/s) preserves near-1:1 physical roll
        let omega_low = ieloop_visual_wheel_omega(1.0);
        let phys_low = 1.0 / 0.326;
        assert!(omega_low > phys_low * 0.90 && omega_low <= phys_low);

        // Monotonic across city/highway/autobahn speeds and strictly below 25% spoke/frame at 60 fps
        let omega_60 = ieloop_visual_wheel_omega(60.0 / 3.6);
        let omega_120 = ieloop_visual_wheel_omega(120.0 / 3.6);
        let omega_200 = ieloop_visual_wheel_omega(200.0 / 3.6);
        assert!(omega_low < omega_60);
        assert!(omega_60 <= omega_120);
        assert!(omega_120 <= omega_200);
        assert!(
            omega_200 < max_safe_omega,
            "200 km/h omega {omega_200:.3} rad/s must stay strictly below 60 fps anti-alias cap {max_safe_omega:.3}"
        );

        // Non-finite speeds fail closed to 0.0
        assert_eq!(ieloop_visual_wheel_omega(f32::NAN), 0.0);
        assert_eq!(ieloop_visual_wheel_omega(f32::INFINITY), 0.0);
        assert_eq!(ieloop_visual_wheel_omega(f32::NEG_INFINITY), 0.0);
    }

    #[test]
    fn stability_filters_reject_nan_negative_and_huge_dt() {
        let mut filt = DisplayStabilityFilter::default();
        filt.step(
            0.016,
            Some(340),
            Some(72.0),
            Some(13.9),
            Some(21.4),
            Some(0),
        );
        let _ = filt.step_electrical_state(0.016, IeloopElectricalState::CapacitorSupply);

        for bad_dt in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -5.0, 100.0] {
            filt.step(
                bad_dt,
                Some(360),
                Some(74.0),
                Some(14.0),
                Some(21.6),
                Some(500),
            );
            let mode = filt.step_electrical_state(bad_dt, IeloopElectricalState::Regenerating);
            assert!(filt.display_load_w().is_some());
            assert!(filt.display_cap_pct().is_some());
            assert!(filt.display_bus_v().is_some_and(f32::is_finite));
            assert!(filt.display_cap_v().is_some_and(f32::is_finite));
            assert!(filt.display_cap_frac().is_some_and(f32::is_finite));
            assert!(matches!(
                mode,
                IeloopElectricalState::CapacitorSupply | IeloopElectricalState::Regenerating
            ));
        }

        // Direct StabilizedChannel::update also defends against NaN/negative dt
        let mut ch = StabilizedChannel::new();
        ch.update(13.9, 0.016, &VOLT_CFG);
        ch.update(14.2, f32::NAN, &VOLT_CFG);
        ch.update(14.2, -10.0, &VOLT_CFG);
        assert!(ch.committed().is_some_and(f32::is_finite));
        assert!(ch.display().is_some_and(f32::is_finite));
    }

    #[test]
    fn batt_soc_stability_absorbs_tenth_percent_jitter_and_clears_on_none() {
        let mut filt = DisplayStabilityFilter::default();
        assert_eq!(filt.display_batt_soc_pct(), None);
        assert_eq!(filt.display_batt_soc_frac(), None);

        filt.step_batt_soc(0.016, Some(62.0));
        assert_eq!(filt.display_batt_soc_pct(), Some(62));
        for i in 0..180 {
            let jitter = if i % 2 == 0 { 61.9 } else { 62.1 };
            filt.step_batt_soc(0.016, Some(jitter));
            assert_eq!(filt.display_batt_soc_pct(), Some(62));
        }

        for _ in 0..240 {
            filt.step_batt_soc(0.016, Some(65.0));
        }
        assert_eq!(filt.display_batt_soc_pct(), Some(65));
        assert!(
            filt.display_batt_soc_frac()
                .is_some_and(|f| (f - 0.65).abs() < 0.02)
        );

        filt.step_batt_soc(0.016, None);
        assert_eq!(filt.display_batt_soc_pct(), None);
        assert_eq!(filt.display_batt_soc_frac(), None);
    }
}
