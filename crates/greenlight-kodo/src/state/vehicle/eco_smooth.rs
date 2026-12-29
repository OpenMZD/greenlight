// SPDX-License-Identifier: GPL-3.0-or-later
//! Zero-allocation 60 fps exponential glide smoother for Vehicle Economy numeric readouts,
//! Current gauge ribbon/color, 15-Minute Skyline spline vertices, and Recent Drives pillars.

use super::{
    EconomySkylineRing, FuelEconomyUnit, RECENT_DRIVES_MAX, RecentDrivesRing, SKYLINE_BUCKET_COUNT,
};

const INST_NUM_TAU_S: f32 = 0.28;
const INST_BAR_TAU_S: f32 = 0.22;
const AVG_TAU_S: f32 = 0.28;
const CHART_TAU_S: f32 = 0.28;
const COLOR_ABOVE_TAU_S: f32 = 0.18;
const COLOR_DFCO_TAU_S: f32 = 0.16;

const VALUE_SNAP_EPS: f32 = 0.02;
const NORM_SNAP_EPS: f32 = 0.002;
const BLEND_SNAP_EPS: f32 = 0.005;

#[inline]
fn sanitize_dt(dt: f32) -> f32 {
    if dt.is_finite() {
        dt.clamp(0.0, 0.1)
    } else {
        0.0
    }
}

#[inline]
fn exp_glide(cur: f32, target: f32, dt: f32, tau_s: f32, snap_eps: f32) -> f32 {
    if !target.is_finite() {
        return cur;
    }
    if !cur.is_finite() || tau_s <= 0.0 {
        return target;
    }
    if dt <= 0.0 {
        return cur;
    }
    let alpha = 1.0 - (-dt / tau_s).exp();
    let next = cur + (target - cur) * alpha;
    if (target - next).abs() <= snap_eps {
        target
    } else {
        next
    }
}

#[inline]
fn step_scalar_slot(slot: &mut Option<f32>, raw: Option<f32>, dt: f32, tau_s: f32, snap: bool) {
    match raw.filter(|v| v.is_finite()) {
        None => *slot = None,
        Some(target) => {
            *slot = Some(match *slot {
                Some(cur) if !snap => exp_glide(cur, target, dt, tau_s, VALUE_SNAP_EPS),
                _ => target,
            });
        }
    }
}

/// Snapshot of raw Economy telemetry fed into [`EconomyVisualSmoother::step`] each 60 fps frame.
pub struct EconomySmoothInput<'a> {
    pub unit: FuelEconomyUnit,
    pub avg_opt: Option<f32>,
    pub this_drive_opt: Option<f32>,
    pub skyline: &'a EconomySkylineRing,
    pub recent_drives: &'a RecentDrivesRing,
}

/// Zero-allocation 60 fps interpolation state for all Economy tab visuals and numeric readouts.
///
/// Snaps cleanly on initial sample arrival (never animates up from `0.0`), unit changes, parked
/// clearing, and explicit Reset while smoothly gliding between Mazda's `1.089 s` pulse packets
/// and 60-second Skyline bucket rollovers.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct EconomyVisualSmoother {
    last_unit: Option<FuelEconomyUnit>,
    inst_num: Option<f32>,
    inst_bar_norm: Option<f32>,
    above_avg_blend: f32,
    dfco_blend: f32,
    avg_val: Option<f32>,
    this_drive_val: Option<f32>,
    skyline_vals: [f32; SKYLINE_BUCKET_COUNT],
    skyline_len: usize,
    skyline_live_val: Option<f32>,
    recent_vals: [f32; RECENT_DRIVES_MAX],
    recent_len: usize,
}

impl EconomyVisualSmoother {
    /// Reset all smoothed channels cleanly (called on explicit `Reset Average Fuel`).
    #[inline]
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    #[inline]
    pub fn avg_for(&self, unit: FuelEconomyUnit) -> Option<f32> {
        (self.last_unit == Some(unit)).then_some(self.avg_val)?
    }

    #[inline]
    pub fn this_drive_for(&self, unit: FuelEconomyUnit) -> Option<f32> {
        (self.last_unit == Some(unit)).then_some(self.this_drive_val)?
    }

