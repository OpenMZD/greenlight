# CarPlay Continuity & Sidecar Bridge (`greenlight-carplay`)

Implements the clean-room, hardware-agnostic Layer-2 CarPlay continuity and mode-arbitration layer bridging [`OpenMZD/cprxd`](https://github.com/OpenMZD/cprxd) with `greenlight-daemon`, `greenlight-kodo`, and `mzd-protocol`. Zero proprietary or unlicensed CarPlay code is vendored in this repository (see [`docs/architecture.md`](architecture.md#4-wireless-carplay-continuity---16-ms-hot-screen-switching)).

For the authoritative sidecar wire ABI, command/event schemas, and `cprxd --sim` contract, see [`OpenMZD/cprxd` `docs/IPC_V1.md`](https://github.com/OpenMZD/cprxd/blob/main/docs/IPC_V1.md).

---

## 1. Process Boundary & Transport Endpoints

`cprxd` runs as an isolated Layer-1/sidecar process bound strictly to local Unix sockets (zero loopback UDP IPC):

| Channel | Endpoint | Owner / Direction | Wire Format |
|---|---|---|---|
| Continuity Control & Metadata | `/run/cprxd/control.sock` (`CPRX_CONTROL_SOCK` / `$CPRX_RUN_DIR/control.sock`) | `cprxd` binds `0660`; `greenlightd` connects as non-blocking client | Versioned UTF-8 NDJSON (`v: 1`, `<= 16 KiB/line`) |
| Low-Latency HID Bridge | `/run/cprxd/hid.sock` (`CPRX_HID_SOCK` / `$CPRX_RUN_DIR/hid.sock`) | `cprxd` binds `0660`; `greenlightd` sends (`T`/`MT`/`K`) | Compact ASCII Unix `SOCK_DGRAM` (`<= 128 B`) |
| Raw Vehicle GNSS Ingress | `/run/cprxd/gps.sock` (`$CPRX_RUN_DIR/gps.sock`) | `cprxd` binds `0660`; host GNSS feeds raw NMEA-0183 | ASCII Unix `SOCK_DGRAM` (`<= 1,024 B`) |
| Decoded Video Stream | `cprxd` -> `/run/mzd/vpu-stream.sock` -> `mzd-vpu` -> `/run/mzd/video.sock` | `mzd-vpu` owns sockets; `greenlightd` receives `NV12`/`YU12` DMABUFs | `[u32_le len][H.264 Annex-B]` -> `SCM_RIGHTS` DMABUF |

Every continuity control message uses `ContinuityEnvelope { v: 1, ts_ms, cmd | event }` defined in `crates/greenlight-carplay/src/ipc/`:

```json
{"v":1,"ts_ms":4200,"cmd":{"type":"set_night_mode","enabled":true}}
{"v":1,"ts_ms":4310,"cmd":{"type":"request_ui","url":"maps:"}}
{"v":1,"ts_ms":4520,"event":{"type":"route_guidance","guidance":{"route_state":"active","maneuver":{"kind":"roundabout_exit","exit_number":2},"distance_to_maneuver_m":250,"road_name":"E Washington Ave","speed_limit_kph":50}}}
{"v":1,"ts_ms":5100,"event":{"type":"call_state","call":{"status":"active","call_uuid":"c1","display_name":"Alex","started_mono_ms":5100,"direction":"incoming","muted":false}}}
```

---

## 2. Apple CarPlay Modes & Resource Arbitration (`crates/greenlight-carplay/src/modes/`)

`ModeArbitrator` (`crates/greenlight-carplay/src/modes/arbitrator/`) tracks all five CarPlay mode domains:

- **Permanent `Take` (`screen`, `mainAudio`):** Last-started wins. Viewing CarPlay Maps (`screen = Controller`) while listening to Native FM or USB audio (`mainAudio = Accessory`) keeps native audio playing until CarPlay takes `mainAudio = Controller` (emitting `ModeEffect::StopNativeAudio`).
- **Priority `Borrow` / `Unborrow` Stack:** Overlapping transient borrows resolve by strict safety-first priority and unwind cleanly:
  1. `BorrowReason::ReverseCamera` (`100`, FMVSS 111 unconditional screen owner; never preempted by calls, Siri, or CarPlay `Take`)
  2. `BorrowReason::PhoneCall` (`70`, borrows `screen` + `mainAudio`, pauses native audio via `PauseNativeAudio` and restores via `ResumeNativeAudio`)
  3. `BorrowReason::Speech` (`60`, Siri borrows `screen` + `mainAudio`)
  4. `BorrowReason::NavPrompt` (`40`) / `TransientUi` (`20`)
- **Mutual Exclusion (`turnByTurn`):** Starting a CarPlay route emits `CancelNativeNavigation`; starting a native offline map route clears native HUD ownership cleanly so two navigation engines never talk over each other.

### Native FM handoff in Live USB Try

Use the matching mzd-kit tuner protocol from aeharding/mzd-kit#45. The vehicle trial requires `GREENLIGHT_NATIVE_FM=1` for Greenlight, plus `MZD_FM_LIVE_TX=1`, `MZD_REGION=NA` and confirmed Bose equipment for the HAL. Leave the two FM opt-ins unset on normal builds.

- Display clients subscribe to `GUEST_CAP_TUNER_STATE` at each HAL connection. The trial waits for the initial `EvtTunerState` replay and the tuner capability. An older or disabled HAL cannot confirm physical tuning.
- Opening FM requests the current dial position. New detents replace the queued target. Greenlight waits for a successful ACK and a matching `Tuned` observation before requesting accessory main audio. Steering seek requires a confirmed station. `EvtTuner` only supplies metadata. Neither a zero frequency nor the ACK persistence flag can transfer ownership.
- Explicit CarPlay and USB selections request `ReleaseTuner`. Only `Released` after an accepted request permits the handoff. USB keeps accessory ownership. An unsolicited `Lost` or `Unavailable` clears the station without reclaiming phone audio. A new selection supersedes pending transfers and a final USB selection takes precedence over earlier dial changes.
- Opening Maps and temporary screen borrows leave permanent audio ownership alone. Calls, speech, guidance, Reverse and unavailable output defer transfer. The hardware confirmation window restarts when media becomes available again. A receiver timeout uses the last observed permanent owner.

For vehicle verification, check FM dispatch, station confirmation, audio handoff and release in order. Compare `FM_MAIN_AUDIO_REQUEST` with `FM_MAIN_AUDIO_CONFIRMED`. Check reception, prompt and call restoration, and that losing FM during Reverse or shutdown never starts phone music on wake. The simulator cannot verify vehicle reception or amplifier behavior.

### Smart Physical Commander Routing (`crates/greenlight-carplay/src/modes/button_router.rs`)

| Mazda Commander Key | Inside CarPlay (`screen = Controller`) | Outside CarPlay (`screen = Accessory`) |
|---|---|---|
| `Home` (short `< 600 ms`) | HID `AC Home` (`0x0C / 0x0223`) via `K 0 0 1 0 0 0` -> `K 0 0 0 0 0 0` | Greenlight Home |
| `Home` (long `>= 600 ms`) | Exit CarPlay -> Greenlight Home (`take screen = Accessory`) | Enter CarPlay (if connected) |
| `Music` | Native `mainAudio` -> Entertainment; CarPlay `mainAudio` -> `requestUI("nowplaying:")` | CarPlay `mainAudio` -> Enter CarPlay `"nowplaying:"`; else Native Entertainment |
| `Nav` | Native `turnByTurn` -> Native Nav; else `requestUI("maps:")` | CarPlay `turnByTurn` (or idle) -> Enter CarPlay `"maps:"`; else Native Nav |
| `Favorites` (default) | 1-press toggle -> Greenlight Home | 1-press toggle -> Enter CarPlay |
| `Back` | HID `AC Back` (`0x0C / 0x0224`) press/release | Native Back |

While `ReverseCamera` borrow is active, all Commander navigation keys return `RouteAction::BlockedByReverse`.

---

## 3. Daemon Integration (`crates/greenlight-daemon/src/subsystems/`)

CarPlay Continuity state is coordinated by `GuestSubsystems` (`crates/greenlight-daemon/src/subsystems/mod.rs`) and its focused sub-modules:

1. **Connect & Initial Sync (`subsystems/continuity_session.rs`):**
   - `GuestSubsystems::on_continuity_connected()` runs immediately upon connecting or reconnecting to `/run/cprxd/control.sock` so `cprxd` receives state before the first AirPlay RTSP `/info`:
     `SetAudioOutputReady` -> `SetNightMode` -> `SetNavGain` / `SetNavSplit` -> `SetPairingMode` (if active) -> `SetOemIcons`.
   - `on_continuity_disconnected()` clears active transport/focus/pairing-coex/location state, restores balanced radio coexistence (`HalCommand::SetRadioCoex { wifi_priority: false }`), clears active CarPlay HUD guidance, and marks phone time disconnected.
2. **Mazda OEM Return Icons (`subsystems/oem_icons.rs`):**
   - Source PNGs (`carplay-mazda-oem-{120,180,256}.png`) live in `assets/carplay-oem/` and are declared in `mzd-guest.toml` (`assets = ["assets/carplay-oem"]`).
   - On target hardware, `mzd-pack` stages them at `CANONICAL_OEM_ICON_DIR = "/usr/share/mzd/guest/greenlight/assets/carplay-oem"` (with compile-time `include_bytes!` fallback materialized safely with `O_NOFOLLOW` if absent on disk).
3. **Inbound `ContinuityEvent` Dispatch (`subsystems/continuity_session.rs`):**
   - `SessionState { connected, device_name, wireless, bt_mac }`: tracks authoritative wired vs. wireless transport identity (`ActiveCarPlayTransport`), coordinates focus handoff (`subsystems/focus/`), and feeds `KodoEngine` session identity so forgetting an unrelated paired phone preserves an active CarPlay session.
   - `ModesChanged { snapshot }`: updates `ModeArbitrator` and emits `ModeEffect`s (`ShowNativeScreen` preserves stateful return target; involuntary disconnect `ReturnToNativeHome` lands on Home Stop 0 so auto-reconnect resumes cleanly).
   - `RouteGuidance { guidance }`: routed through `CarPlayHudNavController` (`subsystems/hud_nav.rs`) to `HalCommand::SetHudNav` / `HalCommand::ClearHud` (deferring updates safely during Reverse and restoring active guidance on Reverse exit).
   - `CallState { call }`: drives `CallTimerTracker` and Kodo's `(400, 34)` top-bar mid-call timer.
   - `AltAudioState { active }`: coordinates CarPlay navigation/speech ducking and Bose/non-Bose audio readiness (`subsystems/audio_nav.rs`).
   - `RadioPriority { wifi_priority }`: forwards to `mzdd` via `HalCommand::SetRadioCoex { wifi_priority }` so a single Layer-1 supervisor owns WL1285Q 2.4 GHz coexistence.
   - `LocationControl { active, mask }`: enables/disables 1 Hz NMEA location updates (`crates/greenlight-carplay/src/location/`, `subsystems/location.rs`).
   - `TimeObservation { .. }`: feeds `clock_sync/` for verified phone-derived wall-clock synchronization.
4. **Outbound Session & Pairing Control (`subsystems/continuity_controls.rs`):**
   - Dispatches `ConnectSession`, `DisconnectSession`, `SetPairingMode`, `ForgetDevice`, and `ClearPairings` to `cprxd` in sync with `mzdd` Bluetooth pairing commands (`supervisor/bt_actions.rs`, `supervisor/bt_pairing.rs`).
5. **Low-Latency HID Forwarding (`crates/greenlight-daemon/src/carplay_hid.rs` & `realtime_input/`):**
   - `CarPlayHidSender` validates `/run/cprxd/hid.sock` with `symlink_metadata()` (`S_ISSOCK`) once per connection and uses a connected `UnixDatagram` shared between the 60 Hz compositor thread (Commander keys) and the `gl-input-rt` real-time touch/rotary worker thread (zero per-event `lstat(2)`).
   - Strictly gated on `!reverse && screen == Screen::CarPlay && !sleeping`; neutral release reports are emitted on Reverse preemption, screen switch, or session disconnect so no key or touch contact ever sticks.
   - Input descriptor geometry, `primaryInputDevice = Knob`, Wi-Fi iAP2 session lifecycle, and WL1285Q BT disconnect timing are owned and tested in [`OpenMZD/cprxd`](https://github.com/OpenMZD/cprxd) (see [`cprxd/docs/IPC_V1.md`](https://github.com/OpenMZD/cprxd/blob/main/docs/IPC_V1.md)).
