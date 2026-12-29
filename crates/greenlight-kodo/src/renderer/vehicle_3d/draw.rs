// SPDX-License-Identifier: GPL-3.0-or-later
//! Lazy GLES2 shader compilation, static VBO/IBO upload, 1-pass opaque / 2-pass Mode B Z-prepass
//! rendering, and unconditional GL state restoration for the generic 3D vehicle renderer.

use core::ffi::c_void;
use core::mem::size_of;
use std::time::Instant;

use super::math::{Vehicle3dCameraParams, build_camera_mvp};
use super::overlays::push_3d_tire_floor_rails;
use super::shaders::{CAR_DEPTH_FRAG, CAR_DEPTH_VERT, CAR_FRAG, CAR_VERT};
use super::{
    LazyMeshSlot, Vehicle3dActiveFrame, Vehicle3dDepthProgram, Vehicle3dMeshGpu, Vehicle3dProgram,
    load_resolved_glcar_mesh,
};
use crate::glcar::GlCarMesh;
use crate::renderer::KodoRenderer;
use crate::renderer::geometry::smoothstep;
use crate::renderer::gl::*;
use crate::renderer::lazy_gl::LazySlot;
use crate::renderer::resources::ORTHO_800X480;
use crate::state::{
    KodoFrameState, Screen, VEHICLE_3D_SCAN_EMERALD_RGB, VehicleTab, ease_out_cubic_01,
};
use crate::{SCREEN_H, SCREEN_W};

/// Kodo cyan accent RGB (`#38BDF8`) used on steady Vehicle views.
pub(super) const ACCENT_CYAN: [f32; 3] = [0.22, 0.74, 0.97];
/// Kodo crimson accent RGB (`#F87171`) used on `Maintenance -> Warnings`.
const ACCENT_CRIMSON: [f32; 3] = [0.97, 0.44, 0.44];

/// Effective per-frame 3D vehicle uniform snapshot passed into the GLES2 draw pass.
pub(super) struct CarDrawUniforms {
    pub(super) mvp: [f32; 16],
    pub(super) cam_pos: [f32; 3],
    pub(super) accent: [f32; 3],
    pub(super) car_alpha: f32,
    pub(super) ghost: f32,
    pub(super) oil_glow: f32,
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
        })
    }
}

/// Compute effective 3D car alpha accounting for `plane_gate` and Home First Breath / dive gates.
fn effective_car_alpha(f: &KodoFrameState, plane_gate: f32) -> f32 {
    let mut alpha = (f.vehicle_3d.car_alpha * plane_gate).clamp(0.0, 1.0);
    if f.screen == Screen::Home && f.vehicle_3d.ghost > 0.5 {
        let stage2 = if f.awake {
            ease_out_cubic_01((f.wake_reveal_u.clamp(0.0, 1.0) - 0.17) / 0.46)
        } else {
            f.wake_text.clamp(0.0, 1.0)
        };
        let dive_fade = 1.0 - smoothstep(0.0, 0.65, f.pairing.dive_s.clamp(0.0, 1.0));
        alpha *= stage2 * dive_fade;
    }
    alpha
}