    #[inline]
    pub fn inst_num_for(&self, unit: FuelEconomyUnit) -> Option<f32> {
        (self.last_unit == Some(unit)).then_some(self.inst_num)?
    }

    #[inline]
    pub fn inst_bar_norm_for(&self, unit: FuelEconomyUnit) -> Option<f32> {
        (self.last_unit == Some(unit)).then_some(self.inst_bar_norm)?
    }

    #[inline]
    pub fn above_avg_blend_for(&self, unit: FuelEconomyUnit) -> Option<f32> {
        (self.last_unit == Some(unit) && self.inst_bar_norm.is_some())
            .then_some(self.above_avg_blend)
    }

    #[inline]
    pub fn dfco_blend_for(&self, unit: FuelEconomyUnit) -> Option<f32> {
        (self.last_unit == Some(unit) && self.inst_bar_norm.is_some()).then_some(self.dfco_blend)
    }

    #[inline]
    pub fn skyline_val_for(&self, unit: FuelEconomyUnit, idx: usize) -> Option<f32> {
        if self.last_unit == Some(unit) && idx < self.skyline_len {
            Some(self.skyline_vals[idx])
        } else {
            None
        }
    }

    #[inline]
    pub fn skyline_live_for(&self, unit: FuelEconomyUnit) -> Option<f32> {
        (self.last_unit == Some(unit)).then_some(self.skyline_live_val)?
    }

    #[inline]
    pub fn recent_val_for(&self, unit: FuelEconomyUnit, idx: usize) -> Option<f32> {
        if self.last_unit == Some(unit) && idx < self.recent_len {
            Some(self.recent_vals[idx])
        } else {
            None
        }
    }

    /// Advance all 60 fps Economy smoothers toward live targets in `inp.unit`.
    pub fn step(&mut self, dt: f32, inp: &EconomySmoothInput<'_>) {
        let dt = sanitize_dt(dt);
        let unit = inp.unit;
        let unit_changed = self.last_unit != Some(unit);
        self.last_unit = Some(unit);

        step_scalar_slot(&mut self.avg_val, inp.avg_opt, dt, AVG_TAU_S, unit_changed);
        step_scalar_slot(
            &mut self.this_drive_val,
            inp.this_drive_opt,
            dt,
            AVG_TAU_S,
            unit_changed,
        );
        self.step_current(dt, inp, unit_changed);
        self.step_skyline(dt, inp, unit_changed);
        self.step_recent(dt, inp, unit_changed);
    }

    fn step_current(&mut self, dt: f32, inp: &EconomySmoothInput<'_>, unit_changed: bool) {
        let unit = inp.unit;
        let is_dfco = inp.skyline.instant_is_dfco;
        let raw_inst = inp.skyline.instant_in_unit(unit).filter(|v| v.is_finite());
        let max_val = unit.ribbon_max().max(1.0);
        let was_absent = self.inst_bar_norm.is_none();

        if !is_dfco && raw_inst.is_none() {
            self.inst_num = None;
            self.inst_bar_norm = None;
            self.above_avg_blend = 1.0;
            self.dfco_blend = 0.0;
            return;
        }

        let target_bar = if is_dfco {
            if unit.higher_is_better() { 1.0 } else { 0.0 }
        } else {
            raw_inst
                .map(|v| (v / max_val).clamp(0.0, 1.0))
                .unwrap_or(0.0)
        };
        let target_above = if is_dfco {
            1.0
        } else {
            match (raw_inst, inp.avg_opt) {
                (Some(inst), Some(avg)) => {
                    let good = if unit.higher_is_better() {
                        inst >= avg
                    } else {
                        inst <= avg
                    };
                    if good { 1.0 } else { 0.0 }
                }
                _ => 1.0,
            }
        };
        let target_dfco = if is_dfco { 1.0 } else { 0.0 };

        if is_dfco {
            // Clear finite numeric slot during DFCO so exiting DFCO snaps directly to the first
            // genuine fueled reading rather than displaying an artificial `60.0` while on throttle.
            self.inst_num = None;
        } else if let Some(v) = raw_inst {
            self.inst_num = Some(match self.inst_num {
                Some(cur) if !unit_changed => exp_glide(cur, v, dt, INST_NUM_TAU_S, VALUE_SNAP_EPS),
                _ => v,
            });
        }

        self.inst_bar_norm = Some(match self.inst_bar_norm {
            Some(cur) if !unit_changed => {
                exp_glide(cur, target_bar, dt, INST_BAR_TAU_S, NORM_SNAP_EPS)
            }
            _ => target_bar,
        });

        if was_absent || unit_changed {
            self.above_avg_blend = target_above;
            self.dfco_blend = target_dfco;
        } else {
            self.above_avg_blend = exp_glide(
                self.above_avg_blend,
                target_above,
                dt,
                COLOR_ABOVE_TAU_S,
                BLEND_SNAP_EPS,
            );
            self.dfco_blend = exp_glide(
                self.dfco_blend,
                target_dfco,
                dt,
                COLOR_DFCO_TAU_S,
                BLEND_SNAP_EPS,
            );
        }
    }

