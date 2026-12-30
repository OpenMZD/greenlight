# Security & Safety Policy

## Experimental Automotive Software

Greenlight OS is experimental, community-developed software that runs on
automotive infotainment hardware. Bugs in infotainment or vehicle-bus software
can create safety hazards or distract the driver. Use strictly on bench
hardware or at your own risk in accordance with all applicable laws.

## Layer-2 Guest Security & Safety Boundary

Greenlight OS is a pure **Layer-2 infotainment Guest** running atop
[`aeharding/mzd-kit`](https://github.com/aeharding/mzd-kit) Two-Stage
(`mzd-boot` on eMMC `p3`/`p4`, with Live-USB Try support and byte-exact factory
restore). All hardware-level Zero-Brick locks (permanent SPI-NOR `mtd0..mtd8`,
eFuse `ocotp`, stock NAND/rootfs protection, kernel read-only locks on
`mmcblk0p1`/`p2`/`p3`/MBR, and power-cut-safe `MZD_RECOVERY/` factory restore)
are owned and enforced by Layer 1 in
[`aeharding/mzd-kit`](https://github.com/aeharding/mzd-kit) (see
[`mzd-kit/docs/FACTORY_RECOVERY.md`](https://github.com/aeharding/mzd-kit/blob/main/docs/FACTORY_RECOVERY.md)
and
[`mzd-kit/docs/MZD_BOOT_GUIDE.md`](https://github.com/aeharding/mzd-kit/blob/main/docs/MZD_BOOT_GUIDE.md)).

All changes inside `aeharding/greenlight` are held to the following Layer-2
Guest invariants (enforced automatically via
`./scripts/check-safety-invariants.sh --strict` 10/10 and CI):

1. **Strict Layer-2 Isolation:** Zero direct access to internal Mazda hardware,
   flash, or vehicle-bus paths (`/dev/spidev*`, `/sys/class/gpio*`,
   `/dev/ttymxc*`, `/dev/mem`, `/dev/mtd[0-9]`, `mmcblk0boot1`, or hardcoded
   `/dev/dri/card0`). Guests communicate strictly with Layer 1 over `/run/mzd/*`
   (`mzd-protocol`), with the optional CarPlay sidecar over `/run/cprxd/*`
   (`aeharding/cprxd`), and via standard Linux DRM/KMS (`mzd-display`) and ALSA.
2. **FMVSS 111 Unconditional Rearview Preemption (`0 ms`):** Hardware Reverse
   camera state from `/run/mzd/state.shm` (`MzdFlags::REVERSE`) unconditionally
   overrides every Kodo UI, CarPlay projection, modal, sleep, and backlight
   dimming state (backed by `mzdd`'s crash-only Layer-1 DRM Reverse failover).
3. **Bounded Embedded Inputs & Fail-Closed Interlocks:** IPC sockets,
   `$MZD_GUEST_DIR` storage, removable USB/map mounts, parked-only Companion
   Wi-Fi setup (`http://192.168.100.1`, port `80`), parked ADB-style Live SSH
   key/CA approval (`ConfirmKind::ApproveSshKey`), and Ed25519-signed OTA
   staging must enforce explicit size bounds, symlink/traversal rejection
   (`O_NOFOLLOW` + `st_dev`), and fail-closed verification (zero silent error
   swallowing, zero cold-boot `Instant::now()` subtraction panics, zero unreaped
   child processes).
4. **Clean-Room Licensing & Public Privacy:** GNU `GPL-3.0-or-later`; zero
   proprietary firmware blobs, unlicensed CarPlay binaries, private LAN
   IPs/hostnames, or local developer paths in-tree.

## Reporting a Vulnerability or Safety Defect

If you discover a security vulnerability, Layer-2 isolation bypass, or
safety-critical defect:

- **Do not** open a public issue with an active exploit against vehicle systems.
- Report privately via **GitHub Security Advisories** ("Security" -> "Report a
  vulnerability" on `aeharding/greenlight`, or on `aeharding/mzd-kit` /
  `aeharding/cprxd` if the defect lives in Layer 1 or the CarPlay sidecar).
- Include affected file/commit, reproduction steps (or deterministic `mzd-vm` /
  unit test case), and safety impact.