fn select_car_accent(f: &KodoFrameState) -> [f32; 3] {
    if f.vehicle_3d.warn_pulse > 0.08 {
        ACCENT_CRIMSON
    } else if f.vehicle.maint_reset_wave > 0.05 {
        VEHICLE_3D_SCAN_EMERALD_RGB
    } else {
        ACCENT_CYAN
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

    /// Pass 4.5: Render the generic GLES2 3D vehicle (Mode B Horizon Ghost on Home Stop 3,
    /// locked side profile on `i-ELOOP`, and left-stage choreography on `Maintenance`).
    ///
    /// Skips depth clear, lazy shader compile, and lazy VBO/IBO upload completely (`0.00 ms`)
    /// whenever `!has_depth_buffer || car_alpha <= 0.005 || Screen::Reverse`.
    pub(in crate::renderer) fn render_vehicle_3d_layer(
        &mut self,
        f: &KodoFrameState,
        target_fbo: GLuint,
        plane_gate: f32,
        day_boost: f32,
    ) {
        self.vehicle_3d.active_frame = None;
        if !f.vehicle_3d.has_depth_buffer || f.screen == Screen::Reverse || f.reverse.w > 0.001 {
            return;
        }
        let car_alpha = effective_car_alpha(f, plane_gate);
        if car_alpha <= 0.005 {
            return;
        }

        let ghost = f.vehicle_3d.ghost.clamp(0.0, 1.0);
        let steady_opaque = ghost <= 0.01 && car_alpha >= 0.99;

        let Some(prog) = self.ensure_vehicle_3d_program() else {
            return;
        };
        let depth_prog = if steady_opaque {
            None
        } else {
            let Some(dp) = self.ensure_vehicle_3d_depth_program() else {
                return;
            };
            Some(dp)
        };
        if !self.ensure_vehicle_3d_mesh() {
            return;
        }
        let Some(mesh) = self.vehicle_3d.mesh.get() else {
            return;
        };

        let on_ieloop = f.screen == Screen::Vehicle
            && f.vehicle.ieloop_equipped
            && f.vehicle.tab == VehicleTab::IEloop;
        let fit_w = if on_ieloop { 1.0 - ghost } else { 0.0 };
        let fit = [
            mesh.header.ieloop_overlay_fit[0] * fit_w,
            mesh.header.ieloop_overlay_fit[1] * fit_w,
        ];
        let idle_breath = if f.screen == Screen::Home && ghost > 0.5 {
            (f.time_s * 0.58).sin() * 0.025 * ghost
        } else {
            0.0
        };
        let cam = build_camera_mvp(Vehicle3dCameraParams {
            yaw: f.vehicle_3d.yaw + idle_breath,
            pitch: f.vehicle_3d.pitch,
            dist: f.vehicle_3d.dist,
            cx: f.vehicle_3d.cx + fit[0],
            cy: f.vehicle_3d.cy + fit[1],
            fov_px: f.vehicle_3d.fov,
            scale_fit: mesh.header.scale_fit,
        });

        let active = Vehicle3dActiveFrame {
            cam,
            car_alpha,
            ghost,
            wheel_centers: mesh.header.wheel_centers,
            engine_bay_anchor: mesh.header.engine_bay_anchor,
            lamp_bloom_anchors: mesh.header.lamp_bloom_anchors,
            lamp_bloom_valid_mask: mesh.header.lamp_bloom_valid_mask,
        };
        self.vehicle_3d.active_frame = Some(active);

        // Pre-car ground-plane Tire Rotation rails & contact pads (occluded naturally by 3D car).
        let rail_vis = f.vehicle_3d.tire_glow * car_alpha * (1.0 - ghost);
        if rail_vis > 0.015 {
            self.ribbons.clear();
            push_3d_tire_floor_rails(&mut self.ribbons, &active, f.time_s, rail_vis, day_boost);
            self.flush_ribbons(&ORTHO_800X480, false);
        }

        let Some(mesh) = self.vehicle_3d.mesh.get() else {
            return;
        };
        let uniforms = CarDrawUniforms {
            mvp: cam.mvp,
            cam_pos: cam.cam_pos,
            accent: select_car_accent(f),
            car_alpha,
            ghost,
            oil_glow: f.vehicle_3d.oil_glow * (0.80 + 0.20 * (f.time_s * 2.8).sin()),
        };
        let draws = draw_car_mesh_gles2(&self.gl, target_fbo, prog, depth_prog, mesh, f, &uniforms);
        self.last_stats.draw_calls += draws;
    }
}

fn draw_car_mesh_gles2(
    gl: &Gl,
    target_fbo: GLuint,
    prog: Vehicle3dProgram,
    depth_prog: Option<Vehicle3dDepthProgram>,
    mesh: &Vehicle3dMeshGpu,
    f: &KodoFrameState,
    u: &CarDrawUniforms,
) -> u32 {
    let stride = (8 * size_of::<f32>()) as GLsizei;

    unsafe {
        (gl.bind_framebuffer)(GL_FRAMEBUFFER, target_fbo);
        (gl.viewport)(0, 0, SCREEN_W as GLsizei, SCREEN_H as GLsizei);

        // Clear depth buffer ONLY when 3D vehicle actually draws on this frame.
        gl.clear_depth(1.0);
        (gl.depth_mask)(GL_TRUE);
        (gl.clear)(GL_DEPTH_BUFFER_BIT);

        (gl.enable)(GL_DEPTH_TEST);
        (gl.enable)(GL_CULL_FACE);
        (gl.cull_face)(GL_BACK);
        (gl.front_face)(GL_CCW);

        (gl.bind_buffer)(GL_ARRAY_BUFFER, mesh.vbo);
        (gl.bind_buffer)(GL_ELEMENT_ARRAY_BUFFER, mesh.ibo);

        let draw_count = if let Some(dprog) = depth_prog {
            // Pass A: Minimal depth-only Z-prepass (`CAR_DEPTH_VERT`/`CAR_DEPTH_FRAG`, zero
            // varyings, zero normal/material fetch, 1-instruction constant frag output).
            (gl.use_program)(dprog.prog);
            bind_depth_car_attribs(gl, stride);
            upload_depth_car_uniforms(gl, dprog, mesh, &u.mvp, f.vehicle_3d.wheel_angle);
            (gl.color_mask)(GL_FALSE, GL_FALSE, GL_FALSE, GL_FALSE);
            (gl.depth_mask)(GL_TRUE);
            (gl.depth_func)(GL_LESS);
            (gl.disable)(GL_BLEND);
            (gl.draw_elements)(
                GL_TRIANGLES,
                mesh.index_count,
                GL_UNSIGNED_SHORT,
                core::ptr::null(),
            );

            // Pass B: Front-surface blended pass using pre-populated 16-bit depth (`GL_LEQUAL`).
            (gl.use_program)(prog.prog);
            bind_full_car_attribs(gl, stride);
            upload_car_uniforms(gl, prog, mesh, f, u);
            (gl.color_mask)(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
            (gl.depth_mask)(GL_FALSE);
            (gl.depth_func)(GL_LEQUAL);
            (gl.enable)(GL_BLEND);
            (gl.blend_func)(GL_ONE, GL_ONE_MINUS_SRC_ALPHA);
            (gl.draw_elements)(
                GL_TRIANGLES,
                mesh.index_count,
                GL_UNSIGNED_SHORT,
                core::ptr::null(),
            );
            2
        } else {
            // Fast 1-pass opaque draw on steady i-ELOOP / Maintenance frames.
            (gl.use_program)(prog.prog);
            bind_full_car_attribs(gl, stride);
            upload_car_uniforms(gl, prog, mesh, f, u);
            (gl.color_mask)(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
            (gl.depth_mask)(GL_TRUE);
            (gl.depth_func)(GL_LEQUAL);
            (gl.disable)(GL_BLEND);
            (gl.draw_elements)(
                GL_TRIANGLES,
                mesh.index_count,
                GL_UNSIGNED_SHORT,
                core::ptr::null(),
            );
            1
        };

        restore_post_car_gl_state(gl);
        draw_count
    }
}

pub(super) unsafe fn bind_depth_car_attribs(gl: &Gl, stride: GLsizei) {
    unsafe {
        (gl.disable_vertex_attrib_array)(3);
        (gl.disable_vertex_attrib_array)(2);
        (gl.enable_vertex_attrib_array)(0);
        (gl.enable_vertex_attrib_array)(1);
        (gl.vertex_attrib_pointer)(0, 3, GL_FLOAT, GL_FALSE, stride, core::ptr::null());
        (gl.vertex_attrib_pointer)(1, 1, GL_FLOAT, GL_FALSE, stride, (7 * 4) as *const c_void);
    }
}

pub(super) unsafe fn bind_full_car_attribs(gl: &Gl, stride: GLsizei) {
    unsafe {
        (gl.enable_vertex_attrib_array)(0);
        (gl.enable_vertex_attrib_array)(1);
        (gl.enable_vertex_attrib_array)(2);
        (gl.enable_vertex_attrib_array)(3);
        (gl.vertex_attrib_pointer)(0, 3, GL_FLOAT, GL_FALSE, stride, core::ptr::null());
        (gl.vertex_attrib_pointer)(1, 3, GL_FLOAT, GL_FALSE, stride, (3 * 4) as *const c_void);
        (gl.vertex_attrib_pointer)(2, 1, GL_FLOAT, GL_FALSE, stride, (6 * 4) as *const c_void);
        (gl.vertex_attrib_pointer)(3, 1, GL_FLOAT, GL_FALSE, stride, (7 * 4) as *const c_void);
    }
}

pub(super) unsafe fn restore_post_car_gl_state(gl: &Gl) {
    unsafe {
        (gl.disable_vertex_attrib_array)(3);
        (gl.disable_vertex_attrib_array)(2);
        (gl.disable_vertex_attrib_array)(1);
        (gl.disable_vertex_attrib_array)(0);
        (gl.bind_buffer)(GL_ELEMENT_ARRAY_BUFFER, 0);
        (gl.bind_buffer)(GL_ARRAY_BUFFER, 0);
        (gl.color_mask)(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
        (gl.depth_mask)(GL_TRUE);
        (gl.depth_func)(GL_LESS);
        (gl.disable)(GL_DEPTH_TEST);
        (gl.disable)(GL_CULL_FACE);
        (gl.enable)(GL_BLEND);
        (gl.blend_func)(GL_ONE, GL_ONE_MINUS_SRC_ALPHA);
    }
}

pub(super) unsafe fn upload_depth_car_uniforms(
    gl: &Gl,
    prog: Vehicle3dDepthProgram,
    mesh: &Vehicle3dMeshGpu,
    mvp: &[f32; 16],
    wheel_angle: f32,
) {
    unsafe {
        (gl.uniform_matrix_4fv)(prog.u_mvp, 1, GL_FALSE, mvp.as_ptr());
        (gl.uniform_1f)(prog.u_wheel_angle, wheel_angle);
        (gl.uniform_3fv)(prog.u_wheel_centers, 4, mesh.wheel_centers_flat.as_ptr());
    }
}

pub(super) unsafe fn upload_car_uniforms(
    gl: &Gl,
    prog: Vehicle3dProgram,
    mesh: &Vehicle3dMeshGpu,
    f: &KodoFrameState,
    u: &CarDrawUniforms,
) {
    let v3 = &f.vehicle_3d;
    let ea = mesh.header.engine_bay_anchor;
    unsafe {
        (gl.uniform_matrix_4fv)(prog.u_mvp, 1, GL_FALSE, u.mvp.as_ptr());
        (gl.uniform_1f)(prog.u_wheel_angle, v3.wheel_angle);
        (gl.uniform_3fv)(prog.u_wheel_centers, 4, mesh.wheel_centers_flat.as_ptr());
        (gl.uniform_3f)(prog.u_cam_pos, u.cam_pos[0], u.cam_pos[1], u.cam_pos[2]);
        (gl.uniform_3f)(prog.u_engine_anchor, ea[0], ea[1], ea[2]);
        (gl.uniform_3f)(prog.u_accent, u.accent[0], u.accent[1], u.accent[2]);
        (gl.uniform_1f)(prog.u_headlight, v3.headlight);
        (gl.uniform_1f)(prog.u_fog, v3.fog);
        (gl.uniform_1f)(prog.u_taillight, v3.taillight);
        (gl.uniform_1f)(prog.u_brake, v3.brake);
        (gl.uniform_1f)(prog.u_scan_z, v3.scan_z);
        (gl.uniform_3f)(
            prog.u_scan_col,
            v3.scan_rgb[0],
            v3.scan_rgb[1],
            v3.scan_rgb[2],
        );
        (gl.uniform_1f)(prog.u_oil_glow, u.oil_glow);
        (gl.uniform_1f)(prog.u_tire_glow, v3.tire_glow);
        (gl.uniform_1f)(prog.u_front_glow, v3.front_glow);
        (gl.uniform_1f)(prog.u_warn_pulse, v3.warn_pulse);
        (gl.uniform_1f)(prog.u_car_alpha, u.car_alpha);
        (gl.uniform_1f)(prog.u_ghost, u.ghost);
    }
}
