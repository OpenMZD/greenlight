// SPDX-License-Identifier: GPL-3.0-or-later
//! Strict GLSL ES 1.00 / Vivante GC2000 generic 3D vehicle shaders.
//!
//! Hardware conformance guarantees:
//! - Strictly GLSL ES 1.00 (`#version 100` omitted; `precision` guarded by `#ifdef GL_ES`)
//! - Zero `pow()` calls (uses direct multiplies / `sqrt` for GC2000 NaN safety)
//! - Zero `discard`, zero dynamic loops, zero derivatives; zero texture lookups in 3D car
//!   geometry passes (`CAR_DEPTH` / `CAR_GHOST` / `CAR_FRAG`), and single-tap `GL_LINEAR`
//!   premultiplied downsample in `CAR_SSAA_BLIT_FRAG`
//! - Zero hardcoded car geometry or coordinates (all window borders and body character lines come
//!   from baked `mat_id == 12` `feature_line` triangles, engine thermal glow comes from
//!   `u_engineAnchor`, and GPU wheel spin comes from `u_wheelCenters[4]`).

/// Minimal depth-only GLSL ES 1.00 vertex shader for Pass A Z-prepass on Vivante GC2000.
///
/// Transforms ONLY `a_pos` + GPU wheel rotation (`a_wheel`) with ZERO normal transforms and
/// ZERO varyings, matching `CAR_VERT`'s `gl_Position` bit-for-bit for exact `GL_LEQUAL` Pass B.
pub const CAR_DEPTH_VERT: &str = r#"
attribute vec3 a_pos;
attribute float a_wheel;

uniform mat4 u_mvp;
uniform float u_wheelAngle;
uniform vec3 u_wheelCenters[4];

void main() {
    vec3 pos = a_pos;
    if (a_wheel > 0.5) {
        vec3 wc = (a_wheel < 1.5) ? u_wheelCenters[0]
                : (a_wheel < 2.5) ? u_wheelCenters[1]
                : (a_wheel < 3.5) ? u_wheelCenters[2]
                : u_wheelCenters[3];
        float c = cos(u_wheelAngle);
        float s = sin(u_wheelAngle);
        vec3 lp = pos - wc;
        pos = wc + vec3(lp.x, lp.y * c - lp.z * s, lp.y * s + lp.z * c);
    }
    gl_Position = u_mvp * vec4(pos, 1.0);
}
"#;

/// Minimal depth-only GLSL ES 1.00 fragment shader for Pass A Z-prepass (`glColorMask(FALSE)`).
///
/// Avoids running full material/Fresnel/scan fragment ALU twice on Mesa `etnaviv` Vivante GC2000
/// (which executes the bound fragment shader even when color writes are masked).
pub const CAR_DEPTH_FRAG: &str = r#"
#ifdef GL_ES
precision mediump float;
#endif

void main() {
    gl_FragColor = vec4(0.0);
}
"#;

/// Generic 3D vehicle vertex shader with zero-CPU GPU wheel spin around `u_wheelCenters[4]`.
pub const CAR_VERT: &str = r#"
attribute vec3 a_pos;
attribute vec3 a_norm;
attribute float a_mat;
attribute float a_wheel;

uniform mat4 u_mvp;
uniform float u_wheelAngle;
uniform vec3 u_wheelCenters[4];

varying vec3 v_worldPos;
varying vec3 v_worldNorm;
varying float v_mat;
varying float v_wheel;

void main() {
    vec3 pos = a_pos;
    vec3 nrm = a_norm;
    if (a_wheel > 0.5) {
        vec3 wc = (a_wheel < 1.5) ? u_wheelCenters[0]
                : (a_wheel < 2.5) ? u_wheelCenters[1]
                : (a_wheel < 3.5) ? u_wheelCenters[2]
                : u_wheelCenters[3];
        float c = cos(u_wheelAngle);
        float s = sin(u_wheelAngle);
        vec3 lp = pos - wc;
        pos = wc + vec3(lp.x, lp.y * c - lp.z * s, lp.y * s + lp.z * c);
        nrm = vec3(nrm.x, nrm.y * c - nrm.z * s, nrm.y * s + nrm.z * c);
    }
    v_worldPos = pos;
    v_worldNorm = nrm;
    v_mat = a_mat;
    v_wheel = a_wheel;
    gl_Position = u_mvp * vec4(pos, 1.0);
}
"#;

