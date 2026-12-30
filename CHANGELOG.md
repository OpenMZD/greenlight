# Changelog

All notable changes to **Greenlight OS** are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

---

## [2.0.0] (Unreleased / Pre-Release, Layer-2 Guest Architecture)

Greenlight OS v2.0 separates Layer-1 Mazda Gen-1 board/kernel/boot/HAL/persistence plumbing into [`aeharding/mzd-kit`](https://github.com/aeharding/mzd-kit) and Wireless CarPlay reception into [`aeharding/cprxd`](https://github.com/aeharding/cprxd), turning `aeharding/greenlight` into a pure, hardware-agnostic Layer-2 Guest built and verified reproducibly atop `mzd-kit` Two-Stage (`p3`/`p4`).

### Architecture, Safety & Packaging
- **Pure Layer-2 Guest Split (`mzd-protocol`, `mzd-dmabuf-egl`, `mzd-display`):** Removed embedded board/kernel/DTS/HAL/boot/persist paths from this repository; `greenlightd` communicates exclusively over L1-bound `/run/mzd/*` and `cprxd`-bound `/run/cprxd/*` Unix IPC, pinned via `mzd-guest.toml` and `mzd-kit.lock`.
- **Unified Live-USB + Two-Stage Reproducible Builder (`scripts/build-live-usb.sh`):** Single-source-of-truth Bookworm Docker ARMv7 cross-builder (`scripts/Dockerfile.armhf`, `GLIBC <= 2.34`, `<= 6.0 MiB` ELF soft ceiling, `mzd-check` 4/4, `--repro` byte-for-byte reproducibility) emitting unified zero-gap multi-frame `guest-initramfs-hw11-fastboot.cpio.zst` bundles for both Live-USB Try and Two-Stage `p3`/`p4` Install, with fast local non-CI repacks (`zstd -3 -T0`) while keeping strict deterministic `zstd -19 -T1` for `--ci`, `--repro`, and `--strict-zstd`.
- **10/10 Pure Guest Safety Gate & Modularity Ratchet (`scripts/check-safety-invariants.sh`, `scripts/check-structure.sh`):** Enforces Layer-2 isolation, GLSL ES 1.00 hygiene, dynamic DRM discovery, zero unreaped `Command::spawn()`, zero cold-boot `Instant::now()` subtraction panics, `<= 600` prod LOC, `<= 150` inline test LOC, `0/0` tracked Clippy allows, and `0` production `.hypot()` calls.
- **Explicit 4-Bit `GUEST_CAP_*` Opt-In & 3-Process Loopback CI:** Live display surfaces declare `GUEST_CAP_REVERSE_RENDER | GUEST_CAP_BOOT_UI | GUEST_CAP_EXTENDED_TELEMETRY | GUEST_CAP_BT_PAIRING_EVENTS` (keeping headless `--mzd-smoke` at `caps = 0` safe-by-default), verified fail-closed in CI with real `mzd-vm` + `cprxd --sim` + `greenlightd` 3-process loopback suites.

### Kodo Obsidian 60 FPS UI, 3D Vehicle Stage & Native Apps
- **3D Vehicle Stage & Mode B Horizon Ghost (`crates/greenlight-kodo`, `tools/kodo-car-baker`, `docs/CUSTOM_CAR_MODELS.md`):** Added `.glcar` binary vehicle packs with `EGL_DEPTH_SIZE=16`, dual-bucket `1.5x` per-axis (`2.25x`) SSAA (`768x256` Wide & `512x512` Compact FBOs), live hardware-verified exterior lamps (`0x0101` + 10 Hz `0x0116` brake pressure), Home Stop 3 Horizon Ghost choreography, interactive Maintenance 3D touch orbit with turntable fling inertia, and zero-pop 2D fallback.
- **Native Vehicle App (`i-ELOOP`, `Maintenance`, `Economy`, `Warnings`):** Added honest two-stage `0x0153` i-ELOOP electrical topology (calm Stage 1 `dir_rly == 1` `Direct12V` across accel/cruise/decel with `0.0 Wh` DFCO integration; cyan `ALT -> CAP` capture and emerald `CAP -> 12V -> Load` reserved for Stage 2 `dir_rly == 0`), live 12 V battery SOC (`EEM_VALID_BATT_SOC`) with 65% unlock ticks, enlarged 64 px CAP gauge with `0% <-> 2%` anti-flap, 60 fps Economy skyline + DFCO smoothing, interactive Maintenance schedules & cluster sync, and 40-warning list/detail views (`WARNING_CATALOG_LEN = 40`).
- **Vehicle Settings, Audio HUD & CarPlay Polish:** Wired 39 BCM/ADAS vehicle setting keys (including M2 Safety keys `32..=39` with per-trim/region bounds and parked interlocks), Macro Right Crescent Volume HUD v2 driven by Layer-1 `EvtVolumeUi` (Bose and non-Bose parity), sticky multi-phone primary preference & smooth pairing Stop dismissal, unrelated-phone Forget isolation, depth-2 CarPlay DMABUF FIFO ring, and Night Auto Screen-Off pre-enable explanation modal.

### Quiet Kodo Companion, Standing Developer Mode SSH & Telemetry
- **User-Facing `Wi-Fi & Updates` & Concurrent `scan0` Scanning (`crates/greenlight-kodo/src/qr/`, `crates/greenlight-sync`, `supervisor/dev_sync/`):** Added pure-Rust ISO/IEC 18004 V1..=V4 QR encoder with Mazda Flying-M crest cutout, parked-only Quiet Kodo Companion HTTP setup server (`http://192.168.100.1`, port `80`), live nearby Wi-Fi scanning via a transient concurrent `scan0` managed VIF on WL1285Q multi-role (11x 1-ch 2.4 GHz active sweep in `~670 ms` with zero CarPlay disconnect, failing closed on single-role kernels), post-drive Home Wi-Fi STA log/OTA sync keeping `wlan0` IPv4-only across STA -> AP transitions, and tightened diagnostic log PII scrubbing.
- **Standing All-Interface Developer Mode SSH, Optional `HostCertificate` & `eth0` Auto-DHCP (`greenlight-sync/src/ssh.rs`, `supervisor/dev_sync/`):** Added 7-tap `Developer Options` standing all-interface OpenSSH `sshd` (`0.0.0.0:22` across `eth0`, CarPlay AP `192.168.100.1`, Home Wi-Fi STA, `wlan1`; stays completely stopped when Developer Mode is OFF, when `0` keys/CAs are trusted without an open parked Authorize Window or Home Wi-Fi SSH session, or during shutdown/power-hold) backed natively by `0600` `/var/lib/mzd/guest/greenlight/authorized_keys` (`AuthorizedKeysFile` before `AuthorizedKeysCommand` for plain keys and `cert-authority`/`principals`), strictly parked 60 s interactive ADB-style dash approval (`ConfirmKind::ApproveSshKey`), RAM-only ephemeral Live-USB Try isolation, optional `HostCertificate` (`/var/lib/mzd/guest/greenlight/ssh_host_ed25519_key-cert.pub`, detected at standing `sshd` start on installed boots; first install requires restarting `sshd` / toggling Developer Mode, and subsequent in-place renewals reload via native `SIGHUP` to `sshd`), Developer Mode USB-Ethernet `eth0` auto-DHCP (`metric 200` default route + automatic cold-boot UDP SNTP fallback when `< 2025-01-01`), and rapid `~4 s` bench swaps via `./scripts/bench-push-ssh.sh` (tmpfs bind-mount over standing SSH, zero eMMC writes).
- **Standalone Telemetry Collector (`services/greenlight-telemetry`):** Added hardened Axum HTTP telemetry bundle collector for opt-in drive diagnostics.

---

## [1.0.0 - 1.0.2] (Historical Pre-Split Monolith Archive)

> **Archive Note:** Entries below document the pre-split v1.0.x monolith prior to extracting Layer 1 (`board/mazda-gen1/*`, `greenlight-boot`, `greenlight-hal*`, `greenlight-persist`) into [`aeharding/mzd-kit`](https://github.com/aeharding/mzd-kit) and Wireless CarPlay reception into [`aeharding/cprxd`](https://github.com/aeharding/cprxd). Wireless Android Auto (`greenlight-aa`) was archived at `v1.0.2`.

### Safety, Zero-Brick & FMVSS 111
- **Zero-Brick Hardware Partitioning:** Locked internal boot flash (`ecspi1` NOR), stock rootfs (`gpmi` NAND), internal eMMC (`usdhc3` in v1.0 RAM-only mode), and eFuses (`ocotp`) off in `board/mazda-gen1/imx6q-mazda-cmu.dts` and enforced all 13 mandatory Kconfig symbols in `board/mazda-gen1/kernel.fragment` (now maintained in `aeharding/mzd-kit`).
- **Direct `GPIO43` Dual-Source FMVSS 111 Reverse (`#30`):** Wired `GPIO43` (`DI_VIP_SHIFTR`) OR-ed with Renesas VIP SPI via lock-free `AtomicU8` dual-source preemption, synchronous `T=0` boot sampling, `< 5 ms` CarPlay HID release, full-width `800x480` camera scaling, and safety backlight floor.
- **Static Safety Gate & Offline Ship-Gate Harness (`#17`, `#30`, `#35`):** Introduced `scripts/check-safety-invariants.sh --strict` and cross-crate simulation/offline verification harnesses.

### Offline Boot, SD Packer & Persistence (Superseded by `mzd-kit` Two-Stage)
- **Static ARMv7 SD Chainloader & 4-Partition SD Builder (`#8`, `#18`, `#25`, `#26`, `#29`, `#32`):** Built `greenlight-boot`, `oc_kexec_jump.ko`, loop-free `pack-sd-card.sh`, reversible `greenlight-bootstrap` hooks, and crash-safe `GL_DATA` (`p4`) `GLP1` double-buffered persistence with `250 ms` ACC-OFF quiesce and `0.001-0.002 A` deep sleep (`#4`, `#14`, `#27`).

### Kodo Obsidian GLES2 UI, CarPlay Continuity, Maps & USB Media
- **60.0 FPS Kodo Obsidian GLES2 Compositor (`#1`, `#6`, `#7`, `#16`, `#19`, `#23`, `#28`, `#29`):** Built `crates/greenlight-kodo` for Vivante GC2000 (`etnaviv` + `kmsro`, GLSL ES 1.00) with MSDF text batching, spring-physics controls, Night Auto-Dim & Auto Screen-Off, first-time Wireless CarPlay pairing UI, and 4-category Settings IA.
- **CarPlay Continuity, USB Audio & Offline Vector Maps (`#2`, `#3`, `#10`, `#15`, `#20`, `#22`, `#24`, `#35`):** Built `crates/greenlight-carplay`, `crates/greenlight-media` (zero-brick `O_NOFOLLOW` USB WAV/FLAC/MP3 scanner, 48 kHz PCM streaming, Q15 ducking, Silk RMS), `crates/greenlight-maps` (`.glmap` v1 binary vector tiles + Madison fixture + TBT guidance), and `crates/greenlight-recorder`.
- **Public GPL-3.0-or-Later Release & CI (`#33`, `#36`, `#37`):** Adopted `GPL-3.0-or-later` (`LICENSE`), documented license boundaries (`NOTICE`) and `SECURITY.md`, and stood up green GitHub Actions CI.
