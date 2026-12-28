//! PASS 8c: Full-obsidian Lifecycle Operation Progress, Completion, and Failure overlays.

use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::geometry::{BeamSpec, SilkWaveStyle};
use crate::renderer::{KodoRenderer, ORTHO_800X480};
use crate::state::{KodoFrameState, LifecycleOpKind, LifecycleOpState};
use crate::tokens::{
    CONFIRM_ACTION_Y, FONT_BODY, FONT_CAPTION, FONT_CTA, FONT_OVERLAY_HERO, HINGE_HOME_Y,
    OVERLAY_HERO_Y, RGB_CRIMSON_DANGER, RGB_TEXT_HINT, RGB_TEXT_SUB, RGB_WHITE, SCREEN_CENTER_X,
    STROKE_HAIRLINE, STROKE_STANDARD, rgba,
};

impl KodoRenderer {
    /// PASS 8c: Pure-obsidian (`#000000`) Lifecycle Progress / Complete / Failed screen.
    /// Reuses existing `RibbonBatcher` + `TextBatcher` (zero extra shaders, FBOs, or allocs).
    pub(in crate::renderer) fn draw_lifecycle_op_overlay(
        &mut self,
        f: &KodoFrameState,
        day_boost: f32,
    ) {
        self.ribbons.clear();
        self.text.clear();

        match f.lifecycle_op_visible {
            LifecycleOpState::Idle => return,
            LifecycleOpState::InProgress { op, progress_pct } => {
                self.draw_lifecycle_in_progress(f, op, progress_pct, day_boost);
            }
            LifecycleOpState::Complete { op } => {
                self.draw_lifecycle_complete(f, op, day_boost);
            }
            LifecycleOpState::Failed { op, reason, detail } => {
                let sub = if !detail.is_empty() {
                    detail.as_str()
                } else if let Some(r) = reason {
                    r.failed_subtext()
                } else {
                    "Safety check tripped  ·  Try again when parked"
                };
                self.draw_lifecycle_failed(f, op, sub, day_boost);
            }
        }

        self.flush_ribbons(&ORTHO_800X480, false);
        self.flush_text(&ORTHO_800X480, false);
    }

    fn draw_lifecycle_in_progress(
        &mut self,
        f: &KodoFrameState,
        op: LifecycleOpKind,
        progress_pct: Option<u8>,
        day_boost: f32,
    ) {
        let (ctx, hero, sub, rgb) = match op {
            LifecycleOpKind::BootOptions => (
                "Boot Options",
                "Opening Boot Options…",
                "Starting Mazda Boot Menu…",
                [0.52, 0.88, 0.96],
            ),
            LifecycleOpKind::Uninstall => (
                "Restore Factory",
                "Restoring Factory Mazda…",
                "Do not turn off ignition",
                RGB_CRIMSON_DANGER,
            ),
            LifecycleOpKind::UsbUpdate => (
                "System Update",
                "Upgrading Greenlight…",
                "Do not turn off ignition or remove USB",
                [0.52, 0.88, 0.96],
            ),
            LifecycleOpKind::RebootToStock if f.lifecycle.live_usb_try => (
                "Mazda Connect",
                "Returning to Mazda Connect…",
                "Starting Mazda Connect…",
                [0.98, 0.84, 0.56],
            ),
            LifecycleOpKind::RebootToStock => (
                "Dual-Boot  ·  Stock Mazda",
                "Rebooting to Stock Mazda…",
                "One-time boot  ·  Next ignition returns to Greenlight",
                [0.98, 0.84, 0.56],
            ),
        };

        self.text.push_text(
            ctx,
            SCREEN_CENTER_X,
            116.0,
            FontWeight::Regular,
            FONT_BODY,
            TextAlign::Center,
            rgba(RGB_TEXT_SUB, 1.0),
        );
        self.text.push_text(
            hero,
            SCREEN_CENTER_X,
            OVERLAY_HERO_Y,
            FontWeight::Medium,
            FONT_OVERLAY_HERO,
            TextAlign::Center,
            rgba(RGB_WHITE, 1.0),
        );

        if let Some(pct) = progress_pct {
            let frac = (pct.min(100) as f32) / 100.0;
            // Determinate silk progress track at y=266 spanning x=180..620 (440 px)
            self.ribbons.push_segment(
                (180.0, HINGE_HOME_Y),
                (620.0, HINGE_HOME_Y),
                STROKE_STANDARD,
                rgba(rgb, 0.22),
                true,
            );
            if frac > 0.005 {
                let tip_x = 180.0 + 440.0 * frac;
                self.ribbons.push_segment(
                    (180.0, HINGE_HOME_Y),
                    (tip_x, HINGE_HOME_Y),
                    2.8,
                    rgba(rgb, (0.96 * day_boost).min(1.0)),
                    true,
                );
                self.ribbons.push_disc(
                    tip_x,
                    HINGE_HOME_Y,
                    9.0,
                    rgba(rgb, (0.24 * day_boost).min(1.0)),
                );
                self.ribbons.push_disc(
                    tip_x,
                    HINGE_HOME_Y,
                    4.8,
                    [1.0, 0.92, 0.92, (0.96 * day_boost).min(1.0)],
                );
            }
        } else {
            // Calm indeterminate silk shimmer along y=266
            self.ribbons.push_woven_silk_wave(SilkWaveStyle {
                base_y: HINGE_HOME_Y,
                focus_x: SCREEN_CENTER_X,
                amp_scale: 0.24,
                t_sec: f.time_s,
                base_rgb: rgb,
                cp_wave: STROKE_STANDARD,
                alpha: (0.78 * day_boost).min(1.0),
            });
        }

        self.text.push_truncated(
            sub,
            720.0,
            SCREEN_CENTER_X,
            312.0,
            FontWeight::Regular,
            FONT_CAPTION,
            TextAlign::Center,
            rgba(RGB_TEXT_HINT, 1.0),
        );
    }

