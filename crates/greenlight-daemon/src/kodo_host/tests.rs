// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for `kodo_host` view routing, DMABUF slot rings, `DP-FG` overlay geometry/state,
//! and NV12 shader pre-warm pacing.

use super::carplay_dmabuf::DirectOverlayPool;
use super::dmabuf_ipc::should_skip_dmabuf_rebind;
use super::*;
use mzd_dmabuf_egl::DmabufIpcEvent;

#[test]
fn apply_daemon_view_maps_bench_e2e_views_onto_kodo() {
    let mut eng = KodoEngine::new_live();
    eng.step(1.0 / 60.0, 0.1);
    apply_daemon_view_to_kodo(
        &mut eng,
        UiViewTarget::Settings(SettingCategoryId::Display),
        0.2,
    );
    assert_eq!(eng.frame().screen, Screen::Settings);
    assert_eq!(eng.frame().set_cat_idx, CAT_DISPLAY);

    apply_daemon_view_to_kodo(&mut eng, UiViewTarget::Screen(Screen::CarPlay), 0.3);
    assert_eq!(eng.frame().screen, Screen::CarPlay);

    apply_daemon_view_to_kodo(&mut eng, UiViewTarget::Screen(Screen::Maps), 0.35);
    assert_eq!(eng.frame().screen, Screen::Maps);

    apply_daemon_view_to_kodo(&mut eng, UiViewTarget::Screen(Screen::Home), 0.4);
    assert_eq!(eng.frame().screen, Screen::Home);

    apply_radio_mode_to_kodo(&mut eng, true, 0.5);
    assert_eq!(eng.frame().screen, Screen::Fm);
    assert_eq!(eng.frame().audio.source, AudioSource::Fm);
}

#[test]
fn apply_daemon_view_never_hangs_during_hw_reverse_and_guards_settings_zone() {
    let mut eng = KodoEngine::new_live();
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, 0.1);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert_eq!(eng.frame().home_idx, 0);

    apply_daemon_view_to_kodo(&mut eng, UiViewTarget::Screen(Screen::Home), 0.2);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert_eq!(eng.frame().home_idx, 0);

    apply_daemon_view_to_kodo(
        &mut eng,
        UiViewTarget::Settings(SettingCategoryId::System),
        0.3,
    );
    assert_eq!(eng.frame().screen, Screen::Reverse);

    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, 0.4);
    apply_daemon_view_to_kodo(
        &mut eng,
        UiViewTarget::Settings(SettingCategoryId::System),
        0.5,
    );
    assert_eq!(eng.frame().screen, Screen::Settings);
    assert_eq!(eng.frame().set_cat_idx, CAT_SYSTEM);
}

#[test]
fn kodo_engine_new_live_clears_all_demo_defaults() {
    let eng = KodoEngine::new_live();
    assert!(!eng.frame().carplay.live);
    assert_eq!(eng.frame().carplay.bg_vis, 0.0);
    assert_eq!(eng.frame().reverse.steer_deg, 0.0);
    assert!(!eng.frame().audio.usb_playing);
    assert_eq!(eng.frame().clock.outside_temp_f, None);
}

