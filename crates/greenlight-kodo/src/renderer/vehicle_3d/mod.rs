// SPDX-License-Identifier: GPL-3.0-or-later
//! Generic GLES2 / Desktop GL2.1 3D vehicle renderer driven purely by `.glcar` binary packs.
//!
//! Zero vehicle-specific geometry or coordinates live in Rust or GLSL: wheel centers, engine bay
//! anchor, lamp bloom anchors, scale fit, and baked `feature_line` creases all come from the
//! active `GlCarMesh`. Shader compilation and static VBO/IBO upload happen lazily on first
//! visible 3D draw (`car_alpha > 0.005`), keeping cold-boot First Breath latency at 0.00 ms.

mod draw;
mod math;
mod overlays;
mod prewarm;
pub mod shaders;

use std::path::{Path, PathBuf};

use super::KodoRenderer;
use super::gl::{GLint, GLsizei, GLuint, Gl};
use super::lazy_gl::LazySlot;
use crate::glcar::{
    DEFAULT_USER_MODELS_DIR, GlCarError, GlCarHeader, GlCarMesh, bundled_default_glcar,
    discover_user_glcar_packs, load_glcar_from_file,
};
use crate::state::KodoFrameState;

pub(crate) use math::{Vehicle3dCamera, project_world_to_screen};
#[cfg(test)]
pub(crate) use math::{Vehicle3dCameraParams, build_camera_mvp};
pub(in crate::renderer) use overlays::{
    push_3d_lamp_blooms, push_3d_oil_engine_bars, push_maint_3d_seam_scrim,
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

/// Static GPU buffers (`GL_ARRAY_BUFFER` + `GL_ELEMENT_ARRAY_BUFFER`) and parsed header for one
/// uploaded `.glcar` vehicle pack.
pub(super) struct Vehicle3dMeshGpu {
    pub(super) vbo: GLuint,
    pub(super) ibo: GLuint,
    pub(super) index_count: GLsizei,
    pub(super) header: GlCarHeader,
    pub(super) wheel_centers_flat: [f32; 12],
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

/// Private-field owner of all lazy 3D vehicle GPU resources inside [`KodoRenderer`].
pub(super) struct Vehicle3dResources {
    pub(super) program: LazySlot<Vehicle3dProgram>,
    pub(super) depth_program: LazySlot<Vehicle3dDepthProgram>,
    pub(super) mesh: LazyMeshSlot,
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
            mesh: LazyMeshSlot::Uninit,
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
        }
        self.program = LazySlot::Uninit;
        self.depth_program = LazySlot::Uninit;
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

impl KodoRenderer {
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

    /// True when the most recent frame is settled post-reveal and permits incremental 3D vehicle
    /// shader/mesh prewarming (strictly `false` during Boot Veil, Reverse, scroll, or `!depth16`).
    #[inline]
    pub fn is_vehicle_3d_warm_allowed(&self) -> bool {
        self.warmup.vehicle_3d_warm_allowed
    }

    /// True once all 3D vehicle GPU resources (`program`, `depth_program`, static `mesh`, and
    /// 1x1 offscreen ISA predraws) are initialized (or permanently failed).
    #[inline]
    pub fn is_vehicle_3d_warmed(&self) -> bool {
        if matches!(self.vehicle_3d.program, LazySlot::Failed)
            || matches!(self.vehicle_3d.depth_program, LazySlot::Failed)
            || matches!(self.vehicle_3d.mesh, LazyMeshSlot::Failed)
        {
            return true;
        }
        self.vehicle_3d.program.is_ready()
            && self.vehicle_3d.depth_program.is_ready()
            && self.vehicle_3d.mesh.is_ready()
            && self.vehicle_3d.predraw_warmed_mask == 0b11
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn vehicle_3d_program_ids(&self) -> (Option<GLuint>, Option<GLuint>) {
        (
            self.vehicle_3d.program.get().map(|p| p.prog),
            self.vehicle_3d.depth_program.get().map(|p| p.prog),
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
            && !matches!(self.vehicle_3d.mesh, LazyMeshSlot::Failed)
    }
}
