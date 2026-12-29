//! PASS 8b: Spatial-split Z-depth Focus Confirmation, Pairing, USB, and Critical Warning modal.

use core::fmt::Write;

use super::scaled_ortho_800x480;
use crate::layout::confirm_action_y;
use crate::msdf::{FontWeight, TextAlign, TextBatcher};
use crate::renderer::KodoRenderer;
use crate::renderer::geometry::{BeamSpec, smoothstep};
use crate::renderer::telltales::{RGB_WARN_CRIT_SPINE, RGB_WARN_CRIT_TEXT, push_telltale_icon};
use crate::state::{
    ConfirmKind, KodoFrameState, UsbKeyKind, UsbOsBundleUi, WarningId, format_ssp_passkey,
};
use crate::tokens::{
    CONFIRM_B3_ACTION_MAX_W, CONFIRM_B3_ACTION_TEXT_X, CONFIRM_B3_AURA_CX, CONFIRM_B3_BEAM_CX,
    CONFIRM_B3_BEAM_OFFSET_Y, CONFIRM_B3_DIVIDER_SPAN, CONFIRM_B3_DIVIDER_X, CONFIRM_B3_LEFT_MAX_W,
    CONFIRM_B3_LEFT_X, CONFIRM_B3_META_Y, CONFIRM_B3_TITLE_Y, FONT_ACTION, FONT_BODY_LG,
    FONT_CAPTION, FONT_CONFIRM_TITLE, FONT_CTA, FONT_HEADING, FONT_MICRO, RGB_WHITE, rgba,
};

pub(crate) const AUTO_SCREEN_OFF_INFO_TITLE: &str = "Night Auto Screen-Off";
pub(crate) const AUTO_SCREEN_OFF_INFO_LINES: [&str; 3] = [
    "Turns the screen off after idle time in Night mode.",
    "Touch, Commander, or Reverse wakes it instantly (first input wakes only).",
    "Wake for Nav wakes only within 0.3 mi of a turn.",
];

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

