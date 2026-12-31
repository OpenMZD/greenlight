// SPDX-License-Identifier: GPL-3.0-or-later
//! On-demand lazy GLSL ES 1.00 shader compilation, FBO allocation, MSDF atlas upload,
//! and incremental post-boot idle warmup (`<= 150 ms` cold TTFF).

mod predraw;
mod programs;
mod targets;

use core::mem::size_of;
use std::time::Instant;

use super::KodoRenderer;
use super::resources::{
    INIT_PRIMARY_RIBBON_VBO_VERTS, INIT_PRIMARY_TEXT_VBO_VERTS, INIT_SECONDARY_RIBBON_VBO_VERTS,
    INIT_SECONDARY_TEXT_VBO_VERTS,
};
use crate::msdf::TextVertex;
use crate::renderer::geometry::RibbonVertex;

/// Three-state lazy GPU resource slot: initializes once on demand (or idle warmup) and never
/// retries in the 60 Hz hot loop if compilation/allocation fails.
#[derive(Clone, Copy)]
pub(super) enum LazySlot<T: Copy> {
    Uninit,
    Ready(T),
    Failed,
}

impl<T: Copy> LazySlot<T> {
    #[inline]
    pub(super) fn get(self) -> Option<T> {
        match self {
            Self::Ready(v) => Some(v),
            Self::Uninit | Self::Failed => None,
        }
    }

    #[inline]
    pub(super) fn is_uninit(self) -> bool {
        matches!(self, Self::Uninit)
    }

    #[inline]
    pub(super) fn is_ready(self) -> bool {
        matches!(self, Self::Ready(_))
    }
}

impl KodoRenderer {
    pub(super) fn log_lazy_ms(&self, label: &str, t0: Instant) {
        if self.warmup.profile_init {
            println!(
                "KODO_PROFILE_LAZY: {label}={:.2}ms",
                t0.elapsed().as_secs_f64() * 1000.0
            );
        }
    }

    /// Pre-compile ONLY the Sculpted Mazda Crest Boot Veil shaders (`crest_veil`, `ribbon`,
    /// `msdf`) + `384x308` normal map + `RGBA8` MSDF atlas.
    pub fn warm_boot_veil_fast_path(&mut self) {
        let _ = self.ensure_tex_crest_normal();
        let _ = self.ensure_crest_veil();
        let _ = self.ensure_ribbon();
        let _ = self.ensure_tex_msdf();
        let _ = self.ensure_msdf();
    }

    /// Pre-compile the Home cold-boot shaders (`ribbon`, `msdf`, `mist`, `blit_2d`, `mercury`,
    /// `composite`) + `fbo_mist` / `fbo_backdrop` + `RGBA8` MSDF atlas.
    pub fn warm_home_fast_path(&mut self) {
        let _ = self.ensure_ribbon();
        let _ = self.ensure_tex_msdf();
        let _ = self.ensure_msdf();
        let _ = self.ensure_fbo_mist();
        let _ = self.ensure_blit_2d();
        let _ = self.ensure_fbo_backdrop();
        let _ = self.ensure_mercury();
        let _ = self.ensure_composite();
        let _ = self.ensure_mist();
        if self.is_mist_composite_ready() {
            self.mist_state.fade = 1.0;
        }
    }

    /// Pre-compile ONLY the single-pass `GL_TEXTURE_2D` Reverse camera shaders (`composite` +
    /// minimal 1-sampler `reverse_deint_2d`) when cold-booting or watchdog-respawning into Reverse.
    pub fn warm_reverse_path(&mut self) {
        let _ = self.ensure_composite();
        let _ = self.ensure_reverse_deint_2d();
    }

    /// Incrementally warm at most ONE deferred shader/FBO/atlas resource on settled post-boot
    /// idle frames. Returns `true` if a resource was warmed this call, or `false` when gated or
    /// once 100% warmed.
    pub fn warm_next_deferred(&mut self) -> bool {
        if self.warmup.all_warmed || !self.warmup.deferred_warm_allowed {
            return false;
        }
        if self.warm_next_core_resource() || self.warm_next_overlay_resource() {
            return true;
        }
        if self.warm_next_vbo_ring_slot() || self.warm_next_predraw_step() {
            return true;
        }
        self.warmup.all_warmed = true;
        false
    }

