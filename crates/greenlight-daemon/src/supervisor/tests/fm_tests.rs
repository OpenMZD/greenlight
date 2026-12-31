// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic unit tests for Layer-2 `NativeFm` source arbitration, Siri/call/USB/CarPlay
//! transitions, Seek handling, timeouts, single release retry, and upfront unavailability guards.

use crate::media::UsbAudioPlayer;
use crate::subsystems::GuestSubsystems;
use crate::supervisor::fm::{FM_DISABLED_NOTICE, NativeFm, Request};
use crate::supervisor::kodo_actions::stop_usb_audio_if_leaving;
use greenlight_carplay::{
    ButtonRouterConfig, ContinuityCommand, ContinuityEvent, Entity, ModeStateSnapshot, SpeechMode,
    SpeechState,
};
use greenlight_kodo::state::{AudioSource, HardKey, KodoAction, KodoEngine, KodoInput, Screen};
use greenlight_media::metadata::{AudioFormat, TrackMetadata};
use greenlight_media::pcm::{PcmSource, PcmSourceFactory, StaticPcmSource};
use greenlight_media::player::PlaybackController;
use greenlight_media::rms::RmsConfig;
use greenlight_media::sink::MockAudioSink;
use mzd_protocol::{AckStatus, HalAck, HalCommand, TunerState};
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn ok_ack() -> HalAck {
    HalAck {
        status: AckStatus::Ok,
        persisted: false,
        detail: String::new(),
    }
}

fn next_main_audio_owner(subsys: &mut GuestSubsystems) -> Option<Entity> {
    while let Some(cmd) = subsys.outbox_continuity.pop_front() {
        if let ContinuityCommand::ChangeModes { request } = cmd
            && let Some(audio) = request.main_audio
        {
            return Some(audio.entity);
        }
    }
    None
}

fn mode_snapshot(
    screen_owner: Entity,
    main_audio_perm: Entity,
    speech: Option<SpeechState>,
) -> ModeStateSnapshot {
    ModeStateSnapshot {
        carplay_connected: true,
        screen_owner,
        screen_permanent_owner: screen_owner,
        screen_borrowed: false,
        main_audio_owner: main_audio_perm,
        main_audio_permanent_owner: main_audio_perm,
        main_audio_borrowed: false,
        turn_by_turn: None,
        phone_call: None,
        speech,
        reverse_active: false,
    }
}

fn connected_fm_fixture() -> (KodoEngine, GuestSubsystems, NativeFm) {
    let mut engine = KodoEngine::new_live();
    engine.handle_input(KodoInput::GoScreen(Screen::Fm), 0.1);
    let _ = engine.drain_actions();

    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys.modes.on_carplay_connected();
    subsys
        .modes
        .sync_main_audio_snapshot(Entity::Controller, Entity::Controller, false);

    let mut fm = NativeFm::default();
    fm.on_tuner_state(TunerState::Released, 0, &mut engine);
    (engine, subsys, fm)
}

fn tune_to_confirmed_fm(
    fm: &mut NativeFm,
    engine: &mut KodoEngine,
    subsys: &mut GuestSubsystems,
    freq_khz: u32,
    id: u32,
    t0: u64,
) {
    assert_eq!(
        fm.update(engine, subsys, Some(AudioSource::Fm), Some(freq_khz), t0),
        Some(Request::Tune(freq_khz))
    );
    fm.dispatched(Some(id), t0, engine);
    assert!(fm.on_ack(id, &ok_ack(), t0 + 1, engine));
    fm.on_tuner_state(TunerState::Tuning, 0, engine);
    fm.on_tuner_state(TunerState::Tuned, freq_khz, engine);
    assert!(fm.update(engine, subsys, None, None, t0 + 2).is_none());
    assert_eq!(next_main_audio_owner(subsys), Some(Entity::Accessory));
    subsys
        .modes
        .sync_main_audio_snapshot(Entity::Accessory, Entity::Accessory, false);
    assert!(fm.update(engine, subsys, None, None, t0 + 3).is_none());
}

struct SineFactory;

