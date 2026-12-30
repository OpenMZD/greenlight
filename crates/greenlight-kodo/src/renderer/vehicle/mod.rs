//! Native Kodo Obsidian Vehicle App (`Screen::Vehicle`, Z=2).
//!
//! Zero-allocation GLES2 renderer across three tabs and the warnings drill-down:
//! - **Tab 1 (`i-ELOOP`):** Locked 3D side-profile vehicle (automatic 2D BM Mazda3 hatchback
//!   wireframe fallback when depth16 is unavailable), curved horizon road, Concept B linear 4-node
//!   power topology (`ALT` / 6-segment `EDLC Cap` / vertical `12V Battery` with live SOC / L0 IEEE
//!   zig-zag resistor `Load`), overhead Direct-Connect Bypass Relay arch, and 3 telemetry columns.
//! - **Tab 2 (`Maintenance`):** Generic 3D vehicle left stage with soft obsidian seam scrim
//!   (automatic 2D top-down BM Mazda3 chassis fallback when depth16 is unavailable), 4 interactive
//!   service rows (`Oil Change`, `Tire Rotation`, `Scheduled`, `Warnings`), and inline drill-down
//!   schedule editor on the right.
//! - **Tab 3 (`Economy`):** Calm 2-column top stage (`Average` + `This Drive` / `Range` left,
//!   `Current` + horizontal silk bar right), equipment-gated `i-stop` indicators, and full-width
//!   `15-Min History` / `Recent Drives` chart.
//! - **Warnings sub-pages:** Full-width `Warnings List` and `Warning Detail` views.

mod chassis_art;
mod economy;
mod economy_chart;
pub(in crate::renderer) mod ieloop;
pub(in crate::renderer) mod ieloop_battery;
pub(in crate::renderer) mod ieloop_nodes;
mod ieloop_streams;
mod life_bar;
mod maintenance;
mod maintenance_editor;
mod side_profile;
mod warnings;

use core::fmt::Write;

use super::KodoRenderer;
use crate::renderer::geometry::{StackStr, smoothstep};
use crate::state::{
    KodoEngine, KodoFrameState, MaintenanceHealth, NavRoute, OilLevelTone, VehicleTab,
};
use crate::tokens::{RGB_AMBER_FOCUS, RGB_CRIMSON_DANGER, RGB_MINT_CONNECTED, RGB_SLATE_LIGHT};

pub(super) const ROAD_Y_APEX: f32 = 342.0;
pub(super) const ROAD_BOW: f32 = 10.0;

pub(in crate::renderer) const RGB_SKY_CYAN: [f32; 3] = [56.0 / 255.0, 189.0 / 255.0, 248.0 / 255.0];
pub(super) const RGB_SKY_BRIGHT: [f32; 3] = [125.0 / 255.0, 211.0 / 255.0, 252.0 / 255.0];
pub(super) const RGB_ICE_LIGHT: [f32; 3] = [186.0 / 255.0, 230.0 / 255.0, 253.0 / 255.0];
pub(super) const RGB_ICE_FROST: [f32; 3] = [147.0 / 255.0, 197.0 / 255.0, 253.0 / 255.0];
pub(in crate::renderer) const RGB_EMERALD: [f32; 3] = [52.0 / 255.0, 211.0 / 255.0, 153.0 / 255.0];
pub(super) const RGB_EMERALD_BRIGHT: [f32; 3] = [110.0 / 255.0, 231.0 / 255.0, 183.0 / 255.0];
pub(in crate::renderer) const RGB_MINT_SOFT: [f32; 3] =
    [167.0 / 255.0, 243.0 / 255.0, 208.0 / 255.0];
pub(in crate::renderer) const RGB_AMBER_WARM: [f32; 3] =
    [253.0 / 255.0, 230.0 / 255.0, 138.0 / 255.0];
pub(super) const RGB_AMBER_MID: [f32; 3] = [245.0 / 255.0, 158.0 / 255.0, 11.0 / 255.0];
pub(in crate::renderer) const RGB_AMBER_RIB: [f32; 3] =
    [251.0 / 255.0, 191.0 / 255.0, 36.0 / 255.0];
pub(super) const RGB_CRIMSON_SOFT: [f32; 3] = [248.0 / 255.0, 113.0 / 255.0, 113.0 / 255.0];
pub(super) const RGB_CRIMSON_TEXT: [f32; 3] = [252.0 / 255.0, 165.0 / 255.0, 165.0 / 255.0];
pub(in crate::renderer) const RGB_SILVER_COOL: [f32; 3] =
    [226.0 / 255.0, 232.0 / 255.0, 240.0 / 255.0];
pub(super) const RGB_SILVER_BRIGHT: [f32; 3] = [241.0 / 255.0, 245.0 / 255.0, 249.0 / 255.0];
pub(super) const RGB_SLATE_DIM: [f32; 3] = [100.0 / 255.0, 116.0 / 255.0, 139.0 / 255.0];
pub(super) const RGB_SLATE_TEXT: [f32; 3] = [203.0 / 255.0, 213.0 / 255.0, 225.0 / 255.0];

/// Per-frame opacity and daytime-glow scale shared across Vehicle tabs.
#[derive(Clone, Copy)]
pub(super) struct VehicleStyle {
    pub(super) vis: f32,
    pub(super) text_a: f32,
    pub(super) day_boost: f32,
}

