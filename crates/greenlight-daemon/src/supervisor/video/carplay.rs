// SPDX-License-Identifier: GPL-3.0-or-later
//! Zero-copy CODA960 `video.sock` DMABUF draining & binding and CarPlay video session sync.

use super::camera::TickCameraVideo;
use super::{VideoDrainRefs, VideoExternalRefs, VideoPresentationPipeline};
use crate::log_ts::mono_now_us;
use crate::supervisor::FrameClock;
use crate::supervisor::bt_pairing::resolve_live_session_bt_mac;
use crate::supervisor::drm_flip::is_direct_overlay_carplay_eligible;
use greenlight_kodo::state::{KodoEngine, KodoInput, Screen};
use mzd_dmabuf_egl::DmabufIpcEvent;
use mzd_protocol::StateSnapshot;

/// Persistent CarPlay video surface state held privately inside [`VideoPresentationPipeline`].
#[derive(Debug, Default)]
pub(super) struct CarPlayVideoState {
    pub(super) last_carplay_live: bool,
    pub(super) last_cp_video_ready: bool,
    pub(super) last_carplay_edge_luma: Option<u8>,
}

/// Per-tick CarPlay video accounting passed from video drain into presentation & FPS logging.
#[derive(Debug, Clone, Copy)]
pub(in crate::supervisor) struct TickCarPlayVideo {
    pub(super) bound_dmabuf_idx: Option<u32>,
    pub(super) bound_present_rx_us: Option<u64>,
    pub(super) dmabuf_dropped: u32,
    pub(super) dmabuf_live: bool,
}

/// Outcome of CarPlay session live-edge synchronization applied back onto BT/HID state.
pub(in crate::supervisor) struct CarPlaySessionEdge {
    pub(in crate::supervisor) became_live: bool,
    pub(in crate::supervisor) became_inactive: bool,
    pub(in crate::supervisor) resolved_active_mac: Option<String>,
}

impl VideoPresentationPipeline {
    /// Settle any in-flight demand-driven DRM flip, release active CarPlay DMABUF frames, and
    /// notify `KodoEngine` that CarPlay video is no longer ready.
    pub(in crate::supervisor) fn teardown_carplay_video(
        &mut self,
        engine: &mut KodoEngine,
        run_dir: &std::path::Path,
        waterfall: &crate::supervisor::boot_waterfall::BootWaterfall,
        ui_rec: &greenlight_recorder::FlightEmitter,
        elapsed_s: f64,
    ) {
        self.settle_for_video_reset(VideoExternalRefs {
            engine,
            run_dir,
            waterfall,
            ui_rec,
        });
        if let Some(ref mut host) = self.host {
            let _ = host.clear_dmabufs(self.video_ipc.as_ref());
        }
        self.cp_video.last_carplay_edge_luma = None;
        if self.cp_video.last_cp_video_ready {
            self.cp_video.last_cp_video_ready = false;
            engine.handle_input(KodoInput::CarPlayVideoReady(false), elapsed_s);
        }
    }

    /// Step 5e: Drain `video.sock` and `camera.sock` DMABUF channels, bind pending slots, and
    /// synchronize CarPlay session + Reverse camera signals.
    pub(in crate::supervisor) fn drain_and_bind_video(
        &mut self,
        clock: FrameClock,
        snap: &StateSnapshot,
        refs: &mut VideoDrainRefs<'_>,
    ) -> (TickCarPlayVideo, TickCameraVideo, CarPlaySessionEdge) {
        let dmabuf_dropped = self.drain_video_dmabuf_events(refs.last_night, refs.as_external());
        self.drain_camera_dmabuf_events();
        let (bound_dmabuf_idx, bound_present_rx_us) = self.maybe_bind_carplay_dmabuf(refs.engine);
        let dmabuf_live = self.dmabuf_stream_live();
        let edge = self.sync_carplay_video_and_session(clock, dmabuf_live, refs);
        let cam_vid = self.bind_camera_dmabuf_and_signal(clock, snap, refs);

        let cp_vid = TickCarPlayVideo {
            bound_dmabuf_idx,
            bound_present_rx_us,
            dmabuf_dropped,
            dmabuf_live,
        };
        (cp_vid, cam_vid, edge)
    }

    fn pop_next_video_ipc_event(&mut self) -> Option<DmabufIpcEvent> {
        self.video_ipc.as_mut()?.try_recv()
    }