impl PcmSourceFactory for SineFactory {
    fn open(&self, track: &TrackMetadata) -> io::Result<Box<dyn PcmSource>> {
        Ok(Box::new(StaticPcmSource::sine(
            48_000,
            track.duration_ms.max(2_000),
            440.0,
            0.5,
        )))
    }
}

fn dummy_usb_track() -> TrackMetadata {
    TrackMetadata {
        path: PathBuf::from("/mnt/usb/01_track.wav"),
        file_name: "01_track.wav".into(),
        format: AudioFormat::Wav,
        title: "Track One".into(),
        artist: "Artist".into(),
        album: "Album".into(),
        track_number: Some(1),
        year: Some(2026),
        sample_rate_hz: 48_000,
        channels: 2,
        bits_per_sample: 16,
        bitrate_kbps: Some(1536),
        duration_ms: 4_000,
        format_badge: "16-BIT · WAV".into(),
    }
}

fn wait_until(timeout_ms: u64, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < deadline {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    cond()
}

#[test]
fn siri_speech_borrow_and_unborrow_preserves_confirmed_fm() {
    let (mut engine, mut subsys, mut fm) = connected_fm_fixture();
    tune_to_confirmed_fm(&mut fm, &mut engine, &mut subsys, 98_700, 1, 100);
    assert!(fm.accepts_metadata(98_700));

    // Siri starts speaking during active FM playback.
    let _ = subsys.modes.set_speech(Some(SpeechState {
        entity: Entity::Controller,
        mode: SpeechMode::Speaking,
    }));
    assert!(!subsys.can_switch_main_audio());
    assert!(
        fm.update(&mut engine, &mut subsys, None, None, 200)
            .is_none()
    );
    assert!(subsys.outbox_continuity.is_empty());
    assert!(fm.accepts_metadata(98_700));

    // While Siri is active, an in-flight release defers its confirmation deadline cleanly.
    assert!(
        fm.update(&mut engine, &mut subsys, Some(AudioSource::Usb), None, 210)
            .is_none()
    );

    // Siri ends: queued USB release now dispatches cleanly without losing state.
    let _ = subsys.modes.set_speech(None);
    assert!(subsys.can_switch_main_audio());
    assert_eq!(
        fm.update(&mut engine, &mut subsys, None, None, 220),
        Some(Request::Release(Entity::Accessory))
    );
}

#[test]
fn fm_usb_transitions_keep_accessory_owner_and_stop_usb_only_when_playing() {
    let (mut engine, mut subsys, mut fm) = connected_fm_fixture();
    tune_to_confirmed_fm(&mut fm, &mut engine, &mut subsys, 98_700, 1, 100);

    // Switching FM -> USB issues ReleaseTuner targeting Entity::Accessory (never Controller).
    assert_eq!(
        fm.update(&mut engine, &mut subsys, Some(AudioSource::Usb), None, 200),
        Some(Request::Release(Entity::Accessory))
    );
    fm.dispatched(Some(2), 200, &mut engine);
    assert!(fm.on_ack(2, &ok_ack(), 201, &mut engine));
    fm.on_tuner_state(TunerState::Released, 0, &mut engine);
    assert!(
        fm.update(&mut engine, &mut subsys, None, None, 202)
            .is_none()
    );
    assert_eq!(next_main_audio_owner(&mut subsys), None);

    // Switching USB -> FM queues a fresh Tune for the dial position.
    assert_eq!(
        fm.update(
            &mut engine,
            &mut subsys,
            Some(AudioSource::Fm),
            Some(91_500),
            300,
        ),
        Some(Request::Tune(91_500))
    );

    // Verify `stop_usb_audio_if_leaving` only calls `ap.stop()` when USB is actively playing.
    let ctrl = PlaybackController::new(MockAudioSink::new(1024), SineFactory, RmsConfig::default());
    let mut player = UsbAudioPlayer::with_controller(ctrl, Duration::from_millis(2));
    player.load_tracks(vec![dummy_usb_track()]);
    assert!(!player.is_playing());
    assert!(!stop_usb_audio_if_leaving(
        AudioSource::Fm,
        Some(&mut player)
    ));
    assert!(player.drain_hal_commands().is_empty());

    player.play_index(0);
    assert!(
        wait_until(1_000, || player.is_playing()),
        "USB player should transition to playing"
    );
    assert!(!stop_usb_audio_if_leaving(
        AudioSource::Usb,
        Some(&mut player)
    ));
    assert!(player.is_playing());

    assert!(stop_usb_audio_if_leaving(
        AudioSource::Fm,
        Some(&mut player)
    ));
    assert!(!player.is_playing());
}

#[test]
fn seek_requires_confirmed_fm_and_updates_dial_on_tuned() {
    let (mut engine, mut subsys, mut fm) = connected_fm_fixture();

    // Start tuning 98.7 MHz; while still Tuning (unconfirmed), Seek is rejected with a notice.
    assert_eq!(
        fm.update(
            &mut engine,
            &mut subsys,
            Some(AudioSource::Fm),
            Some(98_700),
            100,
        ),
        Some(Request::Tune(98_700))
    );
    fm.dispatched(Some(1), 100, &mut engine);
    assert!(fm.on_ack(1, &ok_ack(), 101, &mut engine));
    fm.on_tuner_state(TunerState::Tuning, 0, &mut engine);
    assert!(!fm.is_active());
    fm.seek(true, &mut engine);
    assert!(
        fm.update(&mut engine, &mut subsys, None, None, 102)
            .is_none()
    );
    assert_eq!(
        engine.frame().status_notice.as_str(),
        "Wait for FM reception"
    );

    // Once Tuned, Seek queues HalCommand::SeekRadio and accepts the new confirmed frequency.
    fm.on_tuner_state(TunerState::Tuned, 98_700, &mut engine);
    assert!(fm.is_active());
    assert!(
        fm.update(&mut engine, &mut subsys, None, None, 103)
            .is_none()
    );
    assert_eq!(next_main_audio_owner(&mut subsys), Some(Entity::Accessory));
    subsys
        .modes
        .sync_main_audio_snapshot(Entity::Accessory, Entity::Accessory, false);
    assert!(
        fm.update(&mut engine, &mut subsys, None, None, 104)
            .is_none()
    );

    fm.seek(true, &mut engine);
    let req = fm
        .update(&mut engine, &mut subsys, None, None, 200)
        .unwrap();
    assert_eq!(req, Request::Seek(true));
    assert_eq!(req.command(), HalCommand::SeekRadio { up: true });
    fm.dispatched(Some(2), 200, &mut engine);
    assert!(fm.on_ack(2, &ok_ack(), 201, &mut engine));
    fm.on_tuner_state(TunerState::Tuned, 101_100, &mut engine);
    assert!(fm.accepts_metadata(101_100));
    assert!((engine.frame().audio.tuned_freq - 101.1).abs() < 0.01);
}

#[test]
fn remote_carplay_media_takeover_triggers_release_while_own_echo_is_ignored() {
    let (mut engine, mut subsys, mut fm) = connected_fm_fixture();
    tune_to_confirmed_fm(&mut fm, &mut engine, &mut subsys, 98_700, 1, 100);

    // 1. Our own request_main_audio(Controller) arms expect_audio_echo; the delayed ModesChanged
    //    echo within 3 s must NOT set media_requested and cancel a newer FM selection.
    subsys.request_main_audio(Entity::Controller, 200);
    subsys.outbox_continuity.clear();
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Accessory, Entity::Controller, None),
        },
        250,
        &mut engine,
        0.25,
    );
    assert!(!subsys.take_carplay_media_request());

    // 2. Return to Accessory ownership on confirmed FM; an unsolicited remote takeover by
    //    Controller sets media_requested -> NativeFm emits Request::Release(Controller).
    subsys
        .modes
        .sync_main_audio_snapshot(Entity::Accessory, Entity::Accessory, false);
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Accessory, Entity::Controller, None),
        },
        400,
        &mut engine,
        0.4,
    );
    assert_eq!(
        fm.update(&mut engine, &mut subsys, None, None, 405),
        Some(Request::Release(Entity::Controller))
    );
}

