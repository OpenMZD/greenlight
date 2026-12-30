//! Left-column contextual title, metadata, and warning copy for PASS 8b Focus Confirmation modals.

use core::fmt::Write;

use crate::msdf::{FontWeight, TextAlign, TextBatcher};
use crate::renderer::KodoRenderer;
use crate::renderer::telltales::{RGB_WARN_CRIT_SPINE, RGB_WARN_CRIT_TEXT, push_telltale_icon};
use crate::state::{
    ConfirmKind, DevSshAuthPromptUi, KodoFrameState, UsbKeyKind, WarningId, format_ssp_passkey,
};
use crate::tokens::{
    CONFIRM_B3_LEFT_MAX_W, CONFIRM_B3_LEFT_X, CONFIRM_B3_META_Y, CONFIRM_B3_TITLE_Y, FONT_ACTION,
    FONT_CAPTION, FONT_CONFIRM_TITLE, FONT_HEADING, FONT_MICRO, RGB_ICE_CYAN, RGB_WHITE, rgba,
};

pub(crate) const AUTO_SCREEN_OFF_INFO_TITLE: &str = "Night Auto Screen-Off";
pub(crate) const AUTO_SCREEN_OFF_INFO_LINES: [&str; 3] = [
    "Turns the screen off after idle time in Night mode.",
    "Touch, Commander, or Reverse wakes it instantly (first input wakes only).",
    "Wake for Nav wakes only within 0.3 mi of a turn.",
];
pub(crate) const FORGET_HOME_WIFI_DETAIL: &str =
    "Removes saved Wi-Fi networks, certificates, and SSH keys.";
/// Expanded left-column text width (`336 px`, leaving `12 px` clear of the `x = 412` divider)
/// used by wrapped confirmation details and ADB-style SSH Key/CA approval prompts.
pub(crate) const SSH_AUTH_LEFT_MAX_W: f32 = CONFIRM_B3_LEFT_MAX_W + 16.0;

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

/// Fit SSH Key/CA approval titles cleanly down to `FONT_ACTION` (26 px) within `max_w` (`336 px`)
/// so `"Allow SSH Certificate?"` renders untruncated at `30 px` (`328.8 px <= 336 px`).
#[inline]
pub(crate) fn fit_ssh_auth_title_px(text: &TextBatcher, title: &str, max_w: f32) -> f32 {
    let full_w = text.measure_width(title, FontWeight::Medium, FONT_CONFIRM_TITLE);
    if full_w <= max_w {
        FONT_CONFIRM_TITLE
    } else {
        (FONT_CONFIRM_TITLE * (max_w / full_w))
            .floor()
            .clamp(FONT_ACTION, FONT_CONFIRM_TITLE)
    }
}

/// Split an unbroken `SHA256:...` fingerprint across up to 4 UTF-8-safe lines fitting `max_w`
/// (normal 50-char base64 fingerprints use 3 lines; pathological all-`W` worst cases use 4).
pub(crate) fn split_fingerprint_lines<'a>(
    text: &TextBatcher,
    fp: &'a str,
    max_w: f32,
) -> [&'a str; 4] {
    let mut lines = [""; 4];
    let mut rem = fp;
    for line_slot in lines.iter_mut().take(3) {
        if rem.is_empty() {
            break;
        }
        if text.measure_width(rem, FontWeight::Regular, FONT_MICRO) <= max_w {
            *line_slot = rem;
            rem = "";
            break;
        }
        let mut split_at = 0usize;
        for (byte_idx, ch) in rem.char_indices() {
            let next_end = byte_idx + ch.len_utf8();
            if text.measure_width(&rem[..next_end], FontWeight::Regular, FONT_MICRO) > max_w {
                break;
            }
            split_at = next_end;
        }
        if split_at == 0 {
            // Guarantee forward progress even if a single glyph somehow exceeded `max_w`.
            split_at = rem.chars().next().map_or(rem.len(), char::len_utf8);
        }
        let (head, tail) = rem.split_at(split_at);
        *line_slot = head;
        rem = tail;
    }
    lines[3] = rem;
    lines
}