    fn step_skyline(&mut self, dt: f32, inp: &EconomySmoothInput<'_>, unit_changed: bool) {
        let unit = inp.unit;
        let max_val = unit.ribbon_max();
        let mut raw_pts = [0.0f32; SKYLINE_BUCKET_COUNT];
        let mut n_raw = 0usize;
        for &b in inp
            .skyline
            .buckets
            .iter()
            .take(inp.skyline.len.min(SKYLINE_BUCKET_COUNT))
        {
            if b.valid
                && let Some(v) = unit.from_l_per_100km(b.l_per_100km)
                && v.is_finite()
            {
                raw_pts[n_raw] = v.clamp(0.0, max_val);
                n_raw += 1;
            }
        }

        let prev_live = self.skyline_live_val;
        if n_raw == 0 {
            self.skyline_len = 0;
        } else if unit_changed || self.skyline_len == 0 {
            self.skyline_vals[..n_raw].copy_from_slice(&raw_pts[..n_raw]);
            self.skyline_len = n_raw;
        } else {
            if n_raw > self.skyline_len {
                for k in self.skyline_len..n_raw {
                    self.skyline_vals[k] = if k == self.skyline_len {
                        prev_live.unwrap_or(raw_pts[k])
                    } else {
                        raw_pts[k]
                    };
                }
            }
            self.skyline_len = n_raw;
            for i in 0..n_raw {
                self.skyline_vals[i] = exp_glide(
                    self.skyline_vals[i],
                    raw_pts[i],
                    dt,
                    CHART_TAU_S,
                    VALUE_SNAP_EPS,
                );
            }
        }

        let raw_live = inp
            .skyline
            .live_bucket()
            .and_then(|b| unit.from_l_per_100km(b.l_per_100km))
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(0.0, max_val));
        step_scalar_slot(
            &mut self.skyline_live_val,
            raw_live,
            dt,
            CHART_TAU_S,
            unit_changed,
        );
    }

    fn step_recent(&mut self, dt: f32, inp: &EconomySmoothInput<'_>, unit_changed: bool) {
        let unit = inp.unit;
        let prior = inp.recent_drives.as_slice();
        let prior_show = prior.len().min(5);
        let prior_start = prior.len().saturating_sub(prior_show);
        let mut raw_recent = [0.0f32; RECENT_DRIVES_MAX];
        let mut n_raw = 0usize;
        for &e in &prior[prior_start..prior_start + prior_show] {
            if let Some(v) = unit.from_l_per_100km(e.l_per_100km)
                && v.is_finite()
            {
                raw_recent[n_raw] = v;
                n_raw += 1;
            }
        }

        if n_raw == 0 {
            self.recent_len = 0;
        } else if unit_changed || self.recent_len == 0 {
            self.recent_vals[..n_raw].copy_from_slice(&raw_recent[..n_raw]);
            self.recent_len = n_raw;
        } else {
            if n_raw > self.recent_len {
                self.recent_vals[self.recent_len..n_raw]
                    .copy_from_slice(&raw_recent[self.recent_len..n_raw]);
            }
            self.recent_len = n_raw;
            for i in 0..n_raw {
                self.recent_vals[i] = exp_glide(
                    self.recent_vals[i],
                    raw_recent[i],
                    dt,
                    CHART_TAU_S,
                    VALUE_SNAP_EPS,
                );
            }
        }
    }
}
