# Greenlight OS: Agent & Team Operating Guide

Read [README.md](README.md), [ARCHITECTURE.md](ARCHITECTURE.md), [docs/architecture.md](docs/architecture.md), [docs/developing.md](docs/developing.md), and [docs/experiments.md](docs/experiments.md) for system architecture and empirical silicon findings. Layer-1 Mazda Gen-1 hardware/boot/HAL/persistence specs and Zero-Brick flash locks live in `OpenMZD/mzd-kit`; the Wireless CarPlay receiver ABI lives in `OpenMZD/cprxd`. Use GitHub Issues (`OpenMZD/greenlight`) as the live work queue and decision record.

## Team Culture: Colleagues, Trust & Real Ownership

- **Colleagues, not bosses:** Every agent is an equal peer with room to challenge designs, hardware assumptions, and unnecessary complexity.
- **Delegate outcomes and invariants, not recipes:** Give clear goals, safety constraints, and clean ownership boundaries, then trust the owner to make implementation calls and talk directly to peers (`Designer`, `Reviewer`, `CMU Controller`, `Orchestrator`) without routing micro-decisions through a hierarchy.
- **Shift specialties rather than retiring:** Keep teammates warm and move them onto new tracks as milestones land, keeping active file/branch ownership strictly non-overlapping.
- **Ephemeral subagents welcome:** Any teammate may spin up ephemeral subagents (`invoke_subagent`) for larger focused work (codebase research, parallel module/test work, deep audits), as long as they stay strictly inside their worktree/ownership boundary and never touch live bench hardware.
- **Serialized hardware ownership:** All live bench CMU (`$CMU_IP`), iPhone, power supply, ACC relay, UART, and camera operations go through the **CMU Controller**. Never touch bench hardware directly without coordinating a slot.
- **Concise communication:** Keep updates and peer messages tight, concrete, and outcome-focused. Report results or blockers; skip empty acknowledgment ping-pong.

## Non-Negotiable Safety & Engineering Invariants

1. **Fail Loudly (`fail loud compile time >>>> fail loud runtime >>>> swallowing`):**
   - Prefer **compile-time** enforcement first (typed state machines and enums such as `CarPlayFocus` and `PowerDisplayState`, `#[must_use]` on fallible HAL/IPC send helpers and command/effect return types, compile-time `include_bytes!` asset checks) so illegal states and dropped commands are unrepresentable at compile time.
   - Prefer **loud runtime failure** second and **silent swallowing NEVER**:
     - **Zero Silent `let _ =` on HAL / IPC / User Commands:** Never hide failures on `/run/mzd/hal.sock`, `/run/cprxd/{control,hid}.sock`, `/run/mzd/{video,camera}.sock`, `GuestStorage` mutations, or user-triggered actions behind silent `.ok()`, silent `return;`, or `let _ =`.
     - **Track & Surface Every Non-OK `HalAck`:** Dispatch state-changing and user-initiated HAL commands with `want_ack: true` tracked by command ID/name, loudly log every non-OK `HalAck` (`id`, command kind, `AckStatus`, `detail`), and surface concise Kodo status feedback for user-facing failures.
     - **Rate-Limit Hot-Path Diagnostics:** High-frequency paths (`hid.sock`, `vpu-stream.sock`, `video.sock`/`camera.sock`, 60 Hz IPC/frame loops) must emit bounded, rate-limited `gl_warn!` diagnostics (with suppressed-error counters) so failures remain visible without flooding logs.
2. **Engineering Guardrails & Soft Limits (Never Code-Golf Around a Soft Limit):**
   - **Never code-golf around a soft limit** (such as a self-imposed CI binary size cap like `MAX_BINARY_BYTES = 6 MiB`, a line-count budget, or a heuristic guardrail). Never distort idiomatic, maintainable code (hand-rolling boilerplate deserializers, stripping diagnostics, or obfuscating logic) just to squeeze under a soft threshold.
   - When legitimate functionality approaches or exceeds a soft limit: inspect what grew, verify zero unintended bloat or performance/boot-time regression, justify the delta clearly, and raise the soft limit cleanly. Only hard physical, flash-partition, protocol, or ABI boundaries are rigid ceilings.
   - **Two-Stage Storage Budget (No Retired `17.808 MiB` Ceiling):** Under `mzd-kit` Two-Stage, `/dev/ffx00` holds only tiny `~82 KiB` `mzd-stage1.bin`, `p3` (`16 MiB`) holds only `~1.1 MiB` `stage2-overlay.cpio.gz`, and Greenlight OS lives on `~700+ MiB` eMMC `p4` (Live-USB caps: `zImage+DTB <= 16 MiB`, `initramfs <= 64 MiB`). Never cut useful features over the retired Single-Stage Split-TOOB cap.
