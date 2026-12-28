//! Offline-baked MSDF Typography & Zero-Alloc GLES2 Text Batcher.
//!
//! Strictly obeys Inter 400/500/600 typography (`>= 18 px` hard floor, zero thin hairlines)
//! and zero runtime glyph rasterization, zero heap allocations per frame, and zero
//! `OES_standard_derivatives` dependency on Vivante GC2000.

#[rustfmt::skip]
mod atlas_data;
mod batcher;
#[cfg(test)]
mod tests;

pub use batcher::{TextBatcher, TextWrap};

pub const FALLBACK_CODEPOINT: u32 = 0xFFFD;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontWeight {
    Regular = 0,  // 400
    Medium = 1,   // 500
    Semibold = 2, // 600
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct TextVertex {
    pub x: f32,
    pub y: f32,
    pub u: f32,
    pub v: f32,
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
    /// Precomputed `atlas.px_range * (font_size_px / atlas.glyph_px)` so GLSL ES 1.00
    /// computes crisp anti-aliasing on Vivante GC2000 without `fwidth()` / `OES_standard_derivatives`.
    pub screen_px_range: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct GlyphMetric {
    pub codepoint: u32,
    pub weight: u8,
    /// Horizontal advance in normalized em units (`advance_px / glyph_px`).
    pub advance: f32,
    /// Quad bounds relative to baseline origin `(0, 0)` in normalized em units (`y` down).
    pub plane_left: f32,
    pub plane_top: f32,
    pub plane_right: f32,
    pub plane_bottom: f32,
    /// Normalized texture UV coordinates `[0..1]`.
    pub uv_left: f32,
    pub uv_top: f32,
    pub uv_right: f32,
    pub uv_bottom: f32,
}

pub struct MsdfAtlas {
    pub width: u32,
    pub height: u32,
    pub px_range: f32,
    pub glyph_px: f32,
    pub ascender: f32,
    pub descender: f32,
    pub cap_height: f32,
    /// Packed RGB8 (`width * height * 3` bytes) MSDF texture ready for `glTexImage2D(GL_RGB, GL_UNSIGNED_BYTE)`.
    pub rgb_pixels: &'static [u8],
    pub glyphs: &'static [GlyphMetric],
}

impl MsdfAtlas {
    /// Zero-cost `&'static` built-in Inter 400/500/600 MSDF atlas embedded via `include_bytes!`.
    pub fn builtin() -> &'static Self {
        &atlas_data::BUILTIN_ATLAS
    }

    /// Exact O(log N) lookup for `(weight, ch)` with no weight or replacement fallback.
    pub fn lookup_exact(&self, weight: FontWeight, ch: char) -> Option<&'static GlyphMetric> {
        let cp = ch as u32;
        let w = weight as u8;
        self.glyphs
            .binary_search_by_key(&(w, cp), |g| (g.weight, g.codepoint))
            .ok()
            .map(|i| &self.glyphs[i])
    }

    /// Look up the clean replacement fallback glyph (`U+FFFD`, or `'?'` if absent).
    pub fn fallback_glyph(&self, weight: FontWeight) -> Option<&'static GlyphMetric> {
        let w = weight as u8;
        let reg = FontWeight::Regular as u8;
        for &(try_w, try_cp) in &[
            (w, FALLBACK_CODEPOINT),
            (reg, FALLBACK_CODEPOINT),
            (w, '?' as u32),
            (reg, '?' as u32),
        ] {
            if let Ok(i) = self
                .glyphs
                .binary_search_by_key(&(try_w, try_cp), |g| (g.weight, g.codepoint))
            {
                return Some(&self.glyphs[i]);
            }
        }
        None
    }

    /// O(log N) glyph lookup with weight fallback to `Regular` and clean replacement glyph fallback
    /// for unknown non-control codepoints so missing characters never crash or vanish silently.
    pub fn lookup(&self, weight: FontWeight, ch: char) -> Option<&'static GlyphMetric> {
        let cp = ch as u32;
        let w = weight as u8;
        self.glyphs
            .binary_search_by_key(&(w, cp), |g| (g.weight, g.codepoint))
            .ok()
            .map(|i| &self.glyphs[i])
            .or_else(|| {
                self.glyphs
                    .binary_search_by_key(&(FontWeight::Regular as u8, cp), |g| {
                        (g.weight, g.codepoint)
                    })
                    .ok()
                    .map(|i| &self.glyphs[i])
            })
            .or_else(|| {
                if ch.is_control() {
                    None
                } else {
                    self.fallback_glyph(weight)
                }
            })
    }
}

/// GLSL ES 1.00 MSDF Vertex Shader (supports 3D projective `uMVP` + Settings optical feather).
pub const MSDF_VERT_SRC: &str = r#"
attribute vec2 aPos;
attribute vec2 aUv;
attribute vec4 aColor;
attribute float aPxRange;

uniform mat4 uMVP;

varying vec2 vUv;
varying vec4 vColor;
varying float vPxRange;
varying float vPlaneY;

void main() {
    vUv = aUv;
    vColor = aColor;
    vPxRange = aPxRange;
    vPlaneY = aPos.y;
    gl_Position = uMVP * vec4(aPos, 0.0, 1.0);
}
"#;

/// GLSL ES 1.00 MSDF Fragment Shader (zero `OES_standard_derivatives`, GC2000-safe!).
/// `uFeather`: x=enabled (0 or 1), y=topFadeStart (130), z=topFadeEnd (161), w=bottomFadeStart (424)
pub const MSDF_FRAG_SRC: &str = r#"
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif

uniform sampler2D uAtlas;
uniform vec4 uFeather; // (enable, top0, top1, bot0)
uniform vec2 uFeatherBot; // (botMid=458, botEnd=476)

varying vec2 vUv;
varying vec4 vColor;
varying float vPxRange;
varying float vPlaneY;

float median3(float r, float g, float b) {
    return max(min(r, g), min(max(r, g), b));
}

void main() {
    vec3 msd = texture2D(uAtlas, vUv).rgb;
    float sd = median3(msd.r, msd.g, msd.b);
    float screenPxDist = max(vPxRange, 1.0) * (sd - 0.5);
    float alpha = clamp(screenPxDist + 0.5, 0.0, 1.0);
    if (uFeather.x > 0.5) {
        float topM = smoothstep(uFeather.y, uFeather.z, vPlaneY);
        float botM = mix(
            1.0,
            mix(0.36, 0.0, smoothstep(uFeatherBot.x, uFeatherBot.y, vPlaneY)),
            smoothstep(uFeather.w, uFeatherBot.x, vPlaneY)
        );
        alpha *= topM * botM;
    }
    float a = alpha * vColor.a;
    if (a < 0.004) discard;
    gl_FragColor = vec4(vColor.rgb * a, a);
}
"#;