/// Dedicated ultra-lean GLSL ES 1.00 fragment shader for Home Stop 3 Mode B Horizon Ghost
/// (`u_ghost >= 0.995`). Uses bell-curve silhouette AA (`smoothstep(0.0, 0.22, ndotv)`) and
/// zero-stride parabolic `feature_line` ribbon feathering (`v_wheel * 2.0`).
pub const CAR_GHOST_FRAG: &str = r#"
#ifdef GL_ES
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
#endif

varying vec3 v_worldPos;
varying vec3 v_worldNorm;
varying float v_mat;
varying float v_wheel;

uniform vec3 u_camPos;
uniform float u_carAlpha;
uniform float u_ghost;

void main() {
    vec3 N = normalize(v_worldNorm);
    vec3 V = normalize(u_camPos - v_worldPos);
    if (dot(N, V) < 0.0) {
        N = -N;
    }
    float ndotv = clamp(dot(N, V), 0.0, 1.0);
    float invNdv = 1.0 - ndotv;
    float m = floor(v_mat + 0.5);
    float yGhostFade = smoothstep(0.22, 0.68, v_worldPos.y);
    float rimAA = smoothstep(0.56, 0.88, invNdv) * smoothstep(0.0, 0.22, ndotv);
    float ghostRim = rimAA * yGhostFade;
    vec3 ghostTint = vec3(0.42, 0.78, 0.90);
    vec3 gCol = vec3(0.0);
    if (m < 0.5) {
        gCol = ghostTint * (ghostRim * 0.36);
    } else if (m > 11.5) {
        float e = v_wheel * 2.0;
        gCol = ghostTint * (yGhostFade * 0.12 * max(1.0 - e * e, 0.0));
    } else if (m > 1.5 && m < 3.5) {
        gCol = ghostTint * (ghostRim * 0.05);
    } else if ((m > 3.5 && m < 4.5) || (m > 9.5 && m < 10.5)) {
        gCol = vec3(0.52, 0.80, 0.94) * (ghostRim * 0.14);
    }
    float outAlpha = u_carAlpha * (1.0 - u_ghost * 0.94);
    gl_FragColor = vec4(gCol * u_carAlpha, outAlpha);
}
"#;

/// Generic minimalist stealth-line 3D vehicle fragment shader (`mat_id` 0..=12, bell-curve
/// silhouette AA, parabolic `feature_line` cross-section AA, live exterior lamps, oil thermal hood
/// glow, wheel rim highlights, and single-exp per-pixel scan).
///
/// Kept strictly leaner than Vivante GC2000 rev 5108's hard ISA/register ceiling: shares one
/// bell-curve `rimAA` across all silhouette materials, scopes metal specular strictly to `mat 3`,
/// uses 0 `pow()` / 0 `sqrt()` / 0 `discard`, and computes scan halo + core from one `exp()`.
pub const CAR_FRAG: &str = r#"
#ifdef GL_ES
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
#endif

varying vec3 v_worldPos;
varying vec3 v_worldNorm;
varying float v_mat;
varying float v_wheel;

uniform vec3 u_camPos;
uniform vec3 u_engineAnchor;
uniform vec3 u_accent;
uniform float u_headlight;
uniform float u_fog;
uniform float u_taillight;
uniform float u_brake;
uniform float u_scanZ;
uniform vec3 u_scanCol;
uniform float u_oilGlow;
uniform float u_tireGlow;
uniform float u_frontGlow;
uniform float u_warnPulse;
uniform float u_carAlpha;
uniform float u_ghost;

