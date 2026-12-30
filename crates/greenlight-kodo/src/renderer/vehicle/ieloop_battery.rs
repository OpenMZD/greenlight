// SPDX-License-Identifier: GPL-3.0-or-later
//! Concept B vertical 12 V battery cell node, live SOC fill, 65% threshold notches, and L0 resistor geometry.

use core::fmt::Write;

use super::ieloop::IeloopVisual;
use super::{
    RGB_AMBER_WARM, RGB_ICE_FROST, RGB_MINT_SOFT, RGB_SILVER_COOL, RGB_SKY_CYAN, RGB_SLATE_DIM,
    RGB_SLATE_TEXT, VehicleStyle,
};
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::KodoRenderer;
use crate::renderer::geometry::StackStr;
use crate::state::{
    BATT_SOC_CHARGING_12V_MAX_X10, Direct12vSub, IeloopElectricalState, KodoFrameState,
};
use crate::tokens::{RGB_WHITE, rgba};

/// Outer geometry for the Concept B vertical 12 V battery cell centered at `(495.0, 234.0)`.
pub(crate) const BATT_CX: f32 = 495.0;
pub(crate) const BATT_X0: f32 = 461.0;
pub(crate) const BATT_Y0: f32 = 208.0;
pub(crate) const BATT_X1: f32 = 529.0;
pub(crate) const BATT_Y1: f32 = 260.0;
pub(super) const BATT_RAD: f32 = 5.0;

/// Inner liquid-SOC inset bounds (`64 x 48 px`) inside the 12 V battery cell.
pub(crate) const BATT_IX0: f32 = 463.0;
pub(crate) const BATT_IX1: f32 = 527.0;
pub(crate) const BATT_IY0: f32 = 210.0;
pub(crate) const BATT_IY1: f32 = 258.0;
pub(crate) const BATT_INNER_H: f32 = BATT_IY1 - BATT_IY0;
/// Y coordinate of the 65% i-ELOOP unlock threshold side ticks (`258.0 - 48.0 * 0.65 = 226.8`).
pub(crate) const BATT_Y65: f32 = BATT_IY1 - BATT_INNER_H * 0.65;

/// L0 IEEE/ANSI zig-zag electric load resistor polyline offsets relative to `(598.0, 234.0)`.
pub(crate) const IELOOP_RESISTOR_PTS: [(f32, f32); 10] = [
    (-14.5, 0.0),
    (-10.2, 0.0),
    (-8.2, -6.0),
    (-4.9, 6.0),
    (-1.6, -6.0),
    (1.7, 6.0),
    (5.0, -6.0),
    (8.3, 6.0),
    (10.2, 0.0),
    (14.5, 0.0),
];

/// Compute the top Y coordinate for the bottom-up 12 V SOC liquid fill (`None` when empty/non-finite).
#[inline]
pub(crate) fn ieloop_batt_fill_top_y(soc_frac: f32) -> Option<f32> {
    if !soc_frac.is_finite() {
        return None;
    }
    let clamped = soc_frac.clamp(0.0, 1.0);
    if clamped <= 0.02 {
        return None;
    }
    Some(BATT_IY1 - BATT_INNER_H * clamped)
}

/// True strictly when `Charging12V` bypass is active and validated live SOC is at or below `65.0%`.
#[inline]
pub(crate) const fn ieloop_show_65pct_ticks(
    elec_state: IeloopElectricalState,
    soc_x10: Option<u16>,
) -> bool {
    matches!(
        elec_state,
        IeloopElectricalState::Direct12V(Direct12vSub::Charging12V)
    ) && matches!(soc_x10, Some(v) if v <= BATT_SOC_CHARGING_12V_MAX_X10)
}

/// True strictly when the overhead `ALT -> 12V` bypass arch should render active
/// (either `Direct12V` bypass or Stage 1 closed-bypass `Regenerating` with `dir_rly == 1`).
#[inline]
pub(crate) const fn ieloop_bypass_arch_active(
    elec_state: IeloopElectricalState,
    bypass_regen: bool,
) -> bool {
    matches!(elec_state, IeloopElectricalState::Direct12V(_))
        || (matches!(elec_state, IeloopElectricalState::Regenerating) && bypass_regen)
}

/// Semantic accent RGB for the Concept B 12 V battery cell across all electrical modes.
#[inline]
pub(crate) const fn ieloop_batt_accent_rgb(
    elec_state: IeloopElectricalState,
    bypass_regen: bool,
) -> [f32; 3] {
    match elec_state {
        IeloopElectricalState::Direct12V(Direct12vSub::Charging12V) => RGB_AMBER_WARM,
        IeloopElectricalState::Direct12V(Direct12vSub::DcDcStandby) => RGB_ICE_FROST,
        IeloopElectricalState::Direct12V(
            Direct12vSub::HighLoad | Direct12vSub::DpfRegen | Direct12vSub::Normal,
        ) => RGB_SILVER_COOL,
        IeloopElectricalState::Regenerating if bypass_regen => RGB_SKY_CYAN,
        IeloopElectricalState::Regenerating | IeloopElectricalState::CapacitorSupply => {
            RGB_MINT_SOFT
        }
        IeloopElectricalState::EngineOff => RGB_SLATE_DIM,
    }
}

/// Format calm integer 12 V SOC (`"62%"`) or clean `"--"` fallback (zero em-dashes, zero fake `0%`).
#[inline]
pub(crate) fn format_ieloop_batt_soc(buf: &mut StackStr<128>, soc_pct: Option<u8>) {
    buf.clear();
    if let Some(pct) = soc_pct {
        let _ = write!(buf, "{}%", pct.min(100));
    } else {
        let _ = write!(buf, "--");
    }
}

