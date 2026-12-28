//! Mazda3 Maintenance schedules, due-soon evaluation, and Stock cluster sync planner.

use mzd_protocol::{MAINT_SCHED_DIST_MAX, MaintenanceAction, MaintenanceEvent};

use super::MAINT_SERVICE_COUNT;

/// One of the 3 canonical Mazda3 Maintenance services rendered in Concept C.
#[repr(u8)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum MaintenanceServiceId {
    #[default]
    Oil = 0,
    Tires = 1,
    Scheduled = 2,
}

impl MaintenanceServiceId {
    pub const ALL: [Self; MAINT_SERVICE_COUNT] = [Self::Oil, Self::Tires, Self::Scheduled];

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    #[inline]
    pub const fn from_index(idx: usize) -> Self {
        match idx {
            0 => Self::Oil,
            1 => Self::Tires,
            _ => Self::Scheduled,
        }
    }

    #[inline]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Oil => "Oil Change",
            Self::Tires => "Tire Rotation",
            Self::Scheduled => "Scheduled",
        }
    }

    #[inline]
    pub const fn reset_label(self) -> &'static str {
        match self {
            Self::Oil => "Reset Oil Change",
            Self::Tires => "Reset Tire Rotation",
            Self::Scheduled => "Reset Scheduled",
        }
    }
}

/// Semantic health status for a Mazda3 Maintenance service row & top-down chassis highlight.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MaintenanceHealth {
    #[default]
    Off,
    Ok,
    DueSoon,
    Overdue,
}

/// Interactive row inside Concept C's inline Maintenance drill-down editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaintenanceEditRowKind {
    ToggleEnabled,
    CycleOilMode,
    DistanceSlider,
    TimeSlider,
    ResetAction,
}

/// Single persisted maintenance interval & baseline record (zero heap allocations, `Copy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaintenanceScheduleSlot {
    pub enabled: bool,
    /// Interval distance in kilometers (`1_000..=30_000`; default `8_047` ≈ `5,000 mi`).
    pub interval_km: u32,
    /// Interval duration in months (`0` = distance-only, e.g. Tire Rotation; `1..=36` otherwise).
    pub interval_months: u8,
    /// Odometer reading (km) when this service was last reset or auto-seeded.
    pub last_reset_odo_km: Option<u32>,
    /// UTC epoch day (`unix_s / 86400`) when this service was last reset or auto-seeded.
    pub last_reset_utc_day: Option<u32>,
}

impl MaintenanceScheduleSlot {
    pub const MIN_KM: u32 = 1_000;
    pub const MAX_KM: u32 = 30_000;
    pub const MIN_MONTHS: u8 = 1;
    pub const MAX_MONTHS: u8 = 36;

    pub fn sanitize(&mut self, allow_time: bool) {
        self.interval_km = self.interval_km.clamp(Self::MIN_KM, Self::MAX_KM);
        if allow_time {
            self.interval_months = self
                .interval_months
                .clamp(Self::MIN_MONTHS, Self::MAX_MONTHS);
        } else {
            self.interval_months = 0;
        }
    }

    /// Remaining distance in km (negative when overdue), or `None` if odometer/baseline unobserved.
    #[inline]
    pub fn remaining_km(&self, cur_odo_km: Option<u32>) -> Option<i32> {
        let cur = cur_odo_km?;
        let base = self.last_reset_odo_km?;
        let target = i64::from(base) + i64::from(self.interval_km);
        let diff = target - i64::from(cur);
        Some(diff.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32)
    }

    /// Remaining days until due (negative when overdue), or `None` if distance-only or clock unobserved.
    #[inline]
    pub fn remaining_days(&self, cur_utc_day: Option<u32>) -> Option<i32> {
        if self.interval_months == 0 {
            return None;
        }
        let cur = cur_utc_day?;
        let base = self.last_reset_utc_day?;
        let target = i64::from(base) + i64::from(self.interval_months) * 30;
        let diff = target - i64::from(cur);
        Some(diff.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32)
    }
}

/// Complete persisted maintenance schedule set for all 3 Mazda3 services (`Oil`, `Tires`, `Scheduled`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KodoMaintenanceSchedules {
    /// True when Mazda Skyactiv-G Flexible Oil Monitor is active (`0x0131 [DD 4A 02]`).
    pub oil_flexible: bool,
    pub oil: MaintenanceScheduleSlot,
    pub tires: MaintenanceScheduleSlot,
    pub scheduled: MaintenanceScheduleSlot,
}