void main() {
    vec3 N = normalize(v_worldNorm);
    vec3 V = normalize(u_camPos - v_worldPos);
    if (dot(N, V) < 0.0) {
        N = -N;
    }
    float ndotv = clamp(dot(N, V), 0.0, 1.0);
    float invNdv = 1.0 - ndotv;
    // Shared bell-curve silhouette Fresnel: peaks softly inside contour, fades to 0 at polygon edge.
    float rimAA = smoothstep(0.56, 0.88, invNdv) * smoothstep(0.0, 0.22, ndotv);
    float m = floor(v_mat + 0.5);
    vec3 col = vec3(0.004, 0.007, 0.012);

    if (m < 0.5) {
        // 0: body (stealth obsidian Z-occluder + anti-aliased Fresnel silhouette)
        float yRim = clamp((v_worldPos.y - 0.12) * 2.0, 0.0, 1.0);
        float silEdge = rimAA * (0.22 + 0.78 * yRim);
        col += mix(vec3(0.68, 0.79, 0.92), u_accent, 0.22 + 0.55 * u_warnPulse) * (silEdge * 0.94);
        if (u_oilGlow > 0.01) {
            vec3 dEng = (v_worldPos - u_engineAnchor) / vec3(0.46, 0.28, 0.44);
            float hoodMask = clamp((dEng.y + 0.85) * 1.43, 0.0, 1.0)
                * exp(-dot(dEng.xz, dEng.xz) * 1.45);
            col += vec3(0.10, 0.62, 0.95) * (hoodMask * u_oilGlow * 0.32);
        }
        float underShadow = clamp((v_worldPos.y - 0.04) * 5.55, 0.0, 1.0);
        col *= (0.54 + 0.46 * underShadow);
    } else if (m < 1.5) {
        // 1: glass (obsidian smoked greenhouse; borders come from mat 12 feature_line)
        col = vec3(0.003, 0.006, 0.012) + vec3(0.45, 0.64, 0.82) * (rimAA * 0.16);
    } else if (m < 2.5) {
        // 2: trim_dark (tires, wheel wells, recessed grille, diffuser, B-pillar)
        float tireRim = rimAA * ((v_wheel > 0.5) ? 0.42 : 0.09);
        col = vec3(0.003, 0.005, 0.009) + vec3(0.62, 0.74, 0.88) * tireRim;
        float wLit = (v_wheel > 0.5) ? max(u_tireGlow, (v_wheel < 2.5) ? u_frontGlow : 0.0) : 0.0;
        if (wLit > 0.01) {
            col += vec3(0.22, 0.74, 1.0) * (rimAA * 0.72 * wLit);
        }
    } else if (m < 3.5) {
        // 3: metal_accent (dark-gunmetal 18" alloys, signature wing, emblems)
        vec3 L1 = vec3(0.2801, 0.8804, 0.3802);
        float diff1 = max(dot(N, L1), 0.0);
        float ndh = max(dot(N, normalize(L1 + V)), 0.0);
        float s2 = ndh * ndh;
        float s4 = s2 * s2;
        float s8 = s4 * s4;
        float mSpec = (s8 * s8) * 0.58;
        float fresnel = invNdv * invNdv * invNdv;
        col = vec3(0.16, 0.21, 0.28) * (0.55 + diff1 * 0.85)
            + vec3(0.66, 0.78, 0.92) * (0.20 + 0.42 * fresnel + mSpec * 0.45);
        float wLit = (v_wheel > 0.5) ? max(u_tireGlow, (v_wheel < 2.5) ? u_frontGlow : 0.0) : 0.0;
        if (wLit > 0.01) {
            vec3 litAlloy = vec3(0.32, 0.82, 1.0) * (0.68 + 0.45 * diff1)
                + vec3(0.70, 0.94, 1.0) * (mSpec * 0.5);
            col = mix(col, litAlloy, 0.78 * wLit);
        }
    } else if (m < 4.5) {
        // 4: lamp_headlight (DRL / Bi-Xenon projector driven by live u_headlight)
        vec3 onCol = vec3(0.88, 0.96, 1.0) * (0.98 + 0.30 * u_headlight);
        col = mix(vec3(0.11, 0.14, 0.19), onCol, clamp(u_headlight, 0.0, 1.0));
    } else if (m < 5.5) {
        // 5: lamp_taillight (Soul-Red LED rings/blades driven by u_taillight + u_brake)
        float boost = 0.92 + 0.58 * u_brake;
        vec3 rubyCore = mix(
            vec3(0.96, 0.11, 0.08),
            vec3(1.0, 0.72, 0.34),
            (ndotv * ndotv) * (0.64 + 0.24 * u_brake)
        );
        col = mix(vec3(0.14, 0.028, 0.032), rubyCore * boost, clamp(max(u_taillight, u_brake), 0.0, 1.0));
    } else if (m < 6.5) {
        // 6: lamp_chmsl (high-mount stop lamp driven by live 10 Hz u_brake)
        col = mix(vec3(0.05, 0.015, 0.02), vec3(1.0, 0.24, 0.16) * 1.30, u_brake);
    } else if (m < 7.5) {
        // 7: lamp_fog (front fog lamps driven by live u_fog)
        col = mix(vec3(0.04, 0.05, 0.07), vec3(0.88, 0.96, 1.0) * 1.15, u_fog);
    } else if (m < 8.5) {
        // 8: lamp_tail_housing (smoked ruby recess)
        col = vec3(0.020, 0.004, 0.006);
    } else if (m < 9.5) {
        // 9: lamp_reverse (smoked clear reverse prism)
        col = vec3(0.08, 0.11, 0.16);
    } else if (m < 10.5) {
        // 10: lamp_head_lens (outer headlamp housing contour)
        col = vec3(0.008, 0.014, 0.024) + vec3(0.55, 0.68, 0.84) * (rimAA * 0.36);
    } else if (m < 11.5) {
        // 11: lamp_amber_marker (outer amber side marker)
        col = mix(vec3(0.24, 0.11, 0.02), vec3(0.92, 0.46, 0.08), clamp(u_headlight, 0.0, 1.0));
    } else {
        // 12: feature_line (baked creases & window surrounds with parabolic cross-section AA)
        float e = v_wheel * 2.0;
        float lineAA = max(1.0 - e * e, 0.0);
        float faceWeight = 0.42 + 0.34 * ndotv;
        vec3 creaseTint = mix(vec3(0.68, 0.80, 0.94), u_accent, 0.18 + 0.48 * u_warnPulse);
        col += creaseTint * (faceWeight * 0.68 * lineAA);
    }

    // Per-pixel nose-to-tail diagnostic / reset scan ribbon (single exponential for GC2000 ALU).
    if (u_scanZ > -50.0 && (m < 3.5 || m > 11.5)) {
        float d = v_worldPos.z - u_scanZ;
        float h = exp(-(d * d) * 2.4);
        float h2 = h * h;
        col += u_scanCol * ((h2 * h2) * 0.58 + h * 0.32);
    }

    // Cross-morph ghost transition blend (steady Home Stop 3 binds dedicated CAR_GHOST_FRAG).
    if (u_ghost > 0.001) {
        float yGhost = clamp((v_worldPos.y - 0.22) * 2.17, 0.0, 1.0);
        float e = v_wheel * 2.0;
        float gGain = (m < 0.5) ? (rimAA * 0.36)
                    : (m > 11.5) ? (max(1.0 - e * e, 0.0) * 0.12)
                    : (m < 4.5 || (m > 9.5 && m < 10.5)) ? (rimAA * 0.08)
                    : 0.0;
        col = mix(col, vec3(0.42, 0.78, 0.90) * (yGhost * gGain), u_ghost);
    }

    float outAlpha = u_carAlpha * (1.0 - u_ghost * 0.94);
    gl_FragColor = vec4(col * u_carAlpha, outAlpha);
}
"#;

