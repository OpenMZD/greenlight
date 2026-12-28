// SPDX-License-Identifier: GPL-3.0-or-later
//! The wrench and offset droplet distinguish scheduled service from low oil pressure.
use super::{ChassisArtSpec, ChassisFocusState, RibbonBatcher, rgba};

pub(super) fn draw(
    r: &mut RibbonBatcher,
    spec: &ChassisArtSpec<'_>,
    st: &ChassisFocusState,
    vis: f32,
) {
    let (cx, cy) = spec.center;
    let tx = |x: f32| cx + x * spec.scale;
    let ty = |y: f32| cy + y * spec.scale;
    let eng_a = ((0.85 + 0.15 * st.pulse) * vis).min(1.0);
    let edge = rgba(st.pal.main, eng_a);
    let light = rgba(st.pal.tip, eng_a);
    let y = |v: f32| ty(v - 105.0);
    let wrench = [
        (11.9, -16.3),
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
}