#[inline]
pub(super) fn road_arc_y(x: f32) -> f32 {
    let u = (x - 400.0) / 372.0;
    ROAD_Y_APEX + ROAD_BOW * u * u
}

#[inline]
pub(in crate::renderer) fn eval_quad(
    x0: f32,
    y0: f32,
    cx: f32,
    cy: f32,
    x1: f32,
    y1: f32,
    t: f32,
) -> (f32, f32) {
    let mt = 1.0 - t;
    (
        mt * mt * x0 + 2.0 * mt * t * cx + t * t * x1,
        mt * mt * y0 + 2.0 * mt * t * cy + t * t * y1,
    )
}

#[inline]
pub(super) fn eval_cubic(p0: f32, c1: f32, c2: f32, p3: f32, t: f32) -> f32 {
    let mt = 1.0 - t;
    let mt2 = mt * mt;
    let t2 = t * t;
    mt2 * mt * p0 + 3.0 * mt2 * t * c1 + 3.0 * mt * t2 * c2 + t2 * t * p3
}

/// Format an integer with US thousands commas into `buf` (zero heap allocations).
pub(super) fn write_commas<const N: usize>(buf: &mut StackStr<N>, val: u32) {
    if val >= 1_000_000 {
        let _ = write!(
            buf,
            "{},{:03},{:03}",
            val / 1_000_000,
            (val / 1_000) % 1_000,
            val % 1_000
        );
    } else if val >= 1_000 {
        let _ = write!(buf, "{},{:03}", val / 1_000, val % 1_000);
    } else {
        let _ = write!(buf, "{val}");
    }
}

#[inline]
pub(super) fn tone_rgb(tone: OilLevelTone) -> [f32; 3] {
    match tone {
        OilLevelTone::Good => RGB_MINT_CONNECTED,
        OilLevelTone::Warn => RGB_AMBER_FOCUS,
        OilLevelTone::Fault => RGB_CRIMSON_DANGER,
        OilLevelTone::Muted => RGB_SLATE_LIGHT,
    }
}

#[derive(Clone, Copy)]
pub(super) struct MaintPalette {
    pub(super) main: [f32; 3],
    pub(super) tip: [f32; 3],
    pub(super) text: [f32; 3],
}

#[inline]
pub(super) fn maint_palette(h: MaintenanceHealth) -> MaintPalette {
    match h {
        MaintenanceHealth::Overdue => MaintPalette {
            main: RGB_CRIMSON_SOFT,
            tip: [254.0 / 255.0, 226.0 / 255.0, 226.0 / 255.0],
            text: RGB_CRIMSON_TEXT,
        },
        MaintenanceHealth::DueSoon => MaintPalette {
            main: RGB_AMBER_MID,
            tip: [254.0 / 255.0, 240.0 / 255.0, 138.0 / 255.0],
            text: RGB_AMBER_WARM,
        },
        MaintenanceHealth::Off => MaintPalette {
            main: RGB_SLATE_DIM,
            tip: RGB_SLATE_TEXT,
            text: RGB_SLATE_LIGHT,
        },
        MaintenanceHealth::Ok => MaintPalette {
            main: RGB_SKY_BRIGHT,
            tip: [240.0 / 255.0, 249.0 / 255.0, 1.0],
            text: RGB_ICE_LIGHT,
        },
    }
}

impl KodoRenderer {
    pub(super) fn draw_vehicle_plane(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        veh_vis: f32,
        ui_vis: f32,
        day_boost: f32,
    ) {
        let mvp = f.pose_vehicle.to_mvp_800x480();
        let text_a = ui_vis * smoothstep(0.50, 0.90, f.vehicle_w);
        if veh_vis <= 0.01 && text_a <= 0.01 {
            return;
        }
        self.ribbons.clear();
        self.text.clear();

        let style = VehicleStyle {
            vis: veh_vis,
            text_a,
            day_boost,
        };

        // Top-bar tabs live in `overlays::draw_top_bar` at `y = 34` (beam `y = 54`).
        // Full-width Warnings drill-down sub-pages route directly from `f.nav_route`; any
        // other route (including non-Vehicle routes during animated cross-fades) renders the
        // active Vehicle tab.
        match f.nav_route {
            NavRoute::VehicleWarningsList => {
                self.draw_vehicle_warnings_list(f, style);
            }
            NavRoute::VehicleWarningDetail(id) => {
                self.draw_vehicle_warning_detail(f, id, style);
            }
            _ => {
                let active_tab =
                    if !f.vehicle.ieloop_equipped && f.vehicle.tab == VehicleTab::IEloop {
                        VehicleTab::Maintenance
                    } else {
                        f.vehicle.tab
                    };

                match active_tab {
                    VehicleTab::IEloop => self.draw_vehicle_ieloop_tab(f, style),
                    VehicleTab::Economy => self.draw_vehicle_economy_tab(engine, f, style),
                    VehicleTab::Maintenance => self.draw_vehicle_maintenance_tab(engine, f, style),
                }
            }
        }

        self.flush_ribbons(&mvp, false);
        self.flush_text(&mvp, false);
    }
}
