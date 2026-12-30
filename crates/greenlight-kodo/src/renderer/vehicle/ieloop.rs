//! Vehicle Tab 1: i-ELOOP regenerative braking road/car layer and bottom telemetry columns.

use core::fmt::Write;
use std::f32::consts::PI;

use super::ieloop_battery::ieloop_bypass_arch_active;
use super::side_profile::{
    CAR_CX, CAR_FX, CAR_R_RIM, CAR_R_TIRE, CAR_RX, CAR_SCALE, WheelStyle, push_mazda3_wheel,
    push_mazda3_wireframe,
};
use super::{
    RGB_AMBER_RIB, RGB_AMBER_WARM, RGB_EMERALD, RGB_EMERALD_BRIGHT, RGB_ICE_LIGHT, RGB_MINT_SOFT,
    RGB_SILVER_BRIGHT, RGB_SILVER_COOL, RGB_SKY_BRIGHT, RGB_SKY_CYAN, RGB_SLATE_DIM,
    RGB_SLATE_TEXT, ROAD_BOW, ROAD_Y_APEX, VehicleStyle, road_arc_y,
};
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::KodoRenderer;
use crate::renderer::geometry::{BeamSpec, StackStr};
use crate::renderer::vehicle_3d::{
    Vehicle3dActiveFrame, project_world_to_screen, push_3d_lamp_blooms,
};
use crate::state::{Direct12vSub, IeloopElectricalState, KM_PER_MILE, KodoFrameState};
use crate::tokens::{RGB_SLATE_LIGHT, RGB_WHITE, rgba};

/// Derived visual parameters for one i-ELOOP frame.
pub(in crate::renderer) struct IeloopVisual {
    pub(in crate::renderer) elec_state: IeloopElectricalState,
    pub(in crate::renderer) bypass_regen: bool,
    pub(super) is_cold: bool,
    pub(super) cap_frac: f32,
    pub(in crate::renderer) regen_i: f32,
    pub(in crate::renderer) cap_regen_i: f32,
    pub(in crate::renderer) supply_i: f32,
    pub(in crate::renderer) bypass_i: f32,
    pub(in crate::renderer) bypass_rgb: [f32; 3],
    pub(super) mood_rgb: [f32; 3],
}

impl IeloopVisual {
    pub(in crate::renderer) fn from_frame(f: &KodoFrameState) -> Self {
        let tel = &f.vehicle.tel;
        let elec_state = tel.display_electrical_state();
        let is_regen = elec_state == IeloopElectricalState::Regenerating;
        let bypass_regen = is_regen && tel.display_is_bypass_regen();
        let is_cap_regen = is_regen && !bypass_regen;
        let is_supply = elec_state == IeloopElectricalState::CapacitorSupply;
        let is_direct = matches!(elec_state, IeloopElectricalState::Direct12V(_));
        let is_cold = tel.display_is_cold_soak_snowflake();
        let is_chg12v = matches!(
            elec_state,
            IeloopElectricalState::Direct12V(
                Direct12vSub::Charging12V | Direct12vSub::DpfRegen | Direct12vSub::HighLoad
            )
        );

        let cap_frac = f.vehicle.cap_s.clamp(0.0, 1.0);
        let regen_i = if is_regen {
            1.0
        } else {
            f.vehicle.regen_glow.clamp(0.0, 1.0)
        };
        // Stage 1 bypass regen (`dir_rly == 1`) vaults over the bypassed EDLC capacitor, so
        // `ALT -> CAP` stays dark during bypass regen and after bypass regen winds down.
        let cap_regen_i = if is_cap_regen {
            1.0
        } else if is_direct
            || bypass_regen
            || tel.display_last_regen_was_bypass()
            || elec_state == IeloopElectricalState::EngineOff
        {
            0.0
        } else {
            f.vehicle.regen_glow.clamp(0.0, 1.0)
        };
        let supply_i = if is_supply {
            1.0
        } else if is_cap_regen && cap_frac > 0.05 {
            0.65
        } else if is_direct || bypass_regen {
            0.0
        } else {
            f.vehicle.supply_glow.clamp(0.0, 1.0)
        };
        let bypass_i = if ieloop_bypass_arch_active(elec_state, bypass_regen) {
            1.0
        } else {
            0.0
        };
        let bypass_rgb = if bypass_regen {
            RGB_SKY_CYAN
        } else if is_chg12v {
            RGB_AMBER_WARM
        } else {
            RGB_SILVER_COOL
        };
        let mood_rgb = if is_regen {
            RGB_SKY_CYAN
        } else if is_supply {
            RGB_EMERALD
        } else if is_direct {
            if is_chg12v {
                RGB_AMBER_RIB
            } else if is_cold {
                RGB_ICE_LIGHT
            } else {
                RGB_SILVER_COOL
            }
        } else {
            RGB_SLATE_DIM
        };

        Self {
            elec_state,
            bypass_regen,
            is_cold,
            cap_frac,
            regen_i,
            cap_regen_i,
            supply_i,
            bypass_i,
            bypass_rgb,
            mood_rgb,
        }
    }

