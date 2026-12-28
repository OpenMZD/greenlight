//! PASS 7a: Offline Vector Maps 3D horizon plane (Z=2).

mod hud;

use greenlight_maps::{FeatureLayer, GeometryKind, ViewportFrame};

use super::{KodoRenderer, MAX_TEXT_GLYPHS, day_mix};
use crate::msdf::{FontWeight, TextAlign};
use crate::renderer::geometry::SilkWaveStyle;
use crate::state::{KodoFrameState, MapGuidanceUiState};
use crate::{SCREEN_H, SCREEN_W};

/// Guaranteed per-frame MSDF glyph headroom reserved for TBT guidance, scale bar, ETA, Top Bar,
/// Volume overlay, and Confirm Overlays so dense vector map packs can never starve HUD text or
/// emit partial halo-only labels.
pub(super) const MAP_HUD_TEXT_GLYPH_RESERVE: usize = 384;

#[inline]
pub(super) fn map_label_fits_glyph_budget(used_glyphs: usize, text: &str, passes: usize) -> bool {
    let needed = text.chars().count().max(1).saturating_mul(passes);
    used_glyphs
        .saturating_add(needed)
        .saturating_add(MAP_HUD_TEXT_GLYPH_RESERVE)
        <= MAX_TEXT_GLYPHS
}

struct MapPalette {
    canvas: [f32; 4],
    water: [f32; 4],
    park: [f32; 4],
    road: [f32; 4],
    arterial_casing: [f32; 4],
    arterial_core: [f32; 4],
    route_glow: [f32; 4],
    route_core: [f32; 4],
    route_filament: [f32; 4],
}

impl MapPalette {
    fn from_day(d: f32, maps_vis: f32) -> Self {
        Self {
            canvas: [
                day_mix(0.0, 0.055, d),
                day_mix(0.0, 0.075, d),
                day_mix(0.0, 0.106, d),
                maps_vis,
            ],
            water: [
                day_mix(0.016, 0.063, d),
                day_mix(0.043, 0.145, d),
                day_mix(0.082, 0.235, d),
                maps_vis,
            ],
            park: [
                day_mix(0.031, 0.063, d),
                day_mix(0.094, 0.157, d),
                day_mix(0.071, 0.118, d),
                maps_vis,
            ],
            road: [
                day_mix(0.133, 0.227, d),
                day_mix(0.169, 0.282, d),
                day_mix(0.220, 0.361, d),
                maps_vis,
            ],
            arterial_casing: [
                day_mix(0.392, 0.118, d),
                day_mix(0.455, 0.161, d),
                day_mix(0.545, 0.231, d),
                day_mix(0.25, 0.34, d) * maps_vis,
            ],
            arterial_core: [
                day_mix(0.278, 0.482, d),
                day_mix(0.337, 0.553, d),
                day_mix(0.420, 0.651, d),
                maps_vis,
            ],
            route_glow: [
                day_mix(0.145, 0.114, d),
                day_mix(0.388, 0.306, d),
                day_mix(0.922, 0.847, d),
                day_mix(0.35, 0.42, d) * maps_vis,
            ],
            route_core: [
                day_mix(0.376, 0.576, d),
                day_mix(0.647, 0.773, d),
                day_mix(0.980, 0.992, d),
                maps_vis,
            ],
            route_filament: [
                day_mix(0.729, 1.0, d),
                day_mix(0.902, 1.0, d),
                day_mix(0.992, 1.0, d),
                0.92 * maps_vis,
            ],
        }
    }
}