impl KodoRenderer {
    pub(super) fn draw_confirm_left_column(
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
                self.push_confirm_wrapped_detail(title, detail, a, meta_col);
            }
            ConfirmKind::CriticalWarning { id } => {
                self.draw_confirm_critical_warning(id, a, day_boost);
            }
            ConfirmKind::AutoScreenOffInfo { .. } => {
                self.draw_confirm_auto_screen_off_info(a);
            }
            ConfirmKind::ForgetHomeWifi => {
                self.push_confirm_wrapped_detail(
                    "Forget Saved Wi-Fi?",
                    FORGET_HOME_WIFI_DETAIL,
                    a,
                    meta_col,
                );
            }
            ConfirmKind::ApproveSshKey(prompt) => {
                self.draw_confirm_ssh_auth(prompt, a, meta_col);
            }
        }
    }

    fn draw_confirm_ssh_auth(&mut self, prompt: DevSshAuthPromptUi, a: f32, meta_col: [f32; 4]) {
        let max_w = SSH_AUTH_LEFT_MAX_W;
        let title = if prompt.is_ca_cert {
            "Allow SSH Certificate?"
        } else {
            "Allow SSH Access?"
        };
        let title_px = fit_ssh_auth_title_px(&self.text, title, max_w);
        self.text.push_truncated(
            title,
            max_w,
            [CONFIRM_B3_LEFT_X, 164.0],
            FontWeight::Medium,
            title_px,
            TextAlign::Left,
            rgba(RGB_WHITE, a),
        );

        self.str_buf.clear();
        if prompt.is_ca_cert {
            if prompt.principal_hint.is_empty() {
                let _ = write!(self.str_buf, "OpenSSH CA Certificate");
            } else {
                let _ = write!(self.str_buf, "CA · {}", prompt.principal_hint.as_str());
            }
        } else {
            let kt = if prompt.key_type.is_empty() {
                "SSH Public Key"
            } else {
                prompt.key_type.as_str()
            };
            if prompt.principal_hint.is_empty() {
                let _ = write!(self.str_buf, "{kt}");
            } else {
                let _ = write!(self.str_buf, "{kt} · {}", prompt.principal_hint.as_str());
            }
        }
        self.text.push_truncated(
            self.str_buf.as_str(),
            max_w,
            [CONFIRM_B3_LEFT_X, 224.0],
            FontWeight::Medium,
            FONT_CAPTION,
            TextAlign::Left,
            rgba(RGB_ICE_CYAN, 0.94 * a),
        );

        let fp = prompt.fingerprint.as_str();
        if !fp.is_empty() {
            let fp_col = [0.92, 0.95, 0.98, 0.92 * a];
            let lines = split_fingerprint_lines(&self.text, fp, max_w);
            for (idx, line) in lines.iter().enumerate() {
                if line.is_empty() {
                    continue;
                }
                let y = 264.0 + (idx as f32) * 27.0;
                if idx < 3 {
                    self.text.push_text(
                        line,
                        CONFIRM_B3_LEFT_X,
                        y,
                        FontWeight::Regular,
                        FONT_MICRO,
                        TextAlign::Left,
                        fp_col,
                    );
                } else {
                    self.text.push_truncated(
                        line,
                        max_w,
                        [CONFIRM_B3_LEFT_X, y],
                        FontWeight::Regular,
                        FONT_MICRO,
                        TextAlign::Left,
                        fp_col,
                    );
                }
            }
        } else {
            self.text.push_text(
                "Verify key fingerprint on your host",
                CONFIRM_B3_LEFT_X,
                264.0,
                FontWeight::Regular,
                FONT_MICRO,
                TextAlign::Left,
                meta_col,
            );
        }
    }

    fn push_confirm_wrapped_detail(
        &mut self,
        title: &str,
        detail: &str,
        a: f32,
        meta_col: [f32; 4],
    ) {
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
}
