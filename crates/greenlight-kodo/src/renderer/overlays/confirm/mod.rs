//! PASS 8b: Spatial-split Z-depth Focus Confirmation, Pairing, USB, and Critical Warning modal.

mod left_column;

#[cfg(test)]
pub(crate) use left_column::{
    AUTO_SCREEN_OFF_INFO_LINES, AUTO_SCREEN_OFF_INFO_TITLE, FORGET_HOME_WIFI_DETAIL,
    SSH_AUTH_LEFT_MAX_W, fit_ssh_auth_title_px, split_fingerprint_lines,
};

use super::scaled_ortho_800x480;
use crate::layout::{confirm_action_y, confirm_list_shift_y};
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::KodoRenderer;
use crate::renderer::geometry::{BeamSpec, smoothstep};
use crate::state::{ConfirmKind, KodoFrameState, UsbKeyKind, UsbOsBundleUi};
use crate::tokens::{
    CONFIRM_B3_ACTION_MAX_W, CONFIRM_B3_ACTION_TEXT_X, CONFIRM_B3_AURA_CX, CONFIRM_B3_BEAM_CX,
    CONFIRM_B3_BEAM_OFFSET_Y, CONFIRM_B3_DIVIDER_SPAN, CONFIRM_B3_DIVIDER_X, FONT_BODY_LG,
    FONT_CTA,
};

/// Action button label for the third (`can_install == true`) row on [`ConfirmKind::UsbOsBundlePrompt`].
///
/// Returns `"Upgrade"` when upgrading an already-installed Greenlight system with a Greenlight USB
/// bundle, and `"Install"` on Live-USB Try first-time installs or when installing a different OS.
#[inline]
pub(crate) fn usb_bundle_install_action_label(
    bundle: &UsbOsBundleUi,
    live_usb_try: bool,
) -> &'static str {
    if !live_usb_try
        && bundle
            .name
            .as_str()
            .trim()
            .eq_ignore_ascii_case("Greenlight")
    {
        "Upgrade"
    } else {
        "Install"
    }
}

#[inline]
fn confirm_action_labels(kind: ConfirmKind, live_usb_try: bool) -> [&'static str; 3] {
    match kind {
        ConfirmKind::UsbOsBundlePrompt { bundle } if bundle.can_install => [
            "Cancel",
            "Try",
            usb_bundle_install_action_label(&bundle, live_usb_try),
        ],
        ConfirmKind::UsbOsBundlePrompt { .. } => ["Cancel", "Try", ""],
        ConfirmKind::ClearPairings => ["Cancel", "Clear All", ""],
        ConfirmKind::RebootToStock if live_usb_try => ["Cancel", "Restart", ""],
        ConfirmKind::RebootToStock => ["Cancel", "Reboot", ""],
        ConfirmKind::SspPasskey { .. } => ["Cancel", "Pair", ""],
        ConfirmKind::UsbKeyPrompt {
            kind: UsbKeyKind::Update,
            ..
        } => ["Not Now", "Update", ""],
        ConfirmKind::UsbKeyPrompt {
            kind: UsbKeyKind::Reinstall,
            ..
        } => ["Dismiss", "System", ""],
        ConfirmKind::UsbUpdateConfirm {
            kind: UsbKeyKind::Update,
            ..
        } => ["Cancel", "Update", ""],
        ConfirmKind::UsbUpdateConfirm {
            kind: UsbKeyKind::Reinstall,
            ..
        } => ["Cancel", "Reinstall", ""],
        ConfirmKind::MaintenanceReset { .. } => ["Cancel", "Reset", ""],
        ConfirmKind::CriticalWarning { .. } => ["OK", "Details", ""],
        ConfirmKind::AutoScreenOffInfo { .. } => ["Cancel", "Enable", ""],
        ConfirmKind::ForgetHomeWifi => ["Cancel", "Forget", ""],
        ConfirmKind::ApproveSshKey(prompt) if prompt.is_ca_cert => {
            ["Deny", "Allow Once", "Trust This CA"]
        }
        ConfirmKind::ApproveSshKey(_) => ["Deny", "Allow Once", "Always Allow"],
    }
}

