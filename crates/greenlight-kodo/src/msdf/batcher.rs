//! Zero-allocation MSDF triangle batcher & layout measurement (`TextBatcher`).

use super::{FontWeight, GlyphMetric, MsdfAtlas, TextAlign, TextVertex};

/// Multi-line word-wrap geometry passed to [`TextBatcher::push_wrapped`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextWrap {
    pub max_w: f32,
    pub max_lines: usize,
    pub line_height: f32,
}

/// Zero-alloc MSDF triangle batcher (pre-allocates vertex buffer once at init).
pub struct TextBatcher {
    atlas: &'static MsdfAtlas,
    pub(super) verts: Vec<TextVertex>,
}

impl TextBatcher {
    pub fn new(atlas: &'static MsdfAtlas, max_glyphs: usize) -> Self {
        Self {
            atlas,
            verts: Vec::with_capacity(max_glyphs * 6),
        }
    }

    pub fn atlas(&self) -> &'static MsdfAtlas {
        self.atlas
    }

    pub fn clear(&mut self) {
        self.verts.clear();
    }

    pub fn vertices(&self) -> &[TextVertex] {
        &self.verts
    }

    pub fn measure_width(&self, text: &str, weight: FontWeight, size_px: f32) -> f32 {
        if size_px <= 0.0 {
            return 0.0;
        }
        let mut w = 0.0f32;
        for ch in text.chars() {
            if let Some(g) = self.atlas.lookup(weight, ch) {
                w += g.advance * size_px;
            }
        }
        w
    }

    /// Measure width using fixed tabular digit cells (`'0'` advance for `'0'..='9'`) so live
    /// telemetry counters never jitter horizontally (zero heap allocations).
    pub fn measure_tabular_width(&self, text: &str, weight: FontWeight, size_px: f32) -> f32 {
        if size_px <= 0.0 {
            return 0.0;
        }
        let digit_adv = self
            .atlas
            .lookup(weight, '0')
            .map(|g| g.advance * size_px)
            .unwrap_or(0.6 * size_px);
        let mut w = 0.0f32;
        for ch in text.chars() {
            if ch.is_ascii_digit() {
                w += digit_adv;
            } else if let Some(g) = self.atlas.lookup(weight, ch) {
                w += g.advance * size_px;
            }
        }
        w
    }

    #[inline]
    fn push_glyph_quad(
        &mut self,
        g: &GlyphMetric,
        bounds: [f32; 4],
        color: [f32; 4],
        screen_px_range: f32,
    ) -> bool {
        if self.verts.len() + 6 > self.verts.capacity() {
            return false;
        }
        let [x0, y0, x1, y1] = bounds;
        let mk = |px, py, u, v| TextVertex {
            x: px,
            y: py,
            u,
            v,
            r: color[0],
            g: color[1],
            b: color[2],
            a: color[3],
            screen_px_range,
        };
        let tl = mk(x0, y0, g.uv_left, g.uv_top);
        let tr = mk(x1, y0, g.uv_right, g.uv_top);
        let bl = mk(x0, y1, g.uv_left, g.uv_bottom);
        let br = mk(x1, y1, g.uv_right, g.uv_bottom);
        self.verts.extend_from_slice(&[tl, bl, tr, tr, bl, br]);
        true
    }

    /// Push text with fixed tabular digit cells (`'0'..='9'` centered inside `'0'`'s advance box)
    /// for rock-steady live automotive telemetry readouts (zero heap allocations).
    pub fn push_tabular_text(
        &mut self,
        text: &str,
        x: f32,
        y_middle: f32,
        weight: FontWeight,
        size_px: f32,
        align: TextAlign,
        color: [f32; 4],
    ) {
        if text.is_empty() || size_px <= 0.0 {
            return;
        }
        let digit_adv = self
            .atlas
            .lookup(weight, '0')
            .map(|g| g.advance * size_px)
            .unwrap_or(0.6 * size_px);
        let total_w = self.measure_tabular_width(text, weight, size_px);
        let mut pen_x = match align {
            TextAlign::Left => x,
            TextAlign::Center => x - total_w * 0.5,
            TextAlign::Right => x - total_w,
        };
        let baseline_y = y_middle + (self.atlas.cap_height * 0.5) * size_px;
        let screen_px_range = (self.atlas.px_range * (size_px / self.atlas.glyph_px)).max(1.0);

        for ch in text.chars() {
            let Some(g) = self.atlas.lookup(weight, ch) else {
                continue;
            };
            let cell_w = if ch.is_ascii_digit() {
                digit_adv
            } else {
                g.advance * size_px
            };
            let glyph_x = if ch.is_ascii_digit() {
                pen_x + (cell_w - g.advance * size_px) * 0.5
            } else {
                pen_x
            };
            if g.uv_right > g.uv_left && g.uv_bottom > g.uv_top {
                let bounds = [
                    glyph_x + g.plane_left * size_px,
                    baseline_y + g.plane_top * size_px,
                    glyph_x + g.plane_right * size_px,
                    baseline_y + g.plane_bottom * size_px,
                ];
                if !self.push_glyph_quad(g, bounds, color, screen_px_range) {
                    break;
                }
            }
            pen_x += cell_w;
        }
    }

    pub fn push_text(
        &mut self,
        text: &str,
        x: f32,
        y_middle: f32,
        weight: FontWeight,
        size_px: f32,
        align: TextAlign,
        color: [f32; 4],
    ) {
        self.push_text_scaled(
            text,
            [x, y_middle],
            weight,
            size_px,
            align,
            color,
            [1.0, 1.0],
        );
    }

    pub fn push_text_scaled(
        &mut self,
        text: &str,
        pos: [f32; 2],
        weight: FontWeight,
        size_px: f32,
        align: TextAlign,
        color: [f32; 4],
        scale: [f32; 2],
    ) {
        let [x, y_middle] = pos;
        let [sx, sy] = scale;
        if text.is_empty() || size_px <= 0.0 || sx <= 0.0 || sy <= 0.0 {
            return;
        }
        let total_w = self.measure_width(text, weight, size_px) * sx;
        let mut pen_x = match align {
            TextAlign::Left => x,
            TextAlign::Center => x - total_w * 0.5,
            TextAlign::Right => x - total_w,
        };
        let baseline_y = y_middle + (self.atlas.cap_height * 0.5) * size_px * sy;
        let screen_px_range =
            (self.atlas.px_range * (size_px / self.atlas.glyph_px) * sx.min(sy)).max(1.0);

        for ch in text.chars() {
            let Some(g) = self.atlas.lookup(weight, ch) else {
                continue;
            };
            if g.uv_right > g.uv_left && g.uv_bottom > g.uv_top {
                let bounds = [
                    pen_x + g.plane_left * size_px * sx,
                    baseline_y + g.plane_top * size_px * sy,
                    pen_x + g.plane_right * size_px * sx,
                    baseline_y + g.plane_bottom * size_px * sy,
                ];
                if !self.push_glyph_quad(g, bounds, color, screen_px_range) {
                    break;
                }
            }
            pen_x += g.advance * size_px * sx;
        }
    }

    /// Measure exact rendered width of `push_truncated(text, max_w, ..., weight, size_px, ...)`.
    pub fn measure_truncated(
        &self,
        text: &str,
        max_w: f32,
        weight: FontWeight,
        size_px: f32,
    ) -> f32 {
        if text.is_empty() || max_w <= 0.0 || size_px <= 0.0 {
            return 0.0;
        }
        let full_w = self.measure_width(text, weight, size_px);
        if full_w <= max_w {
            return full_w;
        }
        let ell_w = self.measure_width("…", weight, size_px);
        let budget = (max_w - ell_w).max(0.0);
        let mut acc = 0.0f32;
        let mut end_byte = 0usize;
        for (idx, ch) in text.char_indices() {
            let cw = self
                .atlas
                .lookup(weight, ch)
                .map(|g| g.advance * size_px)
                .unwrap_or(0.0);
            if acc + cw > budget {
                break;
            }
            acc += cw;
            end_byte = idx + ch.len_utf8();
        }
        let prefix = text[..end_byte].trim_end_matches(' ');
        let prefix_w = if prefix.len() == end_byte {
            acc
        } else {
            self.measure_width(prefix, weight, size_px)
        };
        prefix_w + ell_w
    }

    pub fn push_truncated(
        &mut self,
        text: &str,
        max_w: f32,
        pos: [f32; 2],
        weight: FontWeight,
        size_px: f32,
        align: TextAlign,
        color: [f32; 4],
    ) {
        let [x, y_middle] = pos;
        if text.is_empty() || max_w <= 0.0 || size_px <= 0.0 {
            return;
        }
        if self.measure_width(text, weight, size_px) <= max_w {
            self.push_text(text, x, y_middle, weight, size_px, align, color);
            return;
        }
        let ell_w = self.measure_width("…", weight, size_px);
        let budget = (max_w - ell_w).max(0.0);
        let mut acc = 0.0f32;
        let mut end_byte = 0usize;
        for (idx, ch) in text.char_indices() {
            let cw = self
                .atlas
                .lookup(weight, ch)
                .map(|g| g.advance * size_px)
                .unwrap_or(0.0);
            if acc + cw > budget {
                break;
            }
            acc += cw;
            end_byte = idx + ch.len_utf8();
        }
        // Trim trailing whitespace before the ellipsis without allocating.
        let prefix = text[..end_byte].trim_end_matches(' ');
        let prefix_w = if prefix.len() == end_byte {
            acc
        } else {
            self.measure_width(prefix, weight, size_px)
        };
        let total_w = prefix_w + ell_w;
        let start_x = match align {
            TextAlign::Left => x,
            TextAlign::Center => x - total_w * 0.5,
            TextAlign::Right => x - total_w,
        };
        self.push_text(
            prefix,
            start_x,
            y_middle,
            weight,
            size_px,
            TextAlign::Left,
            color,
        );
        self.push_text(
            "…",
            start_x + prefix_w,
            y_middle,
            weight,
            size_px,
            TextAlign::Left,
            color,
        );
    }

    /// Render word-wrapped text up to `wrap.max_lines`, returning the exact number of lines drawn.
    pub fn push_wrapped(
        &mut self,
        text: &str,
        wrap: TextWrap,
        pos: [f32; 2],
        weight: FontWeight,
        size_px: f32,
        align: TextAlign,
        color: [f32; 4],
    ) -> usize {
        let [x, y_first_middle] = pos;
        let TextWrap {
            max_w,
            max_lines,
            line_height,
        } = wrap;
        if max_lines == 0 || max_w <= 0.0 || size_px <= 0.0 {
            return 0;
        }
        if max_lines == 1 {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return 0;
            }
            self.push_truncated(
                trimmed,
                max_w,
                [x, y_first_middle],
                weight,
                size_px,
                align,
                color,
            );
            return 1;
        }
        let space_w = self.measure_width(" ", weight, size_px);
        let mut line_idx = 0usize;
        let mut line_start = 0usize;
        let mut line_end = 0usize;
        let mut line_w = 0.0f32;

        let bytes = text.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            while i < bytes.len() && bytes[i] == b' ' {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let w_start = i;
            while i < bytes.len() && bytes[i] != b' ' {
                i += 1;
            }
            let word = &text[w_start..i];
            let ww = self.measure_width(word, weight, size_px);
            if line_end == line_start {
                line_start = w_start;
                line_end = i;
                line_w = ww;
            } else if line_w + space_w + ww <= max_w {
                line_end = i;
                line_w += space_w + ww;
            } else {
                let y = y_first_middle + line_idx as f32 * line_height;
                self.push_truncated(
                    &text[line_start..line_end],
                    max_w,
                    [x, y],
                    weight,
                    size_px,
                    align,
                    color,
                );
                line_idx += 1;
                if line_idx + 1 >= max_lines {
                    let y_last = y_first_middle + line_idx as f32 * line_height;
                    self.push_truncated(
                        text[w_start..].trim_end(),
                        max_w,
                        [x, y_last],
                        weight,
                        size_px,
                        align,
                        color,
                    );
                    return line_idx + 1;
                }
                line_start = w_start;
                line_end = i;
                line_w = ww;
            }
        }
        if line_end > line_start && line_idx < max_lines {
            let y = y_first_middle + line_idx as f32 * line_height;
            self.push_truncated(
                &text[line_start..line_end],
                max_w,
                [x, y],
                weight,
                size_px,
                align,
                color,
            );
            return line_idx + 1;
        }
        line_idx
    }
}