    #[inline]
    pub(super) fn is_regen(&self) -> bool {
        self.elec_state == IeloopElectricalState::Regenerating
    }

    #[inline]
    pub(super) fn is_bypass_regen(&self) -> bool {
        self.bypass_regen
    }

    #[inline]
    pub(super) fn is_cap_regen(&self) -> bool {
        self.is_regen() && !self.bypass_regen
    }

    #[inline]
    pub(super) fn is_supply(&self) -> bool {
        self.elec_state == IeloopElectricalState::CapacitorSupply
    }

    #[inline]
    pub(super) fn is_direct(&self) -> bool {
        matches!(self.elec_state, IeloopElectricalState::Direct12V(_))
    }

    #[inline]
    pub(super) fn is_cap_bypassed(&self) -> bool {
        ieloop_bypass_arch_active(self.elec_state, self.bypass_regen)
    }

    #[inline]
    pub(super) fn is_charging_12v_only(&self) -> bool {
        matches!(
            self.elec_state,
            IeloopElectricalState::Direct12V(Direct12vSub::Charging12V)
        )
    }

    #[inline]
    pub(super) fn is_chg12v(&self) -> bool {
        matches!(
            self.elec_state,
            IeloopElectricalState::Direct12V(
                Direct12vSub::Charging12V | Direct12vSub::DpfRegen | Direct12vSub::HighLoad
            )
        )
    }

    #[inline]
    pub(super) fn is_engine_off(&self) -> bool {
        self.elec_state == IeloopElectricalState::EngineOff
    }
}

impl KodoRenderer {
    pub(super) fn draw_vehicle_ieloop_tab(&mut self, f: &KodoFrameState, style: VehicleStyle) {
        let v = IeloopVisual::from_frame(f);
        let (front_x, wheel_y_front) = if let Some(v3d) = self.vehicle_3d_active_frame() {
            self.draw_ieloop_road_over_3d(f, &v, &v3d, style)
        } else if self.vehicle_3d_uses_3d_pipeline(f) {
            // 3D pipeline owns the car silhouette; on transient zero-alpha frames (Reverse exit,
            // Economy -> i-ELOOP at small dt, or live NV12 CarPlay dissolve) keep only the curved
            // horizon road so 2D wireframe art never flashes in.
            self.draw_ieloop_horizon_road(f, &v, (210.0, 604.0), ROAD_Y_APEX, style);
            (210.0, 288.0)
        } else {
            self.draw_ieloop_road_and_car_2d(f, &v, style)
        };
        self.draw_ieloop_power_topology(f, &v, front_x, wheel_y_front, style);
        self.draw_ieloop_telemetry_columns(f, &v, style.text_a);
    }

