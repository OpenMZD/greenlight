# Developer & Bench Guide

Everything you need to build, test on your laptop, cross-compile `greenlightd` for ARMv7, and pack unified Live-USB + Two-Stage bundles onto [`OpenMZD/mzd-kit`](https://github.com/OpenMZD/mzd-kit).

> **Looking for Layer-1 kernel, DTS, Two-Stage `mzd-boot` (`p3`/`p4`), `mzdd` HAL, or `mzd-persist` build instructions?** Those live in **[`OpenMZD/mzd-kit`](https://github.com/OpenMZD/mzd-kit)** (see [`mzd-kit/docs/FACTORY_RECOVERY.md`](https://github.com/OpenMZD/mzd-kit/blob/main/docs/FACTORY_RECOVERY.md) for power-cut safety and recovery). Wireless CarPlay receiver build & ABI docs live in **[`OpenMZD/cprxd`](https://github.com/OpenMZD/cprxd)**.

---

## 1. 5-Minute Laptop Loop (No Hardware, No Docker)

Requires Rust (edition 2024; on Homebrew macOS put `/opt/homebrew/opt/rustup/bin` on `PATH`).

```bash
# Formatting, zero-warning Clippy, and unit & integration tests
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-features --all-targets -- -D warnings
cargo test --locked --workspace --all-features
cargo test --locked --manifest-path tools/kodo-car-baker/Cargo.toml

# Boot live 60 fps Kodo Obsidian inside mzd-kit's virtual CMU simulator (macOS & Linux)
cargo build --locked -p greenlight-daemon --bin greenlightd
mzd-vm run --gui -- ./target/debug/greenlightd --cmu

# Optional: headless /run/mzd/* protocol smoke test against mzd-vm or mzdd
cargo run --locked -p greenlight-daemon --bin greenlightd -- --mzd-smoke /tmp/mzd-vm-run
```

### Camera mode

With the car parked and accessory power on, open **Settings → Display**. A manual gearbox can report Neutral or no gear at rest. The kit checks speed, gear, Reverse and power state before accepting a change. Use the Commander or tap **Camera Mode (Next Boot)**. Saving a preference leaves the current video stream and hardware Reverse priority unchanged.

| Choice | Next boot |
|---|---|
| Standard 30i | Use the default interlaced capture path. |
| Progressive 60p | Request hardware deinterlacing. The kit can fall back to Standard. |
| Auto | Prefer hardware deinterlacing after the kit has recorded a prior camera lock. Otherwise use Standard. |

**Active Camera Mode** shows the kit's negotiated path. It can differ from the saved preference during fallback. Check camera lock and frame delivery separately. Greenlight logs the boot preference, actual mode and next selection under `CAMERA_MODE`.

Display sessions opt into `GUEST_CAP_CAMERA_MODE`. A compatible kit sends `EvtCameraMode` on connection and when status changes. Older kits omit both rows. Live USB and forced modes show only the active mode. Greenlight sends `SetCameraMode` and confirms the selection only after the kit acknowledges persistence. A rejection or timeout restores the last reported selection.

To check persistence in a compatible `mzd-vm`, reuse the same data directory across launches. The active mode reads **Simulated** because the VM has no hardware capture path. Verify frame cadence, repeated Reverse entry and fallback on the target display before release.

---

## 2. ARMv7 Cross-Compile & Unified Live-USB / Two-Stage Packaging (`cargo xtask build-usb`)

`cargo xtask build-usb` (`tools/xtask`) is the single-source-of-truth pure-Rust builder used identically by local development, GitHub Actions CI, and Releases. It builds inside the pinned Bookworm Docker image (`scripts/Dockerfile.armhf`, matching `MZD_TOOLS_VERSION` and `GLIBC <= 2.34`), runs ARMv7 Clippy and `mzd-check` 4/4 (`elf --max-glibc 2.34`, `glsl`, `manifest`, `package`), and packs a unified zero-gap multi-frame `guest-initramfs-hw11-fastboot.cpio.zst` serving both **Live-USB Try** and **Two-Stage `p3`/`p4` Install**.

```bash
# Fast ARMv7 Clippy + stripped release ELF + mzd-check 4/4 gate only
cargo xtask build-usb --elf-only

# Fast local unified Live-USB + Two-Stage bundle (defaults to multi-threaded zstd -3)
cargo xtask build-usb --zip

# Bit-for-bit reproducible CI/Release build (strict zstd -19, two offline passes verified byte-for-byte)
cargo xtask build-usb --ci --repro --zip
```

Local non-CI repacks default to multi-threaded `zstd -3` (`--fast`) for rapid iteration while `--ci`, `--repro`, `GITHUB_ACTIONS=true`, and explicit `SOURCE_DATE_EPOCH` enforce strict deterministic single-threaded `zstd -19`. Optional local-iteration flags for bench development: `--local-base <file>`, `--local-cprxd-layer <file>`, `--diag` (arms empty `MZD_DRIVE_DIAG` sentinel; forbidden with `--ci`), and `--clean`.

All Layer-1 board payloads (Linux 7.3.7 `zImage`, DTS, sysroot, `mzdd`, `mzd-cam`, `mzd-vpu`, `mzd-persist`, Two-Stage `mzd-boot`) are assembled and locked by [`OpenMZD/mzd-kit`](https://github.com/OpenMZD/mzd-kit) and pinned via [`mzd-kit.lock`](../mzd-kit.lock).

---

## 3. Standing Developer Mode SSH & Bench Probes

When **Developer Mode** is enabled (`Settings -> System -> Developer Options`), standing OpenSSH `sshd` listens on `0.0.0.0:22` across `eth0`, CarPlay AP (`192.168.100.1`), Home Wi-Fi STA, and `wlan1` once at least one key/CA is trusted in native `0600` `/var/lib/mzd/guest/greenlight/authorized_keys` or a parked 60 s Authorize Window / Home Wi-Fi SSH session is opened (`sshd` stays completely stopped when Developer Mode is OFF, when `0` keys/CAs are trusted, or during shutdown/power-hold; interactive 60 s ADB dash approval stays parked-only; Live-USB Try stays RAM-only ephemeral). On installed boots, an optional signed host certificate at `/var/lib/mzd/guest/greenlight/ssh_host_ed25519_key-cert.pub` is detected when standing `sshd` starts (first installation requires restarting standing `sshd` / toggling Developer Mode; subsequent in-place renewals reload via native `SIGHUP` to `sshd`), and USB-Ethernet `eth0` runs automatic `metric 200` DHCP with automatic cold-boot UDP SNTP fallback when `< 2025-01-01`.

Standalone ARMv7 C bench probes (`drag_60fps`, `glrec_stat`, `udp_send`, `ab_wire_prof`) live in `tools/bench-probes/`:

```bash
make -C tools/bench-probes docker-armhf OUT_DIR="$PWD/dist/bench-probes"
```

---

## 4. Safety, 100% Rust & KISS Contributor Rules

- **Strict Layer-2 Isolation:** Zero direct `/dev/spidev*`, `/sys/class/gpio*`, `/dev/ttymxc*`, `/dev/mem`, `/dev/mtd*`, `mmcblk0boot1`, or hardcoded `/dev/dri/card0` calls inside this repo. All Mazda Gen-1 silicon access belongs in [`OpenMZD/mzd-kit`](https://github.com/OpenMZD/mzd-kit).
- **0 ms FMVSS 111 Reverse:** Backup camera preemption always wins over every UI, projection, and sleep state (backed by `mzdd`'s crash-only Layer-1 DRM failover).
- **Zero Cold-Boot `Instant` Panics:** Never write `Instant::now() - Duration` in production Rust code (`CLOCK_MONOTONIC < Duration` panics on `< 60 s` cold boots; use `Option<Instant>` or `checked_sub()`).
- **100% Rust Codebase & Standard Crates:** Zero `.sh` or `.py` scripts in this repo. Use standard crates (`serde`, `serde_json`, `toml`, `clap`, `tar`, `zip`, `zstd`, `sha2`, `crc32fast`, etc.) instead of hand-rolling parsers, keep zero `.hypot()` calls in production Rust (prevents `hypotf@GLIBC_2.35`), and keep `cargo clippy --locked --workspace --all-features --all-targets -- -D warnings` clean.
- **Delete Before Adding (KISS):** Remove superseded legacy paths in the same PR, keep draw coordinates and touch `HitRect`s unified in `crates/greenlight-kodo/src/layout/`, and log empirical silicon findings in [`docs/experiments.md`](experiments.md) so dead ends are never repeated.
- **Strict Clean-Room Licensing:** GNU `GPL-3.0-or-later`; never commit proprietary firmware blobs, unlicensed third-party code, personal paths, or private LAN IPs/hostnames. CarPlay receiver work lives cleanly in [`OpenMZD/cprxd`](https://github.com/OpenMZD/cprxd).
