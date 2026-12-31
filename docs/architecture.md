# Greenlight OS Architecture (Layer-2 Guest)

> For the 1-page diagram & crate map, see root [`ARCHITECTURE.md`](../ARCHITECTURE.md).
> For Layer-1 hardware drivers, Renesas VIP SPI, zero-brick kernel/DTS, Two-Stage `mzd-boot` (`p3`/`p4`), `mzdd`, `mzd-cam`, `mzd-vpu`, and `mzd-persist`, see **[`OpenMZD/mzd-kit`](https://github.com/OpenMZD/mzd-kit)**.
> For the pluggable wireless CarPlay receiver ABI & daemon, see **[`OpenMZD/cprxd`](https://github.com/OpenMZD/cprxd)** ([`IPC_V1.md`](https://github.com/OpenMZD/cprxd/blob/main/docs/IPC_V1.md)).

---

## 1. Pure Layer-2 Guest Isolation

Greenlight OS enforces a strict **Layer-1 / Layer-2 repository & ABI boundary** verified on every commit by `mzd-check` (`elf --max-glibc 2.34`, `glsl`, `manifest`, `package`) and workspace CI (`cargo fmt --all -- --check`, `cargo clippy --locked --workspace --all-features --all-targets -- -D warnings`, `cargo test --locked --workspace --all-features`):

- **Layer 1 ([`OpenMZD/mzd-kit`](https://github.com/OpenMZD/mzd-kit)):** Owns all Mazda Connect Gen-1 silicon and OEM buses (Renesas VIP SPI, `DO_WDI` watchdog, GPIO43 Reverse, LVDS UART1 touch/backlight, UART5 RDS, ADV7182/IPU2 60p VDIC camera capture, CODA960 H.264 decode, TI WL1285Q Wi-Fi/BT whose Gen-1 PCB RF front-end is 2.4 GHz-only with `dual_mode_select=0x00` and no 5 GHz RF path despite `iw phy` advertising Band 2, Apple MFi 2.0C, TAU/Bose audio routing, crash-safe persistence, and Two-Stage zero-brick boot on `p3`/`p4`).
- **Layer 2 (`OpenMZD/greenlight`):** Hardware-agnostic pure-Rust infotainment Guest connecting strictly as a client to L1-bound `/run/mzd/*` (`mzd-protocol`, pinned by [`mzd-kit.lock`](../mzd-kit.lock)), `cprxd`-bound `/run/cprxd/{control,hid}.sock`, standard Linux DRM/KMS + GBM/EGL (`mzd-display` / `$MZD_DRM_DEVICE`), and ALSA. Guests never bind sockets or write files inside `/run/mzd/` (`mzdd` owns `/run/mzd/healthy` and `mzd-cam` owns `/run/mzd/camera.shm`). Every crate builds and passes its full unit/simulation test suite on macOS and Linux with zero hardware access.

---

## 2. Runtime IPC Surface (`greenlightd`)

| Endpoint | Direction | Wire Format | Purpose |
|---|---|---|---|
| `/run/mzd/state.shm` | `mzdd` -> Guest (RO) | 64 B `MZDS` atomic seqlock (`< 50 ns`) | Zero-syscall 60 Hz Reverse, ACC, brightness, scrim, volume & CAN snapshot |
| `/run/mzd/input.sock` | `mzdd` -> Guest (L1-bound) | 16 B binary `SOCK_SEQPACKET` (`< 5 us`) | LVDS multi-touch, Commander dial & non-volume Mazda buttons (L1-owned volume/mute arrive purely via `EvtVolumeUi`) |
| `/run/mzd/hal.sock` | Bidirectional (L1-bound) | Binary C-ABI + 4 B-aligned TLV | `CmdGuestReady` (all 4 `GUEST_CAP_*` bits), `EvtVolumeUi`, `EvtEnergyEconomy`, `EvtMaintenance`, `EvtVehicleWarnings`, `EvtBodyLightingWipers`, `EvtVehicleDynamics`, `EvtYieldDrmMaster`/`CmdDrmYielded`/`CmdClaimDrmMaster`, `SetNightTrimStep`, `SetRadioCoex`, RDS, HUD, BT & quiesce |
| `/run/mzd/camera.sock` | `mzd-cam` -> Guest (L1-bound) | `SOCK_SEQPACKET` + `SCM_RIGHTS` DMABUF | Zero-copy `'RG16'` (`800x480` 60p VDIC / 30i weave) rear camera frames |
| `/run/mzd/camera.shm` | `mzd-cam` -> Guest (RO) | 1.38 MiB 2-slot ping-pong RGB565 SHM | Read-only fallback rear camera ring owned by `mzd-cam` |
| `/run/mzd/video.sock` | `mzd-vpu` -> Guest (L1-bound) | `SOCK_SEQPACKET` + `SCM_RIGHTS` DMABUF | Zero-copy CODA960 `'NV12'`/`'YU12'` CarPlay video frames (depth-2 FIFO ring in `kodo_host/carplay_dmabuf.rs`) |
| `/run/cprxd/control.sock` | `cprxd` <-> Guest (`cprxd`-bound) | Unix `SOCK_STREAM` NDJSON (`v1`) | Wireless CarPlay Continuity modes, `RadioPriority`, `TimeObservation`, pairing & session control, route guidance & calls |
| `/run/cprxd/hid.sock` | Guest -> `cprxd` (`cprxd`-bound) | Unix `SOCK_DGRAM` ASCII (`<= 128 B`) | Low-latency multi-touch (`T`/`MT`) & Commander knob (`K`) bridge |
| `$MZD_GUEST_DIR` | Guest local | Atomic JSON (`O_NOFOLLOW` + `fsync`) | Crash-safe Guest UI preferences (`guest_storage/`) synced inside `mzd-kit`'s 250 ms ACC-OFF window |

---

## 3. Safety-Critical Backup Camera Pipeline (FMVSS 111)

Federal Motor Vehicle Safety Standard **FMVSS 111** (49 CFR § 571.111) mandates rear visibility within **2.0 seconds** of shifting into Reverse.

1. **0 ms Unconditional Preemption:** `greenlightd` reads `MzdFlags::REVERSE` from `/run/mzd/state.shm` on every frame/tick (`supervisor/shm_sync.rs`) and unconditionally overrides Kodo UI, 3D Vehicle stage, CarPlay, Confirmation/SSH/USB overlays, and Night Auto Screen-Off while locking out CarPlay touch/HID forwarding.
2. **Zero-Copy Hardware Import:** `mzd-cam` exports `800x480` `RG16` (`RGB565`) CMA buffers over `/run/mzd/camera.sock` (`REGISTER_BUFFERS_V2`), imported directly into an isolated GC2000 `GL_TEXTURE_2D` `EGLImage` inside `greenlight-kodo` via `kodo_host/camera_dmabuf.rs` (strictly depth-1 latest-frame-wins, with zero-allocation ping-pong RGB565 SHM fallback in `camera_shm.rs`).
3. **Explicit 4-Bit Opt-In vs Safe-by-Default Failover (`supervisor/display_backend.rs`):** Before any Guest sends `CmdGuestReady` (or whenever a Guest sends `caps = 0`, such as headless `--mzd-smoke` sessions), `mzdd` keeps safe-by-default cooperative DRM Reverse & USB boot-prompt failover active (`EvtYieldDrmMaster` -> `CmdDrmYielded` -> `CmdClaimDrmMaster`). On live display surfaces (`DrmKms` on Mazda hardware and `SimShm` inside `mzd-vm`), `greenlightd` explicitly opts in with `CmdGuestReady { caps: GUEST_CAP_REVERSE_RENDER | GUEST_CAP_BOOT_UI | GUEST_CAP_EXTENDED_TELEMETRY | GUEST_CAP_BT_PAIRING_EVENTS }` for zero DRM interference while owning 60 fps optical Reverse rendering, native Kodo USB Try/Install prompts, extended vehicle telemetry, and Bluetooth pairing lifecycle events.

---

## 4. Wireless CarPlay Continuity & `< 16 ms` Hot-Screen Switching

Greenlight OS keeps a strict clean-room receiver boundary: **no proprietary or unlicensed CarPlay stack is vendored into this repository**. Any compatible receiver (such as [`OpenMZD/cprxd`](https://github.com/OpenMZD/cprxd)) attaches over local IPC:

- **Continuity & Mode Arbitration (`crates/greenlight-carplay`, `subsystems/continuity_session.rs`):** Non-blocking NDJSON Unix IPC ([`docs/carplay-continuity.md`](carplay-continuity.md)) for session state & wired/wireless transport identity, `NightModeSync`, `CallTimerTracker`, `CarPlayHudNavController` turn-by-turn HUD guidance, `AltAudioState` / nav gain, `RadioPriority` -> `SetRadioCoex`, `TimeObservation`, and non-screen mode domains (`mainAudio`, `turnByTurn`, `phoneCall`, `speech`).
- **Low-Latency Input (`crates/greenlight-daemon/src/carplay_hid.rs`, `realtime_input/`):** Connected symlink-safe `UnixDatagram` sender shared between the 60 Hz compositor thread and `gl-input-rt` real-time worker, forwarding multi-touch and coalesced rotary/media HID reports strictly when `!reverse && screen == Screen::CarPlay && !sleeping`.
- **Zero-Copy Video (`mzd-dmabuf-egl` + `crates/greenlight-daemon/src/kodo_host/`):** Imports CODA960 `NV12`/`YU12` DMABUFs via `SCM_RIGHTS` on `/run/mzd/video.sock` through a depth-2 FIFO ring (`kodo_host/carplay_dmabuf.rs`) straight into GC2000 `GL_TEXTURE_EXTERNAL_OES` `EGLImage` (with `< 1 us` right-edge luma sampling for automatic Daylight Pearl / Night Smoked adaptation).
- **Instant `< 16 ms` Home / Reverse <-> CarPlay Hot-Screen:** `greenlightd` keeps AirPlay Screen TCP live in background while local HID gates route input to Greenlight. Settled Home reuses a frozen 1-shot Kawase bokeh cache and skips redundant background CarPlay DMABUF rebinds without adding resume latency.
- **Android Auto Status:** Android Auto support was **archived at `v1.0.2`**; active development focuses exclusively on Wireless CarPlay and native Greenlight OS features.

---

## 5. Kodo GLES2 60.0 FPS Compositor & 3D Vehicle Stage (`crates/greenlight-kodo`)

- **Vivante GC2000 GLSL ES 1.00 Budget:** Strictly single-pass (`fullscreen_passes <= 1`, `fullscreen_blended_passes == 0`, `active_ui_planes <= 1`, zero `fwidth`/`dFdx`, zero hot-loop heap allocations, triple-buffered per-flush VBO ring in `renderer/vbo_ring.rs` with zero intra-frame BO aliasing).
- **3D Vehicle Rig (`glcar/`, `state/vehicle_3d/`, `renderer/vehicle_3d/`, `tools/kodo-car-baker`):** Renders `.glcar` binary vehicle packs (`docs/CUSTOM_CAR_MODELS.md`) using `EGL_DEPTH_SIZE=16`, dual-bucket `1.5x` per-axis (`2.25x`) SSAA (`768x256` Wide & `512x512` Compact FBOs), Mode B Horizon Ghost Z-prepass, live hardware-verified exterior lamps (`0x0101` + 10 Hz `0x0116` brake pressure), and interactive Maintenance touch orbit with turntable fling inertia, falling back cleanly to 2D silhouettes if depth16 is unavailable.
- **Single Source of Truth:**
  - `tokens.rs`: ISO 15008 typography scale (`>= 22 px` floor), Kodo Obsidian color palette, stroke weights, and anchor constants.
  - `layout/` (`mod.rs`, `screens.rs`, `vehicle.rs`): Unified `HitRect` + anchor geometry shared by `renderer/` draw calls, `state/step/` spring targets, and `state/touch/` hit-testing, with unit tests guaranteeing every interactive visual anchor lands strictly inside its `HitRect`.
- **Real-Car Ergonomics:** Macro Right Crescent Volume HUD v2 (`20 px` arc, `56 px` stream icon, strictly monotonic `v^0.68` perceptual audio taper with exact inverse touch drag, flat Daylight Pearl on bright video vs Night OLED cushion on native dark screens, Quiescent Slate Mute).
- **Bose & Non-Bose Audio Parity:** `greenlightd` consumes `mzdd`'s semantic, L1-deglitched `EvtVolumeUi` (`display_stream`, `latched_stream`, `music_muted`, `user_initiated`, `event_origin`); volume/mute hardware inputs are handled strictly in Layer 1, preserving Music-only mute across active Nav/Phone latches and suppressing boot/stream-switch HUD flashes.

---

## 6. Quiet Kodo Companion, Standing Developer Mode SSH & Diagnostics (`greenlight-sync`, `supervisor/dev_sync/`, `services/greenlight-telemetry`)

- **Quiet Kodo Companion & Concurrent `scan0` Wi-Fi Scanner (`Settings -> System -> Wi-Fi & Updates`, `NavRoute::SettingsWifi`):** Displays a pure-Rust ISO/IEC 18004 V1..=V4 Smooth Liquid QR with Mazda crest cutout (`crates/greenlight-kodo/src/qr/`) while parked. Scanning opens a local setup server (`http://greenlight.local` via a co-resident pure-Rust RFC 6762 mDNS A-record responder with `http://192.168.100.1` fallback, port `80`, `greenlight-sync/src/setup_server/`) serving a single-page phone helper (no tabs; automatic light/dark theme via `prefers-color-scheme`) to configure Home Wi-Fi STA credentials (WPA2/WPA3/802.1X), trigger diagnostic log transfers, and adjust update/privacy toggles. On Linux WL1285Q Multi-Role (`wl128x-fw-5-mr.bin`, always-on in `mzd-kit >= 0.4.6`), `setup_server/wifi_scan.rs` creates a transient concurrent managed VIF (`scan0`) with unconditional RAII teardown and runs a 4-pass 11-channel 2.4 GHz active sweep (`~1.8-3.4 s`, matching the Gen-1 WL1285Q 2.4 GHz-only PCB RF front-end with `dual_mode_select=0x00`, zero CarPlay disconnect) while preserving dedicated `wlan1` scanning when present. Post-drive STA sync pauses/resumes `wlan0` AP cleanly when joining a cross-channel Home Wi-Fi network (WL1285Q enforces `#channels <= 1` for AP+STA), keeps `wlan0` strictly IPv4-only across STA -> AP transitions, and stages Ed25519-signed OTA updates (`greenlight-sync/src/ota/`).
- **Companion App North Star:**
  - **What it IS:** A quiet, zero-install, parked-only phone web helper over local CarPlay SoftAP (`http://greenlight.local` / `http://192.168.100.1`) strictly for tasks that benefit from a phone keyboard or file picker: managing Home Wi-Fi networks (including 802.1X `.p12`/`.pem` certificates), transferring or downloading diagnostic flight logs, and toggling minimal update/privacy/custom-server preferences.
  - **What it IS NOT:** Not a remote control or second dash UI, no Vehicle tab or media/car controls, not an App Store or account-based app, not a CarPlay or Bluetooth pairing manager, and never active while driving (shut down immediately on unpark, Reverse, or sleep/ACC-OFF).
- **Standing All-Interface Developer Mode SSH (`Settings -> System -> Developer Options`, `NavRoute::SettingsDeveloper`):** Gated behind 7-tap unlock (`supervisor/dev_sync/{standing_ssh,ssh_standing_ctrl,net_ifaces}.rs`, `greenlight-sync/src/{ssh.rs,ssh_auth/}`). `sshd` stays completely stopped when Developer Mode is OFF, during shutdown/power-hold phases (`PowerHold`, `Quiescing`, `PoweringDown`), or when `0` keys/CAs are trusted (until a parked 60 s Authorize Window or Home Wi-Fi SSH session is opened, or at least one key/CA is present in `authorized_keys`). While running, standing `sshd` listens on `0.0.0.0:22` across `eth0`, CarPlay AP (`192.168.100.1`), Home Wi-Fi STA, and `wlan1` with pubkey-only authentication backed natively by `0600` `/var/lib/mzd/guest/greenlight/authorized_keys` (plain keys and `cert-authority`/`principals` evaluated natively by OpenSSH `AuthorizedKeysFile` before invoking `AuthorizedKeysCommand`). Interactive 60 s ADB-style on-screen key/CA approval (`ConfirmKind::ApproveSshKey`: Deny / Allow Once / Always Allow or Trust This CA, with SHA-256 fingerprint display) stays strictly parked and awake only. Installed boots detect an optional `O_NOFOLLOW`-validated `HostCertificate` at `/var/lib/mzd/guest/greenlight/ssh_host_ed25519_key-cert.pub` when standing `sshd` starts (initial installation requires restarting standing `sshd` / toggling Developer Mode; subsequent in-place renewals reload via native `SIGHUP` to `sshd`), while Live-USB Try boots stay strictly ephemeral in RAM (`/run/greenlight/ssh/`). Developer Mode also runs non-blocking USB-Ethernet `eth0` auto-DHCP (`metric 200` default route) with automatic bounded cold-boot UDP SNTP fallback whenever the wall clock is before `2025-01-01`.
- **Standalone Telemetry Collector (`services/greenlight-telemetry`):** Hardened Axum HTTP collector service accepting opt-in redacted `.tar.gz` drive diagnostic bundles for offline analysis.
