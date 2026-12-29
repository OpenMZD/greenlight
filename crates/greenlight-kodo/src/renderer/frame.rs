//! Main frame orchestration (`render_frame_with_map`) split into crisp pass phases:
//! fast-boot prewarm, mist & Kawase blur updates, Pass-3 base composite, 3D UI planes, and HUD.

use greenlight_maps::ViewportFrame;

use super::frame_passes::{BackdropClearMode, SceneFramePlan, TransitionPhase};
use super::frame_reverse::reverse_visual_mode;
use super::resources::CarPlayBlurStage;
use super::state_caches::FrameMotion;
use super::{FrameDrawStats, KodoRenderer, is_pure_black_frame};
use crate::renderer::geometry::smoothstep;
use crate::renderer::gl::GLuint;
use crate::state::{KodoEngine, KodoFrameState, ReverseExitPhase, Screen};

/// Action selected for CarPlay Kawase bokeh capture on this frame.
#[derive(Clone, Copy)]
enum CarPlayBlurAction {
    /// CarPlay blur is not needed on this frame (allows Volume HUD frosted wing fallback).
    NotNeeded,
    /// CarPlay blur is needed and already valid (keep existing blur, skip Volume wing frost).
    HoldExisting,
    PipelineK1Frame0 {
        sat_boost: f32,
        vib_q: i32,
    },
    Capture2Pass {
        sat_boost: f32,
        vib_gain: f32,
        vib_q: i32,
    },
}

/// Inputs for `select_carplay_blur_action`.
struct BlurSelectCtx {
    modal_w: f32,
    modal_blur_cp: bool,
    curtain_or_wake_cp: bool,
    eff_wake: f32,
    animating_cp_transition: bool,
    vol_visible: bool,
}

/// Inputs for `step_mist_cache`.
struct MistStepContext {
    eligible: bool,
    cp_bokeh_covers_home: bool,
    animating_cp_transition: bool,
}

impl KodoRenderer {
    /// Render one complete Kodo Obsidian frame into `target_fbo` (0 for default window/GBM surface).
    /// Performs zero heap allocations.
    pub fn render_frame(&mut self, engine: &KodoEngine, target_fbo: GLuint) {
        self.render_frame_with_map(engine, target_fbo, None);
    }

    /// Render one complete Kodo Obsidian frame with optional zero-alloc culled offline vector
    /// map [`ViewportFrame`] into `target_fbo`. Performs zero heap allocations.
    pub fn render_frame_with_map(
        &mut self,
        engine: &KodoEngine,
        target_fbo: GLuint,
        map_frame: Option<&ViewportFrame>,
    ) {
        let f = engine.frame();
        self.last_stats = FrameDrawStats::default();
        self.skip_bg_cp_bind = false;
        self.vehicle_3d.active_frame = None;
        self.begin_frame_vbos();

        let motion = self.warmup.sample_motion_and_update_gate(f);

        // Cold-boot / sleep zero-shader pure `#000000` fast path.
        if is_pure_black_frame(f) {
            self.clear_target_rgb(target_fbo, 0.0, 0.0, 0.0);
            return;
        }

        self.ensure_fast_boot_shaders(f);

        let rev_mode = (f.screen == Screen::Reverse).then(|| reverse_visual_mode(f));
        if self.try_render_reverse_pipeline(f, target_fbo, rev_mode) {
            return;
        }
        if self.try_render_early_obsidian_overlays(engine, f, target_fbo, rev_mode) {
            return;
        }

        let plan = self.update_mist_and_blur_passes(f, rev_mode.is_some(), motion);
        self.render_base_backdrop(f, target_fbo, &plan);

        if plan.reverse_unblur_cp()
            || plan.kawase_capture_fast_blit()
            || (plan.direct_cp_unblur() && !plan.entering_cp_dissolve())
            || (plan.curtain_unblur_cp() && plan.modal_w <= 0.005)
        {
            if f.boot_veil_visible() {
                self.draw_boot_veil_layer(engine, f, f.boot_veil.alpha, f.boot_veil.scale);
            }
            if plan.vol_visible && f.wake_text > 0.015 && f.screen_curtain < 0.995 {
                self.draw_volume_layer(f, false);
            }
            return;
        }

        self.render_foreground_and_overlays(engine, f, target_fbo, map_frame, &plan);
    }