    fn draw_ieloop_road_over_3d(
        &mut self,
        f: &KodoFrameState,
        v: &IeloopVisual,
        v3d: &Vehicle3dActiveFrame,
        style: VehicleStyle,
    ) -> (f32, f32) {
        // 3D-tracked subtle exterior lamp blooms (active headlamps/fogs/brake on side profile).
        push_3d_lamp_blooms(&mut self.ribbons, v3d, f, style.day_boost);

        // Pick camera-facing (+X under yaw = PI/2) front and rear wheels directly from .glcar header.
        let wc_front = if v3d.wheel_centers[1][0] >= v3d.wheel_centers[0][0] {
            v3d.wheel_centers[1]
        } else {
            v3d.wheel_centers[0]
        };
        let wc_rear = if v3d.wheel_centers[3][0] >= v3d.wheel_centers[2][0] {
            v3d.wheel_centers[3]
        } else {
            v3d.wheel_centers[2]
        };

        let (front_x, wheel_y_front) = project_world_to_screen(wc_front, &v3d.cam.mvp)
            .map_or((210.0, 288.0), |[sx, sy, _]| (sx, sy));
        let rear_x = project_world_to_screen(wc_rear, &v3d.cam.mvp).map_or(604.0, |[sx, _, _]| sx);
        let tire_bot_y = project_world_to_screen([wc_front[0], 0.0, wc_front[2]], &v3d.cam.mvp)
            .map_or(ROAD_Y_APEX, |[_, sy, _]| sy.clamp(324.0, 348.0));

        self.draw_ieloop_horizon_road(f, v, (front_x, rear_x), tire_bot_y, style);
        (front_x, wheel_y_front)
    }

    fn draw_ieloop_road_and_car_2d(
        &mut self,
        f: &KodoFrameState,
        v: &IeloopVisual,
        style: VehicleStyle,
    ) -> (f32, f32) {
        let tel = &f.vehicle.tel;
        let vis = style.vis;
        let day_boost = style.day_boost;

        // Layer 1: Single restrained atmospheric horizon wash (trimmed for GC2000 60 fps fillrate)
        let sky_a = if v.is_regen() {
            0.18
        } else if v.is_supply() {
            0.15
        } else if v.is_direct() {
            0.11
        } else {
            0.06
        };
        self.ribbons.push_gaussian_aura(
            406.0,
            ROAD_Y_APEX - 72.0,
            190.0,
            96.0,
            rgba(v.mood_rgb, (sky_a * vis * day_boost).min(1.0)),
        );

        // Layer 2: 2D fallback 1.13x BM Mazda3 wireframe + curved Kodo horizon road + spinning wheels
        let front_x = CAR_CX + CAR_FX * CAR_SCALE;
        let rear_x = CAR_CX + CAR_RX * CAR_SCALE;
        let tire_r = CAR_R_TIRE * CAR_SCALE;
        let rim_r = CAR_R_RIM * CAR_SCALE;
        let wheel_y_front = road_arc_y(front_x) - tire_r;
        let wheel_y_rear = road_arc_y(rear_x) - tire_r;
        let wheel_y_mid = (wheel_y_front + wheel_y_rear) * 0.5;

        push_mazda3_wireframe(
            &mut self.ribbons,
            CAR_CX,
            wheel_y_mid,
            CAR_SCALE,
            (if v.is_engine_off() { 0.44 } else { 0.64 }) * vis,
        );

        self.draw_ieloop_horizon_road(f, v, (front_x, rear_x), ROAD_Y_APEX, style);

        let speed_mph = (f32::from(tel.speed_kph_x10) * 0.1) / KM_PER_MILE;
        let motion_blur = ((speed_mph - 24.0) / 38.0).clamp(0.0, 1.0);
        push_mazda3_wheel(
            &mut self.ribbons,
            &WheelStyle {
                center: (front_x, wheel_y_front),
                tire_r,
                rim_r,
                angle: tel.wheel_angle_rad,
                motion_blur,
                glow: v.regen_i,
            },
            vis,
            day_boost,
        );
        push_mazda3_wheel(
            &mut self.ribbons,
            &WheelStyle {
                center: (rear_x, wheel_y_rear),
                tire_r,
                rim_r,
                angle: tel.wheel_angle_rad,
                motion_blur,
                glow: 0.0,
            },
            vis,
            day_boost,
        );

        (front_x, wheel_y_front)
    }