impl KodoRenderer {
    /// PASS 8b: Unclipped spatial-split Kodo Focus Confirmation & USB Overlay.
    ///
    /// Background Kawase blur + calibrated radial dark obsidian scrim (`0.58` center -> `0.85` edge,
    /// `1.00 -> 1.09` backdrop Z-zoom) are composited in Pass 3 (`COMPOSITE_FRAG`, `GL_BLEND` OFF ->
    /// zero extra full-screen blended pass on Vivante GC2000). Preempted unconditionally at 0 ms
    /// by FMVSS 111 Reverse.
    pub(in crate::renderer) fn draw_confirm_overlay(
        &mut self,
        f: &KodoFrameState,
        day_boost: f32,
        curtain_vis: f32,
    ) {
        let Some(kind) = f.confirm.active.or(f.confirm.visual) else {
            return;
        };
        let aw = f.confirm.w.clamp(0.0, 1.0);
        if aw <= 0.005 || curtain_vis <= 0.005 {
            return;
        }
        let (fg_t, div_t, light_t) = if f.confirm.active.is_none() {
            // Cohesive dismiss: text, divider, luminous beam, and Pass-3 optical blur dissolve together.
            let u = smoothstep(0.0, 0.96, aw);
            (u, u, u)
        } else {
            (
                smoothstep(0.10, 0.96, aw),
                smoothstep(0.12, 0.88, aw),
                smoothstep(0.24, 1.0, aw),
            )
        };
        let fg_scale = 0.91 + 0.09 * fg_t;
        let ortho_z = scaled_ortho_800x480(fg_scale);
        let a = fg_t * curtain_vis;
        let div_t = div_t * curtain_vis;
        let light_t = light_t * curtain_vis;
        if a <= 0.005 && div_t <= 0.005 {
            return;
        }

        self.ribbons.clear();
        self.text.clear();

        self.draw_confirm_beam_and_divider(f, kind, light_t, div_t, day_boost);
        self.draw_confirm_left_column(f, kind, a, day_boost);
        self.draw_confirm_actions(f, kind, a);

        self.flush_ribbons(&ortho_z, false);
        self.flush_text(&ortho_z, false);
    }

    fn draw_confirm_beam_and_divider(
        &mut self,
        f: &KodoFrameState,
        kind: ConfirmKind,
        light_t: f32,
        div_t: f32,
        day_boost: f32,
    ) {
        let shift_y = confirm_list_shift_y(f.confirm.focus_y);
        let focus_y = f.confirm.focus_y + shift_y;
        let speed = (f.confirm.focus_vel.abs() / 900.0).min(1.0);
        let danger_t = f.confirm.danger.clamp(0.0, 1.0);

        // 1. Full-canvas unclipped Kodo Luminous Beam (>= 30 px clear of x=412 divider)
        if light_t > 0.005 {
            let aura_rgb = [
                0.902 + (0.973 - 0.902) * danger_t,
                0.949 + (0.443 - 0.949) * danger_t,
                1.000 + (0.443 - 1.000) * danger_t,
            ];
            let aura_rx = 78.0 * (1.0 - speed * 0.08) * (0.75 + 0.25 * light_t);
            let aura_ry = 34.0 * (1.0 + speed * 0.24);
            let aura_alpha = (0.17 + 0.05 * danger_t) * light_t * day_boost;
            self.ribbons.push_gaussian_aura(
                CONFIRM_B3_AURA_CX,
                focus_y,
                aura_rx,
                aura_ry,
                [aura_rgb[0], aura_rgb[1], aura_rgb[2], aura_alpha.min(1.0)],
            );

            let beam_rgb = [
                0.941 + (0.973 - 0.941) * danger_t,
                0.969 + (0.443 - 0.969) * danger_t,
                1.000 + (0.443 - 1.000) * danger_t,
            ];
            let beam_y = focus_y + CONFIRM_B3_BEAM_OFFSET_Y;
            let beam_scale_x = (1.0 - speed * 0.16) * (0.50 + 0.50 * light_t);
            let beam_vis = (1.0 - speed * 0.28) * light_t;
            self.ribbons.push_tapered_h_beam(BeamSpec {
                center: (CONFIRM_B3_BEAM_CX, beam_y),
                span_radius: 62.0 * beam_scale_x,
                taper_power: 1.45,
                half_w: 7.0,
                falloff_rate: 0.45,
                color: [
                    beam_rgb[0],
                    beam_rgb[1],
                    beam_rgb[2],
                    ((0.30 + 0.06 * danger_t) * beam_vis * day_boost).min(1.0),
                ],
                steps: 24,
            });
            self.ribbons.push_tapered_h_beam(BeamSpec {
                center: (CONFIRM_B3_BEAM_CX, beam_y),
                span_radius: 58.0 * beam_scale_x,
                taper_power: 1.35,
                half_w: 4.6,
                falloff_rate: 1.25,
                color: [
                    beam_rgb[0],
                    beam_rgb[1],
                    beam_rgb[2],
                    ((0.82 + 0.06 * danger_t) * beam_vis * day_boost).min(1.0),
                ],
                steps: 24,
            });
        }

        // 2. Tapered vertical spatial divider unsheathing from center (`scaleY 0 -> 1`)
        let is_critical_warning = matches!(kind, ConfirmKind::CriticalWarning { .. });
        let div_span = match kind {
            ConfirmKind::CriticalWarning { .. } => 112.0 * div_t,
            ConfirmKind::AutoScreenOffInfo { .. } | ConfirmKind::ApproveSshKey(_) => 124.0 * div_t,
            _ => CONFIRM_B3_DIVIDER_SPAN * div_t,
        };
        if div_t > 0.02 && div_span > 1.0 {
            let div_col = if is_critical_warning {
                [0.988, 0.725, 0.725, (0.28 * div_t * day_boost).min(1.0)]
            } else {
                [0.941, 0.969, 1.0, (0.22 * div_t * day_boost).min(1.0)]
            };
            self.ribbons.push_tapered_v_beam(BeamSpec {
                center: (CONFIRM_B3_DIVIDER_X, 240.0),
                span_radius: div_span,
                taper_power: 1.65,
                half_w: 1.8,
                falloff_rate: 1.60,
                color: div_col,
                steps: 20,
            });
        }
    }

