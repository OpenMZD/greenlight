//! PASS 8 / 8a / 8b: Unified Top Bar, Volume Veil, Lifecycle Progress, and Focus Confirmations.

mod confirm;
mod lifecycle;
mod top_bar;
mod volume;

#[cfg(test)]
pub(crate) use confirm::{
    AUTO_SCREEN_OFF_INFO_LINES, AUTO_SCREEN_OFF_INFO_TITLE, usb_bundle_install_action_label,
};

/// Pure Z-depth orthographic 800x480 projection scaled cleanly around screen center `(400, 240)`
/// (zero horizontal `translateX` drift, bit-exact match with `ORTHO_800X480` at `scale == 1.0`).
#[inline]
pub(super) fn scaled_ortho_800x480(scale: f32) -> [f32; 16] {
    [
        (2.0 * scale) / 800.0,
        0.0,
        0.0,
        0.0,
        0.0,
        (-2.0 * scale) / 480.0,
        0.0,
        0.0,
        0.0,
        0.0,
        -1.0,
        0.0,
        -scale,
        scale,
        0.0,
        1.0,
    ]
}
