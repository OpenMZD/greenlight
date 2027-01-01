// SPDX-License-Identifier: GPL-3.0-or-later
//! Generic GLES2 / Desktop GL2.1 3D vehicle renderer driven purely by `.glcar` binary packs.
//!
//! Zero vehicle-specific geometry or coordinates live in Rust or GLSL: wheel centers, engine bay
//! anchor, lamp bloom anchors, scale fit, and baked `feature_line` creases all come from the
//! active `GlCarMesh`. Shader compilation and static VBO/IBO upload happen lazily on first
//! visible 3D draw (`car_alpha > 0.005`), keeping cold-boot First Breath latency at 0.00 ms.

mod draw;
#[cfg(test)]
pub(in crate::renderer) use draw::effective_vehicle_3d_screen;
mod math;
mod overlays;
mod prewarm;
pub mod shaders;
mod ssaa;

use core::ffi::c_void;
use std::path::{Path, PathBuf};
use std::time::Instant;

use super::KodoRenderer;
use super::gl::{
    GL_ARRAY_BUFFER, GL_ELEMENT_ARRAY_BUFFER, GL_STATIC_DRAW, GLint, GLsizei, GLsizeiptr, GLuint,
    Gl,
};
use super::lazy_gl::LazySlot;
use crate::glcar::{
    DEFAULT_USER_MODELS_DIR, GlCarError, GlCarHeader, GlCarMesh, bundled_default_glcar,
    discover_user_glcar_packs, load_glcar_from_file,
};
use crate::state::KodoFrameState;
use shaders::{CAR_DEPTH_FRAG, CAR_DEPTH_VERT, CAR_FRAG, CAR_GHOST_FRAG, CAR_VERT};
use ssaa::{Vehicle3dSsaaBlitProgram, Vehicle3dSsaaPool, delete_ssaa_fbo};

#[cfg(test)]
pub(crate) use math::{
    Aabb3, SsaaLogicalRect, Vehicle3dCameraParams, build_camera_mvp, build_camera_mvp_for_subrect,
    build_conservative_mesh_aabbs, compute_ssaa_logical_rect,
};
pub(crate) use math::{Vehicle3dCamera, project_world_to_screen};
pub(in crate::renderer) use overlays::{
    push_3d_lamp_blooms, push_3d_oil_engine_bars, push_maint_3d_seam_scrim,
};
#[cfg(test)]
pub(crate) use ssaa::{
    SSAA_COMPACT_FBO_H, SSAA_COMPACT_FBO_W, SSAA_SCALE_DEN, SSAA_SCALE_NUM, SSAA_WIDE_FBO_H,
    SSAA_WIDE_FBO_W, select_ssaa_bucket_dims,
};

/// Compiled GLSL ES 1.00 3D vehicle shader program and cached uniform locations.
#[derive(Clone, Copy)]
pub(super) struct Vehicle3dProgram {
    pub(super) prog: GLuint,
    pub(super) u_mvp: GLint,
    pub(super) u_wheel_angle: GLint,
    pub(super) u_wheel_centers: GLint,
    pub(super) u_cam_pos: GLint,
    pub(super) u_engine_anchor: GLint,
    pub(super) u_accent: GLint,
    pub(super) u_headlight: GLint,
    pub(super) u_fog: GLint,
    pub(super) u_taillight: GLint,
    pub(super) u_brake: GLint,
    pub(super) u_scan_z: GLint,
    pub(super) u_scan_col: GLint,
    pub(super) u_oil_glow: GLint,
    pub(super) u_tire_glow: GLint,
    pub(super) u_front_glow: GLint,
    pub(super) u_warn_pulse: GLint,
    pub(super) u_car_alpha: GLint,
    pub(super) u_ghost: GLint,
}

/// Minimal compiled GLSL ES 1.00 depth-only shader program for Pass A Z-prepass (`glColorMask(FALSE)`).
#[derive(Clone, Copy)]
pub(super) struct Vehicle3dDepthProgram {
    pub(super) prog: GLuint,
    pub(super) u_mvp: GLint,
    pub(super) u_wheel_angle: GLint,
    pub(super) u_wheel_centers: GLint,
}

