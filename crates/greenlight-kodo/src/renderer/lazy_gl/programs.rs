// SPDX-License-Identifier: GPL-3.0-or-later
//! On-demand GLSL ES 1.00 shader program compilation and uniform location lookup.

use std::time::Instant;

use super::LazySlot;
use crate::msdf::{MSDF_FRAG_SRC, MSDF_VERT_SRC};
use crate::renderer::KodoRenderer;
use crate::renderer::gl::GLuint;
use crate::renderer::resources::{
    Blit2dProgram, CompositeProgram, CrestVeilProgram, KawaseProgram, MercuryProgram, MistProgram,
    MsdfProgram, ReverseDeint2dProgram, ReverseExtProgram, RibbonProgram, UnblurExtProgram,
    VolVeilProgram,
};
use crate::renderer::shaders;

impl KodoRenderer {
    fn ensure_fullscreen_vs(&mut self) -> Option<GLuint> {
        match self.programs.vs_fullscreen {
            LazySlot::Ready(vs) => Some(vs),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let t0 = Instant::now();
                match self
                    .gl
                    .compile_vertex_shader("fullscreen_vs", shaders::FULLSCREEN_VERT)
                {
                    Ok(vs) => {
                        self.log_lazy_ms("fullscreen_vs", t0);
                        self.programs.vs_fullscreen = LazySlot::Ready(vs);
                        Some(vs)
                    }
                    Err(e) => {
                        eprintln!("KODO_SHADER_ERR(fullscreen_vs): {e}");
                        self.programs.vs_fullscreen = LazySlot::Failed;
                        None
                    }
                }
            }
        }
    }

    pub(in crate::renderer) fn ensure_mist(&mut self) -> Option<MistProgram> {
        match self.programs.mist {
            LazySlot::Ready(p) => Some(p),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let Some(vs) = self.ensure_fullscreen_vs() else {
                    self.programs.mist = LazySlot::Failed;
                    return None;
                };
                let t0 = Instant::now();
                match self.gl.compile_program_with_vert(
                    "mist",
                    vs,
                    shaders::MIST_FRAG,
                    &[(0, "aPos")],
                ) {
                    Ok(prog) => {
                        let p = MistProgram {
                            u_time: self.gl.uniform_loc(prog, "uTime"),
                            u_col_a: self.gl.uniform_loc(prog, "uColA"),
                            u_col_b: self.gl.uniform_loc(prog, "uColB"),
                            u_set_w: self.gl.uniform_loc(prog, "uSetW"),
                            u_wake: self.gl.uniform_loc(prog, "uWake"),
                            u_cam_z: self.gl.uniform_loc(prog, "uCamZ"),
                            u_cam_vel: self.gl.uniform_loc(prog, "uCamVel"),
                            u_cam_pose: self.gl.uniform_loc(prog, "uCamPose"),
                            u_focus_pos: self.gl.uniform_loc(prog, "uFocusPos"),
                            u_home_shift: self.gl.uniform_loc(prog, "uHomeShift"),
                            u_day_w: self.gl.uniform_loc(prog, "uDayW"),
                            u_ripple: self.gl.uniform_loc(prog, "uRipple"),
                            prog,
                        };
                        self.log_lazy_ms("mist", t0);
                        self.programs.mist = LazySlot::Ready(p);
                        Some(p)
                    }
                    Err(e) => {
                        eprintln!("KODO_SHADER_ERR(mist): {e}");
                        self.programs.mist = LazySlot::Failed;
                        None
                    }
                }
            }
        }
    }

    pub(in crate::renderer) fn ensure_kawase(&mut self) -> Option<KawaseProgram> {
        match self.programs.kawase {
            LazySlot::Ready(p) => Some(p),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let Some(vs) = self.ensure_fullscreen_vs() else {
                    self.programs.kawase = LazySlot::Failed;
                    return None;
                };
                let t0 = Instant::now();
                match self.gl.compile_program_with_vert(
                    "kawase",
                    vs,
                    shaders::KAWASE_FRAG,
                    &[(0, "aPos")],
                ) {
                    Ok(prog) => {
                        let p = KawaseProgram {
                            u_tex: self.gl.uniform_loc(prog, "uTex"),
                            u_half_pixel: self.gl.uniform_loc(prog, "uHalfPixel"),
                            u_offset: self.gl.uniform_loc(prog, "uOffset"),
                            u_sat: self.gl.uniform_loc(prog, "uSat"),
                            u_flip_y: self.gl.uniform_loc(prog, "uFlipY"),
                            u_vib_gain: self.gl.uniform_loc(prog, "uVibGain"),
                            prog,
                        };
                        self.log_lazy_ms("kawase", t0);
                        self.programs.kawase = LazySlot::Ready(p);
                        Some(p)
                    }
                    Err(e) => {
                        eprintln!("KODO_SHADER_ERR(kawase): {e}");
                        self.programs.kawase = LazySlot::Failed;
                        None
                    }
                }
            }
        }
    }

    pub(in crate::renderer) fn ensure_kawase_ext(&mut self) -> Option<KawaseProgram> {
        if !(self.gl.is_gles && self.gl.has_external_oes) {
            return None;
        }
        match self.programs.kawase_ext {
            LazySlot::Ready(p) => Some(p),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let Some(vs) = self.ensure_fullscreen_vs() else {
                    self.programs.kawase_ext = LazySlot::Failed;
                    return None;
                };
                let t0 = Instant::now();
                match self.gl.compile_program_with_vert(
                    "kawase_ext",
                    vs,
                    shaders::KAWASE_EXT_FRAG,
                    &[(0, "aPos")],
                ) {
                    Ok(prog) => {
                        let p = KawaseProgram {
                            u_tex: self.gl.uniform_loc(prog, "uTex"),
                            u_half_pixel: self.gl.uniform_loc(prog, "uHalfPixel"),
                            u_offset: self.gl.uniform_loc(prog, "uOffset"),
                            u_sat: self.gl.uniform_loc(prog, "uSat"),
                            u_flip_y: self.gl.uniform_loc(prog, "uFlipY"),
                            u_vib_gain: -1,
                            prog,
                        };
                        self.log_lazy_ms("kawase_ext", t0);
                        self.programs.kawase_ext = LazySlot::Ready(p);
                        Some(p)
                    }
                    Err(e) => {
                        eprintln!("KODO_SHADER_ERR(kawase_ext): {e}");
                        self.programs.kawase_ext = LazySlot::Failed;
                        None
                    }
                }
            }
        }
    }

    pub(in crate::renderer) fn ensure_composite(&mut self) -> Option<CompositeProgram> {
        match self.programs.composite {
            LazySlot::Ready(p) => Some(p),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let Some(vs) = self.ensure_fullscreen_vs() else {
                    self.programs.composite = LazySlot::Failed;
                    return None;
                };
                let t0 = Instant::now();
                match self.gl.compile_program_with_vert(
                    "composite",
                    vs,
                    shaders::COMPOSITE_FRAG,
                    &[(0, "aPos")],
                ) {
                    Ok(prog) => {
                        let p = CompositeProgram {
                            u_mist_tex: self.gl.uniform_loc(prog, "uMistTex"),
                            u_cp_sharp: self.gl.uniform_loc(prog, "uCarPlaySharp"),
                            u_cp_blur: self.gl.uniform_loc(prog, "uCarPlayBlur"),
                            u_rev_tex: self.gl.uniform_loc(prog, "uReverseTex"),
                            u_cp_w: self.gl.uniform_loc(prog, "uCpW"),
                            u_cp_bg_vis: self.gl.uniform_loc(prog, "uCpBgVis"),
                            u_wake: self.gl.uniform_loc(prog, "uWake"),
                            u_day_w: self.gl.uniform_loc(prog, "uDayW"),
                            u_rev_w: self.gl.uniform_loc(prog, "uRevW"),
                            u_transition: self.gl.uniform_loc(prog, "uTransition"),
                            prog,
                        };
                        self.log_lazy_ms("composite", t0);
                        self.programs.composite = LazySlot::Ready(p);
                        Some(p)
                    }
                    Err(e) => {
                        eprintln!("KODO_SHADER_ERR(composite): {e}");
                        self.programs.composite = LazySlot::Failed;
                        None
                    }
                }
            }
        }
    }

    pub(in crate::renderer) fn ensure_blit_2d(&mut self) -> Option<Blit2dProgram> {
        match self.programs.blit_2d {
            LazySlot::Ready(p) => Some(p),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let Some(vs) = self.ensure_fullscreen_vs() else {
                    self.programs.blit_2d = LazySlot::Failed;
                    return None;
                };
                let t0 = Instant::now();
                match self.gl.compile_program_with_vert(
                    "blit_2d",
                    vs,
                    shaders::BLIT_2D_FRAG,
                    &[(0, "aPos")],
                ) {
                    Ok(prog) => {
                        let p = Blit2dProgram {
                            u_tex: self.gl.uniform_loc(prog, "uTex"),
                            prog,
                        };
                        self.log_lazy_ms("blit_2d", t0);
                        self.programs.blit_2d = LazySlot::Ready(p);
                        Some(p)
                    }
                    Err(e) => {
                        eprintln!("KODO_SHADER_ERR(blit_2d): {e}");
                        self.programs.blit_2d = LazySlot::Failed;
                        None
                    }
                }
            }
        }
    }

    pub(in crate::renderer) fn ensure_unblur_ext(&mut self) -> Option<UnblurExtProgram> {
        if !(self.gl.is_gles && self.gl.has_external_oes) {
            return None;
        }
        match self.programs.unblur_ext {
            LazySlot::Ready(p) => Some(p),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let Some(vs) = self.ensure_fullscreen_vs() else {
                    self.programs.unblur_ext = LazySlot::Failed;
                    return None;
                };
                let t0 = Instant::now();
                match self.gl.compile_program_with_vert(
                    "unblur_ext",
                    vs,
                    shaders::UNBLUR_EXT_FRAG,
                    &[(0, "aPos")],
                ) {
                    Ok(prog) => {
                        let p = UnblurExtProgram {
                            u_cp_sharp: self.gl.uniform_loc(prog, "uCarPlaySharp"),
                            u_cp_blur: self.gl.uniform_loc(prog, "uCarPlayBlur"),
                            u_params: self.gl.uniform_loc(prog, "uParams"),
                            prog,
                        };
                        self.log_lazy_ms("unblur_ext", t0);
                        self.programs.unblur_ext = LazySlot::Ready(p);
                        Some(p)
                    }
                    Err(e) => {
                        eprintln!("KODO_SHADER_ERR(unblur_ext): {e}");
                        self.programs.unblur_ext = LazySlot::Failed;
                        None
                    }
                }
            }
        }
    }

    pub(in crate::renderer) fn ensure_reverse_ext(&mut self) -> Option<ReverseExtProgram> {
        if !(self.gl.is_gles && self.gl.has_external_oes) {
            return None;
        }
        match self.programs.reverse_ext {
            LazySlot::Ready(p) => Some(p),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let Some(vs) = self.ensure_fullscreen_vs() else {
                    self.programs.reverse_ext = LazySlot::Failed;
                    return None;
                };
                let t0 = Instant::now();
                match self.gl.compile_program_with_vert(
                    "reverse_ext",
                    vs,
                    shaders::REVERSE_EXT_FRAG,
                    &[(0, "aPos")],
                ) {
                    Ok(prog) => {
                        let p = ReverseExtProgram {
                            u_rev_tex: self.gl.uniform_loc(prog, "uReverseTex"),
                            u_rev_alpha: self.gl.uniform_loc(prog, "uRevAlpha"),
                            prog,
                        };
                        self.log_lazy_ms("reverse_ext", t0);
                        self.programs.reverse_ext = LazySlot::Ready(p);
                        Some(p)
                    }
                    Err(e) => {
                        eprintln!("KODO_SHADER_ERR(reverse_ext): {e}");
                        self.programs.reverse_ext = LazySlot::Failed;
                        None
                    }
                }
            }
        }
    }

    pub(in crate::renderer) fn ensure_reverse_deint_2d(&mut self) -> Option<ReverseDeint2dProgram> {
        match self.programs.reverse_deint_2d {
            LazySlot::Ready(p) => Some(p),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let Some(vs) = self.ensure_fullscreen_vs() else {
                    self.programs.reverse_deint_2d = LazySlot::Failed;
                    return None;
                };
                let t0 = Instant::now();
                match self.gl.compile_program_with_vert(
                    "reverse_deint_2d",
                    vs,
                    shaders::REVERSE_DEINT_2D_FRAG,
                    &[(0, "aPos")],
                ) {
                    Ok(prog) => {
                        let p = ReverseDeint2dProgram {
                            u_rev_tex: self.gl.uniform_loc(prog, "uReverseTex"),
                            u_deint: self.gl.uniform_loc(prog, "uDeint"),
                            prog,
                        };
                        self.log_lazy_ms("reverse_deint_2d", t0);
                        self.programs.reverse_deint_2d = LazySlot::Ready(p);
                        Some(p)
                    }
                    Err(e) => {
                        eprintln!("KODO_SHADER_ERR(reverse_deint_2d): {e}");
                        self.programs.reverse_deint_2d = LazySlot::Failed;
                        None
                    }
                }
            }
        }
    }

    pub(in crate::renderer) fn ensure_ribbon(&mut self) -> Option<RibbonProgram> {
        match self.programs.ribbon {
            LazySlot::Ready(p) => Some(p),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let t0 = Instant::now();
                match self.gl.compile_program(
                    "ribbon",
                    shaders::RIBBON_VERT,
                    shaders::RIBBON_FRAG,
                    &[(0, "aPos"), (1, "aDist"), (2, "aColor")],
                ) {
                    Ok(prog) => {
                        let p = RibbonProgram {
                            u_mvp: self.gl.uniform_loc(prog, "uMVP"),
                            u_feather: self.gl.uniform_loc(prog, "uFeather"),
                            u_feather_bot: self.gl.uniform_loc(prog, "uFeatherBot"),
                            prog,
                        };
                        self.log_lazy_ms("ribbon", t0);
                        self.programs.ribbon = LazySlot::Ready(p);
                        Some(p)
                    }
                    Err(e) => {
                        eprintln!("KODO_SHADER_ERR(ribbon): {e}");
                        self.programs.ribbon = LazySlot::Failed;
                        None
                    }
                }
            }
        }
    }

    pub(in crate::renderer) fn ensure_mercury(&mut self) -> Option<MercuryProgram> {
        match self.programs.mercury {
            LazySlot::Ready(p) => Some(p),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let t0 = Instant::now();
                match self.gl.compile_program(
                    "mercury",
                    shaders::MERCURY_VERT,
                    shaders::MERCURY_FRAG,
                    &[(0, "aPos")],
                ) {
                    Ok(prog) => {
                        let p = MercuryProgram {
                            u_mvp: self.gl.uniform_loc(prog, "uMVP"),
                            u_dot_pos: self.gl.uniform_loc(prog, "uDotPos"),
                            u_col_a: self.gl.uniform_loc(prog, "uColA"),
                            u_alpha: self.gl.uniform_loc(prog, "uAlpha"),
                            u_day_boost: self.gl.uniform_loc(prog, "uDayBoost"),
                            prog,
                        };
                        self.log_lazy_ms("mercury", t0);
                        self.programs.mercury = LazySlot::Ready(p);
                        Some(p)
                    }
                    Err(e) => {
                        eprintln!("KODO_SHADER_ERR(mercury): {e}");
                        self.programs.mercury = LazySlot::Failed;
                        None
                    }
                }
            }
        }
    }

    pub(in crate::renderer) fn ensure_vol_veil(&mut self) -> Option<VolVeilProgram> {
        match self.programs.vol_veil {
            LazySlot::Ready(p) => Some(p),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let t0 = Instant::now();
                match self.gl.compile_program(
                    "vol_veil",
                    shaders::VOL_VEIL_VERT,
                    shaders::VOL_VEIL_FRAG,
                    &[(0, "aPos")],
                ) {
                    Ok(prog) => {
                        let p = VolVeilProgram {
                            u_blur_tex: self.gl.uniform_loc(prog, "uBlurTex"),
                            u_vol_params: self.gl.uniform_loc(prog, "uVolParams"),
                            u_tip_glow: self.gl.uniform_loc(prog, "uTipGlow"),
                            u_accent_rgb: self.gl.uniform_loc(prog, "uAccentRgb"),
                            prog,
                        };
                        self.log_lazy_ms("vol_veil", t0);
                        self.programs.vol_veil = LazySlot::Ready(p);
                        Some(p)
                    }
                    Err(e) => {
                        eprintln!("KODO_SHADER_ERR(vol_veil): {e}");
                        self.programs.vol_veil = LazySlot::Failed;
                        None
                    }
                }
            }
        }
    }

    pub(in crate::renderer) fn ensure_msdf(&mut self) -> Option<MsdfProgram> {
        match self.programs.msdf {
            LazySlot::Ready(p) => Some(p),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let t0 = Instant::now();
                match self.gl.compile_program(
                    "msdf",
                    MSDF_VERT_SRC,
                    MSDF_FRAG_SRC,
                    &[(0, "aPos"), (1, "aUv"), (2, "aColor"), (3, "aPxRange")],
                ) {
                    Ok(prog) => {
                        let p = MsdfProgram {
                            u_mvp: self.gl.uniform_loc(prog, "uMVP"),
                            u_atlas: self.gl.uniform_loc(prog, "uAtlas"),
                            u_feather: self.gl.uniform_loc(prog, "uFeather"),
                            u_feather_bot: self.gl.uniform_loc(prog, "uFeatherBot"),
                            prog,
                        };
                        self.log_lazy_ms("msdf", t0);
                        self.programs.msdf = LazySlot::Ready(p);
                        Some(p)
                    }
                    Err(e) => {
                        eprintln!("KODO_SHADER_ERR(msdf): {e}");
                        self.programs.msdf = LazySlot::Failed;
                        None
                    }
                }
            }
        }
    }

    pub(in crate::renderer) fn ensure_crest_veil(&mut self) -> Option<CrestVeilProgram> {
        match self.programs.crest_veil {
            LazySlot::Ready(p) => Some(p),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let t0 = Instant::now();
                match self.gl.compile_program(
                    "crest_veil",
                    shaders::CREST_VEIL_VERT,
                    shaders::CREST_VEIL_FRAG,
                    &[(0, "aPos")],
                ) {
                    Ok(prog) => {
                        let p = CrestVeilProgram {
                            u_quad_rect: self.gl.uniform_loc(prog, "uQuadRect"),
                            u_normal_map: self.gl.uniform_loc(prog, "uNormalMap"),
                            u_light_pos: self.gl.uniform_loc(prog, "uLightPos"),
                            u_veil_params: self.gl.uniform_loc(prog, "uVeilParams"),
                            prog,
                        };
                        self.log_lazy_ms("crest_veil", t0);
                        self.programs.crest_veil = LazySlot::Ready(p);
                        Some(p)
                    }
                    Err(e) => {
                        eprintln!("KODO_SHADER_ERR(crest_veil): {e}");
                        self.programs.crest_veil = LazySlot::Failed;
                        None
                    }
                }
            }
        }
    }
}
