//! USB Lossless Audio now-playing typography, track strip, and empty-drive state.

use core::fmt::Write;

use crate::layout::{AUDIO_WAVE_X0, usb_track_center_x};
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::{KodoRenderer, day_mix, format_mm_ss};
use crate::state::{KodoFrameState, UsbDriveState, UsbTrack};
use crate::tokens::{
    EDGE_MARGIN_RIGHT_X, FONT_BODY_LG, FONT_CAPTION, FONT_HEADING, FONT_MICRO, RGB_MINT_GLOW,
    RGB_TEXT_HINT, RGB_WHITE, SCREEN_CENTER_X, SUB_HORIZON_Y, rgba,
};

impl KodoRenderer {
    pub(super) fn draw_usb_now_playing(
        &mut self,
        f: &KodoFrameState,
        trk: &UsbTrack,
        plane_alpha: f32,
    ) {
        self.text.push_truncated(
            trk.title.as_str(),
            560.0,
            [34.0, 118.0],
            FontWeight::Medium,
            48.0,
            TextAlign::Left,
            [1.0, 1.0, 1.0, plane_alpha],
        );
        self.str_buf.clear();
        if !trk.artist.is_empty() && !trk.album.is_empty() {
            let _ = write!(
                self.str_buf,
                "{}  ·  {}",
                trk.artist.as_str(),
                trk.album.as_str()
            );
        } else if !trk.artist.is_empty() {
            let _ = write!(self.str_buf, "{}", trk.artist.as_str());
        } else if !trk.album.is_empty() {
            let _ = write!(self.str_buf, "{}", trk.album.as_str());
        }
        if !self.str_buf.as_str().is_empty() {
            self.text.push_truncated(
                self.str_buf.as_str(),
                680.0,
                [34.0, 166.0],
                FontWeight::Regular,
                26.0,
                TextAlign::Left,
                [
                    0.840,
                    0.878,
                    0.925,
                    day_mix(0.84, 0.95, f.day_w) * plane_alpha,
                ],
            );
        }
        let play_col = if f.audio.usb_playing {
            rgba(RGB_MINT_GLOW, plane_alpha)
        } else {
            [
                0.820,
                0.858,
                0.906,
                day_mix(0.76, 0.90, f.day_w) * plane_alpha,
            ]
        };
        self.text.push_text(
            if f.audio.usb_playing {
                "Playing"
            } else {
                "Paused"
            },
            EDGE_MARGIN_RIGHT_X,
            122.0,
            FontWeight::Medium,
            FONT_CAPTION,
            TextAlign::Right,
            play_col,
        );

        let tcol = [
            0.820,
            0.858,
            0.906,
            day_mix(0.76, 0.90, f.day_w) * plane_alpha,
        ];
        format_mm_ss(&mut self.str_buf, f.audio.usb_pos_s);
        self.text.push_text(
            self.str_buf.as_str(),
            AUDIO_WAVE_X0,
            SUB_HORIZON_Y,
            FontWeight::Regular,
            FONT_MICRO,
            TextAlign::Left,
            tcol,
        );
        format_mm_ss(&mut self.str_buf, trk.dur_s);
        self.text.push_text(
            self.str_buf.as_str(),
            EDGE_MARGIN_RIGHT_X,
            SUB_HORIZON_Y,
            FontWeight::Regular,
            FONT_MICRO,
            TextAlign::Right,
            tcol,
        );
    }

    pub(super) fn draw_usb_track_strip(
        &mut self,
        f: &KodoFrameState,
        tracks: &[UsbTrack],
        plane_alpha: f32,
    ) {
        for (i, t_item) in tracks.iter().take(4).enumerate() {
            let cx = usb_track_center_x(i);
            let is_cur = i == f.audio.usb_idx;
            let (tw, tsz, tc) = if is_cur {
                (
                    FontWeight::Medium,
                    FONT_BODY_LG,
                    rgba(RGB_WHITE, plane_alpha),
                )
            } else {
                (
                    FontWeight::Regular,
                    FONT_MICRO,
                    [
                        0.820,
                        0.863,
                        0.910,
                        day_mix(0.58, 0.78, f.day_w) * plane_alpha,
                    ],
                )
            };
            self.text.push_truncated(
                t_item.title.as_str(),
                174.0,
                [cx, 386.0],
                tw,
                tsz,
                TextAlign::Center,
                tc,
            );
            if !t_item.artist.is_empty() {
                let ac = if is_cur {
                    [
                        0.886,
                        0.918,
                        0.957,
                        day_mix(0.86, 0.96, f.day_w) * plane_alpha,
                    ]
                } else {
                    [
                        0.720,
                        0.772,
                        0.835,
                        day_mix(0.54, 0.74, f.day_w) * plane_alpha,
                    ]
                };
                self.text.push_truncated(
                    t_item.artist.as_str(),
                    174.0,
                    [cx, 420.0],
                    FontWeight::Regular,
                    FONT_MICRO,
                    TextAlign::Center,
                    ac,
                );
            }
        }
    }

    pub(super) fn draw_usb_empty_state(&mut self, f: &KodoFrameState, plane_alpha: f32) {
        let (headline, hint) = match f.audio.usb_drive_state {
            UsbDriveState::Unplugged => (
                "No USB Drive Connected",
                "Insert USB drive with FLAC, MP3, or WAV",
            ),
            UsbDriveState::MountedEmpty | UsbDriveState::Ready => (
                "No Audio Files Found",
                "Supported formats: FLAC, MP3, WAV, M4A",
            ),
        };
        self.text.push_text(
            headline,
            SCREEN_CENTER_X,
            196.0,
            FontWeight::Medium,
            FONT_HEADING,
            TextAlign::Center,
            rgba(RGB_WHITE, plane_alpha),
        );
        self.text.push_text(
            hint,
            SCREEN_CENTER_X,
            SUB_HORIZON_Y,
            FontWeight::Regular,
            FONT_CAPTION,
            TextAlign::Center,
            rgba(RGB_TEXT_HINT, day_mix(0.86, 0.96, f.day_w) * plane_alpha),
        );
    }
}