    fn ensure_fast_boot_shaders(&mut self, f: &KodoFrameState) {
        let in_rev_now = f.screen == Screen::Reverse
            || f.reverse.w > 0.001
            || f.reverse.exit_phase != ReverseExitPhase::Idle;
        if f.boot_veil.phase == crate::state::BootVeilPhase::Active && !in_rev_now {
            if self.textures.crest_normal.is_uninit()
                || self.programs.crest_veil.is_uninit()
                || self.programs.ribbon.is_uninit()
                || self.textures.msdf.is_uninit()
                || self.programs.msdf.is_uninit()
            {
                self.warm_boot_veil_fast_path();
            }
            if self.is_mist_composite_ready() {
                self.mist_state.fade = 1.0;
            }
        } else if f.screen == Screen::Home
            && !in_rev_now
            && (self.programs.ribbon.is_uninit()
                || self.textures.msdf.is_uninit()
                || self.programs.msdf.is_uninit()
                || !self.is_mist_composite_ready()
                || self.programs.mercury.is_uninit())
        {
            self.warm_home_fast_path();
        }
    }

    fn update_mist_and_blur_passes(
        &mut self,
        f: &KodoFrameState,
        in_reverse_screen: bool,
        motion: FrameMotion,
    ) -> SceneFramePlan {
        let vol_visible =
            f.volume.phase != crate::state::VolHudPhase::Hidden || f.volume.alpha > 0.015;
        if !vol_visible {
            self.vol_frost.invalidate();
        }
        let (plan, blur_action, mist_ctx) =
            self.classify_scene_frame(f, in_reverse_screen, vol_visible);
        if plan.direct_crisp_cp() && self.cp_blur.dirty && !self.rev_blur.holds_reverse {
            self.cp_blur.clear_cached_blur();
        }
        if mist_ctx.eligible {
            self.step_mist_cache(f, motion, &mist_ctx);
        }
        self.step_carplay_blur_capture(f, &plan, blur_action);

        let in_rev_now = f.screen == Screen::Reverse
            || f.reverse.w > 0.001
            || f.reverse.exit_phase != ReverseExitPhase::Idle;
        self.skip_bg_cp_bind = !in_rev_now
            && f.screen != Screen::CarPlay
            && f.carplay.w <= 0.001
            && f.carplay.unblur <= 0.001
            && !plan.direct_cp_unblur()
            && !plan.kawase_capture_fast_blit()
            && self.cp_blur.valid
            && !self.rev_blur.holds_reverse;

        plan
    }

    fn classify_clear_mode(
        &self,
        f: &KodoFrameState,
        cp_underlay_now: bool,
        mist_vis: f32,
        modal_w: f32,
        in_reverse_screen: bool,
    ) -> BackdropClearMode {
        let modal_active = modal_w > 0.005;
        let vol_visible =
            f.volume.phase != crate::state::VolHudPhase::Hidden || f.volume.alpha > 0.015;
        let reverse_unblur_cp =
            !in_reverse_screen && f.reverse.exit_phase == ReverseExitPhase::UnblurringCarPlay;
        let reverse_dissolve_native =
            !in_reverse_screen && f.reverse.exit_phase == ReverseExitPhase::DissolvingToNative;
        if f.screen == Screen::Maps
            && f.maps_w >= 0.995
            && f.map.pack_loaded
            && f.wake >= 0.96
            && f.screen_curtain <= 0.001
            && !vol_visible
            && !modal_active
            && !reverse_dissolve_native
        {
            BackdropClearMode::SettledOpaqueMaps
        } else if !cp_underlay_now
            && mist_vis <= 0.001
            && !modal_active
            && !reverse_unblur_cp
            && !reverse_dissolve_native
        {
            BackdropClearMode::PureBlack
        } else if !self.is_mist_composite_ready()
            && f.screen == Screen::Home
            && f.screen_w[0] > 0.5
            && !cp_underlay_now
            && !modal_active
            && !reverse_unblur_cp
            && !reverse_dissolve_native
        {
            BackdropClearMode::FastHomeClear
        } else {
            BackdropClearMode::Composite
        }
    }