impl Default for KodoMaintenanceSchedules {
    fn default() -> Self {
        Self {
            oil_flexible: true,
            oil: MaintenanceScheduleSlot {
                enabled: true,
                interval_km: 8_047, // 5,000 mi
                interval_months: 6,
                last_reset_odo_km: None,
                last_reset_utc_day: None,
            },
            tires: MaintenanceScheduleSlot {
                enabled: true,
                interval_km: 8_047, // 5,000 mi
                interval_months: 0,
                last_reset_odo_km: None,
                last_reset_utc_day: None,
            },
            scheduled: MaintenanceScheduleSlot {
                enabled: false,
                interval_km: 12_070, // 7,500 mi
                interval_months: 12,
                last_reset_odo_km: None,
                last_reset_utc_day: None,
            },
        }
    }
}

/// Computed evaluation of one Mazda3 Maintenance service for both UI rendering and cluster sync.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MaintenanceServiceEval {
    pub id: MaintenanceServiceId,
    pub enabled: bool,
    pub flexible_oil: bool,
    pub health: MaintenanceHealth,
    /// Normalized remaining life fraction (`0.0..=1.0`) for silk progress bar.
    pub life_frac: f32,
    pub oil_life_pct: Option<u8>,
    pub remaining_km: Option<i32>,
    pub remaining_days: Option<i32>,
    pub interval_km: u32,
    pub interval_months: u8,
}

/// Exact Stock Mazda cluster maintenance sync payloads (`0x0145 [D9 30/31]` + `0x0131 [DD 52/53/54]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaintenanceClusterSyncPlan {
    /// Shortest remaining distance in km (`0..=0x1FFFE`), or `MAINT_SCHED_DIST_MAX` (`0x1FFFF`) inactive.
    pub sched_dist_km: u32,
    /// Wire-encoded shortest remaining period (`0..=30` days, `32..=66` months+30, `67` inactive; NEVER `31`).
    pub sched_period_u8: u8,
    /// `0x0131 [DD 52 val]`: `1` = Scheduled due wrench ON, `0` = clear.
    pub sched_due: u8,
    /// `0x0131 [DD 53 val]`: `1` = Tire Rotation due wrench ON, `0` = clear.
    pub tire_due: u8,
    /// `0x0131 [DD 54 val]`: `1` = Fixed Oil Change due wrench ON, `0` = clear.
    pub oil_due: u8,
}

impl MaintenanceClusterSyncPlan {
    /// Convert into the exact sequence of validated `MaintenanceAction` frames for `mzdd`.
    pub const fn to_actions(self) -> [MaintenanceAction; 5] {
        [
            MaintenanceAction::set_scheduled_dist(self.sched_dist_km),
            MaintenanceAction::set_scheduled_period(self.sched_period_u8),
            if self.sched_due != 0 {
                MaintenanceAction::set_scheduled_maint_due()
            } else {
                MaintenanceAction::clear_scheduled_maint()
            },
            if self.tire_due != 0 {
                MaintenanceAction::set_tire_rotation_due()
            } else {
                MaintenanceAction::clear_tire_rotation()
            },
            if self.oil_due != 0 {
                MaintenanceAction::set_oil_change_due()
            } else {
                MaintenanceAction::clear_oil_change()
            },
        ]
    }
}

/// Encode shortest remaining maintenance days into Mazda `0x0145 [D9 31 period_u8]` wire byte
/// via the canonical `mzd_protocol::MaintenanceAction::encode_scheduled_period_days` helper.
#[inline]
pub const fn encode_mazda_maint_period_days(rem_days: Option<i32>) -> u8 {
    MaintenanceAction::encode_scheduled_period_days(rem_days)
}

impl KodoMaintenanceSchedules {
    pub fn sanitize(&mut self) {
        self.oil.sanitize(true);
        self.tires.sanitize(false);
        self.scheduled.sanitize(true);
    }

    #[inline]
    pub const fn slot(&self, id: MaintenanceServiceId) -> &MaintenanceScheduleSlot {
        match id {
            MaintenanceServiceId::Oil => &self.oil,
            MaintenanceServiceId::Tires => &self.tires,
            MaintenanceServiceId::Scheduled => &self.scheduled,
        }
    }

    #[inline]
    pub fn slot_mut(&mut self, id: MaintenanceServiceId) -> &mut MaintenanceScheduleSlot {
        match id {
            MaintenanceServiceId::Oil => &mut self.oil,
            MaintenanceServiceId::Tires => &mut self.tires,
            MaintenanceServiceId::Scheduled => &mut self.scheduled,
        }
    }

