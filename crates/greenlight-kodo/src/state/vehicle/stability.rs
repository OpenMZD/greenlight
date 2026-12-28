//! Zero-rounding Schmitt-deadband + 60 fps glide stability filter for i-ELOOP readouts.

/// Tuning constants for one [`StabilizedChannel`] readout filter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StabilizerConfig {
    pub deadband: f32,
    pub min_drift: f32,
    pub dwell_s: f32,
    pub glide_hz: f32,
    pub endpoint_latch: Option<(f32, f32, f32)>,
    pub snap_zero_immediately: bool,
}

const LOAD_W_CFG: StabilizerConfig = StabilizerConfig {
    deadband: 3.0,
    min_drift: 0.8,
    dwell_s: 0.45,
    glide_hz: 8.0,
    endpoint_latch: None,
    snap_zero_immediately: false,
};

const CAP_PCT_CFG: StabilizerConfig = StabilizerConfig {
    deadband: 1.5,
    min_drift: 0.5,
    dwell_s: 0.45,
    glide_hz: 6.0,
    endpoint_latch: Some((0.0, 100.0, 2.0)),
    snap_zero_immediately: false,
};

const VOLT_CFG: StabilizerConfig = StabilizerConfig {
    deadband: 0.06,
    min_drift: 0.02,
    dwell_s: 0.45,
    glide_hz: 7.0,
    endpoint_latch: None,
    snap_zero_immediately: false,
};

const REGEN_W_CFG: StabilizerConfig = StabilizerConfig {
    deadband: 15.0,
    min_drift: 4.0,
    dwell_s: 0.35,
    glide_hz: 12.0,
    endpoint_latch: None,
    snap_zero_immediately: true,
};

/// Single channel of the zero-rounding Schmitt-deadband + 60 fps glide stability filter.
///
/// Never rounds values to coarse 5 W / 10 W / 5% steps: suppresses 1–2 LSB sensor jitter via
/// deadband hysteresis while converging to the exact sustained raw reading after `dwell_s` so
/// there is zero permanent quantization bias.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StabilizedChannel {
    initialized: bool,
    committed: f32,
    display: f32,
    pending_s: f32,
    pending_sign: i8,
}

impl StabilizedChannel {
    #[inline]
    pub const fn new() -> Self {
        Self {
            initialized: false,
            committed: 0.0,
            display: 0.0,
            pending_s: 0.0,
            pending_sign: 0,
        }
    }

    #[inline]
    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    #[inline]
    pub fn display(&self) -> Option<f32> {
        self.initialized.then_some(self.display)
    }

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
        self.committed = val;
        self.display = val;
        self.pending_s = 0.0;
        self.pending_sign = 0;
    }

    #[inline]
    pub fn clear(&mut self) {
        *self = Self::new();
    }

    /// Update channel with raw reading using `cfg` deadband, sustained-offset convergence, and glide rate.
    pub fn update(&mut self, raw: f32, dt: f32, cfg: &StabilizerConfig) {
        if !raw.is_finite() {
            return;
        }
        if !self.initialized {
            self.snap(raw);
            return;
        }
        if cfg.snap_zero_immediately && raw <= 0.0 {
            self.committed = 0.0;
            self.display = 0.0;
            self.pending_s = 0.0;
            self.pending_sign = 0;
            return;
        }

        let delta = raw - self.committed;
        let abs_d = delta.abs();

        // Optional endpoint latch (e.g., 0% and 100% cap SOC require >= 2.0% departure to unlatch).
        let locked_at_endpoint = if let Some((lo, hi, margin)) = cfg.endpoint_latch {
            ((self.committed <= lo + 0.05) && (raw - lo) < margin)
                || ((self.committed >= hi - 0.05) && (hi - raw) < margin)
        } else {
            false
        };

        if locked_at_endpoint {
            self.pending_s = 0.0;
            self.pending_sign = 0;
        } else if abs_d > cfg.deadband {
            self.committed = raw;
            self.pending_s = 0.0;
            self.pending_sign = 0;
        } else if abs_d >= cfg.min_drift {
            let sign = if delta > 0.0 { 1 } else { -1 };
            if sign == self.pending_sign {
                self.pending_s += dt;
                if self.pending_s >= cfg.dwell_s {
                    self.committed = raw;
                    self.pending_s = 0.0;
                    self.pending_sign = 0;
                }
            } else {
                self.pending_sign = sign;
                self.pending_s = dt;
            }
        } else {
            self.pending_s = 0.0;
            self.pending_sign = 0;
        }

        let alpha = 1.0 - (-cfg.glide_hz * dt).exp();
        self.display += (self.committed - self.display) * alpha;
        if (self.committed - self.display).abs() < 0.015 {
            self.display = self.committed;
        }
    }
}