    fn compute_curtain_and_mist_vis(f: &KodoFrameState) -> (f32, f32, f32) {
        let curtain_vis = (1.0 - f.screen_curtain.clamp(0.0, 1.0)).clamp(0.0, 1.0);
        let mist_vis = (if f.awake {
            crate::state::ease_out_cubic_01(f.wake_reveal_u / 0.50)
        } else {
            smoothstep(0.18, 0.96, f.wake)
        }) * curtain_vis;
        let veil_home_reveal = if f.boot_veil.phase == crate::state::BootVeilPhase::ExitingToHome
            && f.boot_veil.alpha > 0.002
        {
            (1.0 - f.boot_veil.alpha).clamp(0.0, 1.0)
        } else {
            1.0
        };
        (curtain_vis, mist_vis, veil_home_reveal)
    }

    fn classify_scene_frame(
        &self,
        f: &KodoFrameState,
        in_reverse_screen: bool,
        vol_visible: bool,
    ) -> (SceneFramePlan, CarPlayBlurAction, MistStepContext) {
        let reverse_unblur_cp =
            !in_reverse_screen && f.reverse.exit_phase == ReverseExitPhase::UnblurringCarPlay;
        let reverse_dissolve_native =
            !in_reverse_screen && f.reverse.exit_phase == ReverseExitPhase::DissolvingToNative;

        let (curtain_vis, mist_vis, veil_home_reveal) = Self::compute_curtain_and_mist_vis(f);
        let eff_wake = (f.wake.clamp(0.0, 1.0) * curtain_vis).clamp(0.0, 1.0);
        let has_sharp_cp = self.has_sharp_carplay_surface();
        let has_live_cp = self.has_live_carplay_surface();
        let eff_cp_bg_vis = self.effective_cp_bg_vis(f);
        let cp_underlay_now = if has_live_cp {
            f.carplay.w.max(eff_cp_bg_vis * eff_wake) > 0.015
        } else {
            false
        };

        let modal_w = if !in_reverse_screen
            && f.reverse.w <= 0.001
            && (f.confirm.active.is_some() || f.confirm.visual.is_some())
        {
            f.confirm.w.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let modal_active = modal_w > 0.005;
        let modal_blur_cp = modal_active
            && f.screen == Screen::CarPlay
            && has_sharp_cp
            && !self.rev_blur.holds_reverse;
        let clear_mode =
            self.classify_clear_mode(f, cp_underlay_now, mist_vis, modal_w, in_reverse_screen);
        let pending_k2_stage =
            matches!(self.cp_blur.stage, CarPlayBlurStage::Stage1PendingK2 { .. });
        let wake_needs_cp_curtain = f.wake < 0.999
            && (self.cp_blur.valid || pending_k2_stage || (f.wake < 0.98 && !vol_visible));
        let direct_crisp_cp = (f.screen == Screen::CarPlay
            || (in_reverse_screen && f.prev_screen == Screen::CarPlay))
            && f.carplay.unblur >= 0.999
            && f.screen_curtain <= 0.001
            && !wake_needs_cp_curtain
            && has_sharp_cp
            && !modal_active
            && !reverse_unblur_cp;
        let direct_cp_unblur = !in_reverse_screen
            && f.screen == Screen::CarPlay
            && f.reverse.exit_phase == ReverseExitPhase::Idle
            && has_sharp_cp
            && !modal_active
            && f.carplay.unblur > 0.001
            && f.carplay.unblur < 0.999;
        let curtain_or_wake_cp = !in_reverse_screen
            && f.screen == Screen::CarPlay
            && f.reverse.exit_phase == ReverseExitPhase::Idle
            && !direct_cp_unblur
            && !modal_active
            && has_sharp_cp
            && !self.rev_blur.holds_reverse
            && (f.screen_curtain > 0.001 || wake_needs_cp_curtain);

        let entering_cp_dissolve = !in_reverse_screen
            && f.screen == Screen::CarPlay
            && f.reverse.exit_phase == ReverseExitPhase::Idle
            && f.carplay.enter_from.is_some()
            && f.carplay.enter_plane_alpha > 0.005
            && !(direct_cp_unblur
                && f.carplay.enter_from == Some(Screen::Maps)
                && f.map.pack_loaded);
        let animating_cp_transition = (f.carplay.w > 0.001 && f.carplay.w < 0.999)
            || entering_cp_dissolve
            || (f.screen == Screen::CarPlay && f.carplay.unblur < 0.999);
        let need_cp_blur = has_sharp_cp
            && !self.rev_blur.holds_reverse
            && !reverse_unblur_cp
            && !reverse_dissolve_native
            && !direct_cp_unblur
            && cp_underlay_now
            && (f.carplay.unblur < 0.99 || modal_blur_cp || curtain_or_wake_cp);
        let blur_action = if need_cp_blur {
            self.select_carplay_blur_action(
                f,
                &BlurSelectCtx {
                    modal_w,
                    modal_blur_cp,
                    curtain_or_wake_cp,
                    eff_wake,
                    animating_cp_transition,
                    vol_visible,
                },
            )
        } else {
            CarPlayBlurAction::NotNeeded
        };
        let pipeline_k1_frame0 = matches!(blur_action, CarPlayBlurAction::PipelineK1Frame0 { .. });
        let blur_runs_k1_or_2pass = matches!(
            blur_action,
            CarPlayBlurAction::PipelineK1Frame0 { .. } | CarPlayBlurAction::Capture2Pass { .. }
        );
        let curtain_unblur_cp = curtain_or_wake_cp
            && (self.cp_blur.valid || pending_k2_stage)
            && !blur_runs_k1_or_2pass;
        let modal_unblur_cp = !curtain_unblur_cp
            && modal_blur_cp
            && f.screen_curtain <= 0.001
            && !wake_needs_cp_curtain
            && matches!(self.textures.external_carplay, Some((_, true)))
            && (self.cp_blur.valid || pending_k2_stage)
            && !blur_runs_k1_or_2pass;

        let phase = if reverse_unblur_cp {
            TransitionPhase::ReverseUnblurCp
        } else if reverse_dissolve_native {
            TransitionPhase::ReverseDissolveNative
        } else if direct_cp_unblur {
            TransitionPhase::DirectCpUnblur {
                entering_dissolve: entering_cp_dissolve,
            }
        } else if curtain_unblur_cp {
            TransitionPhase::CurtainUnblurCp
        } else {
            TransitionPhase::Normal {
                direct_crisp_cp,
                kawase_capture_fast_blit: pipeline_k1_frame0,
                modal_unblur_cp,
            }
        };
        let mist_ctx = MistStepContext {
            eligible: clear_mode == BackdropClearMode::Composite
                && !direct_crisp_cp
                && !direct_cp_unblur
                && !pipeline_k1_frame0
                && !reverse_unblur_cp
                && !curtain_unblur_cp
                && !modal_unblur_cp
                && !(blur_runs_k1_or_2pass && self.mist_state.valid),
            cp_bokeh_covers_home: self.is_cp_bokeh_covering_home(f, has_live_cp, eff_cp_bg_vis),
            animating_cp_transition,
        };
        let plan = SceneFramePlan {
            clear_mode,
            phase,
            in_reverse_screen,
            vol_visible,
            has_sharp_cp,
            modal_w,
            mist_vis,
            curtain_vis,
            veil_home_reveal,
        };
        (plan, blur_action, mist_ctx)
    }

    fn is_cp_bokeh_covering_home(
        &self,
        f: &KodoFrameState,
        has_live_cp: bool,
        eff_cp_bg_vis: f32,
    ) -> bool {
        f.screen == Screen::Home
            && has_live_cp
            && self.cp_blur.valid
            && !self.rev_blur.holds_reverse
            && (eff_cp_bg_vis >= 0.99
                || (f.carplay.w > 0.001
                    && f.carplay.live
                    && f.home_idx == crate::state::HOME_STOP_CARPLAY
                    && !f.pairing.horizon.is_device_horizon_open()
                    && !f.pairing.horizon.is_pairing_open()))
    }

    fn select_carplay_blur_action(
        &self,
        f: &KodoFrameState,
        ctx: &BlurSelectCtx,
    ) -> CarPlayBlurAction {
        let vib_gain = if f.carplay.unblur < 0.99 || ctx.modal_blur_cp || ctx.curtain_or_wake_cp {
            0.78 + (0.68 - 0.78) * f.day_w
        } else {
            0.0
        };
        let vib_q = (vib_gain * 100.0).round() as i32;
        let animating_transition = ctx.animating_cp_transition
            || (ctx.modal_blur_cp && ctx.modal_w < 0.99)
            || ctx.curtain_or_wake_cp;
        let pending_k2_stage =
            matches!(self.cp_blur.stage, CarPlayBlurStage::Stage1PendingK2 { .. });
        let run_cp_kawase = !pending_k2_stage
            && (!self.cp_blur.valid
                || (!animating_transition && !ctx.vol_visible && vib_q != self.cp_blur.vib_q));
        if !run_cp_kawase {
            return CarPlayBlurAction::HoldExisting;
        }
        let sat_boost = if ctx.modal_blur_cp || ctx.curtain_or_wake_cp {
            1.16
        } else {
            1.22
        };
        let modal_active = ctx.modal_w > 0.005;
        let pipeline_k1_frame0 = ((!modal_active && !ctx.curtain_or_wake_cp && f.carplay.w > 0.65)
            || (ctx.modal_blur_cp && ctx.modal_w < 0.50)
            || (ctx.curtain_or_wake_cp && ctx.eff_wake > 0.50))
            && self.textures.external_carplay.is_some();
        if pipeline_k1_frame0 {
            CarPlayBlurAction::PipelineK1Frame0 { sat_boost, vib_q }
        } else {
            CarPlayBlurAction::Capture2Pass {
                sat_boost,
                vib_gain,
                vib_q,
            }
        }
    }

    fn step_mist_cache(&mut self, f: &KodoFrameState, motion: FrameMotion, ctx: &MistStepContext) {
        let prev_fade = self.mist_state.fade;
        if self.mist_state.fade < 1.0 {
            self.mist_state.fade = (self.mist_state.fade + (1.0 / 18.0)).min(1.0);
        }
        let veil_exiting_home = f.boot_veil.phase == crate::state::BootVeilPhase::ExitingToHome
            && f.boot_veil.alpha > 0.002;
        let prev_veil_exiting = self.mist_state.last_veil_exiting;
        let pending_k2_stage =
            matches!(self.cp_blur.stage, CarPlayBlurStage::Stage1PendingK2 { .. });
        let day_w_changed = (f.day_w - self.mist_state.last_day_w).abs() > 0.005;
        let mist_screen_changed = f.screen != Screen::CarPlay
            && !ctx.cp_bokeh_covers_home
            && self.mist_state.last_screen != Some(f.screen);
        let mist_fading_in = self.mist_state.fade < 0.999;
        let mist_fade_finished = prev_fade < 0.999 && self.mist_state.fade >= 0.999;
        let mist_force_now = !self.mist_state.valid
            || f.wake < 0.999
            || f.screen_curtain > 0.001
            || day_w_changed
            || mist_screen_changed
            || veil_exiting_home
            || prev_veil_exiting
            || mist_fade_finished;
        self.mist_state.last_veil_exiting = veil_exiting_home;

        let freeze_cp_mist = ctx.animating_cp_transition
            && (f.screen == Screen::CarPlay || (f.carplay.w >= 0.85 && !mist_screen_changed));
        let freeze_vehicle_3d_mist = self.mist_state.should_freeze_for_vehicle_3d(
            f,
            motion.active_scroll,
            prev_veil_exiting,
        );
        let freeze_mist = freeze_cp_mist
            || freeze_vehicle_3d_mist
            || motion.modal_animating
            || pending_k2_stage
            || (ctx.cp_bokeh_covers_home
                && !day_w_changed
                && f.wake >= 0.999
                && f.screen_curtain <= 0.001);
        let mist_motion_30hz = motion.active_scroll
            || motion.native_motion_active
            || (f.screen != Screen::CarPlay && f.carplay.w > 0.001 && f.carplay.w < 0.85);
        let next_skip = if mist_motion_30hz { 1 } else { 2 };

        if mist_force_now && !(self.mist_state.valid && freeze_mist) {
            self.run_mist_pass(f);
            self.mist_state.frame_skip = next_skip;
        } else if freeze_mist {
            self.mist_state.frame_skip = 0;
        } else if mist_fading_in {
            self.run_mist_pass(f);
            self.mist_state.frame_skip = 1;
        } else if self.mist_state.frame_skip == 0 {
            self.run_mist_pass(f);
            self.mist_state.frame_skip = next_skip;
        } else {
            self.mist_state.frame_skip -= 1;
        }
    }

    fn step_carplay_blur_capture(
        &mut self,
        f: &KodoFrameState,
        plan: &SceneFramePlan,
        action: CarPlayBlurAction,
    ) {
        if let CarPlayBlurStage::Stage1PendingK2 { vib_gain_q } = self.cp_blur.stage
            && !self.rev_blur.holds_reverse
            && !plan.reverse_unblur_cp()
            && !plan.reverse_dissolve_native()
            && !plan.direct_cp_unblur()
            && !plan.direct_crisp_cp()
        {
            if self.run_kawase_k2_from_a(vib_gain_q as f32 / 100.0) {
                self.cp_blur.stage = CarPlayBlurStage::Ready;
                self.cp_blur.valid = true;
                self.rev_blur.holds_reverse = false;
                self.cp_blur.vib_q = vib_gain_q;
                self.cp_blur.dirty = false;
            } else {
                self.cp_blur.stage = CarPlayBlurStage::Empty;
            }
            return;
        }

        match action {
            CarPlayBlurAction::PipelineK1Frame0 { sat_boost, vib_q } => {
                let (src_tex, is_ext) = self
                    .textures
                    .external_carplay
                    .unwrap_or((self.textures.carplay, false));
                if self.run_kawase_k1(src_tex, is_ext, self.textures.carplay, sat_boost) {
                    self.cp_blur.stage = CarPlayBlurStage::Stage1PendingK2 { vib_gain_q: vib_q };
                    self.rev_blur.holds_reverse = false;
                    self.last_stats.kawase_ran = true;
                }
            }
            CarPlayBlurAction::Capture2Pass {
                sat_boost,
                vib_gain,
                vib_q,
            } => {
                let (src_tex, is_ext) = self
                    .textures
                    .external_carplay
                    .unwrap_or((self.textures.carplay, false));
                self.run_kawase_2pass(src_tex, is_ext, self.textures.carplay, sat_boost, vib_gain);
                self.cp_blur.stage = CarPlayBlurStage::Ready;
                self.cp_blur.valid = true;
                self.rev_blur.holds_reverse = false;
                self.cp_blur.vib_q = vib_q;
                self.cp_blur.dirty = false;
                self.last_stats.kawase_ran = true;
            }
            CarPlayBlurAction::HoldExisting => {}
            CarPlayBlurAction::NotNeeded => {
                if plan.vol_visible
                    && plan.has_sharp_cp
                    && f.carplay.w > 0.5
                    && !plan.reverse_unblur_cp()
                    && !plan.direct_cp_unblur()
                {
                    if !self.vol_frost.valid || (self.cp_blur.dirty && self.vol_frost.skip == 0) {
                        let (src_tex, is_ext) = self
                            .textures
                            .external_carplay
                            .unwrap_or((self.textures.carplay, false));
                        self.run_vol_wing_frost(src_tex, is_ext, self.textures.carplay);
                        self.vol_frost.skip = 1;
                    } else {
                        self.vol_frost.skip = self.vol_frost.skip.saturating_sub(1);
                    }
                }
            }
        }
    }
}