/// Ultra-lean compiled GLSL ES 1.00 Mode B Horizon Ghost shader program (`CAR_VERT` + `CAR_GHOST_FRAG`).
#[derive(Clone, Copy)]
pub(super) struct Vehicle3dGhostProgram {
    pub(super) prog: GLuint,
    pub(super) u_mvp: GLint,
    pub(super) u_wheel_angle: GLint,
    pub(super) u_wheel_centers: GLint,
    pub(super) u_cam_pos: GLint,
    pub(super) u_car_alpha: GLint,
    pub(super) u_ghost: GLint,
}

/// Static GPU buffers (`GL_ARRAY_BUFFER` + `GL_ELEMENT_ARRAY_BUFFER`) and parsed header for one
/// uploaded `.glcar` vehicle pack.
pub(super) struct Vehicle3dMeshGpu {
    pub(super) vbo: GLuint,
    pub(super) ibo: GLuint,
    pub(super) index_count: GLsizei,
    pub(super) header: GlCarHeader,
    pub(super) wheel_centers_flat: [f32; 12],
    pub(super) ssaa_bounds: Vec<math::Aabb3>,
}

/// Per-frame snapshot cached by `render_vehicle_3d_layer` so 2D Vehicle planes (`i-ELOOP` and
/// `Maintenance`) can project 3D-tracked anchors and suppress 2D vector fallbacks identically.
#[derive(Clone, Copy)]
pub(super) struct Vehicle3dActiveFrame {
    pub(super) cam: Vehicle3dCamera,
    pub(super) car_alpha: f32,
    pub(super) ghost: f32,
    pub(super) wheel_centers: [[f32; 3]; 4],
    pub(super) engine_bay_anchor: [f32; 3],
    pub(super) lamp_bloom_anchors: [[f32; 3]; 7],
    pub(super) lamp_bloom_valid_mask: u32,
}

/// Three-state lazy mesh slot (boxed to keep `KodoRenderer` stack footprint compact).
pub(super) enum LazyMeshSlot {
    Uninit,
    Ready(Box<Vehicle3dMeshGpu>),
    Failed,
}

impl LazyMeshSlot {
    #[inline]
    pub(super) fn get(&self) -> Option<&Vehicle3dMeshGpu> {
        match self {
            Self::Ready(m) => Some(m.as_ref()),
            Self::Uninit | Self::Failed => None,
        }
    }

    #[inline]
    pub(super) fn is_ready(&self) -> bool {
        matches!(self, Self::Ready(_))
    }
}

/// Dedicated 1x1 color + 16-bit depth scratch FBO strictly for offscreen Vivante GC2000
/// 3D shader/ISA pre-draws (never touches `FBO 0` or `fbo_c`).
#[derive(Clone, Copy)]
pub(super) struct Vehicle3dPrewarmFbo {
    pub(super) fbo: GLuint,
    pub(super) color_tex: GLuint,
    pub(super) depth_rbo: GLuint,
}

/// Bitmask covering all 5 offscreen 3D pipeline predraw variants (depth prepass, ghost,
/// blended main cross-morph, steady opaque main, and shape-matched SSAA linear downsample blit).
pub(super) const VEHICLE_3D_PREDRAW_ALL_MASK: u8 = 0b1_1111;

/// Private-field owner of all lazy 3D vehicle GPU resources inside [`KodoRenderer`].
pub(super) struct Vehicle3dResources {
    pub(super) program: LazySlot<Vehicle3dProgram>,
    pub(super) depth_program: LazySlot<Vehicle3dDepthProgram>,
    pub(super) ghost_program: LazySlot<Vehicle3dGhostProgram>,
    ssaa_blit_program: LazySlot<Vehicle3dSsaaBlitProgram>,
    pub(super) mesh: LazyMeshSlot,
    ssaa_pool: LazySlot<Vehicle3dSsaaPool>,
    pub(super) prewarm_fbo: LazySlot<Vehicle3dPrewarmFbo>,
    pub(super) predraw_warmed_mask: u8,
    pub(super) custom_pack_path: Option<PathBuf>,
    pub(super) preloaded_mesh: Option<GlCarMesh>,
    pub(super) active_frame: Option<Vehicle3dActiveFrame>,
}

impl Vehicle3dResources {
    pub(super) fn new() -> Self {
        Self {
            program: LazySlot::Uninit,
            depth_program: LazySlot::Uninit,
            ghost_program: LazySlot::Uninit,
            ssaa_blit_program: LazySlot::Uninit,
            mesh: LazyMeshSlot::Uninit,
            ssaa_pool: LazySlot::Uninit,
            prewarm_fbo: LazySlot::Uninit,
            predraw_warmed_mask: 0,
            custom_pack_path: None,
            preloaded_mesh: None,
            active_frame: None,
        }
    }

