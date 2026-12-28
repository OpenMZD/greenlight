//! Stock Mazda instrument cluster maintenance sync planner (`0x0145 [D9 30/31]` + `0x0131 [DD 52/53/54]`).

use mzd_protocol::{MAINT_SCHED_DIST_MAX, MaintenanceAction, MaintenanceEvent};

use super::{KodoMaintenanceSchedules, MaintenanceHealth, MaintenanceServiceId};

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

    /// Compute minimal, edge-triggered cluster sync frames to transition from `prev` to `self`.
    ///
    /// - `0x0145` distance/period frames are emitted only when their values change (skipping
    ///   inactive sentinels `MAINT_SCHED_DIST_MAX` / `67` on initial sync when `prev` is `None`).
    /// - `0x0131` wrench flags (`DD 52/53/54`) are NEVER blasted as `0` on boot or odometer ticks:
    ///   `set_*_due` (`1`) is sent on `0/None -> 1`, and `clear_*` (`0`) is sent strictly on the
    ///   `Overdue -> Ok` (`1 -> 0`) edge.
    pub fn delta_actions(self, prev: Option<Self>) -> ([Option<MaintenanceAction>; 5], usize) {
        let mut out = [None; 5];
        let mut n = 0usize;
        let dist_changed = match prev {
            Some(p) => p.sched_dist_km != self.sched_dist_km,
            None => self.sched_dist_km != MAINT_SCHED_DIST_MAX,
        };
        if dist_changed {
            out[n] = Some(MaintenanceAction::set_scheduled_dist(self.sched_dist_km));
            n += 1;
        }
        let period_changed = match prev {
            Some(p) => p.sched_period_u8 != self.sched_period_u8,
            None => self.sched_period_u8 != 67,
        };
        if period_changed {
            out[n] = Some(MaintenanceAction::set_scheduled_period(
                self.sched_period_u8,
            ));
            n += 1;
        }
        let prev_sched = prev.map_or(0, |p| p.sched_due);
        if self.sched_due != 0 && prev_sched == 0 {
            out[n] = Some(MaintenanceAction::set_scheduled_maint_due());
            n += 1;
        } else if self.sched_due == 0 && prev_sched != 0 {
            out[n] = Some(MaintenanceAction::clear_scheduled_maint());
            n += 1;
        }
        let prev_tire = prev.map_or(0, |p| p.tire_due);
        if self.tire_due != 0 && prev_tire == 0 {
            out[n] = Some(MaintenanceAction::set_tire_rotation_due());
            n += 1;
        } else if self.tire_due == 0 && prev_tire != 0 {
            out[n] = Some(MaintenanceAction::clear_tire_rotation());
            n += 1;
        }
        let prev_oil = prev.map_or(0, |p| p.oil_due);
        if self.oil_due != 0 && prev_oil == 0 {
            out[n] = Some(MaintenanceAction::set_oil_change_due());
            n += 1;
        } else if self.oil_due == 0 && prev_oil != 0 {
            out[n] = Some(MaintenanceAction::clear_oil_change());
            n += 1;
        }
        (out, n)
    }
}

/// Encode shortest remaining maintenance days into Mazda `0x0145 [D9 31 period_u8]` wire byte
/// via the canonical `mzd_protocol::MaintenanceAction::encode_scheduled_period_days` helper.
#[inline]
pub const fn encode_mazda_maint_period_days(rem_days: Option<i32>) -> u8 {
    MaintenanceAction::encode_scheduled_period_days(rem_days)
}

impl KodoMaintenanceSchedules {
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