/// Tight sub-rect vertex shader for 4x SSAA `2x2` hardware `GL_LINEAR` downsample blit onto
/// `target_fbo`. Maps the static `[-1..1]` strip quad onto `u_ndcRect` (`x0, y0, x1, y1`) and
/// scales UV onto `[0..u_uvMax]` so each destination pixel center sits midway between its `2x2`
/// supersampled texels (`0.0 px` subpixel shift).
pub const CAR_SSAA_BLIT_VERT: &str = r#"
attribute vec2 a_pos;

uniform vec4 u_ndcRect;
uniform vec2 u_uvMax;

varying vec2 v_uv;

void main() {
    vec2 t = a_pos * 0.5 + 0.5;
    v_uv = t * u_uvMax;
    gl_Position = vec4(mix(u_ndcRect.xy, u_ndcRect.zw, t), 0.0, 1.0);
}
"#;

/// Single-tap premultiplied-alpha `GL_LINEAR` `2x2` downsample fragment shader for 4x SSAA.
pub const CAR_SSAA_BLIT_FRAG: &str = r#"
#ifdef GL_ES
precision mediump float;
#endif

varying vec2 v_uv;

uniform sampler2D u_tex;

void main() {
    gl_FragColor = texture2D(u_tex, v_uv);
}
"#;