#[test]
fn mzd_dmabuf_egl_slot_ring_integrates_skip_bg_bind_without_starvation() {
    use mzd_dmabuf_egl::{DmabufGeometry, DmabufSlotRing};
    use mzd_protocol::DmabufPresent;
    use mzd_protocol::dmabuf::DMABUF_CMD_PRESENT;
    use std::fs::File;
    use std::os::fd::OwnedFd;

    let mut ring = DmabufSlotRing::new();
    let fds: Vec<OwnedFd> = (0..8)
        .map(|_| File::open("/dev/null").unwrap().into())
        .collect();
    let geom = DmabufGeometry::nv12(800, 480, 800, 800 * 480, 800);
    let tr = ring.register(geom, fds);
    assert!(tr.old_fds.is_empty());
    assert!(!ring.has_bound_frame());

    assert_eq!(
        ring.enqueue_present(DmabufPresent {
            cmd: DMABUF_CMD_PRESENT,
            buf_idx: 0,
            seq: 1,
            fps_x10: 600,
            meta_word: 0,
        }),
        None
    );
    let p0 = ring.peek_pending().unwrap();
    assert_eq!(p0.slot_index, 0);
    ring.commit_bound(0);
    assert!(ring.has_bound_frame());

    assert!(should_skip_dmabuf_rebind(
        ring.has_bound_frame(),
        true,
        false
    ));
    assert!(!should_skip_dmabuf_rebind(
        ring.has_bound_frame(),
        true,
        true
    ));
    assert!(!should_skip_dmabuf_rebind(false, true, false));
    assert!(!should_skip_dmabuf_rebind(
        ring.has_bound_frame(),
        false,
        false
    ));

    let mut released_count = 0usize;
    for step in 1u32..=20 {
        let buf_idx = 1 + (step % 7);
        if let Some(dropped) = ring.enqueue_present(DmabufPresent {
            cmd: DMABUF_CMD_PRESENT,
            buf_idx,
            seq: step + 1,
            fps_x10: 600,
            meta_word: 0,
        }) {
            assert_ne!(dropped, 0, "pinned displayed slot 0 must never be dropped");
            released_count += 1;
        }
    }
    assert_eq!(released_count, 19);

    let latest = ring.peek_pending().unwrap();
    assert_eq!(latest.slot_index, 7);
    ring.commit_bound(latest.slot_index);
    let (retired, n) = ring.on_post_vsync_swap();
    assert_eq!(&retired[..n], &[0]);
}

#[test]
fn wave14_nv12_prewarm_pacer_staggers_bind_and_variants_awake_and_zero_cooldown_stealth_dark() {
    use linux_gles::{Nv12PrewarmAction, Nv12PrewarmPacer};

    let mut pacer = Nv12PrewarmPacer::default();
    assert_eq!(
        pacer.next_action(Some(7), false),
        Nv12PrewarmAction::BindSlot0Only
    );
    for _ in 0..4 {
        assert_eq!(pacer.next_action(Some(7), false), Nv12PrewarmAction::Idle);
    }
    assert_eq!(
        pacer.next_action(Some(7), false),
        Nv12PrewarmAction::WarmNextVariant
    );
    for _ in 0..4 {
        assert_eq!(pacer.next_action(Some(7), false), Nv12PrewarmAction::Idle);
    }
    assert_eq!(
        pacer.next_action(Some(7), false),
        Nv12PrewarmAction::WarmNextVariant
    );

    pacer.reset();
    assert_eq!(
        pacer.next_action(Some(9), true),
        Nv12PrewarmAction::BindSlot0Only
    );
    assert_eq!(
        pacer.next_action(Some(9), true),
        Nv12PrewarmAction::WarmNextVariant
    );
    assert_eq!(
        pacer.next_action(Some(9), true),
        Nv12PrewarmAction::WarmNextVariant
    );
    assert_eq!(
        pacer.next_action(Some(9), true),
        Nv12PrewarmAction::WarmNextVariant
    );
}