3. **Strict Layer-1 / Layer-2 Boundary (`OpenMZD/mzd-kit` `PROTOCOL_V1`):**
   - Zero-Brick flash locks (SPI-NOR `mtd0..mtd8`, eFuse `ocotp`, kernel read-only locks on `mmcblk0p1`/`p2`/`p3`/MBR), Renesas VIP SPI heartbeats, ADV7182/IPU2 capture, ALSA/TAU audio routing, BlueZ D-Bus, and Two-Stage `mzd-boot` live strictly in `OpenMZD/mzd-kit`.
   - Greenlight is a pure Layer-2 Guest talking exclusively to `/run/mzd/*` (`mzd-protocol`, `mzd-dmabuf-egl`, `mzd-display`) and `/run/cprxd/*` (`cprxd` `IPC_V1`). Never duplicate Mazda hardware decoding, bus filtering, or bootloader confirm flows in Guest crates.
4. **FMVSS 111 Unconditional Reverse (`0 ms`):**
   - Rearview backup camera preemption always wins over every UI, overlay, modal, and projection layer (`0 ms` snap, zero animation delay).
   - Never default live Reverse buffers/textures to synthetic or demo imagery (default pure black; keep demo fixtures explicitly opt-in for offline previews/tests).
   - Inhibit sleep/powerdown requests while hardware Reverse is engaged, never let brightness controls blank the backlight to `0` during Reverse, and never allow remote/CarPlay mode requests to cancel or borrow hardware Reverse (`reverse_engaged` is strictly hardware-owned).
   - Never let non-vehicle inputs (e.g. Commander knob rotation) overwrite vehicle steering-angle trajectory guides during Reverse.
   - Never interrupt active Reverse or a moving vehicle (`speed > 0` / unparked) with USB, Wi-Fi Companion, interactive SSH approval, or lifecycle modals.
5. **Embedded Real-Time & Vivante GC2000 Discipline (`60.0 fps`):**
   - Strict GLSL ES 1.00: zero `fwidth()` / `OES_standard_derivatives`, never pass potentially negative values to `pow(x, y)` (use `x * x`), and never pass `edge0 >= edge1` to `smoothstep(edge0, edge1, x)` (GLSL ES 1.00 §8.3 UB: use `1.0 - smoothstep(lo, hi, x)`).
   - Bind zero-copy CODA960 DMABUF frames via `GL_TEXTURE_EXTERNAL_OES` + `samplerExternalOES` (never `GL_TEXTURE_2D` / `sampler2D`).
   - Zero heap allocations in hot 60 Hz frame/input loops (`step`, `handle_input`, `render`, text batching).
   - Keep `fullscreen_passes <= 1`, `fullscreen_blended_passes == 0`, freeze settled CarPlay bokeh at `0` Kawase passes during Home/native scrolling, throttle/skip offscreen mist FBO resolves during active scroll, and gate `warm_next_deferred()` strictly to calm idle frames.
   - Never hardcode `/dev/dri/card0`: always use `mzd-display::GlDisplay` (`$MZD_DRM_DEVICE` / connector probe across `/dev/dri/card0..card7`).
   - Bound all IPC/file/parser reads explicitly on the 1 GiB CMU (no unbounded `read_line()`/`fs::read()`; reject symlinks via `O_NOFOLLOW` on runtime writes; reject non-finite `NaN`/`Inf` floats before wire serialization).
   - **TN-LVDS Backlit Min-Contrast & ISO 15008 Floor:** Keep primary/secondary readable copy at `>= 22 px` (`FONT_MICRO`) with at least `>= 0.62` night / `>= 0.72` day alpha/luminance and zero `valley_dim` double-dimming.