    fn draw_lifecycle_complete(&mut self, f: &KodoFrameState, op: LifecycleOpKind, day_boost: f32) {
        let (ctx, hero, sub) = match op {
            LifecycleOpKind::BootOptions => (
                "Boot Options",
                "Boot Options Ready",
                "Restarting into Boot Menu…",
            ),
            LifecycleOpKind::Uninstall => (
                "Restore Factory",
                "Factory Mazda Restored",
                "Restarting Mazda Connect…",
            ),
            LifecycleOpKind::UsbUpdate => (
                "System Update",
                "Greenlight Updated",
                "Restarting Greenlight…",
            ),
            LifecycleOpKind::RebootToStock if f.lifecycle.live_usb_try => {
                ("Mazda Connect", "Restarting", "Starting Mazda Connect…")
            }
            LifecycleOpKind::RebootToStock => (
                "Dual-Boot  ·  Stock Mazda",
                "Switching to Stock Mazda",
                "Restarting Mazda Connect…",
            ),
        };

        self.text.push_text(
            ctx,
            SCREEN_CENTER_X,
            116.0,
            FontWeight::Regular,
            FONT_BODY,
            TextAlign::Center,
            rgba(RGB_TEXT_SUB, 1.0),
        );
        self.text.push_text(
            hero,
            SCREEN_CENTER_X,
            OVERLAY_HERO_Y,
            FontWeight::Medium,
            FONT_OVERLAY_HERO,
            TextAlign::Center,
            rgba(RGB_WHITE, 1.0),
        );
        self.ribbons.push_tinted_curved_horizon(
            HINGE_HOME_Y,
            19.0,
            [0.64, 0.96, 0.82],
            None,
            1.0,
            day_boost,
        );
        self.text.push_text(
            sub,
            SCREEN_CENTER_X,
            312.0,
            FontWeight::Regular,
            FONT_CAPTION,
            TextAlign::Center,
            rgba(RGB_TEXT_HINT, 1.0),
        );
    }

    fn draw_lifecycle_failed(
        &mut self,
        f: &KodoFrameState,
        op: LifecycleOpKind,
        sub: &str,
        day_boost: f32,
    ) {
        let ctx = match op {
            LifecycleOpKind::BootOptions => "Boot Options Canceled",
            LifecycleOpKind::Uninstall => "Restore Canceled",
            LifecycleOpKind::UsbUpdate => "Update Canceled",
            LifecycleOpKind::RebootToStock if f.lifecycle.live_usb_try => "Restart Canceled",
            LifecycleOpKind::RebootToStock => "Reboot Canceled",
        };

        self.text.push_text(
            ctx,
            SCREEN_CENTER_X,
            116.0,
            FontWeight::Regular,
            FONT_BODY,
            TextAlign::Center,
            rgba(RGB_TEXT_SUB, 1.0),
        );
        self.text.push_text(
            "Greenlight Unchanged",
            SCREEN_CENTER_X,
            OVERLAY_HERO_Y,
            FontWeight::Medium,
            FONT_OVERLAY_HERO,
            TextAlign::Center,
            rgba(RGB_WHITE, 1.0),
        );
        self.ribbons.push_tinted_curved_horizon(
            HINGE_HOME_Y,
            19.0,
            [0.98, 0.84, 0.56],
            None,
            1.0,
            day_boost,
        );
        self.text.push_truncated(
            sub,
            720.0,
            SCREEN_CENTER_X,
            312.0,
            FontWeight::Regular,
            FONT_CAPTION,
            TextAlign::Center,
            rgba(RGB_TEXT_HINT, 1.0),
        );

        // Single centered action [Done] at (400, 388)
        self.ribbons.push_gaussian_aura(
            SCREEN_CENTER_X,
            390.0,
            88.0,
            36.0,
            [0.95, 0.97, 1.0, 0.14],
        );
        self.ribbons.push_tapered_h_beam(BeamSpec {
            center: (SCREEN_CENTER_X, 416.0),
            span_radius: 70.0,
            taper_power: STROKE_HAIRLINE,
            half_w: 4.6,
            falloff_rate: 1.25,
            color: [0.95, 0.97, 1.0, (0.86 * day_boost).min(1.0)],
            steps: 28,
        });
        self.text.push_text(
            "Done",
            SCREEN_CENTER_X,
            CONFIRM_ACTION_Y,
            FontWeight::Medium,
            FONT_CTA,
            TextAlign::Center,
            rgba(RGB_WHITE, 1.0),
        );
    }
}
