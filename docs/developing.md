# Developer & Bench Guide

Everything you need to build, test on your laptop, cross-compile `greenlightd` for ARMv7, pack unified Live-USB + Two-Stage bundles onto [`aeharding/mzd-kit`](https://github.com/aeharding/mzd-kit), and run the HIL bench smoke suite.

> **Looking for Layer-1 kernel, DTS, Two-Stage `mzd-boot` (`p3`/`p4`), `mzdd` HAL, or `mzd-persist` build instructions?** Those live in **[`aeharding/mzd-kit`](https://github.com/aeharding/mzd-kit)** (see [`mzd-kit/docs/FACTORY_RECOVERY.md`](https://github.com/aeharding/mzd-kit/blob/main/docs/FACTORY_RECOVERY.md) for power-cut safety and recovery). Wireless CarPlay receiver build & ABI docs live in **[`aeharding/cprxd`](https://github.com/aeharding/cprxd)**.

---

## 1. 5-Minute Laptop Loop (No Hardware, No Docker)

Requires Rust (edition 2024; on Homebrew macOS put `/opt/homebrew/opt/rustup/bin` on `PATH`).

```bash
# Formatting, unit & integration tests, and zero-warning Clippy
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-features --all-targets -- -D warnings
cargo test --locked --workspace --all-features

# Mandatory 10/10 pure-Guest safety, GLSL ES 1.00, DRM, privacy & structure gate
./scripts/check-safety-invariants.sh --strict
./scripts/check-structure.sh

# Docs site HTML/JS/link validation (when touching docs/site/)
./scripts/check-docs-site.sh

# Boot live 60 fps Kodo Obsidian inside mzd-kit's virtual CMU simulator (macOS & Linux)
cargo build --locked -p greenlight-daemon --bin greenlightd
mzd-vm run --gui -- ./target/debug/greenlightd --cmu

# Optional: headless /run/mzd/* protocol smoke test against mzd-vm or mzdd
cargo run --locked -p greenlight-daemon --bin greenlightd -- --mzd-smoke /tmp/mzd-vm-run
```

---

## 2. ARMv7 Cross-Compile & Unified Live-USB / Two-Stage Packaging (`scripts/build-live-usb.sh`)

`./scripts/build-live-usb.sh` is the single-source-of-truth builder used identically by local development, GitHub Actions CI, and Releases. It builds inside the pinned Bookworm Docker image (`scripts/Dockerfile.armhf`, matching `MZD_TOOLS_VERSION` and `GLIBC <= 2.34`), runs ARMv7 Clippy and `mzd-check` 4/4 (`elf --max-glibc 2.34`, `glsl`, `manifest`, `package`), and packs a unified zero-gap multi-frame `guest-initramfs-hw11-fastboot.cpio.zst` serving both **Live-USB Try** and **Two-Stage `p3`/`p4` Install**.

```bash
# Fast ARMv7 Clippy + stripped release ELF + mzd-check 4/4 gate only
./scripts/build-live-usb.sh --elf-only

# Full unified Live-USB + Two-Stage bundle (.tar.zst + flat .zip + SHA256SUMS)
./scripts/build-live-usb.sh --zip

# Bit-for-bit reproducible CI/Release build (two independent passes verified via cmp)
./scripts/build-live-usb.sh --ci --repro --zip
```

Optional local-iteration flags for bench development: `--local-mzd-kit <dir>`, `--local-cprxd <dir>`, `--diag` (arms empty `MZD_DRIVE_DIAG` sentinel; forbidden with `--ci`), and `--serve [dir]`.

All Layer-1 board payloads (Linux 7.3.7 `zImage`, DTS, sysroot, `mzdd`, `mzd-cam`, `mzd-vpu`, `mzd-persist`, Two-Stage `mzd-boot`) are assembled and locked by [`aeharding/mzd-kit`](https://github.com/aeharding/mzd-kit) and pinned via [`mzd-kit.lock`](../mzd-kit.lock).

---

## 3. Push-Button HIL Bench Smoke (`scripts/bench-hil-smoke.py`)

Standardized bare-metal verification harness covering cold-`eth0`, 60 Hz CarPlay drag (`drag_60fps`), frame/flight-recorder telemetry (`glrec_stat`), HID probes, and wire profiling (`ab_wire_prof`):

```bash
# 1. Offline parser/harness self-tests (zero hardware required)
python3 scripts/bench-hil-smoke.py --selftest
./scripts/test-hil-harness.sh

# 2. Cross-compile ARMv7 bench probes via Docker
make -C tools/bench-probes docker-armhf OUT_DIR="$PWD/dist/bench-probes"

# 3. Run live HIL smoke (or --profile full | cprxd) over UART2
python3 scripts/bench-hil-smoke.py \
  --uart /dev/cu.usbserial-XXXX \
  --serve-probes-dir "$PWD/dist/bench-probes" \
  --host-ip <HOST_LAN_IP> \
  --cmu-ip <CMU_CIDR> \
  --profile smoke \
  --require-cold-eth0 \
  --out-dir ./dist/hil-smoke
```

Use `--dry-run` to render the gate script without opening UART, and repeatable `--expect-sha /path=sha256` to assert exact deployed binary hashes.

---

## 4. Safety, Modularity & KISS Contributor Rules

- **Strict Layer-2 Isolation:** Zero direct `/dev/spidev*`, `/sys/class/gpio*`, `/dev/ttymxc*`, `/dev/mem`, `/dev/mtd*`, `mmcblk0boot1`, or hardcoded `/dev/dri/card0` calls inside this repo. All Mazda Gen-1 silicon access belongs in [`aeharding/mzd-kit`](https://github.com/aeharding/mzd-kit).
- **0 ms FMVSS 111 Reverse:** Backup camera preemption always wins over every UI, projection, and sleep state (backed by `mzdd`'s crash-only Layer-1 DRM failover).
- **Zero Cold-Boot `Instant` Panics:** Never write `Instant::now() - Duration` in production Rust code (`CLOCK_MONOTONIC < Duration` panics on `< 60 s` cold boots; use `Option<Instant>` or `checked_sub()`, enforced by `scripts/check-safety-invariants.sh --strict`).
- **Modular Structure (`./scripts/check-structure.sh`):** Production `.rs` files stay `<= 600` LOC, inline `#[cfg(test)]` blocks stay `<= 150` LOC (place larger suites in sibling `tests/`), `0/0` tracked Clippy suppressions, and `0` `.hypot()` calls in production Rust (prevents `hypotf@GLIBC_2.35`).
- **Delete Before Adding (KISS):** Remove superseded legacy paths in the same PR, keep draw coordinates and touch `HitRect`s unified in `crates/greenlight-kodo/src/layout/`, and log empirical silicon findings in [`docs/experiments.md`](experiments.md) so dead ends are never repeated.
- **Strict Clean-Room Licensing:** GNU `GPL-3.0-or-later`; never commit proprietary firmware blobs, unlicensed third-party code, personal paths, or private LAN IPs/hostnames. CarPlay receiver work lives cleanly in [`aeharding/cprxd`](https://github.com/aeharding/cprxd).