    /// Auto-seed missing odometer/day baselines on enabled services once live CAN/clock arrives.
    /// Returns `true` if any baseline changed and should be persisted.
    pub fn auto_seed_baselines(
        &mut self,
        cur_odo_km: Option<u32>,
        cur_utc_day: Option<u32>,
    ) -> bool {
        let mut changed = false;
        for id in MaintenanceServiceId::ALL {
            let slot = self.slot_mut(id);
            if !slot.enabled {
                continue;
            }
            if slot.last_reset_odo_km.is_none()
                && let Some(odo) = cur_odo_km
            {
                slot.last_reset_odo_km = Some(odo);
                changed = true;
            }
            if slot.interval_months > 0
                && slot.last_reset_utc_day.is_none()
                && let Some(day) = cur_utc_day
            {
                slot.last_reset_utc_day = Some(day);
                changed = true;
            }
        }
        changed
    }

    /// Reset the local odometer & calendar-day baseline for `id` to current live readings.
    pub fn reset_baseline(
        &mut self,
        id: MaintenanceServiceId,
        cur_odo_km: Option<u32>,
        cur_utc_day: Option<u32>,
    ) {
        let slot = self.slot_mut(id);
        if let Some(odo) = cur_odo_km {
            slot.last_reset_odo_km = Some(odo);
        }
        if slot.interval_months > 0
            && let Some(day) = cur_utc_day
        {
            slot.last_reset_utc_day = Some(day);
        }
    }

    /// Return the fixed list of interactive Concept C drill-down rows for `id` (zero alloc).
    pub fn edit_rows(&self, id: MaintenanceServiceId) -> ([MaintenanceEditRowKind; 5], usize) {
        let mut out = [MaintenanceEditRowKind::ResetAction; 5];
        let mut n = 0usize;
        out[n] = MaintenanceEditRowKind::ToggleEnabled;
        n += 1;
        if id == MaintenanceServiceId::Oil {
            out[n] = MaintenanceEditRowKind::CycleOilMode;
            n += 1;
        }
        let slot = self.slot(id);
        if slot.enabled && !(id == MaintenanceServiceId::Oil && self.oil_flexible) {
            out[n] = MaintenanceEditRowKind::DistanceSlider;
            n += 1;
            if id != MaintenanceServiceId::Tires {
                out[n] = MaintenanceEditRowKind::TimeSlider;
                n += 1;
            }
        }
        out[n] = MaintenanceEditRowKind::ResetAction;
        n += 1;
        (out, n)
    }

    /// Distance slider `(min_display, max_display, step_display)` in `mi` (`imperial`) or `km`.
    #[inline]
    pub const fn distance_slider_bounds(
        id: MaintenanceServiceId,
        imperial: bool,
    ) -> (u32, u32, u32) {
        if imperial {
            match id {
                MaintenanceServiceId::Scheduled => (1_000, 15_000, 500),
                MaintenanceServiceId::Oil | MaintenanceServiceId::Tires => (1_000, 10_000, 500),
            }
        } else {
            match id {
                MaintenanceServiceId::Scheduled => (1_000, 25_000, 1_000),
                MaintenanceServiceId::Oil | MaintenanceServiceId::Tires => (1_000, 15_000, 1_000),
            }
        }
    }

    /// Time slider `(min_mo, max_mo, step_mo)` (`1..=12 mo`, step `1 mo`).
    #[inline]
    pub const fn time_slider_bounds() -> (u8, u8, u8) {
        (1, 12, 1)
    }