    fn warm_next_core_resource(&mut self) -> bool {
        if self.textures.crest_normal.is_uninit() {
            let _ = self.ensure_tex_crest_normal();
            return true;
        }
        if self.programs.crest_veil.is_uninit() {
            let _ = self.ensure_crest_veil();
            return true;
        }
        if self.programs.ribbon.is_uninit() {
            let _ = self.ensure_ribbon();
            return true;
        }
        if self.textures.msdf.is_uninit() {
            let _ = self.ensure_tex_msdf();
            return true;
        }
        if self.programs.msdf.is_uninit() {
            let _ = self.ensure_msdf();
            return true;
        }
        if self.fbos.mist.is_uninit() {
            let _ = self.ensure_fbo_mist();
            return true;
        }
        if self.programs.blit_2d.is_uninit() {
            let _ = self.ensure_blit_2d();
            return true;
        }
        if self.fbos.backdrop.is_uninit() {
            let _ = self.ensure_fbo_backdrop();
            return true;
        }
        if self.programs.mercury.is_uninit() {
            let _ = self.ensure_mercury();
            return true;
        }
        if self.programs.composite.is_uninit() {
            let _ = self.ensure_composite();
            return true;
        }
        if self.programs.mist.is_uninit() {
            let _ = self.ensure_mist();
            return true;
        }
        false
    }

    fn warm_next_overlay_resource(&mut self) -> bool {
        let has_oes = self.gl.is_gles && self.gl.has_external_oes;
        if self.fbos.blur_abc.is_uninit() {
            let _ = self.ensure_blur_fbos();
            return true;
        }
        if has_oes && self.programs.reverse_ext.is_uninit() {
            let _ = self.ensure_reverse_ext();
            return true;
        }
        if has_oes && self.programs.kawase_ext.is_uninit() {
            let _ = self.ensure_kawase_ext();
            return true;
        }
        if has_oes && self.programs.unblur_ext.is_uninit() {
            let _ = self.ensure_unblur_ext();
            return true;
        }
        if self.programs.kawase.is_uninit() {
            let _ = self.ensure_kawase();
            return true;
        }
        if self.programs.vol_veil.is_uninit() {
            let _ = self.ensure_vol_veil();
            return true;
        }
        if self.programs.reverse_deint_2d.is_uninit() {
            let _ = self.ensure_reverse_deint_2d();
            return true;
        }
        false
    }

    fn warm_next_vbo_ring_slot(&mut self) -> bool {
        const PREWARM_FLUSH_SLOTS: u8 = 6;
        if self.warmup.vbo_ring_warmed_slots >= PREWARM_FLUSH_SLOTS {
            return false;
        }
        let fidx = self.warmup.vbo_ring_warmed_slots as usize;
        let rib_cap = match fidx {
            0 | 1 => INIT_PRIMARY_RIBBON_VBO_VERTS,
            2 => INIT_SECONDARY_RIBBON_VBO_VERTS * 2,
            _ => INIT_SECONDARY_RIBBON_VBO_VERTS,
        };
        let txt_cap = match fidx {
            0..=2 => INIT_PRIMARY_TEXT_VBO_VERTS,
            _ => INIT_SECONDARY_TEXT_VBO_VERTS,
        };
        self.vbo_ribbon_ring
            .prewarm_flush_slot(&self.gl, fidx, rib_cap, size_of::<RibbonVertex>());
        self.vbo_text_ring
            .prewarm_flush_slot(&self.gl, fidx, txt_cap, size_of::<TextVertex>());
        self.warmup.vbo_ring_warmed_slots += 1;
        true
    }

    /// Update deferred and 3D warmup motion/settle gates from `engine.frame()` without running a
    /// GLES2 frame render. Used by zero-GPU `DP-FG` DirectOverlay CarPlay flips and demand-idle
    /// wakeups so `is_vehicle_3d_warm_allowed()` never stays stale `false` after `Boot Veil -> CarPlay`.
    pub fn sync_warmup_gate(&mut self, engine: &crate::state::KodoEngine) {
        let _ = self.warmup.sample_motion_and_update_gate(engine.frame());
    }

    /// Returns `true` when the most recently rendered frame is calm & settled and permits
    /// incremental deferred shader/FBO/NV12 prewarming without risking a mid-scroll hitch.
    #[inline]
    pub fn is_deferred_warm_allowed(&self) -> bool {
        self.warmup.deferred_warm_allowed
    }

    /// Returns `true` once all 1x1-pixel offscreen pre-draw passes have completed.
    pub fn is_predraw_warmed(&self) -> bool {
        self.warmup.predraw_warmed_mask == 0b0011_1111
    }

    /// Returns `true` once all external-OES NV12 shader variants have been pre-warmed.
    pub fn are_external_nv12_variants_warmed(&self) -> bool {
        self.warmup.ext_nv12_warmed_mask == 0b111
    }

    /// Returns `true` once all applicable shader programs, FBOs, and the MSDF atlas are warmed.
    pub fn is_all_warmed(&self) -> bool {
        self.warmup.all_warmed
    }

    /// Number of currently compiled GLSL shader programs (for profiling and cold-boot tests).
    pub fn compiled_shader_count(&self) -> usize {
        self.programs.compiled_count()
    }
}