#[test]
fn ack_and_confirm_timeouts_roll_back_tune_and_retry_release_once() {
    let (mut engine, mut subsys, mut fm) = connected_fm_fixture();
    tune_to_confirmed_fm(&mut fm, &mut engine, &mut subsys, 98_700, 1, 100);

    // 1. A Tune that times out waiting for ACK rolls the dial back to 98.7 and never retries.
    engine.set_tuned_freq_silent(103_500);
    assert_eq!(
        fm.update(&mut engine, &mut subsys, None, Some(103_500), 200),
        Some(Request::Tune(103_500))
    );
    fm.dispatched(Some(2), 200, &mut engine);
    assert!(
        fm.update(&mut engine, &mut subsys, None, None, 1_200)
            .is_none()
    );
    assert!((engine.frame().audio.tuned_freq - 98.7).abs() < 0.01);
    assert_eq!(
        engine.frame().status_notice.as_str(),
        "Audio change unconfirmed"
    );

    // 2. A Release that times out waiting for confirmation retries ONCE after 500 ms, then stops.
    assert_eq!(
        fm.update(
            &mut engine,
            &mut subsys,
            Some(AudioSource::Usb),
            None,
            2_000
        ),
        Some(Request::Release(Entity::Accessory))
    );
    fm.dispatched(Some(3), 2_000, &mut engine);
    assert!(fm.on_ack(3, &ok_ack(), 2_010, &mut engine));
    // 6.5 s confirmation timeout fires at 8_510 -> schedules retry at 9_010.
    assert!(
        fm.update(&mut engine, &mut subsys, None, None, 8_510)
            .is_none()
    );
    assert!(
        fm.update(&mut engine, &mut subsys, None, None, 9_009)
            .is_none()
    );
    assert_eq!(
        fm.update(&mut engine, &mut subsys, None, None, 9_010),
        Some(Request::Release(Entity::Accessory))
    );

    // If the single retry also times out waiting for ACK, no second retry is queued.
    fm.dispatched(Some(4), 9_010, &mut engine);
    assert!(
        fm.update(&mut engine, &mut subsys, None, None, 10_010)
            .is_none()
    );
    assert!(
        fm.update(&mut engine, &mut subsys, None, None, 11_000)
            .is_none()
    );
}