/// Fit long confirmation titles cleanly between `FONT_CONFIRM_TITLE` (40 px) and
/// `FONT_HEADING` (32 px) before falling back to ellipsis truncation.
#[inline]
fn fit_confirm_title_px(text: &TextBatcher, title: &str) -> f32 {
    let full_w = text.measure_width(title, FontWeight::Medium, FONT_CONFIRM_TITLE);
    if full_w <= CONFIRM_B3_LEFT_MAX_W {
        FONT_CONFIRM_TITLE
    } else {
        (FONT_CONFIRM_TITLE * (CONFIRM_B3_LEFT_MAX_W / full_w))
            .floor()
            .clamp(FONT_HEADING, FONT_CONFIRM_TITLE)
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
        let focus_y = f.confirm.focus_y;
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
            ConfirmKind::AutoScreenOffInfo { .. } => 124.0 * div_t,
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

    fn draw_confirm_left_column(
        &mut self,
        f: &KodoFrameState,
        kind: ConfirmKind,
        a: f32,
        day_boost: f32,
    ) {
        let meta_col = [0.808, 0.855, 0.918, 0.70 * a];
        match kind {
            ConfirmKind::UsbOsBundlePrompt { bundle } => {
                self.push_confirm_title(bundle.name.as_str(), a);
                self.str_buf.clear();
                if bundle.version.is_empty() {
                    let _ = write!(self.str_buf, "USB");
                } else {
                    let _ = write!(self.str_buf, "{} · USB", bundle.version.as_str());
                }
                self.push_confirm_meta_buf(meta_col);
            }
            ConfirmKind::ClearPairings => {
                self.push_confirm_title("Clear Pairings?", a);
                self.text.push_truncated(
                    "Removes saved phones",
                    CONFIRM_B3_LEFT_MAX_W,
                    [CONFIRM_B3_LEFT_X, CONFIRM_B3_META_Y],
                    FontWeight::Regular,
                    FONT_CAPTION,
                    TextAlign::Left,
                    meta_col,
                );
            }
            ConfirmKind::RebootToStock => {
                let (title, sub) = if f.lifecycle.live_usb_try {
                    ("Mazda Connect?", "Restarts into Mazda Connect")
                } else {
                    ("Reboot to Stock?", "One-time boot")
                };
                self.push_confirm_title(title, a);
                let sub_max_w = CONFIRM_B3_LEFT_MAX_W + 16.0;
                let sub_px = if self
                    .text
                    .measure_width(sub, FontWeight::Regular, FONT_CAPTION)
                    <= sub_max_w
                {
                    FONT_CAPTION
                } else {
                    FONT_MICRO
                };
                self.text.push_truncated(
                    sub,
                    sub_max_w,
                    [CONFIRM_B3_LEFT_X, CONFIRM_B3_META_Y],
                    FontWeight::Regular,
                    sub_px,
                    TextAlign::Left,
                    meta_col,
                );
            }
            ConfirmKind::SspPasskey {
                passkey,
                device_name,
            } => {
                let formatted = format_ssp_passkey(passkey);
                self.text.push_truncated(
                    formatted.as_str(),
                    CONFIRM_B3_LEFT_MAX_W,
                    [CONFIRM_B3_LEFT_X, CONFIRM_B3_TITLE_Y - 6.0],
                    FontWeight::Semibold,
                    56.0,
                    TextAlign::Left,
                    rgba(RGB_WHITE, a),
                );
                self.str_buf.clear();
                if device_name.is_empty() {
                    let _ = write!(self.str_buf, "Bluetooth Pairing");
                } else {
                    let _ = write!(self.str_buf, "Pair · {}", device_name.as_str());
                }
                self.text.push_truncated(
                    self.str_buf.as_str(),
                    CONFIRM_B3_LEFT_MAX_W,
                    [CONFIRM_B3_LEFT_X, CONFIRM_B3_META_Y + 8.0],
                    FontWeight::Regular,
                    FONT_CAPTION,
                    TextAlign::Left,
                    meta_col,
                );
            }
            ConfirmKind::UsbKeyPrompt {
                kind: usb_kind,
                version,
            } => {
                self.push_confirm_title("Greenlight", a);
                self.str_buf.clear();
                match usb_kind {
                    UsbKeyKind::Update if !version.is_empty() => {
                        let _ = write!(self.str_buf, "{} · USB Key", version.as_str());
                    }
                    UsbKeyKind::Update => {
                        let _ = write!(self.str_buf, "Update · USB Key");
                    }
                    UsbKeyKind::Reinstall => {
                        let _ = write!(self.str_buf, "Already up to date · USB");
                    }
                }
                self.push_confirm_meta_buf(meta_col);
            }
            ConfirmKind::UsbUpdateConfirm {
                kind: usb_kind,
                version,
            } => {
                let title = match usb_kind {
                    UsbKeyKind::Update => "Update Greenlight?",
                    UsbKeyKind::Reinstall => "Reinstall?",
                };
                self.push_confirm_title(title, a);
                self.str_buf.clear();
                if usb_kind == UsbKeyKind::Update && !version.is_empty() {
                    let _ = write!(self.str_buf, "{} · Keep ignition on", version.as_str());
                } else {
                    let _ = write!(self.str_buf, "Keep ignition on");
                }
                self.push_confirm_meta_buf(meta_col);
            }
            ConfirmKind::MaintenanceReset { title, detail, .. } => {
                self.push_confirm_title(title, a);
                self.text.push_wrapped(
                    detail,
                    crate::msdf::TextWrap {
                        max_w: CONFIRM_B3_LEFT_MAX_W + 16.0,
                        max_lines: 2,
                        line_height: 28.0,
                    },
                    [CONFIRM_B3_LEFT_X, CONFIRM_B3_META_Y],
                    FontWeight::Regular,
                    FONT_MICRO,
                    TextAlign::Left,
                    meta_col,
                );
            }
            ConfirmKind::CriticalWarning { id } => {
                self.draw_confirm_critical_warning(id, a, day_boost);
            }
            ConfirmKind::AutoScreenOffInfo { .. } => {
                self.draw_confirm_auto_screen_off_info(a);
            }
        }
    }

    #[inline]
    fn push_confirm_title(&mut self, title: &str, a: f32) {
        let title_px = fit_confirm_title_px(&self.text, title);
        self.text.push_truncated(
            title,
            CONFIRM_B3_LEFT_MAX_W,
            [CONFIRM_B3_LEFT_X, CONFIRM_B3_TITLE_Y],
            FontWeight::Medium,
            title_px,
            TextAlign::Left,
            rgba(RGB_WHITE, a),
        );
    }

    #[inline]
    fn push_confirm_meta_buf(&mut self, meta_col: [f32; 4]) {
        self.text.push_truncated(
            self.str_buf.as_str(),
            CONFIRM_B3_LEFT_MAX_W,
            [CONFIRM_B3_LEFT_X, CONFIRM_B3_META_Y],
            FontWeight::Regular,
            FONT_CAPTION,
            TextAlign::Left,
            meta_col,
        );
    }

    fn draw_confirm_critical_warning(&mut self, id: WarningId, a: f32, day_boost: f32) {
        let spec = id.spec();
        self.ribbons.push_radial_glow(
            168.0,
            224.0,
            210.0,
            0.024,
            rgba(RGB_WARN_CRIT_SPINE, (0.11 * a * day_boost).min(1.0)),
        );
        self.ribbons.push_radial_glow(
            78.0,
            152.0,
            36.0,
            0.09,
            rgba(RGB_WARN_CRIT_SPINE, (0.28 * a * day_boost).min(1.0)),
        );
        push_telltale_icon(
            &mut self.ribbons,
            spec.icon,
            78.0,
            152.0,
            36.0,
            2.3,
            rgba(RGB_WARN_CRIT_SPINE, a),
        );
        self.text.push_truncated(
            spec.eyebrow,
            276.0,
            [110.0, 153.0],
            FontWeight::Semibold,
            18.0,
            TextAlign::Left,
            rgba(RGB_WARN_CRIT_SPINE, a),
        );
        let left_max_w = CONFIRM_B3_LEFT_MAX_W + 12.0; // x=56..388 (24 px clear of divider)
        let title_w = self
            .text
            .measure_width(spec.title, FontWeight::Semibold, 26.0);
        let title_px = if title_w <= left_max_w {
            26.0
        } else {
            (26.0 * (left_max_w / title_w)).floor().clamp(22.0, 26.0)
        };
        self.text.push_truncated(
            spec.title,
            left_max_w,
            [CONFIRM_B3_LEFT_X, 206.0],
            FontWeight::Semibold,
            title_px,
            TextAlign::Left,
            rgba(RGB_WHITE, a),
        );
        self.text.push_wrapped(
            spec.action,
            crate::msdf::TextWrap {
                max_w: left_max_w,
                max_lines: 2,
                line_height: 30.0,
            },
            [CONFIRM_B3_LEFT_X, 250.0],
            FontWeight::Regular,
            FONT_MICRO,
            TextAlign::Left,
            rgba(RGB_WARN_CRIT_TEXT, 0.92 * a),
        );
        self.text.push_truncated(
            "Saved in Maintenance › Warnings",
            left_max_w,
            [CONFIRM_B3_LEFT_X, 330.0],
            FontWeight::Regular,
            18.0,
            TextAlign::Left,
            [148.0 / 255.0, 163.0 / 255.0, 184.0 / 255.0, 0.76 * a],
        );
    }

    fn draw_confirm_auto_screen_off_info(&mut self, a: f32) {
        // x=56..392 leaves 20 px clear of the x=412 vertical spatial divider.
        let left_max_w = CONFIRM_B3_LEFT_MAX_W + 16.0;
        let title_w =
            self.text
                .measure_width(AUTO_SCREEN_OFF_INFO_TITLE, FontWeight::Medium, FONT_HEADING);
        let title_px = if title_w <= left_max_w {
            FONT_HEADING
        } else {
            (FONT_HEADING * (left_max_w / title_w))
                .floor()
                .clamp(FONT_ACTION, FONT_HEADING)
        };
        self.text.push_truncated(
            AUTO_SCREEN_OFF_INFO_TITLE,
            left_max_w,
            [CONFIRM_B3_LEFT_X, 126.0],
            FontWeight::Medium,
            title_px,
            TextAlign::Left,
            rgba(RGB_WHITE, a),
        );
        let line_h = 27.0;
        let para_gap = 12.0;
        let mut cur_y = 172.0;
        for (i, para) in AUTO_SCREEN_OFF_INFO_LINES.iter().enumerate() {
            let col = if i == 0 {
                [0.87, 0.91, 0.96, 0.88 * a]
            } else {
                [0.808, 0.855, 0.918, 0.78 * a]
            };
            let drawn = self.text.push_wrapped(
                para,
                crate::msdf::TextWrap {
                    max_w: left_max_w,
                    max_lines: 3,
                    line_height: line_h,
                },
                [CONFIRM_B3_LEFT_X, cur_y],
                FontWeight::Regular,
                FONT_MICRO,
                TextAlign::Left,
                col,
            );
            cur_y += (drawn.max(1) as f32) * line_h + para_gap;
        }
    }

    fn draw_confirm_actions(&mut self, f: &KodoFrameState, kind: ConfirmKind, a: f32) {
        let action_count = kind.action_count();
        let focus_y = f.confirm.focus_y;
        let labels = confirm_action_labels(kind, f.lifecycle.live_usb_try);

        // Continuous Gaussian proximity morph (`25 -> 29 px`, `0.62 -> 1.0` alpha, zero X-shift)
        for idx in 0..action_count {
            let label = labels[idx as usize];
            let y = confirm_action_y(action_count, idx);
            let dist = (y - focus_y).abs();
            let prox = (-(dist * dist) / (2.0 * 34.0 * 34.0)).exp();
            let sz = FONT_BODY_LG + (FONT_CTA - FONT_BODY_LG) * prox;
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
                    (0.62 + (1.0 - 0.62) * prox) * a,
                ]
            } else {
                [
                    0.855 + (1.0 - 0.855) * prox,
                    0.894 + (1.0 - 0.894) * prox,
                    0.941 + (1.0 - 0.941) * prox,
                    (0.62 + (1.0 - 0.62) * prox) * a,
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