6. **Licensing Hygiene:** Never vendor or commit proprietary/unlicensed CarPlay stacks or proprietary runtime blobs (NXP VPU / TI WL1285 firmware) into git.
7. **100% Rust Codebase, Standard Crates & Single-Path Deletion:**
   - **No Shell Scripting & No Python:** Do not write or maintain `.sh` shell scripts or `.py` Python scripts for build/pack/verify/CI, on-CMU runtime, or repo tooling. Write real, typed, compiler-checked Rust (`cargo xtask build-usb`, workspace crates, `tools/kodo-car-baker`).
   - **Use Standard Crates, Never Hand-Roll Standard Formats:** Always use well-maintained standard crates (`serde`, `serde_json`, `toml`, `tar`, `zip`, `flate2`, `zstd`, `clap`, `sha2`, `crc32fast`, etc.) instead of hand-rolling JSON, TOML, tar, ZIP, compression, or CLI parsers.
   - **Delete Complexity, Never Port Legacy Glue 1:1:** Delete superseded legacy paths, dead modules, bespoke lint ratchets, and redundant test wrappers outright in the same PR. Standard `cargo fmt`, `cargo clippy --workspace --all-features --all-targets -- -D warnings`, and `cargo test` handle linting and testing directly.
   - **Latest-Only Lockstep ABI (No Backward-Compatibility Shims):** `cprxd` and `greenlight` ship strictly in lockstep inside the same OS image. Never add `#[serde(default)]` shims, optional legacy wire fields, dual parsers, or fallback heuristics to support older `cprxd` or `greenlight` builds; keep wire contracts strict and latest-only, and delete superseded legacy paths in the same change.
   - Desktop preview/simulator tooling targets modern native platforms only: **Linux Wayland-only (zero X11 / XWayland deps or backends)**, native macOS (Cocoa), and native Windows (Win32).
   - Never duplicate Layer-1/SDK plumbing already published by `OpenMZD/mzd-kit` (`mzd-protocol`, `mzd-dmabuf-egl`, `mzd-display`) or `OpenMZD/cprxd`.
   - Keep zero `.hypot()` calls in production Rust (prevents `hypotf@GLIBC_2.35`), keep Clippy clean under `[workspace.lints.clippy]` with zero warnings, and verify every safety interlock against live Layer-1 `mzd-protocol` fields (`StateSnapshot` / `EvtVehicle` / `EvtLifecycle`), never mock-only events.
8. **Empirical Silicon & Log Discipline:**
   - UI, shader, input, and CarPlay continuity changes require real 7" TN-LVDS glass verification and deterministic regression tests covering cross-interrupts (Reverse `0 ms`, sleep, Confirm, multi-detent Commander spins, `mzd-vm` loopback).
   - **WL1285Q Built-In Wi-Fi Is 2.4 GHz-Only (`dual_mode_select=0x00`):** The Mazda Connect Gen-1 CMU PCB wires only a 2.4 GHz RF front-end to the TI WL1285Q (`dual_mode_select=0x00`), with no 5 GHz RF path even though `iw phy` still advertises Band 2 from the silicon's generic capability table. Never assume 5 GHz scanning or STA joins on internal `wlan0` / `scan0` (use 2.4 GHz channels 1..=11 on `scan0`, or an external dual-band USB adapter on `wlan1`).
   - **2-Phone Bench Smoke Matrix:** Verify CarPlay continuity, video, and reconnect changes against the 2-phone bench matrix (iOS 15 + modern iOS) across 0.0 V cold boot, 0-frame background disconnect -> reconnect, and `Home -> CarPlay` round-trip with `audio_output_ready=false`.
   - Log empirical silicon findings and dead ends in [docs/experiments.md](docs/experiments.md) with exact measurements and root causes so the team never repeats them.
9. **Event-Driven State Machines & Immutable Identity (No Heuristic Timers, P1 Blocking):**
   - **No arbitrary wall-clock debounce, freshness, or correlation timers:** Do not use wall-clock debounce windows, polling delays, ordering sleeps, or freshness/correlation timers in connection, device-identity, Bluetooth/CarPlay handoff, or switching logic when an actual protocol or lifecycle event exists. Reserve `CLOCK_MONOTONIC` timers strictly for hard upper-bound safety watchdogs (for genuinely unresponsive peers or hardware) and real hardware pacing budgets.
   - **Explicit event-driven enum state machines & monotonic epoch guards:** Model multi-step connection, pairing, and switching lifecycles as explicit Rust enums paired with monotonic session/epoch counters so stale asynchronous callbacks, delayed ACKs, and teardown notifications are guaranteed no-ops.
   - **Immutable provenance-typed identity:** Carry explicit provenance on device and session identities (such as `bt_mac` / `controller_id` bindings and verified hardware capabilities); never infer or overwrite peer identity from ambient mutable "last seen" global state.
   - **Single-owner protocol lifecycle:** Never locally destroy or mutate producer-owned IPC/daemon state (e.g. `mzd-vpu` DMABUF pool registrations, `hostapd` STA tables, or active `cprxd` sessions) behind the owning daemon; release active handles/frames or let the owner signal teardown, and log loudly once if an out-of-state frame or event is ever dropped.
   - **Single helper for multi-command wire gestures:** Route multi-step protocol sequences (such as CarPlay screen reclaim: `ChangeModes(Take Controller)` + `RequestUi` + `RequestKeyframe`) through one shared helper instead of constructing commands inline across call sites.
   - **Zero silent protocol or state drops:** Every suppressed, debounced, or rejected protocol frame or state transition must emit a bounded structured diagnostic recording the exact causal state (never a silent early return). Violations of this invariant are **P1 blocking review findings**.

