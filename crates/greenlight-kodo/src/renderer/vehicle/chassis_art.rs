//! Top-down BM Mazda3 chassis Bézier sculpture and dashed rotation arcs.

use std::f32::consts::TAU;

pub(super) use super::life_bar::{MaintLifeBarSpec, push_maint_life_bar};
use super::{MaintPalette, eval_cubic, eval_quad, maint_palette};
use crate::renderer::geometry::{ArcGeom, Pt, RibbonBatcher};
use crate::state::{MaintenanceHealth, MaintenanceServiceEval, MaintenanceServiceId};
use crate::tokens::{RGB_SLATE_LIGHT, rgba};

/// Dashed quadratic Bézier curve geometry for tire-rotation overlays.
struct DashedQuadSpec {
    start: Pt,
    ctrl: Pt,
    end: Pt,
    dash_px: f32,
    gap_px: f32,
    phase_px: f32,
}

/// Top-down BM Mazda3 chassis sculpture placement and focus context.
pub(super) struct ChassisArtSpec<'a> {
    pub(super) center: Pt,
    pub(super) scale: f32,
    pub(super) eval: &'a MaintenanceServiceEval,
    pub(super) warnings_focus: Option<([f32; 3], bool)>,
    pub(super) time_s: f32,
    pub(super) reset_wave: f32,
}