    pub(super) unsafe fn delete_mesh(&mut self, gl: &Gl) {
        if let LazyMeshSlot::Ready(gpu) = &self.mesh {
            let bufs = [gpu.vbo, gpu.ibo];
            unsafe {
                (gl.delete_buffers)(bufs.len() as GLsizei, bufs.as_ptr());
            }
        }
        self.mesh = LazyMeshSlot::Uninit;
        self.active_frame = None;
    }

    pub(super) unsafe fn delete_all(&mut self, gl: &Gl) {
        unsafe {
            self.delete_mesh(gl);
            if let Some(p) = self.program.get() {
                (gl.delete_program)(p.prog);
            }
            if let Some(dp) = self.depth_program.get() {
                (gl.delete_program)(dp.prog);
            }
            if let Some(gp) = self.ghost_program.get() {
                (gl.delete_program)(gp.prog);
            }
            if let Some(bp) = self.ssaa_blit_program.get() {
                (gl.delete_program)(bp.prog);
            }
            if let Some(pool) = self.ssaa_pool.get() {
                delete_ssaa_fbo(gl, pool.wide);
                delete_ssaa_fbo(gl, pool.compact);
            }
            if let Some(pf) = self.prewarm_fbo.get() {
                (gl.delete_framebuffers)(1, &pf.fbo);
                (gl.delete_textures)(1, &pf.color_tex);
                (gl.delete_renderbuffers)(1, &pf.depth_rbo);
            }
        }
        self.program = LazySlot::Uninit;
        self.depth_program = LazySlot::Uninit;
        self.ghost_program = LazySlot::Uninit;
        self.ssaa_blit_program = LazySlot::Uninit;
        self.ssaa_pool = LazySlot::Uninit;
        self.prewarm_fbo = LazySlot::Uninit;
        self.predraw_warmed_mask = 0;
    }
}

pub(super) fn load_resolved_glcar_mesh(
    custom_path: Option<&Path>,
) -> Result<GlCarMesh, GlCarError> {
    if let Some(path) = custom_path {
        match load_glcar_from_file(path) {
            Ok(mesh) => return Ok(mesh),
            Err(err) => {
                eprintln!(
                    "KODO_GLCAR_WARN: custom pack {} failed ({err}); falling back to default",
                    path.display()
                );
            }
        }
    } else {
        let user_dir = Path::new(DEFAULT_USER_MODELS_DIR);
        for entry in discover_user_glcar_packs(user_dir) {
            if let Some(path) = entry.path.as_deref()
                && let Ok(mesh) = load_glcar_from_file(path)
            {
                return Ok(mesh);
            }
        }
    }
    bundled_default_glcar()
}

fn flatten_wheel_centers(wc: [[f32; 3]; 4]) -> [f32; 12] {
    [
        wc[0][0], wc[0][1], wc[0][2], wc[1][0], wc[1][1], wc[1][2], wc[2][0], wc[2][1], wc[2][2],
        wc[3][0], wc[3][1], wc[3][2],
    ]
}

fn upload_static_car_mesh(gl: &Gl, mesh: GlCarMesh) -> Option<Vehicle3dMeshGpu> {
    if mesh.vertices.is_empty() || mesh.indices.is_empty() {
        return None;
    }
    let interleaved = mesh.unpack_interleaved_vbo();
    let wheel_centers_flat = flatten_wheel_centers(mesh.header.wheel_centers);
    let ssaa_bounds = math::build_conservative_mesh_aabbs(&mesh);
    let index_count = GLsizei::try_from(mesh.indices.len()).ok()?;

    let mut bufs = [0u32; 2];
    unsafe {
        (gl.gen_buffers)(2, bufs.as_mut_ptr());
        let (vbo, ibo) = (bufs[0], bufs[1]);
        if vbo == 0 || ibo == 0 {
            if vbo != 0 {
                (gl.delete_buffers)(1, &vbo);
            }
            if ibo != 0 {
                (gl.delete_buffers)(1, &ibo);
            }
            return None;
        }
        (gl.bind_buffer)(GL_ARRAY_BUFFER, vbo);
        (gl.buffer_data)(
            GL_ARRAY_BUFFER,
            core::mem::size_of_val(interleaved.as_slice()) as GLsizeiptr,
            interleaved.as_ptr() as *const c_void,
            GL_STATIC_DRAW,
        );
        (gl.bind_buffer)(GL_ELEMENT_ARRAY_BUFFER, ibo);
        (gl.buffer_data)(
            GL_ELEMENT_ARRAY_BUFFER,
            core::mem::size_of_val(mesh.indices.as_slice()) as GLsizeiptr,
            mesh.indices.as_ptr() as *const c_void,
            GL_STATIC_DRAW,
        );
        (gl.bind_buffer)(GL_ELEMENT_ARRAY_BUFFER, 0);
        (gl.bind_buffer)(GL_ARRAY_BUFFER, 0);

        Some(Vehicle3dMeshGpu {
            vbo,
            ibo,
            index_count,
            header: mesh.header,
            wheel_centers_flat,
            ssaa_bounds,
        })
    }
}

