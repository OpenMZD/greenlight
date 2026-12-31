# Greenlight OS Architecture

Greenlight OS is a pure-Rust **Layer-2 automotive infotainment Guest** running on **[`OpenMZD/mzd-kit`](https://github.com/OpenMZD/mzd-kit)** (`PROTOCOL_V1`, Two-Stage `mzd-boot` on eMMC `p3`/`p4`) for 2014+ Mazda Connect Gen-1 CMUs (`800x480 @ 60 Hz`, i.MX6Q / Vivante GC2000). For subsystem details, see [`docs/architecture.md`](docs/architecture.md).

```text
┌─────────────────────────────────────────────────────────────────────────┐
│  greenlightd (Layer-2 Guest: Sole DRM Master while active, 800x480@60)  │
│  Kodo GLES2 + 3D UI │ Vehicle │ Maps │ USB Audio │ Continuity & DevSync │
└──────────────────▲──────────────────────────────────▲───────────────────┘
                   │ /run/mzd/* (L1-bound PROTOCOL_V1)│ /run/cprxd/* (cprxd IPC_V1)
                   │  • state.shm (64 B seqlock)      │  • control.sock (NDJSON v1)
                   │  • input.sock (16 B SEQPACKET)   │  • hid.sock (DGRAM ASCII)
                   │  • hal.sock (C-ABI + TLV)        │  • gps.sock (DGRAM NMEA)
                   │  • camera.sock (RG16 DMABUF)     │
                   │  • video.sock (NV12 DMABUF)      │
                   │  • camera.shm (RO RGB565 SHM)    │
┌──────────────────┴───────────────────────┐  ┌───────┴───────────────────┐
│  OpenMZD/mzd-kit (Layer-1 OS & HAL)      │  │  OpenMZD/cprxd (Sidecar)  │
│  Linux 7.3.7 · mzdd · mzd-cam · mzd-vpu  │  │  Pluggable wireless       │
│  mzd-persist · Two-Stage mzd-boot        │  │  CarPlay receiver daemon  │
└──────────────────────────────────────────┘  └───────────────────────────┘
```

## 1. Strict 3-Repo Boundary

| Repository | Responsibility |
|---|---|
| **[`OpenMZD/mzd-kit`](https://github.com/OpenMZD/mzd-kit)** | Layer-1 OS & hardware platform: Mainline Linux 7.3.7 + zero-brick DTS, Two-Stage `mzd-boot` (`~82 KiB` Stage 1 in `/dev/ffx00`, Stage 2 recovery on `p3`, OS & journaling persistence on `~700+ MiB` `p4`), `mzdd` (VIP SPI, `DO_WDI` watchdog, LVDS touch/backlight, GPIO43 Reverse, TAU/Bose audio, BlueZ D-Bus, crash-only `drm_failover`), `mzd-cam` (ADV7182/IPU2 `RG16` DMABUF), `mzd-vpu` (CODA960 `NV12` DMABUF), `mzd-persist`, and `mzd-pack`/`mzd-check`/`mzd-vm`. |
| **[`OpenMZD/cprxd`](https://github.com/OpenMZD/cprxd)** | Optional clean-room wireless CarPlay receiver sidecar streaming H.264 into `mzd-vpu` and Continuity/HID events to the Guest over `/run/cprxd/*`. Zero proprietary blobs are vendored in `greenlight`. |
| **`OpenMZD/greenlight`** *(this repo)* | Pure Layer-2 Guest: locked **60.0 fps** Vivante GC2000 GLES2 UI & 3D Vehicle stage (`greenlight-kodo` on `mzd-display::GlDisplay`), CarPlay Continuity & ModeArbitrator (`greenlight-carplay`), offline vector maps (`greenlight-maps`), native USB FLAC/MP3/WAV playback (`greenlight-media`), Quiet Kodo Companion & standing Developer Mode SSH (`greenlight-sync`), flight recorder (`greenlight-recorder`), and optional telemetry collector (`services/greenlight-telemetry`), tested live on macOS & Linux via `mzd-vm`. Zero direct hardware paths (verified by `mzd-check` and CI). |

**Design Principle Boundary:** Per [`mzd-kit`'s Design Principles](https://github.com/OpenMZD/mzd-kit/blob/main/docs/NORTH_STAR.md#design-principles), Layer 1 absorbs Mazda hardware quirks below `/run/mzd/*`, reports normalized observations without encoding UX taste, leaves standard Linux subsystems (DRM, ALSA, system clock) plain Linux, and keeps baseline car safety on by default (explicit opt-out). Greenlight owns Guest policy and presentation: explicitly opting into `GUEST_CAP_REVERSE_RENDER | GUEST_CAP_BOOT_UI | GUEST_CAP_EXTENDED_TELEMETRY | GUEST_CAP_BT_PAIRING_EVENTS` on live display surfaces (`DrmKms` and `mzd-vm` `SimShm`, while keeping `caps = 0` safe-by-default when headless), gating UI controls on verified capabilities, and testing strictly against the normalized API (`mzd-vm`).

## 2. Non-Goals (Out of Scope)

Greenlight is a focused, OEM-grade automotive infotainment OS rather than a general-purpose phone or desktop replacement:

- **No general-purpose Bluetooth stack:** Bluetooth is used strictly for the minimum required by Wireless CarPlay and Wireless Android Auto. No standalone A2DP streaming, native Bluetooth phone dialer, contacts/PBAP sync, SMS/MAP, or general host HFP stack.
- **No app store, web browser, video player, or third-party widget/plugin runtime:** Zero webviews or open app ecosystems; phone projection (`cprxd` / `aarxd`) owns phone apps, while Greenlight owns instant projection plus self-contained automotive essentials (offline navigation, FM/RDS, lossless USB audio, OEM vehicle/HUD/i-ELOOP controls, and FMVSS 111 backup camera).
- **No feature-for-feature Mazda Connect cloning:** Keep what genuinely belongs on the dash and drop legacy Mazda Connect bloat.
- **No hardware/engineering jargon in consumer Settings:** Top-level Kodo Settings are strictly for everyday drivers; hardware A/B toggles and live pipeline diagnostics belong in `Developer Options` or logs/telemetry.

## 3. Key Layer-2 Subsystems

| Subsystem | Architecture |
|---|---|
| **Kodo GLES2 60.0 FPS UI & 3D Vehicle Rig** (`greenlight-kodo`) | Pure-Rust GLSL ES 1.00 renderer on Vivante GC2000 (`etnaviv`) via `mzd-display::GlDisplay` with `EGL_DEPTH_SIZE=16`, dual-bucket `1.5x` per-axis (`2.25x`) SSAA (`768x256` Wide & `512x512` Compact FBOs) `.glcar` 3D vehicle stage (`glcar/`, `state/vehicle_3d/`, `renderer/vehicle_3d/`) with Mode B Horizon Ghost, live hardware-verified exterior lamps (`0x0101` + `0x0116`), interactive Maintenance orbit + fling, offline-baked Inter MSDF typography (`msdf/`), ISO 15008 tokens (`tokens.rs`), single-source layout/touch `HitRect`s (`layout/`), zero-alloc 60 Hz spring engine (`state/`), Macro Right Crescent Volume HUD v2 (`v^0.68` perceptual taper), and unit-tested GC2000 pass & blended-pixel hard gates. |
| **Native Vehicle App** (`state/vehicle/`, `renderer/vehicle/`) | Equipment-gated 3-tab Vehicle suite: honest two-stage `0x0153` **i-ELOOP** topology (calm Stage 1 `dir_rly == 1` `Direct12V` across accel/cruise/decel with `0.0 Wh` DFCO integration; cyan `ALT -> CAP` capture & green `CAP -> 12V -> Load` strictly in Stage 2 `dir_rly == 0`), live 12 V battery SOC with 65% unlock ticks, enlarged 64 px CAP gauge with `0% <-> 2%` anti-flap, **Maintenance** schedules & cluster sync, 60 fps **Economy** skyline + DFCO smoothing, and 40-warning **Warnings** list/detail views (`WARNING_CATALOG_LEN = 40`). |
| **0 ms FMVSS 111 Reverse & Native USB Popup** | On live display surfaces, `greenlightd` declares all 4 `GUEST_CAP_*` bits (`GUEST_CAP_REVERSE_RENDER | GUEST_CAP_BOOT_UI | GUEST_CAP_EXTENDED_TELEMETRY | GUEST_CAP_BT_PAIRING_EVENTS`) in `CmdGuestReady`, polls `/run/mzd/state.shm` (`< 50 ns` atomic seqlock), preempts every UI/projection/sleep state at `0 ms` on Reverse, renders zero-copy `RG16` DMABUFs from `/run/mzd/camera.sock` (or `/run/mzd/camera.shm`), and renders a parked-only single-screen Kodo USB popup (`Cancel` · `Try` · `Install`) on `EvtUsbBundleReady` handing off cleanly to standalone Two-Stage `mzd-boot`. Headless runs (`--mzd-smoke`) send `caps = 0` so safe-by-default cooperative DRM yield stays active. |
| **Hot-Screen Wireless CarPlay** (`greenlight-carplay`, `subsystems/`) | Non-blocking client to `cprxd`-bound `/run/cprxd/control.sock` (`NightModeSync`, `CallTimerTracker`, `CarPlayHudNavController`, `AltAudioState`, `RadioPriority` -> `SetRadioCoex`, `TimeObservation`, pairing & session controls) + connected `UnixDatagram` `/run/cprxd/hid.sock` (`carplay_hid.rs` + `realtime_input/`) paired with depth-2 zero-copy `NV12` DMABUF ring from `/run/mzd/video.sock` (`< 16 ms` Home/Reverse <-> CarPlay switching). Android Auto was archived at `v1.0.2`. |
| **Quiet Kodo Companion & Standing Developer Mode SSH** (`greenlight-sync`, `supervisor/dev_sync/`) | User-facing `Settings -> System -> Wi-Fi & Updates` (`NavRoute::SettingsWifi`) renders a pure-Rust V1..=V4 Smooth Liquid QR with Mazda crest cutout (`crates/greenlight-kodo/src/qr/`) for parked phone onboarding (`http://192.168.100.1` port `80` setup server, live nearby Wi-Fi scanning via WL1285Q multi-role `scan0` concurrent managed VIF doing 11x 1-ch 2.4 GHz sweeps in `~670 ms` with zero CarPlay disconnect and fail-closed gating on single-role kernels, Home Wi-Fi STA sync keeping `wlan0` IPv4-only across STA -> AP, Ed25519-signed OTA staging). 7-tap `Developer Options` (`NavRoute::SettingsDeveloper`) runs standing all-interface OpenSSH `sshd` (`0.0.0.0:22` across `eth0`, CarPlay AP `192.168.100.1`, Home Wi-Fi STA, `wlan1`) whenever Developer Mode is ON with at least one trusted key/CA or an active parked Authorize Window / Home Wi-Fi SSH session (staying stopped when Developer Mode is OFF, when `0` keys/CAs are trusted, or during shutdown/power-hold), backed natively by `0600` `/var/lib/mzd/guest/greenlight/authorized_keys` (`AuthorizedKeysFile` before `AuthorizedKeysCommand`, supporting plain keys and `cert-authority`/`principals`), optional `HostCertificate` (`/var/lib/mzd/guest/greenlight/ssh_host_ed25519_key-cert.pub`, detected at standing `sshd` start on installed boots; first install requires restarting `sshd` / toggling Developer Mode, while subsequent in-place renewals reload via native `SIGHUP` to `sshd`), strictly parked 60 s interactive ADB-style dash approval (`ConfirmKind::ApproveSshKey`), RAM-only ephemeral Live-USB Try isolation, and `eth0` auto-DHCP (`metric 200` default route + automatic cold-boot UDP SNTP fallback when `< 2025`). |
| **Offline Maps, USB Audio, Storage & Telemetry** | `greenlight-maps` renders `.glmap` vector cartography with `openat(O_NOFOLLOW)` pack loading; `greenlight-media` decodes native USB FLAC/MP3/WAV into ALSA via `gl-usb-media`; `guest_storage/` writes atomic JSON (`O_NOFOLLOW` + `fsync`) inside `$MZD_GUEST_DIR` synced via `HalCommand::SyncGuestStorage`; `greenlight-recorder` emits `.glrec` telemetry; `services/greenlight-telemetry` provides an optional standalone hardened HTTP bundle collector. |

## 4. Repository & Workspace Map

| Area | Paths | Role |
|---|---|---|
| **UI, 3D Rig & QR** | `crates/greenlight-kodo` | 60 fps Vivante GC2000 GLES2 Kodo Obsidian UI (`layout/`, `msdf/`, `glcar/`, `qr/`, `state/`, `renderer/`) |
| **CarPlay, Maps & Media** | `crates/greenlight-carplay`, `crates/greenlight-media`, `crates/greenlight-maps` | CarPlay Continuity/ModeArbitrator/ButtonRouter (`ipc/`, `modes/`, `location/`), native USB audio, offline `.glmap` maps |
| **Guest Daemon** | `crates/greenlight-daemon` | `greenlightd` (`supervisor/`, `subsystems/`, `kodo_host/`, `mzd_adapter/`, `guest_storage/`, `realtime_input/`, `clock_sync/`, `maps/`, `media/`) + `glctl` |
| **Companion, SSH, Sync & Recorder** | `crates/greenlight-sync`, `crates/greenlight-recorder`, `services/greenlight-telemetry` | Parked Wi-Fi setup server & `scan0` scanner, Home Wi-Fi STA sync, Ed25519 OTA, standing Dev Mode `sshd` + ADB-style SSH auth broker, `.glrec` flight recorder, and standalone HTTP telemetry collector |
| **Packaging, Bakers & Gates** | `mzd-guest.toml`, `mzd-kit.lock`, `assets/carplay-oem/`, `tools/{xtask,kodo-atlas-baker,kodo-car-baker,bench-probes}`, `scripts/Dockerfile.armhf` | `mzd-pack` manifests & OEM CarPlay icons, offline MSDF & `.glcar` bakers, unified `cargo xtask build-usb` builder, pinned ARMv7 Docker builder, and `mzd-check` 4/4 + Clippy CI gates |

## 5. Technical Documentation

- **Layer-2 Guest Guides:** [`docs/architecture.md`](docs/architecture.md) · [`docs/developing.md`](docs/developing.md) · [`docs/quickstart.md`](docs/quickstart.md) · [`docs/carplay-continuity.md`](docs/carplay-continuity.md) · [`docs/CUSTOM_CAR_MODELS.md`](docs/CUSTOM_CAR_MODELS.md) · [`docs/offline-maps.md`](docs/offline-maps.md) · [`docs/usb-media.md`](docs/usb-media.md) · [`docs/experiments.md`](docs/experiments.md)
- **Layer-1 Platform & SDK:** [`openmzd.github.io/mzd-kit`](https://openmzd.github.io/mzd-kit/) · [`OpenMZD/mzd-kit`](https://github.com/OpenMZD/mzd-kit) · [`FACTORY_RECOVERY.md`](https://github.com/OpenMZD/mzd-kit/blob/main/docs/FACTORY_RECOVERY.md) · crates.io: [`mzd-protocol`](https://crates.io/crates/mzd-protocol), [`mzd-dmabuf-egl`](https://crates.io/crates/mzd-dmabuf-egl), [`mzd-display`](https://crates.io/crates/mzd-display)
- **Wireless CarPlay Receiver:** [`OpenMZD/cprxd`](https://github.com/OpenMZD/cprxd) · [`IPC_V1.md`](https://github.com/OpenMZD/cprxd/blob/main/docs/IPC_V1.md)
