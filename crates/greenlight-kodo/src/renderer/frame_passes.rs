//! Pass 3 base backdrop dispatch, Pass 4–7c 3D UI planes, and Pass 8–9 HUD/overlay dispatch.

use greenlight_maps::ViewportFrame;

use super::backdrop::BaseCompositeSpec;
use super::resources::ORTHO_800X480;
use super::{BackdropDrawKind, KodoRenderer, day_mix};
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::geometry::smoothstep;
use crate::renderer::gl::GLuint;
use crate::state::{FIRST_BOOT_USB_NOTICE, KodoEngine, KodoFrameState};
use crate::{SCREEN_H, SCREEN_W};

/// Mutually exclusive Pass-3 clear-vs-composite backdrop path.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BackdropClearMode {
    Composite,
    SettledOpaqueMaps,
    PureBlack,
    FastHomeClear,
}

/// CarPlay / Reverse-exit / optical-curtain transition phase governing Pass 3 and early-return.
#[derive(Clone, Copy)]
pub(super) enum TransitionPhase {
    Normal {
        direct_crisp_cp: bool,
        kawase_capture_fast_blit: bool,
        modal_unblur_cp: bool,
    },
    ReverseUnblurCp,
    ReverseDissolveNative,
    DirectCpUnblur {
        entering_dissolve: bool,
    },
    CurtainUnblurCp,
}

/// Derived Pass 1–3 backdrop & transition state computed once per scene frame.
pub(super) struct SceneFramePlan {
    pub(super) clear_mode: BackdropClearMode,
    pub(super) phase: TransitionPhase,
    pub(super) in_reverse_screen: bool,
    pub(super) vol_visible: bool,
    pub(super) has_sharp_cp: bool,
    pub(super) modal_w: f32,
    pub(super) mist_vis: f32,
    pub(super) curtain_vis: f32,
    pub(super) veil_home_reveal: f32,
}

impl SceneFramePlan {
    #[inline]
    pub(super) fn reverse_unblur_cp(&self) -> bool {
        matches!(self.phase, TransitionPhase::ReverseUnblurCp)
    }

    #[inline]
    pub(super) fn reverse_dissolve_native(&self) -> bool {
        matches!(self.phase, TransitionPhase::ReverseDissolveNative)
    }

    #[inline]
    pub(super) fn direct_cp_unblur(&self) -> bool {
        matches!(self.phase, TransitionPhase::DirectCpUnblur { .. })
    }

    #[inline]
    pub(super) fn curtain_unblur_cp(&self) -> bool {
        matches!(self.phase, TransitionPhase::CurtainUnblurCp)
    }

    #[inline]
    pub(super) fn modal_unblur_cp(&self) -> bool {
        matches!(
            self.phase,
            TransitionPhase::Normal {
                modal_unblur_cp: true,
                ..
            }
        )
    }

    #[inline]
    pub(super) fn entering_cp_dissolve(&self) -> bool {
        matches!(
            self.phase,
            TransitionPhase::DirectCpUnblur {
                entering_dissolve: true
            }
        )
    }

    #[inline]
    pub(super) fn kawase_capture_fast_blit(&self) -> bool {
        matches!(
            self.phase,
            TransitionPhase::Normal {
                kawase_capture_fast_blit: true,
                ..
            }
        )
    }

    #[inline]
    pub(super) fn direct_crisp_cp(&self) -> bool {
        matches!(
            self.phase,
            TransitionPhase::Normal {
                direct_crisp_cp: true,
                ..
            }
        )
    }
}

