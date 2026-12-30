//! Settings action row and inline paired-phone Connect / Forget strip renderers.

use super::SettingsPaneContext;
use super::rows::RowDrawStyle;
use crate::layout::{PHONE_INLINE_ACTION_DY, PHONE_INLINE_FORGET_X, PHONE_INLINE_PRIMARY_X};
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::geometry::BeamSpec;
use crate::renderer::{KodoRenderer, day_mix};
use crate::state::{
    DevLiveSshState, DevUploadState, KodoEngine, KodoFrameState, SettingRow, SettingRowId,
};
use crate::tokens::{
    FONT_BODY, FONT_BODY_LG, FONT_CAPTION, FONT_ROW_TITLE, RGB_AMBER_WARM, RGB_ICE_CYAN,
    RGB_MINT_CONNECTED, RGB_MINT_GLOW, RGB_TEXT_BODY, RGB_TEXT_HINT, RGB_WHITE, ROW_VALUE_RIGHT_X,
    STROKE_HAIRLINE, rgba,
};

#[derive(Clone, Copy)]
enum PhoneLinkState {
    Connected,
    Connecting,
    Idle,
}

impl KodoRenderer {
    pub(super) fn draw_setting_action(
        &mut self,
        engine: &KodoEngine,
        f: &KodoFrameState,
        ctx: &SettingsPaneContext,
        row: &SettingRow,
        style: RowDrawStyle,
        disabled_badge: Option<&str>,
        hint: &str,
    ) {
        if let Some(badge) = disabled_badge {
            self.text.push_text(
                badge,
                732.0,
                style.y,
                FontWeight::Regular,
                FONT_CAPTION,
                TextAlign::Right,
                [0.82, 0.88, 0.94, style.row_alpha],
            );
            return;
        }

        if let SettingRowId::CarPlayPairedDevice(dev_idx) = row.id
            && engine.paired_devices().get(dev_idx).is_some()
        {
            let link = if engine.is_device_carplay_connected(dev_idx) {
                PhoneLinkState::Connected
            } else if engine.is_device_carplay_connecting(dev_idx) {
                PhoneLinkState::Connecting
            } else {
                PhoneLinkState::Idle
            };
            match link {
                PhoneLinkState::Connected => {
                    self.text.push_text(
                        if style.is_exp {
                            "Connected"
                        } else {
                            "Connected  ›"
                        },
                        ROW_VALUE_RIGHT_X,
                        style.y,
                        FontWeight::Medium,
                        FONT_BODY,
                        TextAlign::Right,
                        rgba(RGB_MINT_CONNECTED, style.row_alpha),
                    );
                }
                PhoneLinkState::Connecting => {
                    self.text.push_text(
                        "Connecting…",
                        ROW_VALUE_RIGHT_X,
                        style.y,
                        FontWeight::Medium,
                        FONT_BODY,
                        TextAlign::Right,
                        rgba(RGB_MINT_GLOW, style.row_alpha),
                    );
                }
                PhoneLinkState::Idle => {
                    self.text.push_text(
                        if style.is_exp {
                            "CarPlay"
                        } else {
                            "CarPlay  ›"
                        },
                        ROW_VALUE_RIGHT_X,
                        style.y,
                        FontWeight::Regular,
                        FONT_CAPTION,
                        TextAlign::Right,
                        rgba(
                            RGB_TEXT_HINT,
                            day_mix(0.84, 0.94, f.day_w) * style.row_alpha,
                        ),
                    );
                }
            }
            if style.is_exp && ctx.exp_e > 0.02 {
                self.draw_phone_inline_actions(f, ctx, style.y, link);
            }
            return;
        }

        if row.id == SettingRowId::CarPlayPairNew {
            self.text.push_text(
                "›",
                ROW_VALUE_RIGHT_X,
                style.y,
                FontWeight::Medium,
                FONT_ROW_TITLE,
                TextAlign::Right,
                rgba(RGB_ICE_CYAN, style.row_alpha),
            );
        } else if matches!(row.id, SettingRowId::VehicleGroup(_)) {
            let hcol = if style.is_foc {
                rgba(RGB_WHITE, style.row_alpha)
            } else {
                rgba(
                    RGB_TEXT_HINT,
                    day_mix(0.76, 0.90, f.day_w) * style.row_alpha,
                )
            };
            self.text.push_text(
                hint,
                ROW_VALUE_RIGHT_X,
                style.y,
                if style.is_foc {
                    FontWeight::Medium
                } else {
                    FontWeight::Regular
                },
                FONT_CAPTION,
                TextAlign::Right,
                hcol,
            );
        } else if matches!(
            row.id,
            SettingRowId::DevHomeWifiSetup
                | SettingRowId::DevForgetHomeWifi
                | SettingRowId::DevUploadLogsNow
                | SettingRowId::DevLiveSshDebug
                | SettingRowId::DevAuthorizeSsh
        ) {
            let hcol = Self::dev_action_hint_color(engine, f, row.id, style);
            self.text.push_truncated(
                hint,
                320.0,
                [ROW_VALUE_RIGHT_X, style.y],
                if style.is_foc {
                    FontWeight::Medium
                } else {
                    FontWeight::Regular
                },
                FONT_BODY,
                TextAlign::Right,
                hcol,
            );
        } else {
            let hcol = if style.is_foc {
                rgba(RGB_WHITE, style.row_alpha)
            } else {
                rgba(
                    RGB_TEXT_BODY,
                    day_mix(0.84, 0.94, f.day_w) * style.row_alpha,
                )
            };
            self.text.push_text(
                hint,
                ROW_VALUE_RIGHT_X,
                style.y,
                if style.is_foc {
                    FontWeight::Medium
                } else {
                    FontWeight::Regular
                },
                FONT_BODY,
                TextAlign::Right,
                hcol,
            );
        }
    }