impl KodoRenderer {
    pub(super) fn ensure_vehicle_3d_program(&mut self) -> Option<Vehicle3dProgram> {
        match self.vehicle_3d.program {
            LazySlot::Ready(p) => Some(p),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let t0 = Instant::now();
                match self.gl.compile_program(
                    "vehicle_3d",
                    CAR_VERT,
                    CAR_FRAG,
                    &[(0, "a_pos"), (1, "a_norm"), (2, "a_mat"), (3, "a_wheel")],
                ) {
                    Ok(prog) => {
                        let p = Vehicle3dProgram {
                            u_mvp: self.gl.uniform_loc(prog, "u_mvp"),
                            u_wheel_angle: self.gl.uniform_loc(prog, "u_wheelAngle"),
                            u_wheel_centers: self.gl.uniform_loc(prog, "u_wheelCenters"),
                            u_cam_pos: self.gl.uniform_loc(prog, "u_camPos"),
                            u_engine_anchor: self.gl.uniform_loc(prog, "u_engineAnchor"),
                            u_accent: self.gl.uniform_loc(prog, "u_accent"),
                            u_headlight: self.gl.uniform_loc(prog, "u_headlight"),
                            u_fog: self.gl.uniform_loc(prog, "u_fog"),
                            u_taillight: self.gl.uniform_loc(prog, "u_taillight"),
                            u_brake: self.gl.uniform_loc(prog, "u_brake"),
                            u_scan_z: self.gl.uniform_loc(prog, "u_scanZ"),
                            u_scan_col: self.gl.uniform_loc(prog, "u_scanCol"),
                            u_oil_glow: self.gl.uniform_loc(prog, "u_oilGlow"),
                            u_tire_glow: self.gl.uniform_loc(prog, "u_tireGlow"),
                            u_front_glow: self.gl.uniform_loc(prog, "u_frontGlow"),
                            u_warn_pulse: self.gl.uniform_loc(prog, "u_warnPulse"),
                            u_car_alpha: self.gl.uniform_loc(prog, "u_carAlpha"),
                            u_ghost: self.gl.uniform_loc(prog, "u_ghost"),
                            prog,
                        };
                        self.log_lazy_ms("vehicle_3d_prog", t0);
                        self.vehicle_3d.program = LazySlot::Ready(p);
                        Some(p)
                    }
                    Err(e) => {
                        eprintln!("KODO_SHADER_ERR(vehicle_3d): {e}");
                        self.vehicle_3d.program = LazySlot::Failed;
                        None
                    }
                }
            }
        }
    }

    pub(super) fn ensure_vehicle_3d_depth_program(&mut self) -> Option<Vehicle3dDepthProgram> {
        match self.vehicle_3d.depth_program {
            LazySlot::Ready(p) => Some(p),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let t0 = Instant::now();
                match self.gl.compile_program(
                    "vehicle_3d_depth",
                    CAR_DEPTH_VERT,
                    CAR_DEPTH_FRAG,
                    &[(0, "a_pos"), (1, "a_wheel")],
                ) {
                    Ok(prog) => {
                        let p = Vehicle3dDepthProgram {
                            u_mvp: self.gl.uniform_loc(prog, "u_mvp"),
                            u_wheel_angle: self.gl.uniform_loc(prog, "u_wheelAngle"),
                            u_wheel_centers: self.gl.uniform_loc(prog, "u_wheelCenters"),
                            prog,
                        };
                        self.log_lazy_ms("vehicle_3d_depth_prog", t0);
                        self.vehicle_3d.depth_program = LazySlot::Ready(p);
                        Some(p)
                    }
                    Err(e) => {
                        eprintln!("KODO_SHADER_ERR(vehicle_3d_depth): {e}");
                        self.vehicle_3d.depth_program = LazySlot::Failed;
                        None
                    }
                }
            }
        }
    }

    pub(super) fn ensure_vehicle_3d_ghost_program(&mut self) -> Option<Vehicle3dGhostProgram> {
        match self.vehicle_3d.ghost_program {
            LazySlot::Ready(p) => Some(p),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let t0 = Instant::now();
                match self.gl.compile_program(
                    "vehicle_3d_ghost",
                    CAR_VERT,
                    CAR_GHOST_FRAG,
                    &[(0, "a_pos"), (1, "a_norm"), (2, "a_mat"), (3, "a_wheel")],
                ) {
                    Ok(prog) => {
                        let p = Vehicle3dGhostProgram {
                            u_mvp: self.gl.uniform_loc(prog, "u_mvp"),
                            u_wheel_angle: self.gl.uniform_loc(prog, "u_wheelAngle"),
                            u_wheel_centers: self.gl.uniform_loc(prog, "u_wheelCenters"),
                            u_cam_pos: self.gl.uniform_loc(prog, "u_camPos"),
                            u_car_alpha: self.gl.uniform_loc(prog, "u_carAlpha"),
                            u_ghost: self.gl.uniform_loc(prog, "u_ghost"),
                            prog,
                        };
                        self.log_lazy_ms("vehicle_3d_ghost_prog", t0);
                        self.vehicle_3d.ghost_program = LazySlot::Ready(p);
                        Some(p)
                    }
                    Err(e) => {
                        eprintln!("KODO_SHADER_ERR(vehicle_3d_ghost): {e}");
                        self.vehicle_3d.ghost_program = LazySlot::Failed;
                        None
                    }
                }
            }
        }
    }

    pub(super) fn ensure_vehicle_3d_mesh(&mut self) -> bool {
        match self.vehicle_3d.mesh {
            LazyMeshSlot::Ready(_) => true,
            LazyMeshSlot::Failed => false,
            LazyMeshSlot::Uninit => {
                let t0 = Instant::now();
                let mesh_res = if let Some(pre) = self.vehicle_3d.preloaded_mesh.take() {
                    Ok(pre)
                } else {
                    load_resolved_glcar_mesh(self.vehicle_3d.custom_pack_path.as_deref())
                };
                match mesh_res
                    .ok()
                    .and_then(|m| upload_static_car_mesh(&self.gl, m))
                {
                    Some(gpu) => {
                        self.log_lazy_ms("vehicle_3d_mesh", t0);
                        self.vehicle_3d.mesh = LazyMeshSlot::Ready(Box::new(gpu));
                        true
                    }
                    None => {
                        eprintln!("KODO_GLCAR_ERR: failed to load or upload 3D vehicle mesh");
                        self.vehicle_3d.mesh = LazyMeshSlot::Failed;
                        false
                    }
                }
            }
        }
    }

    /// Configure an optional runtime custom `.glcar` pack override path.
    ///
    /// Releases any previously uploaded static car VBO/IBO so the new pack uploads lazily on the
    /// next visible 3D frame. Invalid or missing paths log a warning and fall back cleanly to the
    /// bundled default `mazda3-bm-hatch` pack.
    pub fn set_custom_car_pack(&mut self, path: Option<PathBuf>) {
        unsafe {
            self.vehicle_3d.delete_mesh(&self.gl);
        }
        self.vehicle_3d.preloaded_mesh = None;
        self.vehicle_3d.custom_pack_path = path;
    }

    /// Strictly validate and stage a `.glcar` file immediately (used by `kodo_preview --car` so
    /// contributors receive immediate validation errors before rendering).
    pub fn load_car_pack_from_file(&mut self, path: &Path) -> Result<GlCarHeader, GlCarError> {
        let mesh = load_glcar_from_file(path)?;
        let header = mesh.header.clone();
        unsafe {
            self.vehicle_3d.delete_mesh(&self.gl);
        }
        self.vehicle_3d.custom_pack_path = Some(path.to_path_buf());
        self.vehicle_3d.preloaded_mesh = Some(mesh);
        Ok(header)
    }

    /// True once the static 3D vehicle VBO + IBO have been lazily uploaded to the GPU.
    #[inline]
    pub fn is_vehicle_3d_mesh_uploaded(&self) -> bool {
        self.vehicle_3d.mesh.is_ready()
    }

    /// True once the GLSL ES 1.00 3D vehicle shader program has been lazily compiled.
    #[inline]
    pub fn is_vehicle_3d_program_ready(&self) -> bool {
        self.vehicle_3d.program.is_ready()
    }

    /// True once the minimal depth-only GLSL ES 1.00 Z-prepass program has been lazily compiled.
    #[inline]
    pub fn is_vehicle_3d_depth_program_ready(&self) -> bool {
        self.vehicle_3d.depth_program.is_ready()
    }

    /// True once the dedicated Mode B Horizon Ghost shader program has been lazily compiled.
    #[inline]
    pub fn is_vehicle_3d_ghost_program_ready(&self) -> bool {
        self.vehicle_3d.ghost_program.is_ready()
    }

    /// True when the most recent frame is settled post-reveal and permits incremental 3D vehicle
    /// shader/mesh prewarming (strictly `false` during Boot Veil, Reverse, scroll, or `!depth16`).
    #[inline]
    pub fn is_vehicle_3d_warm_allowed(&self) -> bool {
        self.warmup.vehicle_3d_warm_allowed
    }

    /// True once all 3D vehicle GPU resources (`program`, `depth_program`, `ghost_program`,
    /// `ssaa_blit_program`, static `mesh`, `ssaa_fbo`, and offscreen ISA predraws) are initialized
    /// (or permanently failed).
    #[inline]
    pub fn is_vehicle_3d_warmed(&self) -> bool {
        if matches!(self.vehicle_3d.program, LazySlot::Failed)
            || matches!(self.vehicle_3d.depth_program, LazySlot::Failed)
            || matches!(self.vehicle_3d.ghost_program, LazySlot::Failed)
            || matches!(self.vehicle_3d.mesh, LazyMeshSlot::Failed)
        {
            return true;
        }
        self.vehicle_3d.program.is_ready()
            && self.vehicle_3d.depth_program.is_ready()
            && self.vehicle_3d.ghost_program.is_ready()
            && !self.vehicle_3d.ssaa_blit_program.is_uninit()
            && self.vehicle_3d.mesh.is_ready()
            && !self.vehicle_3d.ssaa_pool.is_uninit()
            && self.vehicle_3d.predraw_warmed_mask == VEHICLE_3D_PREDRAW_ALL_MASK
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn vehicle_3d_prewarm_fbo_ids(&self) -> Option<(GLuint, GLuint, GLuint)> {
        self.vehicle_3d
            .prewarm_fbo
            .get()
            .map(|pf| (pf.fbo, pf.color_tex, pf.depth_rbo))
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn vehicle_3d_program_ids(
        &self,
    ) -> (Option<GLuint>, Option<GLuint>, Option<GLuint>) {
        (
            self.vehicle_3d.program.get().map(|p| p.prog),
            self.vehicle_3d.depth_program.get().map(|p| p.prog),
            self.vehicle_3d.ghost_program.get().map(|p| p.prog),
        )
    }

    /// Returns the active 3D vehicle frame context if the 3D car rendered on the current frame.
    #[inline]
    pub(super) fn vehicle_3d_active_frame(&self) -> Option<Vehicle3dActiveFrame> {
        self.vehicle_3d.active_frame
    }

    /// True when the 3D vehicle pipeline is enabled and has not permanently failed.
    ///
    /// Distinct from [`Self::vehicle_3d_active_frame`]: remains `true` on transient zero-alpha
    /// frames (`Reverse -> Vehicle`, `Economy -> i-ELOOP / Maintenance` at small `dt`, `Home`
    /// Stop 2 -> Stop 3 scroll entry, or live NV12 CarPlay dissolves) so 100%-opacity 2D fallback
    /// car/chassis/pulse art never flashes in on depth16 hardware. Triggers zero lazy GL init.
    #[inline]
    pub(super) fn vehicle_3d_uses_3d_pipeline(&self, f: &KodoFrameState) -> bool {
        f.vehicle_3d.has_depth_buffer
            && !matches!(self.vehicle_3d.program, LazySlot::Failed)
            && !matches!(self.vehicle_3d.depth_program, LazySlot::Failed)
            && !matches!(self.vehicle_3d.ghost_program, LazySlot::Failed)
            && !matches!(self.vehicle_3d.mesh, LazyMeshSlot::Failed)
    }
}