## Layer-1 / Layer-2 Design Principles

Greenlight is a Layer-2 Guest running on `OpenMZD/mzd-kit` and follows its shared architecture principles (`OpenMZD/mzd-kit` `docs/NORTH_STAR.md`):

- **Consume normalized observations; own Guest policy:** `mzd-kit` absorbs Mazda hardware quirks below `/run/mzd/*` and reports normalized facts (with validity and freshness); Greenlight owns UI presentation, source arbitration, and user-facing policy.
- **Opt in / override explicitly, never by omission:** `mzd-kit` keeps baseline car safety on by default (cooperative Reverse takeover, hosted USB boot prompt, clean power-down, backlight floors). On live display surfaces (`DrmKms` and `mzd-vm` `SimShm`), Greenlight explicitly opts in via `GUEST_CAP_REVERSE_RENDER | GUEST_CAP_BOOT_UI | GUEST_CAP_EXTENDED_TELEMETRY | GUEST_CAP_BT_PAIRING_EVENTS` to draw its own 0 ms Kodo Reverse camera view, native Kodo USB popup, extended vehicle/economy/maintenance/warning telemetry, and Bluetooth pairing events, while headless runs (`--mzd-smoke`) send `caps = 0` so safe-by-default failover remains active.
- **Use plain Linux where Linux already works:** Talk to `/run/mzd/*` only for Mazda hardware interfaces; use plain Linux directly for DRM/GBM/GLES2 (`mzd-display`), ALSA, and system time.
- **Test strictly against the normalized API:** Guest tests run against `mzd-vm` and the normalized `/run/mzd/*` contract (hardware-level trace tests live in `mzd-kit`).
- **Be explicit about what's proven & document sharp edges:** Render only verified capabilities (`CapabilitySupport::Verified` / `EvtHello` masks) by default, and record car/silicon footguns in [docs/experiments.md](docs/experiments.md).

## Repo, Worktrees, Issues & Review Workflow

- **Isolated worktrees:** Keep the primary `main` checkout clean. Do feature work in a dedicated git worktree (`../greenlight-wt-<slug>`, branch `feat/...` or `fix/...`).
- **GitHub Issues (`OpenMZD/greenlight`):** Track active tracks, bench bugs, and review findings in issues; reference `#<id>` in commits and PRs.
- **Independent Review Gate & Autonomous Merge:** Every non-trivial branch gets an independent unguided read-only cold review (`0` P0/P1/P2 findings) before merging to `main`. Once reviewed and aligned with the Orchestrator, fast-forward push onto `main` and clean up the temporary worktree.

## Build, Verification & Preview Quickstart

```bash
# 1. Host Rust toolchain (macOS / Linux): format, zero-warning Clippy & full tests
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-features --all-targets -- -D warnings
cargo test --locked --workspace --all-features
cargo test --locked --manifest-path tools/kodo-car-baker/Cargo.toml

# 2. Live mzd-vm + real cprxd --sim 3-process loopback integration suite (fail-closed)
MZD_REQUIRE_REAL_3PROC_TEST=1 \
  MZD_VM_BIN=../mzd-kit/target/debug/mzd-vm \
  CPRXD_SIM_BIN=../cprxd/target/debug/cprxd \
  cargo test --locked -p greenlight-daemon --test mzd_v1_loopback

# 3. Pinned Bookworm ARMv7 hard-float Clippy, release ELF & mzd-check 4/4 verification (Docker SSOT)
cargo xtask build-usb --elf-only

# 4. Full unified Live-USB + Two-Stage bundle (fast local zstd -3; --ci --repro uses strict zstd -19)
cargo xtask build-usb --zip
```

- **ARMv7 binary contract:** Release `greenlightd` must stay `ELF32 ARMv7-A` (`VFPv3-D16`), `max_glibc <= 2.34`, `0 libatomic`, `0 __atomic_*_8`, `0 X11`, `<= 6.0 MiB` soft ceiling (`MAX_BINARY_BYTES`), and pass `mzd-check manifest` / `mzd-check elf --max-glibc 2.34` / `mzd-check glsl` / `mzd-check package`.
- **Sharing visual previews / reports:** Write previews/reports under `~/.local/share/mini-preview/<slug>/` and share via the preview HTTP URL rather than raw `file://` links when reviewing remotely.
