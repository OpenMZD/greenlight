> **Shared OpenMZD Charter:** Read [OpenMZD/docs/AGENTS.md](https://github.com/OpenMZD/docs/blob/main/AGENTS.md) (`../openmzd-docs/AGENTS.md` locally) for cross-repo rules (team culture, CMU Controller bench serialization, unguided cold reviews, fail-loud, event-driven state machines, 100% Rust tooling + standard crates, lockstep `cprxd` ABI, Two-Stage storage budget, `WL1285Q` 2.4 GHz-only, clean-room GPL-3.0). See [README.md](README.md), [ARCHITECTURE.md](ARCHITECTURE.md), [docs/architecture.md](docs/architecture.md), [docs/developing.md](docs/developing.md), and [docs/experiments.md](docs/experiments.md) for system context.

# Greenlight OS: Repo Invariants (`AGENTS.md`)

## Non-Negotiable Greenlight Invariants

1. **Fail-Loud HAL, IPC & CarPlay Commands:** Zero silent `let _ =` or `.ok()` on `/run/mzd/*`, `/run/cprxd/*`, `GuestStorage`, or user commands. Dispatch state-changing/user HAL commands with `want_ack: true` tracked by command ID/name, loudly log every non-OK `HalAck` (`id`, kind, `AckStatus`, `detail`), and show concise Kodo status feedback for user-facing failures. Rate-limit `gl_warn!` (with suppressed-error counters) on 60 Hz hot paths. Route multi-command CarPlay wire gestures (`ChangeModes(Take Controller)` + `RequestUi` + `RequestKeyframe`) through one shared helper.
2. **ARMv7 Binary & Packaging Contract:** Release `greenlightd` must stay `ELF32 ARMv7-A` (`VFPv3-D16`), `max_glibc <= 2.34`, `0 libatomic`, `0 __atomic_*_8`, `0 X11`, zero `.hypot()` calls in production Rust (avoids `hypotf@GLIBC_2.35`), `<= 6.0 MiB` soft ceiling (`MAX_BINARY_BYTES`; never code-golf), and pass `mzd-check` 4/4 (`manifest`, `elf --max-glibc 2.34`, `glsl`, `package`). Keep Clippy clean under `[workspace.lints.clippy]` with zero warnings.
3. **Strict Layer-1 / Layer-2 Boundary (`OpenMZD/mzd-kit` `PROTOCOL_V1`):** Greenlight is a pure Layer-2 Guest talking exclusively to `/run/mzd/*` (`mzd-protocol`, `mzd-dmabuf-egl`, `mzd-display`) and `/run/cprxd/*` (`IPC_V1`). Never duplicate Mazda hardware decoding, bus filtering, or bootloader flows. Opt in explicitly on live display surfaces (`DrmKms` and `mzd-vm` `SimShm`) via `GUEST_CAP_REVERSE_RENDER | GUEST_CAP_BOOT_UI | GUEST_CAP_EXTENDED_TELEMETRY | GUEST_CAP_BT_PAIRING_EVENTS`, while headless runs (`--mzd-smoke`) send `caps = 0`. Verify safety interlocks against live `mzd-protocol` fields (`StateSnapshot` / `EvtVehicle` / `EvtLifecycle`), never mock-only events, and render only verified capabilities (`CapabilitySupport::Verified` / `EvtHello` masks) by default.
4. **FMVSS 111 Unconditional Reverse (`0 ms`):** Backup camera preemption always wins over all UI, overlays, modals, and projection at `0 ms` with zero animation delay. Default live Reverse buffers/textures to pure black (demo imagery opt-in only). Inhibit sleep/powerdown and backlight `0` during Reverse; keep `reverse_engaged` strictly hardware-owned; never let Commander rotation overwrite steering-angle trajectory guides; never interrupt active Reverse or a moving/unparked vehicle (`speed > 0`) with USB, Companion, SSH, or lifecycle modals.
5. **Embedded Real-Time & Vivante GC2000 Discipline (`60.0 fps`):**
   - Strict GLSL ES 1.00: zero `fwidth()` / `OES_standard_derivatives`, no negative values to `pow(x, y)` (use `x * x`), no `smoothstep(edge0 >= edge1)` UB (use `1.0 - smoothstep(lo, hi, x)`).
   - Bind zero-copy CODA960 DMABUFs via `GL_TEXTURE_EXTERNAL_OES` + `samplerExternalOES`.
   - Zero heap allocations in hot 60 Hz frame/input loops (`step`, `handle_input`, `render`, text batching).
   - Keep `fullscreen_passes <= 1`, `fullscreen_blended_passes == 0`, freeze settled CarPlay bokeh at `0` Kawase passes during Home/native scroll, skip mist FBO resolves during active scroll, and gate `warm_next_deferred()` to calm idle frames.
   - Always use `mzd-display::GlDisplay` (`$MZD_DRM_DEVICE` / connector probe), never hardcode `/dev/dri/card0`.
   - Bound all IPC/file/parser reads on the 1 GiB CMU (no unbounded `read_line()` / `fs::read()`), use `O_NOFOLLOW` on runtime writes, and reject `NaN`/`Inf` floats before wire serialization.
   - **TN-LVDS contrast & ISO 15008 floor:** Readable copy `>= 22 px` (`FONT_MICRO`), `>= 0.62` night / `>= 0.72` day alpha/luminance, zero `valley_dim` double-dimming.
6. **Empirical Silicon & 2-Phone Bench Matrix:** Verify UI, shader, input, and CarPlay changes on real 7" TN-LVDS glass and deterministic cross-interrupt tests (Reverse `0 ms`, sleep, Confirm, multi-detent Commander spins, `mzd-vm` loopback). Verify CarPlay continuity, video, and reconnect changes against the 2-phone bench matrix (iOS 15 + modern iOS: 0.0 V cold boot, 0-frame background disconnect -> reconnect, `Home -> CarPlay` round-trip with `audio_output_ready=false`). Log empirical findings and dead ends in [docs/experiments.md](docs/experiments.md).
7. **Product Scope & OEM Consumer UX ([ARCHITECTURE.md](ARCHITECTURE.md#2-non-goals-out-of-scope)):** Respect Greenlight's explicit non-goals — in particular, Bluetooth is strictly the minimum required for Wireless CarPlay and Wireless Android Auto (no general-purpose BT/A2DP/HFP/PBAP/MAP stack in Greenlight). Top-level Kodo `Settings` (`Audio`, `Vehicle`, `Display`, `Phones`, `System`) are strictly for everyday Mazda drivers: use plain language, auto-negotiate sane defaults instead of exposing knobs, and never put hardware/protocol/pipeline jargon (e.g., `30i`/`60p`, fallback states, bus IDs, `(Next Boot)` diagnostic readouts) in main Settings. Put hardware A/B switches and live diagnostic readouts in `Developer Options` (7-tap unlock) or logs/telemetry. Reuse the shared parked-interlock helpers (`is_dev_parked_interlock_blocked()` / `effective_interlock_block()`) for parked-only rows, and don't add parked gates to ordinary Display/Audio preferences unless safety or Mazda BCM policy requires it.

## Build & Verification Quickstart

```bash
# 1. Host checks
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-features --all-targets -- -D warnings
cargo test --locked --workspace --all-features
cargo test --locked --manifest-path tools/kodo-car-baker/Cargo.toml

# 2. Fail-closed 3-process loopback suite (mzd-vm + cprxd --sim + greenlightd)
MZD_REQUIRE_REAL_3PROC_TEST=1 \
  MZD_VM_BIN=../mzd-kit/target/debug/mzd-vm \
  CPRXD_SIM_BIN=../cprxd/target/debug/cprxd \
  cargo test --locked -p greenlight-daemon --test mzd_v1_loopback

# 3. Bookworm ARMv7 Clippy, release ELF & mzd-check 4/4 (Docker SSOT)
cargo xtask build-usb --elf-only

# 4. Full Live-USB + Companion .mzd bundle (greenlight-<ver>-usb.zip, greenlight-<ver>.mzd, SHA256SUMS)
cargo xtask build-usb
```