    fn dev_action_hint_color(
        engine: &KodoEngine,
        f: &KodoFrameState,
        id: SettingRowId,
        style: RowDrawStyle,
    ) -> [f32; 4] {
        let dev = engine.dev_state();
        match id {
            SettingRowId::DevHomeWifiSetup => {
                if style.is_foc {
                    rgba(RGB_WHITE, style.row_alpha)
                } else {
                    rgba(
                        RGB_TEXT_BODY,
                        day_mix(0.84, 0.94, f.day_w) * style.row_alpha,
                    )
                }
            }
            SettingRowId::DevForgetHomeWifi => rgba(RGB_AMBER_WARM, 0.90 * style.row_alpha),
            SettingRowId::DevUploadLogsNow => match dev.upload_state {
                DevUploadState::Idle if dev.queued_drives > 0 => {
                    rgba(RGB_ICE_CYAN, style.row_alpha)
                }
                DevUploadState::Connecting | DevUploadState::Uploading => {
                    rgba(RGB_MINT_GLOW, style.row_alpha)
                }
                DevUploadState::Uploaded => rgba(RGB_MINT_CONNECTED, style.row_alpha),
                DevUploadState::Failed => rgba(RGB_AMBER_WARM, style.row_alpha),
                DevUploadState::Idle if style.is_foc => rgba(RGB_WHITE, style.row_alpha),
                DevUploadState::Idle => rgba(
                    RGB_TEXT_BODY,
                    day_mix(0.84, 0.94, f.day_w) * style.row_alpha,
                ),
            },
            SettingRowId::DevLiveSshDebug => match dev.live_ssh_state {
                DevLiveSshState::Active => rgba(RGB_MINT_CONNECTED, style.row_alpha),
                DevLiveSshState::Connecting => rgba(RGB_MINT_GLOW, style.row_alpha),
                DevLiveSshState::Failed => rgba(RGB_AMBER_WARM, style.row_alpha),
                DevLiveSshState::Off if style.is_foc => rgba(RGB_WHITE, style.row_alpha),
                DevLiveSshState::Off => rgba(
                    RGB_TEXT_HINT,
                    day_mix(0.80, 0.92, f.day_w) * style.row_alpha,
                ),
            },
            SettingRowId::DevAuthorizeSsh => {
                if dev.ssh_auth_window_s > 0.0 {
                    rgba(RGB_AMBER_WARM, style.row_alpha)
                } else if style.is_foc {
                    rgba(RGB_WHITE, style.row_alpha)
                } else {
                    rgba(
                        RGB_TEXT_BODY,
                        day_mix(0.84, 0.94, f.day_w) * style.row_alpha,
                    )
                }
            }
            _ => rgba(RGB_WHITE, style.row_alpha),
        }
    }