    fn draw_ieloop_horizon_road(
        &mut self,
        f: &KodoFrameState,
        v: &IeloopVisual,
        wheel_xs: (f32, f32),
        road_apex_y: f32,
        style: VehicleStyle,
    ) {
        let tel = &f.vehicle.tel;
        let vis = style.vis;
        let day_boost = style.day_boost;
        let (front_x, rear_x) = wheel_xs;
        let road_y = |x: f32| {
            let u = (x - 400.0) / 372.0;
            road_apex_y + ROAD_BOW * u * u
        };

        // Curved Kodo Horizon Road Line (`x = 16..784`)
        let peak_a = if v.is_engine_off() { 0.45 } else { 0.88 };
        const ROAD_SEGS: usize = 18;
        for i in 0..=ROAD_SEGS {
            let u = i as f32 / ROAD_SEGS as f32;
            let rx = 16.0 + u * 768.0;
            let ry = road_y(rx);
            let edge_a = (u * PI).sin().max(0.0).powf(0.85);
            let col = rgba(v.mood_rgb, (edge_a * peak_a * vis * day_boost).min(1.0));
            if i == 0 {
                self.ribbons.begin_path(rx, ry, col);
            } else {
                self.ribbons.path_line_to(rx, ry, col);
            }
        }
        self.ribbons.stroke_path(2.2, false, false);

        // Speed-driven road surface ticks
        let speed_mph = (f32::from(tel.speed_kph_x10) * 0.1) / KM_PER_MILE;
        if speed_mph > 0.5 {
            let tick_spacing = 44.0f32;
            let road_off = tel.road_scroll_px.rem_euclid(tick_spacing);
            let mut rx = 24.0 + road_off;
            while rx <= 766.0 {
                let edge_fade = (((rx - 24.0) / 752.0).clamp(0.0, 1.0) * PI).sin();
                self.ribbons.push_segment(
                    (rx, road_y(rx)),
                    (rx + 11.0, road_y(rx + 11.0)),
                    2.0,
                    [
                        226.0 / 255.0,
                        240.0 / 255.0,
                        1.0,
                        (0.36 * edge_fade * vis).min(1.0),
                    ],
                    true,
                );
                rx += tick_spacing;
            }
        }

        // Tire contact light pools on the horizon road
        for &(wx, is_front) in &[(front_x, true), (rear_x, false)] {
            let is_regen_contact = is_front && v.regen_i > 0.2;
            let c_rgb = if is_regen_contact {
                RGB_SKY_CYAN
            } else {
                [226.0 / 255.0, 240.0 / 255.0, 1.0]
            };
            let c_a = if is_regen_contact {
                0.88
            } else if v.is_engine_off() {
                0.24
            } else {
                0.42
            } * vis
                * day_boost;
            self.ribbons.push_tapered_h_beam(BeamSpec {
                center: (wx, road_y(wx)),
                span_radius: 28.0,
                taper_power: 1.4,
                half_w: 3.2,
                falloff_rate: 1.1,
                color: rgba(c_rgb, c_a.min(1.0)),
                steps: 10,
            });
        }
    }

    fn draw_ieloop_telemetry_columns(&mut self, f: &KodoFrameState, v: &IeloopVisual, text_a: f32) {
        let tel = &f.vehicle.tel;
        let cap_v_opt = tel.stability.display_cap_v().or_else(|| tel.cap_volts());
        let bus_v_opt = tel.stability.display_bus_v().or_else(|| tel.bus_volts());
        let load_w_opt = tel
            .stability
            .display_load_w()
            .or_else(|| tel.elec_load_watts());
        let regen_w_opt = tel
            .stability
            .display_regen_w()
            .or_else(|| tel.regen_watts());

        let mut col1_val = StackStr::<24>::new();
        match v.elec_state {
            IeloopElectricalState::Regenerating => {
                format_ieloop_regen_power(&mut col1_val, regen_w_opt);
            }
            IeloopElectricalState::CapacitorSupply => match cap_v_opt {
                Some(volts) => {
                    let _ = write!(col1_val, "{volts:.1} V");
                }
                None => {
                    let _ = write!(col1_val, "-- V");
                }
            },
            IeloopElectricalState::Direct12V(_) | IeloopElectricalState::EngineOff => {
                match bus_v_opt {
                    Some(volts) => {
                        let _ = write!(col1_val, "{volts:.1} V");
                    }
                    None => {
                        let _ = write!(col1_val, "-- V");
                    }
                }
            }
        }
        let (col1_lbl, col1_col, col1_lbl_col) = ieloop_col1_style(v.elec_state, text_a);

        let mut col2_val = StackStr::<24>::new();
        match load_w_opt {
            Some(w) => {
                let _ = write!(col2_val, "{w} W");
            }
            None => {
                let _ = write!(col2_val, "-- W");
            }
        }

        let mut col3_val = StackStr::<24>::new();
        let _ = write!(col3_val, "{:.1} Wh", tel.regen_wh_accum);
        let col3_col = if tel.regen_wh_accum > 0.05 {
            rgba(RGB_ICE_LIGHT, text_a)
        } else {
            rgba(RGB_SLATE_LIGHT, 0.78 * text_a)
        };

        let cols = [
            (
                148.0f32,
                col1_val.as_str(),
                col1_lbl,
                col1_col,
                col1_lbl_col,
            ),
            (
                400.0,
                col2_val.as_str(),
                "Car Load",
                rgba(RGB_WHITE, text_a),
                rgba(RGB_SLATE_TEXT, 0.84 * text_a),
            ),
            (
                652.0,
                col3_val.as_str(),
                "Drive Regen",
                col3_col,
                rgba(RGB_SLATE_TEXT, 0.84 * text_a),
            ),
        ];
        for (cx, val, lbl, v_col, l_col) in cols {
            self.text.push_text(
                val,
                cx,
                402.0,
                FontWeight::Semibold,
                40.0,
                TextAlign::Center,
                v_col,
            );
            self.text.push_text(
                lbl,
                cx,
                442.0,
                FontWeight::Regular,
                22.0,
                TextAlign::Center,
                l_col,
            );
        }
    }
}

