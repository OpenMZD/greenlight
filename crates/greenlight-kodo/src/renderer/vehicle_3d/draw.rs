// SPDX-License-Identifier: GPL-3.0-or-later
//! 1-pass opaque / 2-pass Mode B Z-prepass GLES2 rendering, uniform upload, and unconditional GL
//! state restoration for the generic 3D vehicle renderer.

use core::ffi::c_void;
use core::mem::size_of;

use super::math::{
    Vehicle3dCameraParams, build_camera_mvp, build_camera_mvp_for_subrect,
    compute_ssaa_logical_rect,
};
use super::overlays::push_3d_tire_floor_rails;
use super::ssaa::{SSAA_SCALE_DEN, blit_ssaa_to_target, select_ssaa_bucket};
use super::{
    Vehicle3dActiveFrame, Vehicle3dDepthProgram, Vehicle3dGhostProgram, Vehicle3dMeshGpu,
    Vehicle3dProgram,
};
use crate::renderer::KodoRenderer;
use crate::renderer::geometry::smoothstep;
use crate::renderer::gl::*;
use crate::renderer::resources::ORTHO_800X480;
use crate::state::{
    KodoFrameState, Screen, VEHICLE_3D_SCAN_EMERALD_RGB, VehicleTab, ease_out_cubic_01,
};
use crate::{SCREEN_H, SCREEN_W};

/// Kodo cyan accent RGB (`#38BDF8`) used on steady Vehicle views.
pub(super) const ACCENT_CYAN: [f32; 3] = [0.22, 0.74, 0.97];
/// Kodo crimson accent RGB (`#F87171`) used on `Maintenance -> Warnings`.
const ACCENT_CRIMSON: [f32; 3] = [0.97, 0.44, 0.44];

/// Render target destination for the 3D vehicle mesh draw pass.
enum CarRenderTarget {
    /// Direct `800x480` fallback into `target_fbo` (depth-only clear, preserves backdrop).
    Direct { fbo: GLuint },
    /// Offscreen shape-matched supersampled `GL_RGBA` + `GL_DEPTH_COMPONENT16` FBO with full-FBO
    /// fast clear to `(0, 0, 0, 0)` + depth `1.0` and tight `vp_w x vp_h` viewport.
    Ssaa {
        fbo: GLuint,
        vp_w: GLsizei,
        vp_h: GLsizei,
    },
}

/// Selected 3D vehicle GLES2 shader pass schedule for the current frame.
enum CarPassMode {
    /// Single-pass opaque draw with full `CAR_FRAG` (used for steady Vehicle tabs, and for
    /// cross-morph / fade frames inside the clean transparent offscreen SSAA FBO).
    OpaqueMain(Vehicle3dProgram),
    /// Single-pass Mode B Horizon Ghost (`ghost >= 0.995`) directly into the clean transparent
    /// offscreen SSAA FBO (eliminates Pass A Z-prepass + PE blend read-modify-write while keeping
    /// pixel-identical front-most occlusion before the final premultiplied SSAA downsample blit).
    OpaqueGhost(Vehicle3dGhostProgram),
    /// Direct-FBO fallback Mode B Horizon Ghost (`ghost >= 0.995`): Pass A depth-only + Pass B lean `CAR_GHOST_FRAG`.
    TwoPassGhost {
        depth: Vehicle3dDepthProgram,
        ghost: Vehicle3dGhostProgram,
    },
    /// Direct-FBO fallback cross-morph / fade (`0.01 < ghost < 0.995` or `car_alpha < 0.99`): Pass A depth-only + Pass B `CAR_FRAG`.
    TwoPassMain {
        depth: Vehicle3dDepthProgram,
        main: Vehicle3dProgram,
    },
}

/// Effective per-frame 3D vehicle uniform snapshot passed into the GLES2 draw pass.
pub(super) struct CarDrawUniforms {
    pub(super) mvp: [f32; 16],
    pub(super) cam_pos: [f32; 3],
    pub(super) accent: [f32; 3],
    pub(super) car_alpha: f32,
    pub(super) ghost: f32,
    pub(super) oil_glow: f32,
}

/// Resolve the effective screen owning the 3D vehicle layer, preserving the outgoing native
/// screen while entering `Screen::CarPlay` before its optical dissolve completes.
pub(in crate::renderer) fn effective_vehicle_3d_screen(f: &KodoFrameState) -> Screen {
    if f.screen == Screen::CarPlay
        && !f.carplay.enter_from_boot_veil
        && f.carplay.enter_plane_alpha > 0.001
        && let Some(from) = f.carplay.enter_from
    {
        from
    } else {
        f.screen
    }
}

