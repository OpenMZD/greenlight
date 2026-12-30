// SPDX-License-Identifier: GPL-3.0-or-later
//! Greenlight OS Kodo Obsidian v1.3 GLES2 Host (`greenlightd`).
//!
//! Bridges `greenlight-daemon` (`/run/mzd/*` binary protocol + zero-copy DMABUF via
//! `mzd-dmabuf-egl` + display surface via `mzd-display::GlDisplay`) with `greenlight-kodo`
//! (`KodoRenderer`, `KodoEngine`), composing private-field [`CarPlayDmabufPool`] and
//! [`CameraDmabufPool`] owners with strict GL/EGL/DRM drop ordering.

mod camera_dmabuf;
mod carplay_dmabuf;
mod carplay_dmabuf_helpers;
mod dmabuf_ipc;
pub mod linux_gles;

#[cfg(test)]
mod tests;

pub use dmabuf_ipc::PacedDmabufClient;

use crate::input::UiViewTarget;
use greenlight_kodo::state::{
    AudioSource, CAT_CARPLAY, CAT_DISPLAY, CAT_SYSTEM, KodoEngine, KodoInput, Screen,
    SettingCategoryId, SettingsZone,
};

/// Apply a `glctl` / UDP `UiEvent::SetView(UiViewTarget)` command directly onto `KodoEngine`.
///
/// Strictly bounded and guarded against FMVSS 111 hardware Reverse preemption:
/// if `KodoEngine` refuses to leave `Screen::Reverse`, no stepping loop executes.
pub fn apply_daemon_view_to_kodo(engine: &mut KodoEngine, view: UiViewTarget, now_s: f64) {
    match view {
        UiViewTarget::Screen(screen) => {
            engine.handle_input(KodoInput::GoScreen(screen), now_s);
        }
        UiViewTarget::Settings(cat_id) => {
            engine.handle_input(KodoInput::GoScreen(Screen::Settings), now_s);
            if engine.frame().screen != Screen::Settings
                || engine.frame().set_zone != SettingsZone::Rail
            {
                return;
            }
            let fallback = match cat_id {
                SettingCategoryId::Display => CAT_DISPLAY,
                SettingCategoryId::System => CAT_SYSTEM,
                _ => CAT_CARPLAY,
            };
            let target_cat = engine.category_index(cat_id).unwrap_or(fallback);
            let cur_cat = engine.frame().set_cat_idx;
            let step = if target_cat > cur_cat { 1 } else { -1 };
            for _ in 0..cur_cat.abs_diff(target_cat).min(6) {
                if engine.frame().screen != Screen::Settings
                    || engine.frame().set_zone != SettingsZone::Rail
                {
                    break;
                }
                engine.handle_input(KodoInput::CommanderRotate(step), now_s);
            }
        }
    }
}

/// Apply `glctl radio on/off` onto `KodoEngine`.
pub fn apply_radio_mode_to_kodo(engine: &mut KodoEngine, radio_on: bool, now_s: f64) {
    engine.handle_input(KodoInput::GoScreen(Screen::Fm), now_s);
    engine.handle_input(
        KodoInput::SetAudioSource(if radio_on {
            AudioSource::Fm
        } else {
            AudioSource::Usb
        }),
        now_s,
    );
}