/// Format live i-ELOOP regenerative braking power cleanly in kW once `>= 100 W`
/// (`+0.2 kW .. +1.3 kW`), falling back to `+{w} W` below `100 W` and `0.0 kW` during wind-down.
pub(crate) fn format_ieloop_regen_power(buf: &mut StackStr<24>, regen_w: Option<u16>) {
    buf.clear();
    match regen_w {
        Some(w) if w >= 100 => {
            let _ = write!(buf, "+{:.1} kW", f32::from(w) * 0.001);
        }
        Some(w) if w > 0 => {
            let _ = write!(buf, "+{w} W");
        }
        Some(_) => {
            let _ = write!(buf, "0.0 kW");
        }
        None => {
            let _ = write!(buf, "--");
        }
    }
}

fn ieloop_col1_style(
    elec_state: IeloopElectricalState,
    text_a: f32,
) -> (&'static str, [f32; 4], [f32; 4]) {
    match elec_state {
        IeloopElectricalState::Regenerating => (
            "Regen Power",
            rgba(RGB_SKY_BRIGHT, text_a),
            rgba(RGB_ICE_LIGHT, 0.88 * text_a),
        ),
        IeloopElectricalState::CapacitorSupply => (
            "Cap Voltage",
            rgba(RGB_EMERALD_BRIGHT, text_a),
            rgba(RGB_MINT_SOFT, 0.88 * text_a),
        ),
        IeloopElectricalState::Direct12V(sub) => match sub {
            Direct12vSub::DcDcStandby => (
                "DC-DC Standby",
                [224.0 / 255.0, 242.0 / 255.0, 254.0 / 255.0, text_a],
                rgba(RGB_ICE_LIGHT, 0.86 * text_a),
            ),
            Direct12vSub::DpfRegen => (
                "DPF Regen",
                rgba(RGB_AMBER_WARM, text_a),
                rgba(RGB_AMBER_WARM, 0.88 * text_a),
            ),
            Direct12vSub::Charging12V => (
                "Charging 12V",
                rgba(RGB_AMBER_WARM, text_a),
                rgba(RGB_AMBER_WARM, 0.88 * text_a),
            ),
            Direct12vSub::HighLoad => (
                "High Load",
                rgba(RGB_AMBER_WARM, text_a),
                rgba(RGB_AMBER_WARM, 0.88 * text_a),
            ),
            Direct12vSub::Normal => (
                "Direct 12V",
                rgba(RGB_SILVER_BRIGHT, text_a),
                rgba(RGB_SLATE_TEXT, 0.86 * text_a),
            ),
        },
        IeloopElectricalState::EngineOff => (
            "Engine Off",
            rgba(RGB_SLATE_LIGHT, text_a),
            rgba(RGB_SLATE_LIGHT, 0.82 * text_a),
        ),
    }
}
