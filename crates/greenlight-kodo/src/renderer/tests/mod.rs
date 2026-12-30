//! Unit tests for the Kodo GLES2 renderer, shaders, cartography, and MSDF glyph budget.

mod carplay_and_backdrop_tests;
mod dev_options_tests;
mod gc2000_budget_tests;
mod geometry_and_vbo_tests;
mod home_and_settings_tests;
mod mock_gl;
mod reverse_and_boot_tests;
mod vehicle_3d_tests;
mod vehicle_and_warnings_tests;

use super::geometry::RibbonVertex;
use super::{FrameDrawStats, KodoRenderer};
use crate::msdf::MsdfAtlas;
use crate::state::KodoEngine;

pub(super) const DT_60HZ: f32 = 1.0 / 60.0;

pub(super) fn triangle_pixel_area(verts: &[RibbonVertex]) -> f32 {
    verts
        .as_chunks::<3>()
        .0
        .iter()
        .map(|tri| {
            let ax = tri[1].x - tri[0].x;
            let ay = tri[1].y - tri[0].y;
            let bx = tri[2].x - tri[0].x;
            let by = tri[2].y - tri[0].y;
            0.5 * (ax * by - ay * bx).abs()
        })
        .sum()
}

pub(super) fn assert_gc2000_frame_budget(label: &str, stats: FrameDrawStats) {
    assert!(
        stats.fullscreen_passes <= 1,
        "GC2000 HARD GATE FAILED [{label}]: fullscreen_passes={} > 1 ({stats:?})",
        stats.fullscreen_passes
    );
    assert_eq!(
        stats.fullscreen_blended_passes, 0,
        "GC2000 HARD GATE FAILED [{label}]: fullscreen_blended_passes={} != 0 ({stats:?})",
        stats.fullscreen_blended_passes
    );
    assert!(
        stats.active_ui_planes <= 1,
        "GC2000 HARD GATE FAILED [{label}]: active_ui_planes={} > 1 ({stats:?})",
        stats.active_ui_planes
    );
    assert!(
        !(stats.kawase_ran && stats.sampled_ext_carplay_composite()),
        "GC2000 HARD GATE FAILED [{label}]: Kawase + NV12 COMPOSITE_EXT stacked on same VSync ({stats:?})"
    );
    assert!(
        !(stats.sampled_ext_carplay_composite() && stats.active_ui_planes > 0)
            || (!stats.kawase_ran && !stats.mist_ran && stats.probe.blended_ribbon_px <= 160_000),
        "GC2000 HARD GATE FAILED [{label}]: 3D UI plane stacked over NV12 without UNBLUR_EXT budget ({stats:?})"
    );
}

pub(super) struct Gc2000TestHarness {
    pub(super) renderer: KodoRenderer,
    pub(super) engine: KodoEngine,
    pub(super) now: f64,
}

impl Gc2000TestHarness {
    pub(super) fn new() -> Self {
        let renderer = KodoRenderer::new(
            mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
            MsdfAtlas::builtin(),
        )
        .expect("GLES2 GC2000 renderer");
        Self {
            renderer,
            engine: KodoEngine::new_live(),
            now: 0.0,
        }
    }

    pub(super) fn step_only(&mut self, frames: usize) {
        for _ in 0..frames {
            self.now += DT_60HZ as f64;
            self.engine.step(DT_60HZ, self.now);
        }
    }

    pub(super) fn step_render(&mut self, frames: usize) {
        for _ in 0..frames {
            self.now += DT_60HZ as f64;
            self.engine.step(DT_60HZ, self.now);
            self.renderer.render_frame(&self.engine, 0);
        }
    }

    pub(super) fn step_render_budget(&mut self, frames: usize, label: &str) {
        for _ in 0..frames {
            self.now += DT_60HZ as f64;
            self.engine.step(DT_60HZ, self.now);
            self.renderer.render_frame(&self.engine, 0);
            assert_gc2000_frame_budget(label, self.renderer.last_stats());
        }
    }

    pub(super) fn step_assert_zero_vbo_grow(&mut self, label: &str, frames: usize) {
        for i in 0..frames {
            self.now += DT_60HZ as f64;
            self.engine.step(DT_60HZ, self.now);
            self.renderer.render_frame(&self.engine, 0);
            let st = self.renderer.last_stats();
            assert_eq!(
                st.vbo_grow_count, 0,
                "{label} frame {i} unexpectedly grew a streaming VBO ({st:?})"
            );
        }
    }

    pub(super) fn warm_all(&mut self) {
        while self.renderer.warm_next_deferred() {}
    }
}
