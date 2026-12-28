//! Route plan, GPS fix, configuration, and update types for deterministic turn-by-turn guidance.

use crate::format::{MapError, sanitize_label};
use crate::geo::{GeoCoord, haversine_distance_m};
use crate::hud::{HudCommand, HudManeuver, ResourceOwner, WakeReason};
use serde::{Deserialize, Serialize};

/// Hard ceiling on polyline vertices in a single active guidance route.
pub const MAX_ROUTE_POINTS: usize = 4_096;
/// Hard ceiling on maneuver steps in a single active guidance route.
pub const MAX_ROUTE_STEPS: usize = 256;
/// Default night-screen Wake-for-Nav distance thresholds in meters (descending).
pub const DEFAULT_WAKE_THRESHOLDS_M: [u32; 3] = [500, 150, 40];
/// Fallback urban average speed (m/s, ~40 kph) used for ETA when vehicle is stationary at a light.
pub(super) const FALLBACK_ETA_SPEED_MPS: f64 = 11.1;

/// One maneuver along a [`RoutePlan`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RouteStep {
    pub maneuver: HudManeuver,
    pub road_name: String,
    pub target_coord: GeoCoord,
    /// Inclusive vertex index in `RoutePlan::polyline` where this maneuver executes.
    pub polyline_end_idx: usize,
    pub speed_limit_kph: Option<u16>,
}

/// Validated multi-step route with precomputed cumulative polyline distances.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutePlan {
    pub id: String,
    pub destination_name: String,
    pub polyline: Vec<GeoCoord>,
    pub steps: Vec<RouteStep>,
    pub(super) cumulative_dist_m: Vec<f64>,
}

impl RoutePlan {
    /// Construct and strictly validate a route plan.
    pub fn new(
        id: impl AsRef<str>,
        destination_name: impl AsRef<str>,
        polyline: Vec<GeoCoord>,
        mut steps: Vec<RouteStep>,
    ) -> Result<Self, MapError> {
        if polyline.len() < 2 {
            return Err(MapError::InvalidRoute(
                "route polyline needs at least 2 points",
            ));
        }
        if polyline.len() > MAX_ROUTE_POINTS {
            return Err(MapError::LimitExceeded("MAX_ROUTE_POINTS"));
        }
        if steps.is_empty() {
            return Err(MapError::InvalidRoute(
                "route needs at least 1 maneuver step",
            ));
        }
        if steps.len() > MAX_ROUTE_STEPS {
            return Err(MapError::LimitExceeded("MAX_ROUTE_STEPS"));
        }

        for pt in &polyline {
            if GeoCoord::new(pt.lat_deg, pt.lon_deg).is_none() {
                return Err(MapError::InvalidRoute("route contains invalid coordinate"));
            }
        }

        let last_idx = polyline.len() - 1;
        let mut prev_end = 0usize;
        for step in &mut steps {
            if GeoCoord::new(step.target_coord.lat_deg, step.target_coord.lon_deg).is_none() {
                return Err(MapError::InvalidRoute("step contains invalid target_coord"));
            }
            if step.polyline_end_idx == 0 || step.polyline_end_idx > last_idx {
                return Err(MapError::InvalidRoute("step polyline_end_idx out of range"));
            }
            if step.polyline_end_idx < prev_end {
                return Err(MapError::InvalidRoute(
                    "step polyline_end_idx must be non-decreasing",
                ));
            }
            prev_end = step.polyline_end_idx;
            step.road_name = sanitize_label(&step.road_name).unwrap_or_else(|| "Road".into());
        }
        if steps.last().is_some_and(|s| s.polyline_end_idx != last_idx) {
            return Err(MapError::InvalidRoute(
                "final route step must terminate at the last polyline vertex",
            ));
        }

        let mut cumulative_dist_m = Vec::with_capacity(polyline.len());
        cumulative_dist_m.push(0.0);
        let mut acc = 0.0;
        for pair in polyline.windows(2) {
            acc += haversine_distance_m(pair[0], pair[1]);
            cumulative_dist_m.push(acc);
        }

        Ok(Self {
            id: sanitize_label(id.as_ref()).unwrap_or_else(|| "route".into()),
            destination_name: sanitize_label(destination_name.as_ref())
                .unwrap_or_else(|| "Destination".into()),
            polyline,
            steps,
            cumulative_dist_m,
        })
    }

    pub fn total_distance_m(&self) -> f64 {
        self.cumulative_dist_m.last().copied().unwrap_or(0.0)
    }

    pub fn step_end_distance_m(&self, step_idx: usize) -> f64 {
        self.steps
            .get(step_idx)
            .and_then(|s| self.cumulative_dist_m.get(s.polyline_end_idx))
            .copied()
            .unwrap_or(0.0)
    }
}

/// Vehicle GNSS/dead-reckoning fix fed into [`super::GuidanceEngine::on_gps_fix`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GpsFix {
    pub coord: GeoCoord,
    pub speed_mps: f32,
    pub heading_deg: f32,
    pub horizontal_accuracy_m: f32,
    pub timestamp_ms: u64,
}