impl KodoRenderer {
    pub(super) fn render_base_backdrop(
        &mut self,
        f: &KodoFrameState,
        target_fbo: GLuint,
        plan: &SceneFramePlan,
    ) {
        let composite_transition = if plan.reverse_unblur_cp() {
            #[cfg(test)]
            {
                self.last_stats.probe.reverse_exit_zoom = Some(1.0);
            }
            [0.0, 1.0, 0.0, 0.0]
        } else if plan.direct_cp_unblur() {
            if f.carplay.enter_from_boot_veil {
                [0.0, 1.12, 1.0, 0.0]
            } else if self.cp_blur.valid && !self.rev_blur.holds_reverse {
                [0.0, 1.18, 0.48, 0.0]
            } else {
                [0.0, 1.04, 1.0, 0.0]
            }
        } else if plan.curtain_unblur_cp() {
            [plan.modal_w, 1.06, 0.45, 0.0]
        } else if plan.modal_unblur_cp() {
            [plan.modal_w, 1.09, 0.72, 0.0]
        } else if plan.reverse_dissolve_native() {
            let d = (1.0 - f.reverse.exit_progress.clamp(0.0, 1.0)).clamp(0.0, 1.0);
            #[cfg(test)]
            {
                self.last_stats.probe.reverse_exit_zoom = Some(1.0);
            }
            if d > 0.001 {
                [plan.modal_w, 1.0, 0.0, d]
            } else {
                [plan.modal_w, 0.0, 0.0, 0.0]
            }
        } else {
            [plan.modal_w, 0.0, 0.0, 0.0]
        };
        let unblurring_cp = plan.reverse_unblur_cp()
            || plan.direct_cp_unblur()
            || plan.curtain_unblur_cp()
            || plan.modal_unblur_cp();

        let unblur_fade_from_dark = if plan.curtain_unblur_cp() {
            1.0
        } else if plan.direct_cp_unblur() && f.carplay.enter_from.is_some() {
            let base = (1.0 - f.carplay.enter_start_bg_vis).clamp(0.0, 1.0);
            if f.screen_curtain > 0.001 { 1.0 } else { base }
        } else if plan.direct_cp_unblur() && f.screen_curtain > 0.001 {
            1.0
        } else {
            0.0
        };

        match plan.clear_mode {
            BackdropClearMode::SettledOpaqueMaps => {
                let (bg_r, bg_g, bg_b) = if f.map.pack_loaded {
                    (
                        day_mix(0.0, 0.055, f.day_w),
                        day_mix(0.0, 0.075, f.day_w),
                        day_mix(0.0, 0.106, f.day_w),
                    )
                } else {
                    (0.0, 0.0, 0.0)
                };
                self.clear_target_rgb(target_fbo, bg_r, bg_g, bg_b);
            }
            BackdropClearMode::PureBlack => {
                self.clear_target_rgb(target_fbo, 0.0, 0.0, 0.0);
            }
            BackdropClearMode::FastHomeClear => {
                self.last_stats.backdrop_kind = BackdropDrawKind::FastHomeClear;
                self.clear_target_rgb(
                    target_fbo,
                    day_mix(0.0, 0.028, f.day_w) * plan.mist_vis,
                    day_mix(0.0, 0.033, f.day_w) * plan.mist_vis,
                    day_mix(0.0, 0.044, f.day_w) * plan.mist_vis,
                );
            }
            BackdropClearMode::Composite => {
                self.draw_base_composite(
                    f,
                    &BaseCompositeSpec {
                        target_fbo,
                        transition: composite_transition,
                        unblurring_cp,
                        unblur_fade_from_dark,
                        force_direct_cp_blit: plan.kawase_capture_fast_blit(),
                    },
                );
            }
        }
    }