/// Resolved highlight focus and pulse phase shared across chassis sub-layers.
struct ChassisFocusState {
    pal: MaintPalette,
    warn_rgb: [f32; 3],
    pulse: f32,
    focus: ChassisHighlight,
    warn_active: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChassisHighlight {
    Warnings,
    Oil,
    Tires,
    Scheduled,
}

fn push_dashed_quad(r: &mut RibbonBatcher, spec: &DashedQuadSpec, width: f32, col: [f32; 4]) {
    const SAMPLES: usize = 36;
    let (x0, y0) = spec.start;
    let (cx, cy) = spec.ctrl;
    let (x1, y1) = spec.end;
    let period = (spec.dash_px + spec.gap_px).max(1.0);
    let mut accum = spec.phase_px.rem_euclid(period);
    let mut prev = (x0, y0);
    for i in 1..=SAMPLES {
        let t = (i as f32) / (SAMPLES as f32);
        let cur = eval_quad(x0, y0, cx, cy, x1, y1, t);
        let (sdx, sdy) = (cur.0 - prev.0, cur.1 - prev.1);
        let seg_len = (sdx * sdx + sdy * sdy).sqrt().max(0.01);
        let pos = accum.rem_euclid(period);
        if pos < spec.dash_px {
            r.push_segment((prev.0, prev.1), (cur.0, cur.1), width, col, true);
        }
        accum += seg_len;
        prev = cur;
    }
}

/// Draw the top-down BM Mazda3 Hatchback CAD Bézier sculpture on the left half (`x=180, y=274, sc=0.88`).
pub(super) fn push_top_down_mazda_chassis(
    r: &mut RibbonBatcher,
    spec: &ChassisArtSpec<'_>,
    vis: f32,
    day_boost: f32,
) {
    let pal = maint_palette(spec.eval.health);
    let (warn_rgb, warn_active) = spec.warnings_focus.unwrap_or((RGB_SLATE_LIGHT, false));
    let focus = if spec.warnings_focus.is_some() {
        ChassisHighlight::Warnings
    } else {
        match spec.eval.id {
            MaintenanceServiceId::Oil => ChassisHighlight::Oil,
            MaintenanceServiceId::Tires => ChassisHighlight::Tires,
            MaintenanceServiceId::Scheduled => ChassisHighlight::Scheduled,
        }
    };
    let fast_pulse = (focus != ChassisHighlight::Warnings
        && spec.eval.health == MaintenanceHealth::Overdue)
        || (focus == ChassisHighlight::Warnings && warn_active);
    let pulse = if fast_pulse {
        0.5 + 0.5 * (spec.time_s * 4.5).sin()
    } else {
        0.5 + 0.5 * (spec.time_s * 2.2).sin()
    };
    let state = ChassisFocusState {
        pal,
        warn_rgb,
        pulse,
        focus,
        warn_active,
    };

    push_chassis_ambient_glow(r, spec, &state, vis, day_boost);
    push_chassis_body_and_glass(r, spec, &state, vis);
    push_chassis_service_overlays(r, spec, &state, vis);
}

fn push_chassis_ambient_glow(
    r: &mut RibbonBatcher,
    spec: &ChassisArtSpec<'_>,
    st: &ChassisFocusState,
    vis: f32,
    day_boost: f32,
) {
    let (cx, cy) = spec.center;
    let sc = spec.scale;
    let tx = |x: f32| cx + x * sc;
    let ty = |y: f32| cy + y * sc;

    match st.focus {
        ChassisHighlight::Warnings => {
            let base_a = if st.warn_active {
                0.20 + st.pulse * 0.05
            } else {
                0.10
            };
            let a = (base_a * vis * day_boost).min(1.0);
            r.push_radial_glow(tx(0.0), ty(-46.0), 106.0 * sc, 0.024, rgba(st.warn_rgb, a));
            r.push_radial_glow(tx(0.0), ty(46.0), 106.0 * sc, 0.024, rgba(st.warn_rgb, a));
        }
        ChassisHighlight::Oil => {
            let a = if spec.eval.health == MaintenanceHealth::Overdue {
                0.34
            } else {
                0.25
            } + st.pulse * 0.12;
            r.push_radial_glow(
                tx(0.0),
                ty(-104.0),
                108.0 * sc,
                0.024,
                rgba(st.pal.main, (a * vis * day_boost).min(1.0)),
            );
        }
        ChassisHighlight::Tires => {
            for &(wx, wy) in &[(-64.0, -92.0), (64.0, -92.0), (-64.0, 92.0), (64.0, 92.0)] {
                r.push_radial_glow(
                    tx(wx),
                    ty(wy),
                    52.0 * sc,
                    0.045,
                    rgba(
                        st.pal.main,
                        ((0.32 + st.pulse * 0.08) * vis * day_boost).min(1.0),
                    ),
                );
            }
        }
        ChassisHighlight::Scheduled => {
            let scan_y = -100.0 + (spec.time_s * 72.0).rem_euclid(210.0);
            r.push_radial_glow(
                tx(0.0),
                ty(scan_y),
                108.0 * sc,
                0.025,
                rgba(st.pal.main, (0.24 * vis * day_boost).min(1.0)),
            );
        }
    }

    if spec.reset_wave > 0.01 {
        let wy = -150.0 + (1.0 - spec.reset_wave) * 300.0;
        r.push_radial_glow(
            tx(0.0),
            ty(wy),
            118.0 * sc,
            0.022,
            [
                134.0 / 255.0,
                239.0 / 255.0,
                172.0 / 255.0,
                (0.48 * spec.reset_wave * vis * day_boost).min(1.0),
            ],
        );
    }
}

fn push_chassis_body_and_glass(
    r: &mut RibbonBatcher,
    spec: &ChassisArtSpec<'_>,
    st: &ChassisFocusState,
    vis: f32,
) {
    let (cx, cy) = spec.center;
    let sc = spec.scale;
    let tx = |x: f32| cx + x * sc;
    let ty = |y: f32| cy + y * sc;
    let sched_focus = st.focus == ChassisHighlight::Scheduled;
    let warn_focus = st.focus == ChassisHighlight::Warnings;

    // 2. Dark obsidian filled body silhouette (symmetric horizontal quads from 4 right-side cubics)
    type CubicSeg = ((f32, f32), (f32, f32), (f32, f32), (f32, f32));
    let body_fill = [6.0 / 255.0, 10.0 / 255.0, 16.0 / 255.0, 0.80 * vis];
    let right_segs: [CubicSeg; 4] = [
        (
            (0.0, -162.0),
            (36.0, -162.0),
            (56.0, -148.0),
            (60.0, -118.0),
        ),
        ((60.0, -118.0), (64.0, -84.0), (62.0, -52.0), (58.0, -16.0)),
        ((58.0, -16.0), (56.0, 26.0), (63.0, 72.0), (61.0, 114.0)),
        ((61.0, 114.0), (58.0, 144.0), (38.0, 158.0), (0.0, 158.0)),
    ];
    let mut prev_pt = (0.0f32, -162.0f32);
    for &(p0, c1, c2, p3) in &right_segs {
        for s in 1..=7 {
            let u = s as f32 / 7.0;
            let cur_x = eval_cubic(p0.0, c1.0, c2.0, p3.0, u);
            let cur_y = eval_cubic(p0.1, c1.1, c2.1, p3.1, u);
            r.push_trapezoid_grad(
                (tx(-prev_pt.0), ty(prev_pt.1)),
                (tx(prev_pt.0), ty(prev_pt.1)),
                (tx(-cur_x), ty(cur_y)),
                (tx(cur_x), ty(cur_y)),
                body_fill,
                body_fill,
            );
            prev_pt = (cur_x, cur_y);
        }
    }

    // 3. Body outline stroke
    let body_stroke = if sched_focus {
        rgba(st.pal.main, ((0.78 + 0.16 * st.pulse) * vis).min(1.0))
    } else if warn_focus && st.warn_active {
        rgba(st.warn_rgb, ((0.68 + 0.14 * st.pulse) * vis).min(1.0))
    } else {
        [204.0 / 255.0, 222.0 / 255.0, 242.0 / 255.0, 0.48 * vis]
    };
    r.begin_path(tx(0.0), ty(-162.0), body_stroke);
    r.path_cubic_to(
        (tx(36.0), ty(-162.0)),
        (tx(56.0), ty(-148.0)),
        (tx(60.0), ty(-118.0)),
        6,
        body_stroke,
    );
    r.path_cubic_to(
        (tx(64.0), ty(-84.0)),
        (tx(62.0), ty(-52.0)),
        (tx(58.0), ty(-16.0)),
        6,
        body_stroke,
    );
    r.path_cubic_to(
        (tx(56.0), ty(26.0)),
        (tx(63.0), ty(72.0)),
        (tx(61.0), ty(114.0)),
        6,
        body_stroke,
    );
    r.path_cubic_to(
        (tx(58.0), ty(144.0)),
        (tx(38.0), ty(158.0)),
        (tx(0.0), ty(158.0)),
        6,
        body_stroke,
    );
    r.path_cubic_to(
        (tx(-38.0), ty(158.0)),
        (tx(-58.0), ty(144.0)),
        (tx(-61.0), ty(114.0)),
        6,
        body_stroke,
    );
    r.path_cubic_to(
        (tx(-63.0), ty(72.0)),
        (tx(-56.0), ty(26.0)),
        (tx(-58.0), ty(-16.0)),
        6,
        body_stroke,
    );
    r.path_cubic_to(
        (tx(-62.0), ty(-52.0)),
        (tx(-64.0), ty(-84.0)),
        (tx(-60.0), ty(-118.0)),
        6,
        body_stroke,
    );
    r.path_cubic_to(
        (tx(-56.0), ty(-148.0)),
        (tx(-36.0), ty(-162.0)),
        (tx(0.0), ty(-162.0)),
        6,
        body_stroke,
    );
    r.stroke_path(
        if sched_focus || (warn_focus && st.warn_active) {
            2.2
        } else {
            1.6
        },
        true,
        false,
    );

    // 4. Side mirrors
    let mirror_col = [200.0 / 255.0, 216.0 / 255.0, 236.0 / 255.0, 0.34 * vis];
    for side in [1.0f32, -1.0] {
        r.begin_path(tx(side * 58.0), ty(-52.0), mirror_col);
        r.path_quad_to(
            (tx(side * 74.0), ty(-48.0)),
            (tx(side * 72.0), ty(-37.0)),
            4,
            mirror_col,
        );
        r.path_line_to(tx(side * 58.0), ty(-40.0), mirror_col);
        r.stroke_path(1.3, false, true);
    }

    // 5. Windshield, roofline & rear hatch glass
    let glass_col = [186.0 / 255.0, 206.0 / 255.0, 230.0 / 255.0, 0.32 * vis];
    r.begin_path(tx(-45.0), ty(-56.0), glass_col);
    r.path_quad_to((tx(0.0), ty(-72.0)), (tx(45.0), ty(-56.0)), 8, glass_col);
    r.path_line_to(tx(39.0), ty(-18.0), glass_col);
    r.path_quad_to((tx(0.0), ty(-24.0)), (tx(-39.0), ty(-18.0)), 8, glass_col);
    r.stroke_path(1.3, true, false);

    r.begin_path(tx(-39.0), ty(-18.0), glass_col);
    r.path_cubic_to(
        (tx(-41.0), ty(24.0)),
        (tx(-40.0), ty(68.0)),
        (tx(-35.0), ty(98.0)),
        6,
        glass_col,
    );
    r.path_quad_to((tx(0.0), ty(108.0)), (tx(35.0), ty(98.0)), 6, glass_col);
    r.path_cubic_to(
        (tx(40.0), ty(68.0)),
        (tx(41.0), ty(24.0)),
        (tx(39.0), ty(-18.0)),
        6,
        glass_col,
    );
    r.stroke_path(1.3, false, false);

    r.begin_path(tx(-36.0), ty(120.0), glass_col);
    r.path_quad_to((tx(0.0), ty(130.0)), (tx(36.0), ty(120.0)), 6, glass_col);
    r.stroke_path(1.3, false, true);
}

fn push_chassis_service_overlays(
    r: &mut RibbonBatcher,
    spec: &ChassisArtSpec<'_>,
    st: &ChassisFocusState,
    vis: f32,
) {
    let (cx, cy) = spec.center;
    let sc = spec.scale;
    let tx = |x: f32| cx + x * sc;
    let ty = |y: f32| cy + y * sc;
    let oil_focus = st.focus == ChassisHighlight::Oil;
    let tire_focus = st.focus == ChassisHighlight::Tires;

    // 6. Kodo hood creases
    let crease_col = if oil_focus {
        rgba(st.pal.main, ((0.68 + 0.24 * st.pulse) * vis).min(1.0))
    } else {
        [186.0 / 255.0, 206.0 / 255.0, 230.0 / 255.0, 0.20 * vis]
    };
    for side in [1.0f32, -1.0] {
        r.begin_path(tx(side * 34.0), ty(-148.0), crease_col);
        r.path_quad_to(
            (tx(side * 38.0), ty(-104.0)),
            (tx(side * 42.0), ty(-62.0)),
            6,
            crease_col,
        );
        r.stroke_path(if oil_focus { 1.7 } else { 1.1 }, false, true);
    }

    // 7. Open-end wrench and offset oil droplet for Oil Change service focus
    if oil_focus {
        push_oil_service_emblem(r, spec, st, vis);
    }

    // 8. 4 Wheels + animated dashed curved rotation arcs on Tire Rotation focus
    for &(wx, wy) in &[(-64.0, -92.0), (64.0, -92.0), (-64.0, 92.0), (64.0, 92.0)] {
        let w_fill = if tire_focus {
            rgba(st.pal.main, 0.30 * vis)
        } else {
            [148.0 / 255.0, 163.0 / 255.0, 184.0 / 255.0, 0.12 * vis]
        };
        let w_stroke = if tire_focus {
            rgba(st.pal.main, vis)
        } else {
            [186.0 / 255.0, 206.0 / 255.0, 230.0 / 255.0, 0.34 * vis]
        };
        r.push_rounded_rect_fill(
            tx(wx - 6.5),
            ty(wy - 20.0),
            tx(wx + 6.5),
            ty(wy + 20.0),
            4.5 * sc,
            w_fill,
        );
        r.push_rounded_rect_stroke(
            (tx(wx - 6.5), ty(wy - 20.0)),
            (tx(wx + 6.5), ty(wy + 20.0)),
            4.5 * sc,
            if tire_focus { 2.2 } else { 1.4 },
            w_stroke,
        );
    }
    if tire_focus && spec.eval.enabled {
        let arc_col = rgba(st.pal.main, (0.94 * vis).min(1.0));
        let phase = -spec.time_s * 20.0;
        push_dashed_quad(
            r,
            &DashedQuadSpec {
                start: (tx(-48.0), ty(-68.0)),
                ctrl: (tx(-30.0), ty(0.0)),
                end: (tx(-48.0), ty(68.0)),
                dash_px: 5.0 * sc,
                gap_px: 5.0 * sc,
                phase_px: phase,
            },
            1.9,
            arc_col,
        );
        push_dashed_quad(
            r,
            &DashedQuadSpec {
                start: (tx(48.0), ty(68.0)),
                ctrl: (tx(30.0), ty(0.0)),
                end: (tx(48.0), ty(-68.0)),
                dash_px: 5.0 * sc,
                gap_px: 5.0 * sc,
                phase_px: phase,
            },
            1.9,
            arc_col,
        );
        // Arrowheads
        let tip_col = rgba(st.pal.tip, vis);
        r.push_convex_poly(
            &[
                (tx(-48.0), ty(74.0)),
                (tx(-53.0), ty(64.0)),
                (tx(-42.0), ty(66.0)),
            ],
            tip_col,
        );
        r.push_convex_poly(
            &[
                (tx(48.0), ty(-74.0)),
                (tx(53.0), ty(-64.0)),
                (tx(42.0), ty(-66.0)),
            ],
            tip_col,
        );
    }
}

/// Open-end wrench and offset droplet inside the engine bay to distinguish Oil Change service
/// from a low oil pressure warning.
fn push_oil_service_emblem(
    r: &mut RibbonBatcher,
    spec: &ChassisArtSpec<'_>,
    st: &ChassisFocusState,
    vis: f32,
) {
    let (cx, cy) = spec.center;
    let sc = spec.scale;
    let tx = |x: f32| cx + x * sc;
    let ty = |y: f32| cy + y * sc;
    let y = |v: f32| ty(v - 105.0);
    let eng_a = ((0.85 + 0.15 * st.pulse) * vis).min(1.0);
    let edge = rgba(st.pal.main, eng_a);
    let light = rgba(st.pal.tip, eng_a);

    let wrench = [
        (11.9_f32, -16.3_f32),
        (6.4, -10.8),
        (7.7, -5.7),
        (12.8, -4.4),
        (18.3, -9.9),
    ];
    r.begin_path(tx(18.3), y(-9.9), edge);
    r.path_cubic_to(
        (tx(21.3), y(-1.5)),
        (tx(14.1), y(5.2)),
        (tx(6.7), y(3.2)),
        12,
        edge,
    );
    r.path_line_to(tx(-9.5), y(19.4), edge);
    r.path_cubic_to(
        (tx(-14.1), y(24.0)),
        (tx(-21.0), y(17.1)),
        (tx(-16.4), y(12.5)),
        10,
        edge,
    );
    r.path_line_to(tx(-0.2), y(-3.7), edge);
    r.path_cubic_to(
        (tx(-2.1), y(-11.1)),
        (tx(3.8), y(-18.1)),
        (tx(11.9), y(-16.3)),
        12,
        edge,
    );
    r.stroke_path(2.6, false, true);
    for p in wrench.windows(2) {
        r.push_segment(
            (tx(p[0].0), y(p[0].1)),
            (tx(p[1].0), y(p[1].1)),
            2.6,
            edge,
            true,
        );
    }
    r.push_disc(tx(-12.9), y(16.0), 1.25, light);

    let dx = |v: f32| tx(-12.3 + v);
    r.begin_path(dx(0.0), y(-22.0), light);
    r.path_cubic_to(
        (dx(1.8), y(-18.0)),
        (dx(6.7), y(-13.1)),
        (dx(6.7), y(-9.6)),
        8,
        light,
    );
    r.path_cubic_to(
        (dx(6.7), y(-0.6)),
        (dx(-6.7), y(-0.6)),
        (dx(-6.7), y(-9.6)),
        14,
        light,
    );
    r.path_cubic_to(
        (dx(-6.7), y(-13.1)),
        (dx(-1.8), y(-18.0)),
        (dx(0.0), y(-22.0)),
        8,
        light,
    );
    r.stroke_path(2.35, false, true);

    let rr = 34.0 + (spec.time_s * 20.0).rem_euclid(28.0);
    let ra = (1.0 - (rr - 34.0) / 28.0).max(0.0) * 0.42 * vis;
    if ra > 0.01 {
        r.push_arc_stroke(
            ArcGeom {
                center: (tx(0.0), ty(-105.0)),
                radius: rr * sc,
                start_ang: 0.0,
                end_ang: TAU,
            },
            1.4,
            rgba(st.pal.main, ra),
            24,
            false,
        );
    }
}
