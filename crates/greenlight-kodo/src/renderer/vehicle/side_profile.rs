//! Side-profile 2014–2016 BM Mazda3 hatchback wireframe and 10-spoke alloy wheels.

use std::f32::consts::TAU;

use super::{RGB_ICE_LIGHT, RGB_SKY_CYAN};
use crate::renderer::geometry::{ArcGeom, Pt, RibbonBatcher};
use crate::tokens::{RGB_WHITE, rgba};

/// Exact 2014–2016 BM Mazda3 5-Door Hatchback CAD wireframe coordinates (`1.13×`).
pub(super) const CAR_FX: f32 = -175.1;
pub(super) const CAR_RX: f32 = 191.5;
pub(super) const CAR_R_TIRE: f32 = 43.63;
pub(super) const CAR_R_RIM: f32 = 33.26;
const CAR_R_ARCH: f32 = 50.10;
pub(super) const CAR_CX: f32 = 400.0;
pub(super) const CAR_SCALE: f32 = 1.13;

/// 18" 10-spoke Mazda3 alloy wheel rendering parameters.
pub(super) struct WheelStyle {
    pub(super) center: Pt,
    pub(super) tire_r: f32,
    pub(super) rim_r: f32,
    pub(super) angle: f32,
    pub(super) motion_blur: f32,
    pub(super) glow: f32,
}

/// Draw the intact 2014–2016 BM Mazda3 5-Door Hatchback CAD wireframe.
pub(super) fn push_mazda3_wireframe(
    r: &mut RibbonBatcher,
    cx: f32,
    cy: f32,
    scale: f32,
    body_alpha: f32,
) {
    push_mazda3_outer_silhouette(r, cx, cy, scale, body_alpha);
    push_mazda3_sill_and_arches(r, cx, cy, scale, body_alpha);
    push_mazda3_glass_and_lamps(r, cx, cy, scale, body_alpha);
}

fn push_mazda3_outer_silhouette(
    r: &mut RibbonBatcher,
    cx: f32,
    cy: f32,
    scale: f32,
    body_alpha: f32,
) {
    let tx = |x: f32| cx + x * scale;
    let ty = |y: f32| cy + y * scale;
    let col_body = [
        220.0 / 255.0,
        234.0 / 255.0,
        250.0 / 255.0,
        body_alpha.min(1.0),
    ];

    // 1. Continuous outer silhouette
    r.begin_path(tx(-221.8), ty(17.9), col_body);
    r.path_cubic_to(
        (tx(-247.4), ty(19.2)),
        (tx(-274.1), ty(19.2)),
        (tx(-288.5), ty(17.6)),
        5,
        col_body,
    );
    r.path_cubic_to(
        (tx(-297.1), ty(14.9)),
        (tx(-297.9), ty(2.6)),
        (tx(-298.4), ty(-10.8)),
        5,
        col_body,
    );
    r.path_cubic_to(
        (tx(-299.2), ty(-19.0)),
        (tx(-300.0), ty(-26.2)),
        (tx(-299.8), ty(-32.3)),
        4,
        col_body,
    );
    r.path_cubic_to(
        (tx(-300.4), ty(-38.5)),
        (tx(-300.0), ty(-45.7)),
        (tx(-296.3), ty(-48.8)),
        4,
        col_body,
    );
    r.path_cubic_to(
        (tx(-281.3), ty(-60.1)),
        (tx(-256.7), ty(-68.7)),
        (tx(-229.0), ty(-74.0)),
        5,
        col_body,
    );
    r.path_cubic_to(
        (tx(-193.0), ty(-81.0)),
        (tx(-154.0), ty(-86.8)),
        (tx(-117.0), ty(-90.5)),
        5,
        col_body,
    );
    r.path_cubic_to(
        (tx(-80.1), ty(-110.4)),
        (tx(-39.0), ty(-131.5)),
        (tx(-1.0), ty(-141.8)),
        6,
        col_body,
    );
    r.path_cubic_to(
        (tx(22.6), ty(-147.9)),
        (tx(47.2), ty(-149.4)),
        (tx(70.8), ty(-149.2)),
        5,
        col_body,
    );
    r.path_cubic_to(
        (tx(116.0), ty(-148.8)),
        (tx(165.3), ty(-144.7)),
        (tx(201.2), ty(-137.7)),
        5,
        col_body,
    );
    r.path_line_to(tx(236.8), ty(-138.9), col_body);
    r.path_line_to(tx(230.0), ty(-130.9), col_body);
    r.path_cubic_to(
        (tx(246.4), ty(-120.6)),
        (tx(263.9), ty(-109.8)),
        (tx(277.2), ty(-100.7)),
        5,
        col_body,
    );
    r.path_cubic_to(
        (tx(288.5), ty(-96.0)),
        (tx(295.7), ty(-89.2)),
        (tx(295.7), ty(-80.6)),
        4,
        col_body,
    );
    r.path_cubic_to(
        (tx(295.5), ty(-73.4)),
        (tx(293.0), ty(-67.9)),
        (tx(290.6), ty(-63.1)),
        4,
        col_body,
    );
    r.path_cubic_to(
        (tx(297.5), ty(-51.8)),
        (tx(300.8), ty(-38.5)),
        (tx(300.0), ty(-25.2)),
        5,
        col_body,
    );
    r.path_cubic_to(
        (tx(299.8), ty(-13.9)),
        (tx(298.8), ty(-4.2)),
        (tx(295.7), ty(1.5)),
        4,
        col_body,
    );
    r.path_cubic_to(
        (tx(283.4), ty(9.3)),
        (tx(261.8), ty(12.2)),
        (tx(239.9), ty(12.9)),
        5,
        col_body,
    );
    r.stroke_path(2.0, false, true);
}