#[test]
fn disabled_by_policy_nack_marks_unavailable_and_blocks_kodo_fm_tuning() {
    let (mut engine, mut subsys, mut fm) = connected_fm_fixture();
    // Simulate HalHello { has_tuner: true } enabling FM availability before a policy NACK arrives.
    engine.set_fm_tuner_available(true);
    assert!(engine.frame().audio.fm_tuner_available);

    assert_eq!(
        fm.update(
            &mut engine,
            &mut subsys,
            Some(AudioSource::Fm),
            Some(91_500),
            100
        ),
        Some(Request::Tune(91_500))
    );
    fm.dispatched(Some(1), 100, &mut engine);
    let nack = HalAck {
        status: AckStatus::DisabledByPolicy,
        persisted: false,
        detail: "native FM disabled".into(),
    };
    assert!(fm.on_ack(1, &nack, 105, &mut engine));
    assert!(fm.is_unavailable());
    assert!(!fm.ready());
    assert!(!engine.frame().audio.fm_tuner_available);
    assert_eq!(engine.frame().status_notice.as_str(), FM_DISABLED_NOTICE);

    // Upfront unavailable state in Kodo blocks dial rotation and push from emitting Tune actions.
    let _ = engine.drain_actions();
    engine.handle_input(KodoInput::CommanderRotate(1), 1.0);
    engine.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.1);
    let tune_actions: Vec<_> = engine
        .drain_actions()
        .filter(|a| matches!(a, KodoAction::SetFmFrequencyKhz(_)))
        .collect();
    assert!(
        tune_actions.is_empty(),
        "unavailable FM tuner must block dial tuning actions: {tune_actions:?}"
    );
}