    fn draw_phone_inline_actions(
        &mut self,
        f: &KodoFrameState,
        ctx: &SettingsPaneContext,
        y: f32,
        link: PhoneLinkState,
    ) {
        let act_y = y + PHONE_INLINE_ACTION_DY;
        let exp_a = ctx.exp_e * ctx.browse_alpha;
        let pri_label = match link {
            PhoneLinkState::Connected => "Disconnect",
            PhoneLinkState::Connecting => "Cancel Connection",
            PhoneLinkState::Idle => "Connect",
        };
        let pri_x = PHONE_INLINE_PRIMARY_X;
        let fgt_x = PHONE_INLINE_FORGET_X;
        let act_t = f.phone_inline_action_s.clamp(0.0, 1.0);
        let focus_x = pri_x + (fgt_x - pri_x) * act_t;
        let is_fgt_foc = f.phone_inline_action == 1;

        let aura_rgb = if is_fgt_foc {
            [0.984, 0.749, 0.141] // #FBBF24 warm amber
        } else {
            RGB_MINT_CONNECTED
        };
        self.ribbons.push_gaussian_aura(
            focus_x,
            act_y + 4.0,
            74.0,
            22.0,
            rgba(aura_rgb, 0.24 * exp_a * ctx.day_boost),
        );

        let beam_rgb = if is_fgt_foc {
            RGB_AMBER_WARM
        } else {
            RGB_MINT_GLOW
        };
        let beam_hw = if is_fgt_foc {
            58.0
        } else if matches!(link, PhoneLinkState::Connecting) {
            106.0
        } else {
            82.0
        };
        self.ribbons.push_tapered_h_beam(BeamSpec {
            center: (focus_x, act_y + 23.0),
            span_radius: beam_hw,
            taper_power: STROKE_HAIRLINE,
            half_w: 4.4,
            falloff_rate: 1.25,
            color: rgba(beam_rgb, (0.86 * exp_a * ctx.day_boost).min(1.0)),
            steps: 28,
        });

        let (pri_w, pri_col) = if !is_fgt_foc {
            let col = if matches!(link, PhoneLinkState::Connected) {
                rgba(RGB_WHITE, exp_a)
            } else {
                rgba(RGB_MINT_CONNECTED, exp_a)
            };
            (FontWeight::Semibold, col)
        } else {
            (FontWeight::Regular, [0.680, 0.750, 0.840, 0.78 * exp_a])
        };
        self.text.push_text(
            pri_label,
            pri_x,
            act_y,
            pri_w,
            FONT_BODY_LG,
            TextAlign::Center,
            pri_col,
        );

        let (fgt_w, fgt_col) = if is_fgt_foc {
            (FontWeight::Semibold, rgba(RGB_AMBER_WARM, exp_a))
        } else {
            (FontWeight::Regular, rgba(RGB_AMBER_WARM, 0.70 * exp_a))
        };
        self.text.push_text(
            "Forget",
            fgt_x,
            act_y,
            fgt_w,
            FONT_BODY_LG,
            TextAlign::Center,
            fgt_col,
        );
    }
}