fn push_mazda3_sill_and_arches(
    r: &mut RibbonBatcher,
    cx: f32,
    cy: f32,
    scale: f32,
    body_alpha: f32,
) {
    let tx = |x: f32| cx + x * scale;
    let ty = |y: f32| cy + y * scale;
    let col_body = [
        220.0 / 255.0,
        234.0 / 255.0,
        250.0 / 255.0,
        body_alpha.min(1.0),
    ];

    // 2. Rocker sill & front/rear wheel arches
    r.push_segment(
        (tx(-128.3), ty(18.0)),
        (tx(144.6), ty(17.6)),
        2.0,
        col_body,
        true,
    );
    let f_a0 = 17.9_f32.atan2(-221.8 - CAR_FX);
    let f_a1 = 18.0_f32.atan2(-128.3 - CAR_FX) + TAU;
    r.push_arc_stroke(
        ArcGeom {
            center: (tx(CAR_FX), ty(0.0)),
            radius: CAR_R_ARCH * scale,
            start_ang: f_a0,
            end_ang: f_a1,
        },
        2.0,
        col_body,
        18,
        true,
    );
    let r_a0 = 17.6_f32.atan2(144.6 - CAR_RX);
    let r_a1 = 12.9_f32.atan2(239.9 - CAR_RX) + TAU;
    r.push_arc_stroke(
        ArcGeom {
            center: (tx(CAR_RX), ty(0.0)),
            radius: CAR_R_ARCH * scale,
            start_ang: r_a0,
            end_ang: r_a1,
        },
        2.0,
        col_body,
        18,
        true,
    );
}