    fn drain_video_dmabuf_events(&mut self, last_night: bool, ext: VideoExternalRefs<'_>) -> u32 {
        let mut dropped_count = 0u32;
        while let Some(vev) = self.pop_next_video_ipc_event() {
            match vev {
                DmabufIpcEvent::Registered { info, fds } => {
                    self.telemetry.cp_vid_tracker.reset_stream_gap();
                    self.settle_for_video_reset(ext);
                    if let Some(ref mut host) = self.host {
                        host.register_dmabufs(info, fds, self.video_ipc.as_ref());
                    }
                }
                DmabufIpcEvent::Present(present) => {
                    if let Some(y) = present.right_edge_luma() {
                        self.cp_video.last_carplay_edge_luma = Some(y);
                    }
                    let dropped = if let Some(ref mut host) = self.host {
                        let rx_us = mono_now_us();
                        let d = host.enqueue_dmabuf_present(present, self.video_ipc.as_ref());
                        if host.has_pending_dmabuf() {
                            self.demand_flip.note_present_rx(present.buf_idx, rx_us);
                        }
                        d
                    } else {
                        if let Some(ref vipc) = self.video_ipc {
                            vipc.send_release(present.buf_idx);
                        }
                        false
                    };
                    if dropped {
                        dropped_count = dropped_count.saturating_add(1);
                    }
                }
                DmabufIpcEvent::Stopped => {
                    self.telemetry.cp_vid_tracker.reset_stream_gap();
                    self.settle_for_video_reset(ext);
                    if let Some(ref mut host) = self.host {
                        let day_w = if last_night { 0.0 } else { 1.0 };
                        let ef = ext.engine.frame();
                        let defer_egl_destroy = ef.screen == Screen::CarPlay
                            || ef.carplay.w > 0.001
                            || ef.carplay.unblur > 0.001
                            || ef.carplay.enter_from.is_some();
                        let _ = host.clear_dmabufs_preserving_blur(
                            self.video_ipc.as_ref(),
                            day_w,
                            defer_egl_destroy,
                        );
                    }
                }
            }
        }
        dropped_count
    }

    fn maybe_bind_carplay_dmabuf(&mut self, engine: &KodoEngine) -> (Option<u32>, Option<u64>) {
        if self.demand_flip.is_in_flight() || self.host.as_ref().is_none_or(|h| h.is_flip_pending())
        {
            return (None, None);
        }
        let in_transition = self.current_in_transition(engine);
        let demand_pre =
            self.is_demand_eligible(engine, self.cp_video.last_carplay_live, in_transition);
        let direct_ready = self
            .host
            .as_ref()
            .is_some_and(|h| h.is_direct_overlay_carplay_ready());
        if is_direct_overlay_carplay_eligible(demand_pre, direct_ready, engine.frame()) {
            return (None, None);
        }
        self.bind_pending_carplay_dmabuf(engine.frame().screen)
    }

    fn sync_carplay_video_and_session(
        &mut self,
        clock: FrameClock,
        dmabuf_live: bool,
        refs: &mut VideoDrainRefs<'_>,
    ) -> CarPlaySessionEdge {
        if dmabuf_live != self.cp_video.last_cp_video_ready {
            self.cp_video.last_cp_video_ready = dmabuf_live;
            refs.engine
                .handle_input(KodoInput::CarPlayVideoReady(dmabuf_live), clock.elapsed_s);
        }
        if (!dmabuf_live || refs.power_awake)
            && refs.subsys.on_video_stream_live(
                dmabuf_live,
                clock.now_ms,
                refs.engine,
                clock.elapsed_s,
            )
        {
            gl_log!("GREENLIGHT_UI_AUTO_FOCUS_CARPLAY! (dmabuf={dmabuf_live})");
        }
        let carplay_live = refs.subsys.modes.carplay_connected();
        let mut edge = CarPlaySessionEdge {
            became_live: false,
            became_inactive: false,
            resolved_active_mac: None,
        };
        if carplay_live != self.cp_video.last_carplay_live {
            self.cp_video.last_carplay_live = carplay_live;
            if carplay_live {
                edge.became_live = true;
                edge.resolved_active_mac = resolve_live_session_bt_mac(
                    refs.subsys.active_carplay_transport(),
                    refs.bt_devices,
                    refs.active_connect_mac,
                    refs.subsys.last_carplay_device(),
                );
                let _ = maybe_promote_cached_carplay_device(
                    refs.subsys.active_carplay_transport(),
                    edge.resolved_active_mac.as_deref(),
                    refs.subsys.last_carplay_device(),
                    refs.engine,
                    refs.storage,
                );
            } else {
                edge.became_inactive = true;
                self.cp_video.last_carplay_edge_luma = None;
                if let Some(ref mut host) = self.host {
                    host.reset_carplay_to_black();
                }
            }
            gl_log!("CARPLAY_SESSION: live={carplay_live} dmabuf={dmabuf_live}");
        }
        edge
    }
}

/// Promote the active wireless CarPlay phone to `cached_paired_devices[0]` by MAC first then
/// folded display name. Strictly ignores Wired USB sessions so plugged-in phones never override
/// the wireless primary phone cached for the next cold boot.
pub(in crate::supervisor) fn maybe_promote_cached_carplay_device(
    transport: &crate::subsystems::ActiveCarPlayTransport,
    resolved_active_mac: Option<&str>,
    last_carplay_device: Option<&str>,
    engine: &KodoEngine,
    storage: &mut crate::guest_storage::GuestStorage,
) -> bool {
    if transport.is_wired_usb() {
        return false;
    }
    let cp_mac = resolved_active_mac.or_else(|| engine.preferred_primary_mac());
    let cp_name = last_carplay_device.or_else(|| engine.preferred_primary_name());
    storage.promote_cached_paired_device(cp_mac, cp_name)
}