#[test]
fn wave16b_paced_dmabuf_client_exposes_raw_fd_and_clears_on_eof() {
    let dir = std::env::temp_dir().join(format!("gl-w16b-dmabuf-fd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sock_path = dir.join("video.sock");

    let mut client = PacedDmabufClient::new(sock_path.clone());
    assert!(!client.is_connected());
    assert!(client.raw_fd().is_none());

    #[cfg(target_os = "linux")]
    let (lfd, cfd) = {
        use std::mem::{size_of, zeroed};
        let s = unsafe {
            libc::socket(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                0,
            )
        };
        assert!(s >= 0);
        let mut addr: libc::sockaddr_un = unsafe { zeroed() };
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        let bytes = sock_path.as_os_str().as_encoded_bytes();
        for (i, &b) in bytes.iter().enumerate() {
            addr.sun_path[i] = b as libc::c_char;
        }
        assert_eq!(
            unsafe {
                libc::bind(
                    s,
                    &addr as *const libc::sockaddr_un as *const libc::sockaddr,
                    size_of::<libc::sockaddr_un>() as libc::socklen_t,
                )
            },
            0
        );
        assert_eq!(unsafe { libc::listen(s, 2) }, 0);
        client = PacedDmabufClient::new(sock_path.clone());
        let accepted = unsafe { libc::accept(s, std::ptr::null_mut(), std::ptr::null_mut()) };
        (s, accepted)
    };
    #[cfg(not(target_os = "linux"))]
    let (_listener, _peer) = {
        let l = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        client = PacedDmabufClient::new(sock_path.clone());
        let p = l.accept().unwrap().0;
        (l, p)
    };

    assert!(client.is_connected());
    assert!(client.raw_fd().is_some_and(|fd| fd >= 0));

    #[cfg(target_os = "linux")]
    unsafe {
        if cfd >= 0 {
            libc::close(cfd);
        }
        libc::close(lfd);
    }
    #[cfg(not(target_os = "linux"))]
    {
        drop(_peer);
        drop(_listener);
    }

    let ev = client.try_recv();
    assert!(matches!(ev, Some(DmabufIpcEvent::Stopped)));
    assert!(!client.is_connected());
    assert!(client.raw_fd().is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wave16b_nonblocking_flip_dmabuf_ring_defers_bind_while_flip_pending_and_releases_post_vsync() {
    use mzd_dmabuf_egl::{DmabufGeometry, DmabufSlotRing};
    use mzd_protocol::DmabufPresent;
    use mzd_protocol::dmabuf::DMABUF_CMD_PRESENT;
    use std::fs::File;
    use std::os::fd::OwnedFd;

    let mut ring = DmabufSlotRing::new();
    let fds: Vec<OwnedFd> = (0..4)
        .map(|_| File::open("/dev/null").unwrap().into())
        .collect();
    let geom = DmabufGeometry::nv12(800, 480, 800, 800 * 480, 800);
    let _ = ring.register(geom, fds);

    let mk = |idx: u32, seq: u32| DmabufPresent {
        cmd: DMABUF_CMD_PRESENT,
        buf_idx: idx,
        seq,
        fps_x10: 600,
        meta_word: 0,
    };
    assert_eq!(ring.enqueue_present(mk(0, 1)), None);
    ring.commit_bound(0);
    let (_, n0) = ring.on_post_vsync_swap();
    assert_eq!(n0, 0);

    assert_eq!(ring.enqueue_present(mk(1, 2)), None);
    ring.commit_bound(1);
    assert_eq!(ring.enqueue_present(mk(2, 3)), None);
    assert_eq!(ring.enqueue_present(mk(3, 4)), Some(2));
    assert_eq!(ring.peek_pending().map(|p| p.slot_index), Some(3));

    let (retired1, n1) = ring.on_post_vsync_swap();
    assert_eq!(&retired1[..n1], &[0]);

    assert_eq!(ring.peek_pending().map(|p| p.slot_index), Some(3));
    ring.commit_bound(3);
    let (retired2, n2) = ring.on_post_vsync_swap();
    assert_eq!(&retired2[..n2], &[1]);
}

#[test]
fn wave19c_direct_overlay_geometry_requires_native_nv12_full_crop() {
    use linux_gles::is_direct_overlay_geometry_supported;
    use mzd_dmabuf_egl::{CropRect, DmabufGeometry};

    let nv12_native = DmabufGeometry::nv12(800, 480, 800, 800 * 480, 800);
    assert!(is_direct_overlay_geometry_supported(nv12_native, 800, 480));

    let mut zero_crop = nv12_native;
    zero_crop.crop = CropRect::default();
    assert!(is_direct_overlay_geometry_supported(zero_crop, 800, 480));

    let mut sub_crop = nv12_native;
    sub_crop.crop = CropRect {
        x: 8,
        y: 0,
        width: 784,
        height: 480,
    };
    assert!(!is_direct_overlay_geometry_supported(sub_crop, 800, 480));

    let nv12_scaled = DmabufGeometry::nv12(1280, 720, 1280, 1280 * 720, 1280);
    assert!(!is_direct_overlay_geometry_supported(nv12_scaled, 800, 480));
    let rg16 = DmabufGeometry::rgb565(800, 480, 1600);
    assert!(!is_direct_overlay_geometry_supported(rg16, 800, 480));
}

#[test]
fn direct_overlay_pool_state_transitions_are_exclusive() {
    let mut state = DirectOverlayPool::default();
    assert!(!state.is_ready());
    state = DirectOverlayPool::Ready;
    assert!(state.is_ready());
    state = DirectOverlayPool::FailedThisPool;
    assert!(!state.is_ready());
    state.on_drop_master();
    assert_eq!(state, DirectOverlayPool::Unavailable);
}

#[test]
fn carplay_ring_uses_depth2_and_camera_ring_uses_depth1_latest_frame_wins() {
    use linux_gles::{CARPLAY_DMABUF_MAX_PENDING, new_camera_dmabuf_ring, new_carplay_dmabuf_ring};
    use mzd_dmabuf_egl::DmabufGeometry;
    use mzd_protocol::DmabufPresent;
    use mzd_protocol::dmabuf::DMABUF_CMD_PRESENT;
    use std::fs::File;
    use std::os::fd::OwnedFd;

    let mk = |idx: u32, seq: u32| DmabufPresent {
        cmd: DMABUF_CMD_PRESENT,
        buf_idx: idx,
        seq,
        fps_x10: 600,
        meta_word: 0,
    };

    let mut cp_ring = new_carplay_dmabuf_ring();
    assert_eq!(CARPLAY_DMABUF_MAX_PENDING, 2);
    assert_eq!(cp_ring.max_pending(), 2);

    let cp_fds: Vec<OwnedFd> = (0..8)
        .map(|_| File::open("/dev/null").unwrap().into())
        .collect();
    let nv12 = DmabufGeometry::nv12(800, 480, 800, 800 * 480, 800);
    let _ = cp_ring.register(nv12, cp_fds);
    assert_eq!(cp_ring.max_pending(), 2);

    assert_eq!(cp_ring.enqueue_present(mk(0, 1)), None);
    cp_ring.commit_bound(0);
    let (_, n0) = cp_ring.on_post_vsync_swap();
    assert_eq!(n0, 0);

    // Depth-2 bounded FIFO: 2-frame bursts stay queued in FIFO order without dropping, and a 3rd
    // arrival drops only the oldest queued slot (1) while keeping slots 2 and 3 ready.
    assert_eq!(cp_ring.enqueue_present(mk(1, 2)), None);
    assert_eq!(cp_ring.enqueue_present(mk(2, 3)), None);
    assert_eq!(cp_ring.pending_len(), 2);
    assert_eq!(cp_ring.peek_pending().map(|p| p.slot_index), Some(1));

    assert_eq!(cp_ring.enqueue_present(mk(3, 4)), Some(1));
    assert_eq!(cp_ring.pending_len(), 2);
    assert_eq!(cp_ring.peek_pending().map(|p| p.slot_index), Some(2));

    cp_ring.commit_bound(2);
    assert_eq!(cp_ring.pending_len(), 1);
    assert_eq!(cp_ring.peek_pending().map(|p| p.slot_index), Some(3));
    let (ret1, n1) = cp_ring.on_post_vsync_swap();
    assert_eq!(&ret1[..n1], &[0]);

    cp_ring.commit_bound(3);
    assert_eq!(cp_ring.pending_len(), 0);
    assert!(cp_ring.peek_pending().is_none());
    let (ret2, n2) = cp_ring.on_post_vsync_swap();
    assert_eq!(&ret2[..n2], &[2]);

    // Reverse camera ring stays strictly depth-1 latest-frame-wins for minimum FMVSS-111 latency.
    let mut cam_ring = new_camera_dmabuf_ring();
    assert_eq!(cam_ring.max_pending(), 1);
    let cam_fds: Vec<OwnedFd> = (0..4)
        .map(|_| File::open("/dev/null").unwrap().into())
        .collect();
    let rg16 = DmabufGeometry::rgb565(800, 480, 1600);
    let _ = cam_ring.register(rg16, cam_fds);
    assert_eq!(cam_ring.max_pending(), 1);

    assert_eq!(cam_ring.enqueue_present(mk(0, 1)), None);
    cam_ring.commit_bound(0);
    let _ = cam_ring.on_post_vsync_swap();

    assert_eq!(cam_ring.enqueue_present(mk(1, 2)), None);
    assert_eq!(cam_ring.enqueue_present(mk(2, 3)), Some(1));
    assert_eq!(cam_ring.pending_len(), 1);
    assert_eq!(cam_ring.peek_pending().map(|p| p.slot_index), Some(2));
}

struct RecordingCarPlayPoolOps {
    supports_overlay: bool,
    direct_overlay_active: bool,
    events: Vec<String>,
    released: Vec<u32>,
}

impl RecordingCarPlayPoolOps {
    fn new(supports_overlay: bool) -> Self {
        Self {
            supports_overlay,
            direct_overlay_active: false,
            events: Vec::new(),
            released: Vec::new(),
        }
    }
}

impl super::carplay_dmabuf_helpers::CarPlayPoolOps for RecordingCarPlayPoolOps {
    fn wait_pending_flip(&mut self, phase: &str) {
        self.events.push(format!("wait_flip:{phase}"));
    }

    fn is_direct_overlay_active(&self) -> bool {
        self.direct_overlay_active
    }

    fn clear_direct_overlay_pool(&mut self) {
        self.direct_overlay_active = false;
        self.events.push("clear_direct_overlay".into());
    }

    fn supports_direct_overlay(&self) -> bool {
        self.supports_overlay
    }

    fn display_size(&self) -> (u32, u32) {
        (800, 480)
    }

    fn register_direct_overlay_pool(
        &mut self,
        slots: &[mzd_display::DirectOverlaySlotDesc],
    ) -> Result<bool, String> {
        self.events
            .push(format!("register_overlay:{}", slots.len()));
        Ok(self.supports_overlay && !slots.is_empty())
    }

    fn set_external_carplay_texture(
        &mut self,
        tex: Option<(greenlight_kodo::renderer::gl::GLuint, bool)>,
    ) {
        self.events.push(format!("set_ext_tex:{}", tex.is_some()));
    }

    fn reset_carplay_to_black(&mut self) {
        self.events.push("reset_black".into());
    }

    fn send_release(&mut self, buf_idx: u32) {
        self.released.push(buf_idx);
        self.events.push(format!("release:{buf_idx}"));
    }
}

fn make_nv12_reg_v2(count: u32) -> mzd_protocol::DmabufRegV2 {
    mzd_protocol::DmabufRegV2 {
        cmd: mzd_protocol::dmabuf::DMABUF_CMD_REGISTER_V2,
        count,
        width: 800,
        height: 480,
        y_stride: 800,
        u_offset: 800 * 480,
        v_offset: 0,
        uv_stride: 800,
        buf_size: 800 * 480 * 3 / 2,
        fourcc: mzd_protocol::dmabuf::FOURCC_NV12,
    }
}

fn make_present(buf_idx: u32, seq: u32) -> mzd_protocol::DmabufPresent {
    mzd_protocol::DmabufPresent {
        cmd: mzd_protocol::dmabuf::DMABUF_CMD_PRESENT,
        buf_idx,
        seq,
        fps_x10: 600,
        meta_word: 0,
    }
}

fn open_dummy_fds(count: usize) -> Vec<std::os::fd::OwnedFd> {
    (0..count)
        .map(|_| std::fs::File::open("/dev/null").unwrap().into())
        .collect()
}

#[test]
fn carplay_dmabuf_release_active_preserves_ring_across_zero_frame_disconnect() {
    use super::carplay_dmabuf::CarPlayDmabufPool;

    // Reproduces exact bench session_id=2 -> DisconnectDevice -> session_id=3 sequence:
    // mzd-vpu registers 4 DMABUF slots, disconnects before decoding a frame (no CMD_STOP),
    // teardown calls release_active(), then the next session immediately sends Present(0).
    let mut pool = CarPlayDmabufPool::new(None, 0);
    let mut ops = RecordingCarPlayPoolOps::new(true);
    pool.register_with(make_nv12_reg_v2(4), open_dummy_fds(4), &mut ops);
    assert!(pool.is_ring_live());
    assert_eq!(pool.slot_raw_fd_count(), 4);
    assert!(pool.is_direct_overlay_ready());
    assert!(!pool.has_bound_frame());

    ops.events.clear();
    ops.released.clear();
    let was_live = pool.release_active_with(&mut ops);
    assert!(!was_live);
    assert!(
        pool.is_ring_live(),
        "release_active must keep DMABUF ring registered"
    );
    assert_eq!(
        pool.slot_raw_fd_count(),
        4,
        "release_active must retain slot_raw_fds"
    );
    assert!(pool.is_direct_overlay_ready());
    assert!(ops.released.is_empty());
    assert!(
        !ops.events.iter().any(|e| e == "clear_direct_overlay"),
        "inactive overlay must not be torn down unnecessarily: {:?}",
        ops.events
    );
    assert!(ops.events.iter().any(|e| e == "reset_black"));

    // Next session immediately presents slot 0: must succeed with zero dropped frames!
    let dropped = pool.enqueue_present(make_present(0, 1), None);
    assert!(
        !dropped,
        "Present(0) after release_active must not be dropped"
    );
    assert!(pool.has_pending());
    assert!(!pool.has_warned_unregistered_present());
}

#[test]
fn carplay_dmabuf_release_active_orders_overlay_clear_before_release_and_keeps_ring_warm() {
    use super::carplay_dmabuf::CarPlayDmabufPool;

    let mut pool = CarPlayDmabufPool::new(None, 0);
    let mut ops = RecordingCarPlayPoolOps::new(true);
    pool.register_with(make_nv12_reg_v2(4), open_dummy_fds(4), &mut ops);

    // Enqueue slot 0 -> commit bound (active display), enqueue slot 1 (pending), mark DP-FG active.
    assert!(!pool.enqueue_present(make_present(0, 1), None));
    pool.commit_bound_for_test(0);
    assert!(!pool.enqueue_present(make_present(1, 2), None));
    assert!(pool.has_bound_frame());
    assert!(pool.has_pending());
    ops.direct_overlay_active = true;
    ops.events.clear();
    ops.released.clear();

    let _ = pool.release_active_with(&mut ops);
    assert!(!pool.has_bound_frame());
    assert!(!pool.stream_live());
    assert!(!pool.has_pending());
    assert!(pool.is_ring_live());
    assert_eq!(pool.slot_raw_fd_count(), 4);
    assert!(pool.is_direct_overlay_ready());

    // Both tracked slots (0 and 1) must be released strictly AFTER disabling DP-FG & black reset,
    // and strictly BEFORE re-registering KMS overlay FBs.
    let mut released_sorted = ops.released.clone();
    released_sorted.sort_unstable();
    assert_eq!(released_sorted, vec![0, 1]);
    let idx_wait = ops
        .events
        .iter()
        .position(|e| e == "wait_flip:release_active_dmabufs")
        .expect("wait_flip must run");
    let idx_clear_ov = ops
        .events
        .iter()
        .position(|e| e == "clear_direct_overlay")
        .expect("clear_direct_overlay must run when had_overlay");
    let idx_black = ops
        .events
        .iter()
        .position(|e| e == "reset_black")
        .expect("reset_black must run");
    let idx_first_rel = ops
        .events
        .iter()
        .position(|e| e.starts_with("release:"))
        .expect("CMD_RELEASE must run");
    let idx_last_rel = ops
        .events
        .iter()
        .rposition(|e| e.starts_with("release:"))
        .expect("CMD_RELEASE must run");
    let idx_reg_ov = ops
        .events
        .iter()
        .position(|e| e == "register_overlay:4")
        .expect("overlay pool must re-register from warm ring");
    assert!(idx_wait < idx_clear_ov);
    assert!(idx_clear_ov < idx_black);
    assert!(idx_black < idx_first_rel);
    assert!(idx_last_rel < idx_reg_ov);

    // Subsequent Present works immediately on the warm ring.
    assert!(!pool.enqueue_present(make_present(0, 3), None));
    assert!(pool.has_pending());
}

#[test]
fn carplay_dmabuf_enqueue_present_warns_once_per_unregistered_epoch_and_resets_on_register() {
    use super::carplay_dmabuf::CarPlayDmabufPool;
    use super::carplay_dmabuf_helpers::UnregisteredPresentGuard;

    // Direct single-shot guard verification.
    let mut guard = UnregisteredPresentGuard::default();
    assert!(!guard.has_warned());
    assert!(guard.note_present_without_pool(0, 1));
    assert!(guard.has_warned());
    assert!(!guard.note_present_without_pool(1, 2));
    guard.reset();
    assert!(!guard.has_warned());
    assert!(guard.note_present_without_pool(2, 3));

    // Integrated CarPlayDmabufPool unregistered epoch -> register resets -> Present succeeds.
    let mut pool = CarPlayDmabufPool::new(None, 0);
    assert!(!pool.is_ring_live());
    assert!(!pool.has_warned_unregistered_present());
    assert!(pool.enqueue_present(make_present(0, 1), None));
    assert!(pool.has_warned_unregistered_present());
    assert!(pool.enqueue_present(make_present(1, 2), None));
    assert!(pool.has_warned_unregistered_present());

    let mut ops = RecordingCarPlayPoolOps::new(false);
    pool.register_with(make_nv12_reg_v2(4), open_dummy_fds(4), &mut ops);
    assert!(!pool.has_warned_unregistered_present());
    assert!(!pool.enqueue_present(make_present(0, 3), None));
    assert!(pool.has_pending());
    assert!(!pool.has_warned_unregistered_present());
}

#[test]
fn reverse_field_pacer_alternates_bottom_then_top_and_holds_across_cadence_slip() {
    use linux_gles::TestReverseFieldPacer;

    let mut pacer = TestReverseFieldPacer::default();
    assert!(!pacer.renderer_state().enabled);
    assert_eq!(
        pacer.renderer_state().to_uniform_vec4(),
        [0.0, 0.0, 0.0, 0.0]
    );

    // Enable interlaced 30i capture (`weave_30i`, 800x480).
    pacer.set_interlaced(true);
    pacer.set_source_height(480);

    // VSync 0: fresh 30 Hz DMABUF arrives -> Bottom Field (`field_phase = 0`, odd rows = 1.0).
    pacer.on_new_frame();
    assert_eq!(pacer.renderer_state().field_phase, 0);
    assert_eq!(
        pacer.renderer_state().to_uniform_vec4(),
        [1.0, 1.0, 1.0 / 480.0, 480.0]
    );

    // VSync 1 (post-swap): same DMABUF still displayed -> Top Field (`field_phase = 1`, even rows = 0.0).
    pacer.on_reverse_vsync_swapped();
    assert_eq!(pacer.renderer_state().field_phase, 1);
    assert_eq!(
        pacer.renderer_state().to_uniform_vec4(),
        [1.0, 0.0, 1.0 / 480.0, 480.0]
    );

    // VSync 2 (29.97/60 cadence slip): stays pinned on Top Field (`1`) — never steps backwards!
    pacer.on_reverse_vsync_swapped();
    assert_eq!(pacer.renderer_state().field_phase, 1);

    // VSync 3: next fresh 30 Hz DMABUF arrives -> resets to Bottom Field (`0`).
    pacer.on_new_frame();
    assert_eq!(pacer.renderer_state().field_phase, 0);

    // Switching to progressive `vdic_60p` forces passthrough `[0, 0, 0, 0]`.
    pacer.set_interlaced(false);
    assert_eq!(
        pacer.renderer_state().to_uniform_vec4(),
        [0.0, 0.0, 0.0, 0.0]
    );

    // Non-480p heights fail closed to passthrough (`source_height = 0` -> `[0,0,0,0]`).
    pacer.set_interlaced(true);
    pacer.set_source_height(576);
    assert_eq!(pacer.renderer_state().source_height, 0);
    assert!(!pacer.renderer_state().is_active());
    assert_eq!(
        pacer.renderer_state().to_uniform_vec4(),
        [0.0, 0.0, 0.0, 0.0]
    );
    pacer.set_source_height(480);
    assert!(pacer.renderer_state().is_active());

    // Re-enabling and clearing stream resets phase cleanly to 0.
    pacer.on_reverse_vsync_swapped();
    assert_eq!(pacer.renderer_state().field_phase, 1);
    pacer.reset();
    assert_eq!(pacer.renderer_state().field_phase, 0);
}