fn push_mazda3_glass_and_lamps(
    r: &mut RibbonBatcher,
    cx: f32,
    cy: f32,
    scale: f32,
    body_alpha: f32,
) {
    let tx = |x: f32| cx + x * scale;
    let ty = |y: f32| cy + y * scale;
    let col_glass = [
        204.0 / 255.0,
        222.0 / 255.0,
        244.0 / 255.0,
        (body_alpha * 0.60).min(1.0),
    ];
    let col_b_pillar = [
        196.0 / 255.0,
        214.0 / 255.0,
        236.0 / 255.0,
        (body_alpha * 0.34).min(1.0),
    ];
    let col_lamps = [
        224.0 / 255.0,
        240.0 / 255.0,
        1.0,
        (body_alpha * 0.78).min(1.0),
    ];

    // 3. Daylight opening glass + B-pillar
    r.begin_path(tx(-95.5), ty(-84.3), col_glass);
    r.path_cubic_to(
        (tx(-55.4), ty(-112.4)),
        (tx(-6.2), ty(-136.0)),
        (tx(48.3), ty(-138.5)),
        6,
        col_glass,
    );
    r.path_cubic_to(
        (tx(107.8), ty(-140.6)),
        (tx(159.1), ty(-130.3)),
        (tx(183.8), ty(-115.9)),
        6,
        col_glass,
    );
    r.path_cubic_to(
        (tx(178.6), ty(-108.3)),
        (tx(167.4), ty(-101.5)),
        (tx(152.0), ty(-98.0)),
        4,
        col_glass,
    );
    r.path_cubic_to(
        (tx(87.3), ty(-90.5)),
        (tx(-19.5), ty(-85.7)),
        (tx(-95.5), ty(-84.3)),
        6,
        col_glass,
    );
    r.stroke_path(1.4, true, false);
    r.push_segment(
        (tx(56.5), ty(-138.5)),
        (tx(45.2), ty(-89.2)),
        1.3,
        col_b_pillar,
        true,
    );

    // 4. Swept headlamp & rear taillamp
    r.begin_path(tx(-288.5), ty(-41.6), col_lamps);
    r.path_quad_to(
        (tx(-252.6), ty(-60.1)),
        (tx(-212.5), ty(-63.1)),
        5,
        col_lamps,
    );
    r.path_quad_to(
        (tx(-241.3), ty(-46.1)),
        (tx(-273.1), ty(-38.5)),
        5,
        col_lamps,
    );
    r.stroke_path(1.55, false, true);

    r.begin_path(tx(235.1), ty(-89.2), col_lamps);
    r.path_quad_to((tx(265.9), ty(-91.9)), (tx(293.0), ty(-87.2)), 4, col_lamps);
    r.path_quad_to((tx(295.7), ty(-78.1)), (tx(290.6), ty(-69.3)), 4, col_lamps);
    r.path_quad_to((tx(261.8), ty(-74.0)), (tx(235.1), ty(-89.2)), 4, col_lamps);
    r.stroke_path(1.55, false, true);
}

/// Draw one transparent 18" 10-spoke Mazda3 alloy wheel with motion blur & optional regen aura.
pub(super) fn push_mazda3_wheel(
    r: &mut RibbonBatcher,
    style: &WheelStyle,
    vis: f32,
    day_boost: f32,
) {
    push_wheel_tire_and_blur(r, style, vis, day_boost);
    push_wheel_rim_and_spokes(r, style, vis);
}