    fn draw_confirm_actions(&mut self, f: &KodoFrameState, kind: ConfirmKind, a: f32) {
        let action_count = kind.action_count();
        let focus_y = f.confirm.focus_y;
        let shift_y = confirm_list_shift_y(focus_y);
        let committed_idx = if f.confirm.active.is_none() {
            f.confirm.committed_idx
        } else {
            None
        };
        let labels = confirm_action_labels(kind, f.lifecycle.live_usb_try);

        // Continuous Gaussian proximity morph (`25 -> 29 px`, `0.62 -> 1.0` alpha, zero X-shift)
        // with subtle spring-driven center-pull translation and committed-dismiss emphasis.
        for idx in 0..action_count {
            let label = labels[idx as usize];
            let base_y = confirm_action_y(action_count, idx);
            let y = base_y + shift_y;
            let dist = (base_y - focus_y).abs();
            let raw_prox = (-(dist * dist) / (2.0 * 34.0 * 34.0)).exp();
            let (prox, sz, alpha_base) = match committed_idx {
                Some(c_idx) if c_idx == idx => (1.0_f32, FONT_CTA + 1.0, 1.0_f32),
                Some(_) => (0.0_f32, FONT_BODY_LG, 0.42_f32),
                None => (
                    raw_prox,
                    FONT_BODY_LG + (FONT_CTA - FONT_BODY_LG) * raw_prox,
                    0.62 + (1.0 - 0.62) * raw_prox,
                ),
            };
            let weight = if prox > 0.55 {
                FontWeight::Medium
            } else {
                FontWeight::Regular
            };
            let is_danger = kind.is_destructive_action(idx);
            let col = if is_danger {
                [
                    0.855 + (0.988 - 0.855) * prox,
                    0.894 + (0.647 - 0.894) * prox,
                    0.941 + (0.647 - 0.941) * prox,
                    alpha_base * a,
                ]
            } else {
                [
                    0.855 + (1.0 - 0.855) * prox,
                    0.894 + (1.0 - 0.894) * prox,
                    0.941 + (1.0 - 0.941) * prox,
                    alpha_base * a,
                ]
            };
            self.text.push_truncated(
                label,
                CONFIRM_B3_ACTION_MAX_W,
                [CONFIRM_B3_ACTION_TEXT_X, y],
                weight,
                sz,
                TextAlign::Left,
                col,
            );
        }
    }
}