impl KodoRenderer {
    /// PASS 7a: Offline Vector Maps 3D Horizon Plane (Z=2).
    ///
    /// Zero-allocation 60 Hz cartography & quiet edge HUD batched into a single `RibbonBatcher`
    /// draw call + a single `TextBatcher` draw call for Vivante GC2000.
    pub(super) fn draw_maps_plane(
        &mut self,
        f: &KodoFrameState,
        map_frame: Option<&ViewportFrame>,
        maps_vis: f32,
        ui_vis: f32,
        day_boost: f32,
        already_cleared_canvas: bool,
    ) {
        let mvp = f.pose_maps.to_mvp_800x480();
        let alpha = (maps_vis * ui_vis).clamp(0.0, 1.0);
        let m = &f.map;

        self.ribbons.clear();
        self.text.clear();

        if !m.pack_loaded {
            self.draw_maps_empty_state(f, maps_vis, alpha, day_boost);
            self.flush_ribbons(&mvp, false);
            self.flush_text(&mvp, false);
            return;
        }

        let palette = MapPalette::from_day(f.day_w, maps_vis);
        if !already_cleared_canvas {
            self.ribbons.push_gradient_rect(
                0.0,
                0.0,
                SCREEN_W as f32,
                SCREEN_H as f32,
                palette.canvas,
                palette.canvas,
            );
        }

        let cull_z = m.camera_zoom_f32.floor().clamp(11.0, 17.0);
        let zoom_scale = 2.0_f32.powf((m.camera_zoom_f32 - cull_z).clamp(0.0, 1.0));
        let anchor = (400.0f32, 480.0 * m.anchor_y_frac);
        let tbt_active = matches!(
            m.guidance_state,
            MapGuidanceUiState::Navigating
                | MapGuidanceUiState::OffRoute
                | MapGuidanceUiState::Arrived
        );

        if let Some(vf) = map_frame {
            self.draw_maps_cartography(vf, &palette, f.day_w, anchor, zoom_scale);
            self.draw_maps_labels(f, vf, anchor, zoom_scale, alpha, tbt_active);
        }

        if m.show_vehicle_cursor {
            self.ribbons.push_vehicle_chevron(
                m.vehicle_screen_x,
                m.vehicle_screen_y,
                m.vehicle_rel_heading_deg.to_radians(),
                maps_vis,
            );
        }

        self.draw_maps_hud(f, maps_vis, ui_vis, alpha);

        self.flush_ribbons(&mvp, false);
        self.flush_text(&mvp, false);
    }

    fn draw_maps_empty_state(
        &mut self,
        f: &KodoFrameState,
        maps_vis: f32,
        alpha: f32,
        day_boost: f32,
    ) {
        self.ribbons
            .push_maps_empty_perspective_roads(f.time_s, maps_vis, day_boost);
        self.ribbons.push_woven_silk_wave(SilkWaveStyle {
            base_y: 266.0,
            focus_x: 400.0,
            amp_scale: 0.14,
            t_sec: f.time_s,
            base_rgb: [0.52, 0.72, 0.96],
            cp_wave: f.cp_wave,
            alpha: 0.62 * maps_vis * day_boost,
        });
        self.ribbons.push_gaussian_aura(
            400.0,
            326.0,
            300.0,
            32.0,
            [0.0, 0.0, 0.0, 0.52 * maps_vis],
        );
        let (empty_title, empty_sub) = if f.lifecycle.sd_card_present {
            (
                "No Offline Map Installed",
                "Copy a .glmap region pack to the maps folder",
            )
        } else {
            (
                "Insert SD Card for Offline Maps",
                "Optional — CarPlay Maps works anytime · SD slot free",
            )
        };
        self.text.push_text(
            empty_title,
            400.0,
            196.0,
            FontWeight::Medium,
            32.0,
            TextAlign::Center,
            [1.0, 1.0, 1.0, alpha],
        );
        self.text.push_text(
            empty_sub,
            400.0,
            326.0,
            FontWeight::Regular,
            23.0,
            TextAlign::Center,
            [0.680, 0.740, 0.820, day_mix(0.88, 0.96, f.day_w) * alpha],
        );
    }

    fn draw_maps_cartography(
        &mut self,
        vf: &ViewportFrame,
        palette: &MapPalette,
        day_w: f32,
        anchor: (f32, f32),
        zoom_scale: f32,
    ) {
        let (ax, ay) = anchor;
        for prim in &vf.primitives {
            let raw_verts = vf.primitive_vertices(prim);
            if raw_verts.is_empty() {
                continue;
            }
            self.map_pts_scratch.clear();
            for sv in raw_verts.iter().take(512) {
                let sx = ax + (sv.x - ax) * zoom_scale;
                let sy = ay + (sv.y - ay) * zoom_scale;
                self.map_pts_scratch.push((sx, sy));
            }
            let pts = self.map_pts_scratch.as_slice();
            match (prim.layer, prim.kind) {
                (FeatureLayer::Water, GeometryKind::Polygon) => {
                    self.ribbons.push_filled_polygon(pts, palette.water);
                }
                (FeatureLayer::Park, GeometryKind::Polygon) => {
                    self.ribbons.push_filled_polygon(pts, palette.park);
                }
                (FeatureLayer::Road, GeometryKind::Polyline) => {
                    let w = (prim.width_px * 0.55)
                        .clamp(day_mix(1.6, 1.8, day_w), day_mix(2.2, 2.5, day_w));
                    self.ribbons
                        .push_map_polyline(pts, w, None, palette.road, true);
                }
                (FeatureLayer::Arterial, GeometryKind::Polyline) => {
                    let w = (prim.width_px * 0.80)
                        .clamp(day_mix(3.2, 3.5, day_w), day_mix(4.4, 4.6, day_w));
                    self.ribbons.push_map_polyline(
                        pts,
                        w + 2.0,
                        None,
                        palette.arterial_casing,
                        true,
                    );
                    self.ribbons
                        .push_map_polyline(pts, w, None, palette.arterial_core, true);
                }
                (FeatureLayer::RouteOverlay, GeometryKind::Polyline) => {
                    self.ribbons
                        .push_map_polyline(pts, 11.5, Some(0.52), palette.route_glow, true);
                    self.ribbons
                        .push_map_polyline(pts, 4.4, None, palette.route_core, true);
                    self.ribbons
                        .push_map_polyline(pts, 2.0, None, palette.route_filament, true);
                }
                _ => {}
            }
        }
    }