impl GpsFix {
    pub fn new(
        coord: GeoCoord,
        speed_mps: f32,
        heading_deg: f32,
        horizontal_accuracy_m: f32,
        timestamp_ms: u64,
    ) -> Result<Self, MapError> {
        let valid_coord = GeoCoord::new(coord.lat_deg, coord.lon_deg)
            .ok_or(MapError::InvalidRoute("invalid GPS coordinate"))?;
        if !speed_mps.is_finite() || !(0.0..=120.0).contains(&speed_mps) {
            return Err(MapError::InvalidRoute("invalid GPS speed_mps"));
        }
        if !heading_deg.is_finite() {
            return Err(MapError::InvalidRoute("non-finite GPS heading_deg"));
        }
        if !horizontal_accuracy_m.is_finite() || horizontal_accuracy_m < 0.0 {
            return Err(MapError::InvalidRoute("invalid GPS horizontal_accuracy_m"));
        }
        Ok(Self {
            coord: valid_coord,
            speed_mps,
            heading_deg: heading_deg.rem_euclid(360.0),
            horizontal_accuracy_m,
            timestamp_ms,
        })
    }
}

/// Tuning parameters for deterministic route tracking and Wake-for-Nav hysteresis.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GuidanceConfig {
    /// Descending approach distance thresholds (meters) that trigger Wake-for-Nav once per step.
    pub wake_thresholds_m: [u32; 3],
    /// Distance within which the engine advances from a maneuver step to the next step.
    pub step_advance_radius_m: f64,
    /// Distance within which the final destination is marked [`GuidanceState::Arrived`].
    pub arrival_radius_m: f64,
    /// Cross-track distance (meters) considered off-route.
    pub off_route_threshold_m: f64,
    /// Consecutive off-route GPS fixes required before alerting (debounces urban multipath).
    pub off_route_debounce_fixes: u8,
    /// Minimum distance change (meters) required to emit an incremental HUD distance update.
    pub min_hud_update_distance_delta_m: u32,
}

impl Default for GuidanceConfig {
    fn default() -> Self {
        Self {
            wake_thresholds_m: DEFAULT_WAKE_THRESHOLDS_M,
            step_advance_radius_m: 25.0,
            arrival_radius_m: 30.0,
            off_route_threshold_m: 45.0,
            off_route_debounce_fixes: 3,
            min_hud_update_distance_delta_m: 5,
        }
    }
}

impl GuidanceConfig {
    pub(super) fn sanitized(self) -> Self {
        let def = Self::default();
        let mut thresholds = self.wake_thresholds_m;
        // Sort descending so bit 0 = farthest alert, bit 2 = closest imminent turn.
        thresholds.sort_by(|a, b| b.cmp(a));
        let step_r = if self.step_advance_radius_m.is_finite() {
            self.step_advance_radius_m.clamp(5.0, 200.0)
        } else {
            def.step_advance_radius_m
        };
        let arr_r = if self.arrival_radius_m.is_finite() {
            self.arrival_radius_m.clamp(5.0, 250.0)
        } else {
            def.arrival_radius_m
        };
        let off_r = if self.off_route_threshold_m.is_finite() {
            self.off_route_threshold_m.clamp(15.0, 500.0)
        } else {
            def.off_route_threshold_m
        };
        Self {
            wake_thresholds_m: thresholds,
            step_advance_radius_m: step_r,
            arrival_radius_m: arr_r,
            off_route_threshold_m: off_r,
            off_route_debounce_fixes: self.off_route_debounce_fixes.clamp(1, 20),
            min_hud_update_distance_delta_m: self.min_hud_update_distance_delta_m.max(1),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GuidanceState {
    Idle,
    Navigating,
    OffRoute,
    Arrived,
    YieldedToCarPlay,
}

/// Specific reason a Wake-for-Nav screen illumination pulse was requested (`#1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NavWakeKind {
    ApproachThreshold { threshold_m: u32 },
    StepAdvanced,
    OffRouteAlert,
    Arrived,
}

/// Display wake trigger handed to `greenlight-daemon` / night auto-dim controller (`#1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeForNavTrigger {
    pub reason: WakeReason,
    pub kind: NavWakeKind,
    pub maneuver: HudManeuver,
    pub distance_m: u32,
    pub road_name: Option<String>,
}

/// Deterministic output produced on route start or each GPS fix update.
#[derive(Debug, Clone, PartialEq)]
pub struct GuidanceUpdate {
    pub state: GuidanceState,
    pub tbt_owner: ResourceOwner,
    pub current_step_index: usize,
    pub maneuver: Option<HudManeuver>,
    pub road_name: Option<String>,
    pub distance_to_maneuver_m: u32,
    pub remaining_distance_m: u32,
    pub eta_seconds: u32,
    pub cross_track_error_m: f32,
    pub hud_command: Option<HudCommand>,
    pub wake_trigger: Option<WakeForNavTrigger>,
}