/// Complete zero-rounding numeric stability filter for i-ELOOP readouts.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct DisplayStabilityFilter {
    pub load_w: StabilizedChannel,
    pub cap_pct: StabilizedChannel,
    pub bus_v: StabilizedChannel,
    pub cap_v: StabilizedChannel,
    pub regen_w: StabilizedChannel,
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
        let dt = dt.clamp(0.0, 0.1);
        match load_w {
            Some(w) => self.load_w.update(f32::from(w), dt, &LOAD_W_CFG),
            None => self.load_w.clear(),
        }
        match cap_pct {
            Some(p) => self.cap_pct.update(p.clamp(0.0, 100.0), dt, &CAP_PCT_CFG),
            None => self.cap_pct.clear(),
        }
        match bus_v {
            Some(v) => self.bus_v.update(v, dt, &VOLT_CFG),
            None => self.bus_v.clear(),
        }
        match cap_v {
            Some(v) => self.cap_v.update(v, dt, &VOLT_CFG),
            None => self.cap_v.clear(),
        }
        match regen_w {
            Some(w) => self.regen_w.update(f32::from(w), dt, &REGEN_W_CFG),
            None => self.regen_w.clear(),
        }
    }

    /// Snap all channels cleanly to immediate raw telemetry (used for deterministic previews & tests).
    pub fn snap_all(
        &mut self,
        load_w: Option<u16>,
        cap_pct: Option<f32>,
        bus_v: Option<f32>,
        cap_v: Option<f32>,
        regen_w: Option<u16>,
    ) {
        match load_w {
            Some(w) => self.load_w.snap(f32::from(w)),
            None => self.load_w.clear(),
        }
        match cap_pct {
            Some(p) => self.cap_pct.snap(p.clamp(0.0, 100.0)),
            None => self.cap_pct.clear(),
        }
        match bus_v {
            Some(v) => self.bus_v.snap(v),
            None => self.bus_v.clear(),
        }
        match cap_v {
            Some(v) => self.cap_v.snap(v),
            None => self.cap_v.clear(),
        }
        match regen_w {
            Some(w) => self.regen_w.snap(f32::from(w)),
            None => self.regen_w.clear(),
        }
    }

    #[inline]
    pub fn display_load_w(&self) -> Option<u16> {
        self.load_w.display().map(|v| v.round().max(0.0) as u16)
    }

    #[inline]
    pub fn display_cap_pct(&self) -> Option<u8> {
        self.cap_pct
            .display()
            .map(|v| v.round().clamp(0.0, 100.0) as u8)
    }

    #[inline]
    pub fn display_cap_frac(&self) -> Option<f32> {
        self.cap_pct.display().map(|v| (v / 100.0).clamp(0.0, 1.0))
    }

    #[inline]
    pub fn display_bus_v(&self) -> Option<f32> {
        self.bus_v.display()
    }

    #[inline]
    pub fn display_cap_v(&self) -> Option<f32> {
        self.cap_v.display()
    }

    #[inline]
    pub fn display_regen_w(&self) -> Option<u16> {
        self.regen_w.display().map(|v| v.round().max(0.0) as u16)
    }
}