    /// Evaluate live status, remaining life fraction, and overdue state for service `id`.
    pub fn evaluate_service(
        &self,
        id: MaintenanceServiceId,
        cur_odo_km: Option<u32>,
        cur_utc_day: Option<u32>,
        maint: &MaintenanceEvent,
    ) -> MaintenanceServiceEval {
        let slot = self.slot(id);
        let flex = id == MaintenanceServiceId::Oil && self.oil_flexible;
        if !slot.enabled {
            return MaintenanceServiceEval {
                id,
                enabled: false,
                flexible_oil: flex,
                health: MaintenanceHealth::Off,
                life_frac: 0.0,
                oil_life_pct: None,
                remaining_km: None,
                remaining_days: None,
                interval_km: slot.interval_km,
                interval_months: slot.interval_months,
            };
        }

        if flex {
            let pct = maint.oil_life_pct();
            let warn_flag = maint.is_oil_warning_active();
            let health = if pct.is_some_and(|p| p == 0 || (p <= 5 && warn_flag)) {
                MaintenanceHealth::Overdue
            } else if warn_flag || pct.is_some_and(|p| p <= 15) {
                MaintenanceHealth::DueSoon
            } else {
                MaintenanceHealth::Ok
            };
            let life_frac = pct.map_or(0.0, |p| (f32::from(p) / 100.0).clamp(0.0, 1.0));
            return MaintenanceServiceEval {
                id,
                enabled: true,
                flexible_oil: true,
                health,
                life_frac,
                oil_life_pct: pct,
                remaining_km: None,
                remaining_days: None,
                interval_km: slot.interval_km,
                interval_months: slot.interval_months,
            };
        }

        let rem_km = slot.remaining_km(cur_odo_km);
        let rem_days = slot.remaining_days(cur_utc_day);
        let frac_km = rem_km.map(|r| (r as f32 / (slot.interval_km.max(1) as f32)).clamp(0.0, 1.0));
        let frac_days = if slot.interval_months > 0 {
            rem_days.map(|d| (d as f32 / (f32::from(slot.interval_months) * 30.0)).clamp(0.0, 1.0))
        } else {
            None
        };
        let life_frac = match (frac_km, frac_days) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => 1.0,
        };
        let overdue = rem_km.is_some_and(|r| r <= 0) || rem_days.is_some_and(|d| d <= 0);
        // Due-soon threshold: <= 500 km (~310 mi) or <= 15 days or <= 15% life.
        let due_soon = rem_km.is_some_and(|r| r <= 500)
            || rem_days.is_some_and(|d| d <= 15)
            || ((rem_km.is_some() || rem_days.is_some()) && life_frac <= 0.15);
        let health = if overdue {
            MaintenanceHealth::Overdue
        } else if due_soon {
            MaintenanceHealth::DueSoon
        } else {
            MaintenanceHealth::Ok
        };
        MaintenanceServiceEval {
            id,
            enabled: true,
            flexible_oil: false,
            health,
            life_frac,
            oil_life_pct: None,
            remaining_km: rem_km,
            remaining_days: rem_days,
            interval_km: slot.interval_km,
            interval_months: slot.interval_months,
        }
    }

    /// Compute exact cluster maintenance sync values (`SetScheduledDist`, `SetScheduledPeriod`,
    /// and per-service `0xDD 52/53/54` due flags).
    pub fn compute_cluster_sync_plan(
        &self,
        cur_odo_km: Option<u32>,
        cur_utc_day: Option<u32>,
        maint: &MaintenanceEvent,
    ) -> MaintenanceClusterSyncPlan {
        let eval_oil =
            self.evaluate_service(MaintenanceServiceId::Oil, cur_odo_km, cur_utc_day, maint);
        let eval_tires =
            self.evaluate_service(MaintenanceServiceId::Tires, cur_odo_km, cur_utc_day, maint);
        let eval_sched = self.evaluate_service(
            MaintenanceServiceId::Scheduled,
            cur_odo_km,
            cur_utc_day,
            maint,
        );

        let mut min_dist_km: Option<i32> = None;
        let mut min_days: Option<i32> = None;

        for ev in [eval_oil, eval_tires, eval_sched] {
            if !ev.enabled || ev.flexible_oil {
                continue;
            }
            if let Some(dk) = ev.remaining_km {
                min_dist_km = Some(match min_dist_km {
                    Some(prev) => prev.min(dk),
                    None => dk,
                });
            }
            if let Some(dd) = ev.remaining_days {
                min_days = Some(match min_days {
                    Some(prev) => prev.min(dd),
                    None => dd,
                });
            }
        }

        let sched_dist_km = match min_dist_km {
            None => MAINT_SCHED_DIST_MAX,
            Some(dk) => dk.clamp(0, 0x0001_FFFE) as u32,
        };
        let sched_period_u8 = encode_mazda_maint_period_days(min_days);

        MaintenanceClusterSyncPlan {
            sched_dist_km,
            sched_period_u8,
            sched_due: u8::from(
                eval_sched.enabled && eval_sched.health == MaintenanceHealth::Overdue,
            ),
            tire_due: u8::from(
                eval_tires.enabled && eval_tires.health == MaintenanceHealth::Overdue,
            ),
            oil_due: u8::from(
                eval_oil.enabled
                    && !eval_oil.flexible_oil
                    && eval_oil.health == MaintenanceHealth::Overdue,
            ),
        }
    }
}
