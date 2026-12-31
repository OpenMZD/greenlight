# Quickstart & Boot Options

Greenlight OS runs as a **Layer-2 infotainment Guest** packaged onto **[`OpenMZD/mzd-kit`](https://github.com/OpenMZD/mzd-kit)** for 2014+ Mazda Connect Gen-1 CMUs (`74.00.324A+` zero-serial `jci-autoupdate` or pre-`59.00.502` `tweaks.sh`). There is **no** 4-partition SD OS install: your center-console SD slot stays free for optional offline `.glmap` maps or USB/SD music.

> **Flashing, Bootstrapping & Recovery Guides:** Live-USB bootstrap hooks, Two-Stage `mzd-boot` (`p3`/`p4`) installation, and power-cut-safe factory recovery live in **[`OpenMZD/mzd-kit`](https://github.com/OpenMZD/mzd-kit)** (see [`mzd-kit/docs/MZD_BOOT_GUIDE.md`](https://github.com/OpenMZD/mzd-kit/blob/main/docs/MZD_BOOT_GUIDE.md) and [`mzd-kit/docs/FACTORY_RECOVERY.md`](https://github.com/OpenMZD/mzd-kit/blob/main/docs/FACTORY_RECOVERY.md)). To build and pack this Guest from source, see [`docs/developing.md`](developing.md).

---

## Mode A: Live USB ("Live CD", Zero Internal Flash Writes)

Best for trying Greenlight OS risk-free. Pull the USB drive at any time to boot 100% factory Mazda Connect.

1. **Build or download a unified Live-USB + Two-Stage bundle:**
   Run `cargo xtask build-usb` (see [`docs/developing.md`](developing.md)) or download a verified `greenlight-<ver>-usb.zip` release archive built from this repo's [`mzd-guest.toml`](../mzd-guest.toml) and [`mzd-kit.lock`](../mzd-kit.lock), then extract it directly to the root of a 1-partition FAT32 USB drive. (Install `mzd-kit`'s reversible one-time USB bootstrap hook on Stock Mazda Connect if not already installed. For installed Two-Stage cars, download `greenlight-<ver>.mzd` to your phone to update over Wi-Fi via `Settings -> System -> Wi-Fi & Updates`.)
2. **Plug in & drive:**
   Insert the Live USB with ignition **ACC ON**. Guest UI preferences (`$MZD_GUEST_DIR`), Bluetooth/CarPlay vaults, and the Mesa `24.0.9` shader cache persist automatically via `mzd-persist` in coalesced atomic bursts under `<USB>/greenlight-data/`.
3. **Instant Return to Stock:**
   Unplug the USB drive (or use `Settings -> System -> Return to Mazda Connect`) to boot 100% factory Mazda Connect on the next power cycle.

---

## Mode B: Two-Stage `mzd-boot` (`p3`/`p4` Direct Internal Boot + Fast USB Override)

Powered by **[`OpenMZD/mzd-kit`](https://github.com/OpenMZD/mzd-kit)** Two-Stage `mzd-boot`:

- **Direct Internal Boot on eMMC `p3`/`p4`:** `/dev/ffx00` holds only the tiny `~82 KiB` `mzd-stage1.bin` loader; `mmcblk0p3` (`16 MiB`) holds the standalone Stage 2 recovery & boot menu (`stage2-overlay.cpio.gz`); and Greenlight OS (`zImage` + unified zero-gap multi-frame `guest-initramfs-hw11-fastboot.cpio.zst`) plus journaling persistence live on `~700+ MiB` `mmcblk0p4`.
- **Zero-Brick Kernel Protection:** Stock Mazda Connect kernel sectors in `/dev/ffx00`, factory SPI-NOR bootloader (`mtd0..mtd8`), eFuses (`ocotp`), and `mmcblk0p1`/`p2`/`p3`/MBR stay kernel-locked read-only during daily driving.
- **Fast USB Live-CD Dev Override:** Plug a FAT32 Live-USB drive into an installed `mzd-boot` unit while parked to either **Try** a dev build with zero internal flash writes or **Install** an atomic single-slot update (`~10-25 s`, zero Mazda `p1` writes).

---

## Boot Options & Factory Recovery

You are **never** trapped in Greenlight: every recovery path works without a laptop or serial cable (full power-cut matrix in [`mzd-kit/docs/FACTORY_RECOVERY.md`](https://github.com/OpenMZD/mzd-kit/blob/main/docs/FACTORY_RECOVERY.md)):

| Action | Where | What Happens |
|---|---|---|
| **Boot Options (`mzd-boot`)** | `Settings -> System -> Boot Options...` *(installed mode)* | Available while **stationary** (`0 km/h`, Reverse off, ACC ON). Emits `HalCommand::EnterBootMenu` (`0x0169`) and hands off straight into standalone `mzd-boot`'s interactive menu, offering **Boot Mazda Connect** (one-shot or permanent default via the Favorites button), **Restore Factory** (`0` bytes different from bone-stock, with `MZD_RECOVERY/` checkpoint safety and Renesas VIP watchdog feeding), and **USB Boot**. |
| **Hardware Escape Hatch** | Hold **`Back`** while powering on *(or **`Back + Nav + Mute`** for 10 s to reset, then hold `Back`)* | Opens standalone Stage 2 `mzd-boot` even if an installed guest fails to start (and 3 consecutive boot failures within 30 s automatically drop into Stage 2 Recovery with a 12 s fallback to **Mazda Connect**). |
| **Return to Mazda Connect** | `Settings -> System -> Return to Mazda Connect` *(Live-USB Try mode)* | Confirms `"Mazda Connect?"` and restarts cleanly back into unmodified Stock Mazda Connect (`HalCommand::RebootStock`). |
| **Uninstall Live USB Hook** | See [`mzd-kit/docs/MZD_BOOT_GUIDE.md`](https://github.com/OpenMZD/mzd-kit/blob/main/docs/MZD_BOOT_GUIDE.md) | Drop `mzd-kit`'s uninstall trigger file on a FAT32 USB root and plug into Stock Mazda Connect (ACC ON) for ~10 seconds to restore factory `/jci/scripts/stage_1.sh`. |

---

## Quick FAQ

| Question | Answer |
|---|---|
| **I shifted into Reverse right after starting the car.** | FMVSS 111 always wins (`0 ms`). `mzd-kit` defers Live-USB boot cleanly while reversing and enforces crash-proof Layer-1 DRM Reverse failover even if the Guest is still starting. |
| **`Boot Options...` says `Park Required` (or `Restore Factory` inside `mzd-boot` says `Low Battery`).** | Entering `Boot Options...` requires stationary (`0 km/h`, Reverse off, ACC ON) via Renesas VIP telemetry. Flash-writing options inside standalone `mzd-boot` additionally require healthy battery power (`>= 11.0 V`, engine running recommended; booting Stock Mazda Connect stays unlocked). |
| **What happens to my factory Mazda Nav SD card?** | Store it in the glovebox while running Greenlight, or swap it back in anytime you use Stock Mazda Connect. |
| **Do I need an SD card in `mzd-boot` mode?** | No. OS payloads, settings, Bluetooth/CarPlay pairings, and shader caches live on eMMC `p4` (`mzd-persist` / journaling `ext4`). The SD slot is optional for offline `.glmap` maps or media. |
| **How do I pair a phone or configure Home Wi-Fi?** | Pair phones in `Settings -> Phone` (or Down-Bump on Home Stop 0 -> `Pair Phone`). Configure Home Wi-Fi & updates via QR code in `Settings -> System -> Wi-Fi & Updates` while parked. |