fn push_wheel_tire_and_blur(r: &mut RibbonBatcher, style: &WheelStyle, vis: f32, day_boost: f32) {
    let (wx, wy) = style.center;
    let tire_r = style.tire_r;
    let rim_r = style.rim_r;
    let motion_blur = style.motion_blur;
    let wheel_glow = style.glow;
    let regen_hi = wheel_glow > 0.15;

    if wheel_glow > 0.05 {
        r.push_radial_glow(
            wx,
            wy,
            tire_r + 22.0,
            0.045,
            [
                RGB_SKY_CYAN[0],
                RGB_SKY_CYAN[1],
                RGB_SKY_CYAN[2],
                (0.42 * wheel_glow * vis * day_boost).min(1.0),
            ],
        );
    }
    let tire_col = if regen_hi {
        [
            125.0 / 255.0,
            211.0 / 255.0,
            252.0 / 255.0,
            (0.90 * vis).min(1.0),
        ]
    } else {
        [
            186.0 / 255.0,
            208.0 / 255.0,
            232.0 / 255.0,
            (0.44 * vis).min(1.0),
        ]
    };
    r.push_arc_stroke(
        ArcGeom {
            center: (wx, wy),
            radius: tire_r,
            start_ang: 0.0,
            end_ang: TAU,
        },
        1.75,
        tire_col,
        24,
        false,
    );

    if motion_blur > 0.05 {
        let mb_col = if regen_hi {
            [
                125.0 / 255.0,
                211.0 / 255.0,
                252.0 / 255.0,
                (0.24 * motion_blur * vis).min(1.0),
            ]
        } else {
            [
                216.0 / 255.0,
                230.0 / 255.0,
                246.0 / 255.0,
                (0.15 * motion_blur * vis).min(1.0),
            ]
        };
        r.push_arc_stroke(
            ArcGeom {
                center: (wx, wy),
                radius: rim_r * 0.72,
                start_ang: 0.0,
                end_ang: TAU,
            },
            7.0,
            mb_col,
            20,
            false,
        );
    }
}

fn push_wheel_rim_and_spokes(r: &mut RibbonBatcher, style: &WheelStyle, vis: f32) {
    let (wx, wy) = style.center;
    let rim_r = style.rim_r;
    let motion_blur = style.motion_blur;
    let regen_hi = style.glow > 0.15;

    let rim_col = if regen_hi {
        rgba(RGB_ICE_LIGHT, (0.94 * vis).min(1.0))
    } else {
        [
            224.0 / 255.0,
            236.0 / 255.0,
            248.0 / 255.0,
            (0.68 * vis).min(1.0),
        ]
    };
    r.push_arc_stroke(
        ArcGeom {
            center: (wx, wy),
            radius: rim_r,
            start_ang: 0.0,
            end_ang: TAU,
        },
        1.85,
        rim_col,
        22,
        false,
    );
    let inner_col = if regen_hi {
        [
            125.0 / 255.0,
            211.0 / 255.0,
            252.0 / 255.0,
            (0.55 * vis).min(1.0),
        ]
    } else {
        [
            148.0 / 255.0,
            163.0 / 255.0,
            184.0 / 255.0,
            (0.26 * vis).min(1.0),
        ]
    };
    r.push_arc_stroke(
        ArcGeom {
            center: (wx, wy),
            radius: rim_r * 0.56,
            start_ang: 0.0,
            end_ang: TAU,
        },
        1.1,
        inner_col,
        18,
        false,
    );

    let spoke_col = if regen_hi {
        [
            224.0 / 255.0,
            242.0 / 255.0,
            254.0 / 255.0,
            (0.92 * vis).min(1.0),
        ]
    } else {
        [
            226.0 / 255.0,
            238.0 / 255.0,
            250.0 / 255.0,
            (0.64 * (1.0 - 0.35 * motion_blur) * vis).min(1.0),
        ]
    };
    for k in 0..10 {
        let a = -style.angle + (k as f32) * (TAU / 10.0);
        let (sa, ca) = a.sin_cos();
        r.push_segment(
            (wx + ca * 6.2, wy + sa * 6.2),
            (wx + ca * (rim_r - 1.0), wy + sa * (rim_r - 1.0)),
            1.45,
            spoke_col,
            true,
        );
    }
    r.push_arc_stroke(
        ArcGeom {
            center: (wx, wy),
            radius: 6.0,
            start_ang: 0.0,
            end_ang: TAU,
        },
        1.4,
        rim_col,
        12,
        false,
    );
    r.push_disc(
        wx,
        wy,
        2.0,
        if regen_hi {
            rgba(RGB_WHITE, vis)
        } else {
            [226.0 / 255.0, 238.0 / 255.0, 250.0 / 255.0, 0.82 * vis]
        },
    );
}