    fn draw_maps_labels(
        &mut self,
        f: &KodoFrameState,
        vf: &ViewportFrame,
        anchor: (f32, f32),
        zoom_scale: f32,
        alpha: f32,
        tbt_active: bool,
    ) {
        let (ax, ay) = anchor;
        let m = &f.map;
        let d = f.day_w;
        let label_shadow = [0.0, 0.0, 0.0, 0.90 * alpha];
        let mut placed_boxes = [(0.0f32, 0.0f32, 0.0f32, 0.0f32); 32];
        let mut placed_count = 0usize;

        // Two-pass priority: Arterials & Landmarks first, then local Roads/Parks/Water
        for pass in 0..2 {
            for lbl in &vf.labels {
                if placed_count >= placed_boxes.len() {
                    break;
                }
                let is_primary = matches!(lbl.layer, FeatureLayer::Arterial | FeatureLayer::Label);
                if (pass == 0) != is_primary {
                    continue;
                }
                let text = lbl.as_str();
                if text.is_empty() {
                    continue;
                }
                let lx = ax + (lbl.x - ax) * zoom_scale;
                let ly = ay + (lbl.y - ay) * zoom_scale;
                if !(56.0..=706.0).contains(&lx) || !(72.0..=410.0).contains(&ly) {
                    continue;
                }
                if tbt_active && lx < 484.0 && ly < 162.0 {
                    continue;
                }
                let half_w = self
                    .text
                    .measure_width(text, FontWeight::Regular, 20.0)
                    .min(230.0)
                    * 0.5
                    + 10.0;
                let half_h = 14.5f32;
                let (x0, y0, x1, y1) = (lx - half_w, ly - half_h, lx + half_w, ly + half_h);
                if x0 < 20.0 || x1 > 716.0 {
                    continue;
                }
                if m.show_vehicle_cursor
                    && x0 < m.vehicle_screen_x + 26.0
                    && x1 > m.vehicle_screen_x - 26.0
                    && y0 < m.vehicle_screen_y + 26.0
                    && y1 > m.vehicle_screen_y - 26.0
                {
                    continue;
                }
                if placed_boxes[..placed_count]
                    .iter()
                    .any(|&(bx0, by0, bx1, by1)| x0 < bx1 && x1 > bx0 && y0 < by1 && y1 > by0)
                {
                    continue;
                }
                // Atomic 5-pass (4 halo + 1 fg) glyph budget guard
                let used_glyphs =
                    (self.vbo_text_ring.frame_verts() + self.text.vertices().len()) / 6;
                if !map_label_fits_glyph_budget(used_glyphs, text, 5) {
                    continue;
                }
                placed_boxes[placed_count] = (x0, y0, x1, y1);
                placed_count += 1;

                let fg_col = if is_primary {
                    [
                        day_mix(0.824, 0.945, d),
                        day_mix(0.863, 0.961, d),
                        day_mix(0.910, 0.976, d),
                        day_mix(0.90, 0.96, d) * alpha,
                    ]
                } else {
                    [
                        day_mix(0.549, 0.796, d),
                        day_mix(0.639, 0.835, d),
                        day_mix(0.741, 0.882, d),
                        day_mix(0.80, 0.90, d) * alpha,
                    ]
                };
                for &(ox, oy) in &[(-1.2, -1.0), (1.2, -1.0), (-1.2, 1.3), (1.3, 1.3)] {
                    self.text.push_truncated(
                        text,
                        230.0,
                        lx + ox,
                        ly + oy,
                        FontWeight::Regular,
                        20.0,
                        TextAlign::Center,
                        label_shadow,
                    );
                }
                self.text.push_truncated(
                    text,
                    230.0,
                    lx,
                    ly,
                    FontWeight::Regular,
                    20.0,
                    TextAlign::Center,
                    fg_col,
                );
            }
        }
    }
}