/// Compute effective 3D car alpha accounting for `plane_gate` and Home First Breath / dive gates.
fn effective_car_alpha(f: &KodoFrameState, plane_gate: f32) -> f32 {
    let mut alpha = (f.vehicle_3d.car_alpha * plane_gate).clamp(0.0, 1.0);
    if effective_vehicle_3d_screen(f) == Screen::Home && f.vehicle_3d.ghost > 0.5 {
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
    fn resolve_car_pass_mode(
        &mut self,
        using_ssaa: bool,
        steady_opaque: bool,
        primary_ghost: Option<Vehicle3dGhostProgram>,
        primary_main: Option<Vehicle3dProgram>,
    ) -> Option<CarPassMode> {
        if using_ssaa {
            // Inside a freshly cleared transparent `(0, 0, 0, 0)` SSAA FBO, single-pass depth-
            // tested opaque writes produce exact front-most occlusion with zero X-ray double-
            // blending before the final premultiplied downsample blit onto `target_fbo`.
            if let Some(ghost_prog) = primary_ghost {
                return Some(CarPassMode::OpaqueGhost(ghost_prog));
            }
            return primary_main.map(CarPassMode::OpaqueMain);
        }
        if steady_opaque {
            return primary_main.map(CarPassMode::OpaqueMain);
        }
        let depth = self.ensure_vehicle_3d_depth_program()?;
        if let Some(ghost_prog) = primary_ghost {
            Some(CarPassMode::TwoPassGhost {
                depth,
                ghost: ghost_prog,
            })
        } else {
            primary_main.map(|main| CarPassMode::TwoPassMain { depth, main })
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
        let primary_ghost = if ghost >= 0.995 {
            let Some(gp) = self.ensure_vehicle_3d_ghost_program() else {
                return;
            };
            Some(gp)
        } else {
            None
        };
        let primary_main = if primary_ghost.is_none() {
            let Some(mp) = self.ensure_vehicle_3d_program() else {
                return;
            };
            Some(mp)
        } else {
            None
        };
        if !self.ensure_vehicle_3d_mesh() {
            return;
        }
        let Some(mesh) = self.vehicle_3d.mesh.get() else {
            return;
        };

        let disp_screen = effective_vehicle_3d_screen(f);
        let on_ieloop = disp_screen == Screen::Vehicle
            && f.vehicle.ieloop_equipped
            && f.vehicle.tab == VehicleTab::IEloop;
        let fit_w = if on_ieloop { 1.0 - ghost } else { 0.0 };
        let fit = [
            mesh.header.ieloop_overlay_fit[0] * fit_w,
            mesh.header.ieloop_overlay_fit[1] * fit_w,
        ];
        let idle_breath = if disp_screen == Screen::Home && ghost > 0.5 {
            (f.time_s * 0.58).sin() * 0.025 * ghost
        } else {
            0.0
        };
        let cam_params = Vehicle3dCameraParams {
            yaw: f.vehicle_3d.yaw + idle_breath,
            pitch: f.vehicle_3d.pitch,
            dist: f.vehicle_3d.dist,
            cx: f.vehicle_3d.cx + fit[0],
            cy: f.vehicle_3d.cy + fit[1],
            fov_px: f.vehicle_3d.fov,
            scale_fit: mesh.header.scale_fit,
        };
        let cam = build_camera_mvp(cam_params);
        let ssaa_rect = compute_ssaa_logical_rect(
            &mesh.ssaa_bounds,
            &cam.mvp,
            SSAA_SCALE_DEN,
            SCREEN_W as i32,
            SCREEN_H as i32,
        );
        let active = Vehicle3dActiveFrame {
            cam,
            car_alpha,
            ghost,
            wheel_centers: mesh.header.wheel_centers,
            engine_bay_anchor: mesh.header.engine_bay_anchor,
            lamp_bloom_anchors: mesh.header.lamp_bloom_anchors,
            lamp_bloom_valid_mask: mesh.header.lamp_bloom_valid_mask,
        };

        // Compile the lightweight blit shader BEFORE allocating the offscreen SSAA FBO pool so a
        // blit shader compile failure skips FBO allocation entirely and falls back directly.
        let ssaa_plan = ssaa_rect.and_then(|rect| {
            let blit = self.ensure_vehicle_3d_ssaa_blit_program()?;
            let pool = self.ensure_vehicle_3d_ssaa_pool(target_fbo)?;
            let sel = select_ssaa_bucket(&pool, rect)?;
            Some((rect, sel, blit))
        });
        let Some(pass_mode) = self.resolve_car_pass_mode(
            ssaa_plan.is_some(),
            steady_opaque,
            primary_ghost,
            primary_main,
        ) else {
            return;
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
        let oil_glow = f.vehicle_3d.oil_glow * (0.80 + 0.20 * (f.time_s * 2.8).sin());
        let accent = select_car_accent(f);

        if let Some((rect, sel, blit)) = ssaa_plan {
            let sub_cam = build_camera_mvp_for_subrect(cam_params, rect);
            let uniforms = CarDrawUniforms {
                mvp: sub_cam.mvp,
                cam_pos: cam.cam_pos,
                accent,
                car_alpha,
                ghost,
                oil_glow,
            };
            let target = CarRenderTarget::Ssaa {
                fbo: sel.fbo.fbo,
                vp_w: sel.vp_w,
                vp_h: sel.vp_h,
            };
            let draws = draw_car_mesh_gles2(&self.gl, target, pass_mode, mesh, f, &uniforms);
            unsafe {
                blit_ssaa_to_target(&self.gl, target_fbo, sel, blit, self.vbo_fs_quad, rect);
            }
            self.last_stats.draw_calls += draws + 1;
        } else {
            let uniforms = CarDrawUniforms {
                mvp: cam.mvp,
                cam_pos: cam.cam_pos,
                accent,
                car_alpha,
                ghost,
                oil_glow,
            };
            let draws = draw_car_mesh_gles2(
                &self.gl,
                CarRenderTarget::Direct { fbo: target_fbo },
                pass_mode,
                mesh,
                f,
                &uniforms,
            );
            self.last_stats.draw_calls += draws;
        }
    }
}

fn draw_car_mesh_gles2(
    gl: &Gl,
    target: CarRenderTarget,
    pass_mode: CarPassMode,
    mesh: &Vehicle3dMeshGpu,
    f: &KodoFrameState,
    u: &CarDrawUniforms,
) -> u32 {
    let stride = (8 * size_of::<f32>()) as GLsizei;

    unsafe {
        match target {
            CarRenderTarget::Direct { fbo } => {
                (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo);
                (gl.viewport)(0, 0, SCREEN_W as GLsizei, SCREEN_H as GLsizei);
                (gl.disable)(GL_SCISSOR_TEST);
                // Clear depth buffer ONLY when 3D vehicle actually draws on this frame.
                gl.clear_depth(1.0);
                (gl.depth_mask)(GL_TRUE);
                (gl.clear)(GL_DEPTH_BUFFER_BIT);
            }
            CarRenderTarget::Ssaa { fbo, vp_w, vp_h } => {
                (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo);
                // Unscissored full-FBO clear uses Vivante GC2000 hardware TS fast-clear and
                // guarantees transparent (0, 0, 0, 0) outside the active supersampled viewport.
                (gl.disable)(GL_SCISSOR_TEST);
                (gl.color_mask)(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
                (gl.depth_mask)(GL_TRUE);
                (gl.clear_color)(0.0, 0.0, 0.0, 0.0);
                gl.clear_depth(1.0);
                (gl.clear)(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);
                (gl.viewport)(0, 0, vp_w, vp_h);
            }
        }

        (gl.enable)(GL_DEPTH_TEST);
        (gl.enable)(GL_CULL_FACE);
        (gl.cull_face)(GL_BACK);
        (gl.front_face)(GL_CCW);

        (gl.bind_buffer)(GL_ARRAY_BUFFER, mesh.vbo);
        (gl.bind_buffer)(GL_ELEMENT_ARRAY_BUFFER, mesh.ibo);

        let draw_count = match pass_mode {
            CarPassMode::OpaqueMain(prog) => {
                // Fast 1-pass opaque draw (`CAR_FRAG`).
                (gl.use_program)(prog.prog);
                bind_full_car_attribs(gl, stride);
                upload_car_uniforms(gl, prog, mesh, f, u);
                draw_opaque_main_pass(gl, mesh.index_count);
                1
            }
            CarPassMode::OpaqueGhost(ghost) => {
                // Fast 1-pass Mode B Horizon Ghost (`CAR_VERT`/`CAR_GHOST_FRAG`) directly into the
                // clean transparent SSAA FBO (half the vertex/raster cost of 2-pass Z-prepass).
                (gl.use_program)(ghost.prog);
                bind_full_car_attribs(gl, stride);
                upload_ghost_car_uniforms(gl, ghost, mesh, f.vehicle_3d.wheel_angle, u);
                draw_opaque_main_pass(gl, mesh.index_count);
                1
            }
            CarPassMode::TwoPassGhost { depth, ghost } => {
                // Pass A: Minimal depth-only Z-prepass (`CAR_DEPTH_VERT`/`CAR_DEPTH_FRAG`).
                draw_depth_prepass_count(
                    gl,
                    depth,
                    mesh,
                    stride,
                    &u.mvp,
                    f.vehicle_3d.wheel_angle,
                    mesh.index_count,
                );
                // Pass B: Ultra-lean Mode B Horizon Ghost (`CAR_VERT`/`CAR_GHOST_FRAG`).
                (gl.use_program)(ghost.prog);
                bind_full_car_attribs(gl, stride);
                upload_ghost_car_uniforms(gl, ghost, mesh, f.vehicle_3d.wheel_angle, u);
                draw_blended_front_pass(gl, mesh.index_count);
                2
            }
            CarPassMode::TwoPassMain { depth, main } => {
                // Pass A: Minimal depth-only Z-prepass (`CAR_DEPTH_VERT`/`CAR_DEPTH_FRAG`).
                draw_depth_prepass_count(
                    gl,
                    depth,
                    mesh,
                    stride,
                    &u.mvp,
                    f.vehicle_3d.wheel_angle,
                    mesh.index_count,
                );
                // Pass B: Full material blended cross-morph pass (`CAR_VERT`/`CAR_FRAG`).
                (gl.use_program)(main.prog);
                bind_full_car_attribs(gl, stride);
                upload_car_uniforms(gl, main, mesh, f, u);
                draw_blended_front_pass(gl, mesh.index_count);
                2
            }
        };

        restore_post_car_gl_state(gl);
        draw_count
    }
}

pub(super) unsafe fn draw_opaque_main_pass(gl: &Gl, index_count: GLsizei) {
    unsafe {
        (gl.color_mask)(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
        (gl.depth_mask)(GL_TRUE);
        (gl.depth_func)(GL_LEQUAL);
        (gl.disable)(GL_BLEND);
        (gl.draw_elements)(
            GL_TRIANGLES,
            index_count,
            GL_UNSIGNED_SHORT,
            core::ptr::null(),
        );
    }
}

pub(super) unsafe fn draw_depth_prepass_count(
    gl: &Gl,
    depth: Vehicle3dDepthProgram,
    mesh: &Vehicle3dMeshGpu,
    stride: GLsizei,
    mvp: &[f32; 16],
    wheel_angle: f32,
    index_count: GLsizei,
) {
    unsafe {
        (gl.use_program)(depth.prog);
        bind_depth_car_attribs(gl, stride);
        upload_depth_car_uniforms(gl, depth, mesh, mvp, wheel_angle);
        (gl.color_mask)(GL_FALSE, GL_FALSE, GL_FALSE, GL_FALSE);
        (gl.depth_mask)(GL_TRUE);
        (gl.depth_func)(GL_LESS);
        (gl.disable)(GL_BLEND);
        (gl.draw_elements)(
            GL_TRIANGLES,
            index_count,
            GL_UNSIGNED_SHORT,
            core::ptr::null(),
        );
    }
}

pub(super) unsafe fn draw_blended_front_pass(gl: &Gl, index_count: GLsizei) {
    unsafe {
        (gl.color_mask)(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
        (gl.depth_mask)(GL_FALSE);
        (gl.depth_func)(GL_LEQUAL);
        (gl.enable)(GL_BLEND);
        (gl.blend_func)(GL_ONE, GL_ONE_MINUS_SRC_ALPHA);
        (gl.draw_elements)(
            GL_TRIANGLES,
            index_count,
            GL_UNSIGNED_SHORT,
            core::ptr::null(),
        );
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
        (gl.use_program)(0);
        (gl.disable)(GL_SCISSOR_TEST);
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

pub(super) unsafe fn upload_ghost_car_uniforms(
    gl: &Gl,
    prog: Vehicle3dGhostProgram,
    mesh: &Vehicle3dMeshGpu,
    wheel_angle: f32,
    u: &CarDrawUniforms,
) {
    unsafe {
        (gl.uniform_matrix_4fv)(prog.u_mvp, 1, GL_FALSE, u.mvp.as_ptr());
        (gl.uniform_1f)(prog.u_wheel_angle, wheel_angle);
        (gl.uniform_3fv)(prog.u_wheel_centers, 4, mesh.wheel_centers_flat.as_ptr());
        (gl.uniform_3f)(prog.u_cam_pos, u.cam_pos[0], u.cam_pos[1], u.cam_pos[2]);
        (gl.uniform_1f)(prog.u_car_alpha, u.car_alpha);
        (gl.uniform_1f)(prog.u_ghost, u.ghost);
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