    pub(super) fn render_foreground_and_overlays(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        target_fbo: GLuint,
        map_frame: Option<&ViewportFrame>,
        plan: &SceneFramePlan,
    ) {
        // PASS 4: Ignition Wake / ACC-OFF Horizon Exhale Spark (suppressed during manual Screen Off)
        let exhaling = !f.awake;
        let spark_max = if exhaling { 0.985 } else { 0.96 };
        if f.screen_curtain <= 0.001 && f.wake > 0.005 && f.wake < spark_max {
            self.ribbons.clear();
            self.ribbons.push_wake_spark(f.wake, exhaling);
            self.flush_ribbons(&ORTHO_800X480, false);
        }

        let confirm_att = (1.0 - plan.modal_w).clamp(0.0, 1.0);
        let native_reveal = if plan.reverse_dissolve_native() {
            f.reverse.exit_progress.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let entering_cp_dissolve = plan.entering_cp_dissolve();
        let cp_att = if entering_cp_dissolve {
            f.carplay.enter_plane_alpha.clamp(0.0, 1.0)
        } else {
            (1.0 - f.carplay.w) * (1.0 - f.carplay.unblur.clamp(0.0, 1.0))
        };
        let plane_gate = if self.last_stats.sampled_ext_carplay_composite() && !entering_cp_dissolve
        {
            0.0
        } else {
            plan.mist_vis * cp_att * confirm_att * plan.veil_home_reveal
        };
        let ui_gate = confirm_att * native_reveal * cp_att * plan.veil_home_reveal;
        let eff_wake_text = f.wake_text * plan.curtain_vis;
        let ui_vis = eff_wake_text * ui_gate;
        let top_bar_vis = if entering_cp_dissolve {
            eff_wake_text
                * confirm_att
                * native_reveal
                * f.carplay.enter_plane_alpha.clamp(0.0, 1.0)
                * plan.veil_home_reveal
        } else {
            eff_wake_text
                * confirm_att
                * native_reveal
                * (1.0 - f.carplay.unblur.clamp(0.0, 1.0))
                * plan.veil_home_reveal
        };
        let day_boost = 1.0 + 0.25 * f.day_w;

        // PASS 4.5: Generic GLES2 3D vehicle (Mode B Horizon Ghost on Home Stop 3, smooth
        // cross-morph into i-ELOOP locked side profile and Maintenance left stage). Skipped
        // whenever Pass 3 sampled live external-OES CarPlay NV12 video so GC2000 never stacks a
        // depth clear + 2-pass Z-prepass + Maintenance seam scrim on top of UNBLUR_EXT_FRAG.
        if !plan.in_reverse_screen && !self.last_stats.sampled_ext_carplay_composite() {
            self.render_vehicle_3d_layer(f, target_fbo, plane_gate * native_reveal, day_boost);
        }

        // PASS 5–7c: Active 3D UI planes (strict non-overlapping crossfade guarantees <= 1 plane)
        let home_vis = smoothstep(0.50, 0.90, f.screen_w[0]) * plane_gate;
        if home_vis > 0.015 {
            self.last_stats.active_ui_planes += 1;
            self.draw_home_plane(engine, f, home_vis, ui_gate, day_boost);
        }
        let set_vis = smoothstep(0.50, 0.90, f.screen_w[1]) * plane_gate;
        if set_vis > 0.015 {
            self.last_stats.active_ui_planes += 1;
            self.draw_settings_planes(engine, f, set_vis, ui_vis, day_boost);
        }
        let fm_vis = smoothstep(0.50, 0.90, f.screen_w[2]) * plane_gate;
        if fm_vis > 0.015 {
            self.last_stats.active_ui_planes += 1;
            self.draw_fm_plane(engine, f, fm_vis, ui_vis, day_boost);
        }
        let maps_vis = smoothstep(0.50, 0.90, f.maps_w) * plane_gate;
        if maps_vis > 0.015 {
            self.last_stats.active_ui_planes += 1;
            self.draw_maps_plane(
                f,
                map_frame,
                maps_vis,
                ui_vis,
                day_boost,
                plan.clear_mode == BackdropClearMode::SettledOpaqueMaps,
            );
        }
        let standby_vis =
            smoothstep(0.50, 0.90, f.standby_w) * plane_gate * (1.0 - 0.88 * plan.modal_w);
        if standby_vis > 0.015 {
            self.last_stats.active_ui_planes += 1;
            self.draw_carplay_standby_plane(engine, f, standby_vis, ui_vis, day_boost);
        }
        let veh_vis = smoothstep(0.50, 0.90, f.vehicle_w) * plane_gate;
        if veh_vis > 0.015 {
            self.last_stats.active_ui_planes += 1;
            self.draw_vehicle_plane(engine, f, veh_vis, ui_vis, day_boost);
        }

        // PASS 8–9: Top Bar, status notice, dissolving boot veil, Volume HUD, confirm modal, scrim
        self.draw_top_bar(engine, f, top_bar_vis);
        self.draw_bottom_status_notice(f, plan.in_reverse_screen, plan.modal_w, plan.curtain_vis);
        if !plan.in_reverse_screen && f.boot_veil_visible() {
            self.draw_boot_veil_layer(engine, f, f.boot_veil.alpha, f.boot_veil.scale);
        }
        if plan.vol_visible && (plan.in_reverse_screen || eff_wake_text > 0.015) {
            let use_blur = !plan.in_reverse_screen
                && f.reverse.w <= 0.001
                && f.carplay.w > 0.5
                && plan.has_sharp_cp
                && self.vol_frost.valid;
            self.draw_volume_layer(f, use_blur);
        }
        if !plan.in_reverse_screen
            && f.reverse.w <= 0.001
            && f.confirm.w > 0.005
            && plan.curtain_vis > 0.005
            && (f.confirm.active.is_some() || f.confirm.visual.is_some())
        {
            self.draw_confirm_overlay(f, day_boost, plan.curtain_vis);
        }
        // Skip the blended night-scrim pass whenever Kodo's optical blur-to-black curtain owns
        // Screen Off/On darkening (zero double-darken, zero extra fullscreen blended pass).
        if !plan.in_reverse_screen
            && f.screen_curtain <= 0.001
            && f.night_scrim_alpha > 0.002
            && f.reverse.w <= 0.001
        {
            self.draw_night_scrim(f.night_scrim_alpha, true);
        }
    }

    fn draw_bottom_status_notice(
        &mut self,
        f: &KodoFrameState,
        in_reverse: bool,
        modal_w: f32,
        curtain_vis: f32,
    ) {
        let bottom_notice = if !f.status_notice.is_empty() {
            Some(f.status_notice.as_str())
        } else if f.confirm.first_boot_notice_visible {
            Some(FIRST_BOOT_USB_NOTICE)
        } else {
            None
        };
        let eff_wake_text = f.wake_text * curtain_vis;
        if let Some(notice) = bottom_notice
            && !in_reverse
            && eff_wake_text > 0.015
            && f.volume.alpha < 0.05
            && modal_w < 0.05
            && f.carplay.w < 0.5
            && f.reverse.w <= 0.001
        {
            self.ribbons.clear();
            self.text.clear();
            if f.screen_w[1] > 0.15 {
                let scrim_a = (0.94 * eff_wake_text * f.screen_w[1]).clamp(0.0, 0.94);
                self.ribbons.push_gradient_rect(
                    0.0,
                    412.0,
                    SCREEN_W as f32,
                    SCREEN_H as f32,
                    [0.0, 0.0, 0.0, 0.0],
                    [0.0, 0.0, 0.0, scrim_a],
                );
                self.flush_ribbons(&ORTHO_800X480, false);
            }
            self.text.push_truncated(
                notice,
                720.0,
                [400.0, 454.0],
                FontWeight::Regular,
                22.0,
                TextAlign::Center,
                [0.980, 0.860, 0.560, 0.94 * eff_wake_text],
            );
            self.flush_text(&ORTHO_800X480, false);
        }
    }
}