impl KodoRenderer {
    pub(super) fn draw_ieloop_batt_node(
        &mut self,
        f: &KodoFrameState,
        v: &IeloopVisual,
        style: VehicleStyle,
    ) {
        let tel = &f.vehicle.tel;
        let vis = style.vis;
        let text_a = style.text_a;
        let is_charging_12v = v.is_charging_12v_only();
        let is_bypass_regen = v.is_bypass_regen();
        let is_engine_off = v.is_engine_off();
        let batt_rgb = ieloop_batt_accent_rgb(v.elec_state, is_bypass_regen);

        // Twin top terminal lugs drawn before body backing and border stroke.
        let lug_a = if is_charging_12v || is_bypass_regen {
            0.94
        } else if is_engine_off {
            0.36
        } else {
            0.72
        };
        let lug_col = rgba(batt_rgb, lug_a * vis);
        self.ribbons.push_rounded_rect_fill(
            BATT_CX - 23.0,
            203.0,
            BATT_CX - 11.0,
            208.5,
            1.5,
            lug_col,
        );
        self.ribbons.push_rounded_rect_fill(
            BATT_CX + 11.0,
            203.0,
            BATT_CX + 23.0,
            208.5,
            1.5,
            lug_col,
        );

        // Opaque obsidian backing fill calibrated per electrical mode so 3D geometry never bleeds behind text.
        let batt_bg = if is_bypass_regen {
            [10.0 / 255.0, 32.0 / 255.0, 52.0 / 255.0, vis]
        } else if is_charging_12v {
            [42.0 / 255.0, 31.0 / 255.0, 13.0 / 255.0, vis]
        } else if v.is_direct() {
            [18.0 / 255.0, 25.0 / 255.0, 36.0 / 255.0, vis]
        } else if is_engine_off {
            [6.0 / 255.0, 9.0 / 255.0, 14.0 / 255.0, vis]
        } else {
            [8.0 / 255.0, 18.0 / 255.0, 22.0 / 255.0, vis]
        };
        self.ribbons
            .push_rounded_rect_fill(BATT_X0, BATT_Y0, BATT_X1, BATT_Y1, BATT_RAD, batt_bg);

        // Live 12 V SOC (DisplayStabilityFilter absorbs 0.1% sensor jitter).
        let soc_x10_opt = tel.batt_soc_pct_x10();
        let soc_pct_opt = soc_x10_opt.map(|raw| {
            tel.stability
                .display_batt_soc_pct()
                .unwrap_or_else(|| (raw.saturating_add(5) / 10).min(100) as u8)
        });
        let soc_frac_opt = soc_x10_opt.map(|raw| {
            tel.stability
                .display_batt_soc_frac()
                .unwrap_or_else(|| (f32::from(raw) * 0.001).clamp(0.0, 1.0))
        });

        // Bottom-up internal liquid SOC fill (omitted cleanly when live SOC is None).
        if let Some(soc_frac) = soc_frac_opt
            && let Some(fill_y0) = ieloop_batt_fill_top_y(soc_frac)
        {
            let fill_a = if is_charging_12v || is_bypass_regen {
                0.24
            } else if is_engine_off {
                0.10
            } else {
                0.15
            };
            self.ribbons.push_rounded_rect_fill(
                BATT_IX0,
                fill_y0,
                BATT_IX1,
                BATT_IY1,
                3.0,
                rgba(batt_rgb, fill_a * vis),
            );
        }

        // Subtle 65% i-ELOOP unlock threshold side notches (strictly Charging12V && soc <= 65.0%).
        if ieloop_show_65pct_ticks(v.elec_state, soc_x10_opt) {
            let tick_col = rgba(RGB_WHITE, 0.78 * vis);
            self.ribbons.push_segment(
                (BATT_IX0, BATT_Y65),
                (BATT_IX0 + 7.5, BATT_Y65),
                1.6,
                tick_col,
                false,
            );
            self.ribbons.push_segment(
                (BATT_IX1 - 7.5, BATT_Y65),
                (BATT_IX1, BATT_Y65),
                1.6,
                tick_col,
                false,
            );
        }

        // Crisp outer cell border stroke.
        let (stroke_w, stroke_a) = if is_charging_12v || is_bypass_regen {
            (2.2, 0.95)
        } else if is_engine_off {
            (1.5, 0.40)
        } else {
            (2.0, 0.78)
        };
        self.ribbons.push_rounded_rect_stroke(
            (BATT_X0, BATT_Y0),
            (BATT_X1, BATT_Y1),
            BATT_RAD,
            stroke_w,
            rgba(batt_rgb, stroke_a * vis),
        );

        // Two-line centered typography: "12V" eyebrow + calm integer SOC (or "--" fallback).
        let eyebrow_a = if is_engine_off {
            0.55
        } else if soc_pct_opt.is_some() {
            0.90
        } else {
            0.78
        };
        self.text.push_text(
            "12V",
            BATT_CX,
            220.5,
            FontWeight::Semibold,
            13.5,
            TextAlign::Center,
            rgba(batt_rgb, eyebrow_a * text_a),
        );

        format_ieloop_batt_soc(&mut self.str_buf, soc_pct_opt);
        let val_col = if soc_pct_opt.is_none() {
            rgba(RGB_SLATE_TEXT, 0.68 * text_a)
        } else if is_engine_off {
            rgba(RGB_SLATE_TEXT, 0.72 * text_a)
        } else {
            rgba(RGB_WHITE, text_a)
        };
        self.text.push_text(
            self.str_buf.as_str(),
            BATT_CX,
            243.0,
            FontWeight::Semibold,
            22.0,
            TextAlign::Center,
            val_col,
        );
    }
}
