#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# In-container ARMv7 Cortex-A9 cross-build, mzd-check 4/4, unified multi-frame initramfs
# (with legacy rootfs.tar fallback for mzd-kit <= 0.4.5), mzd-pack Live-USB, and
# double-build reproducibility runner (invoked by scripts/build-live-usb.sh).

set -euo pipefail

export TZ=UTC
export LC_ALL=C

normalize_source_date_epoch() {
  local raw="${1:-}"
  if [[ ! "$raw" =~ ^[0-9]+$ ]]; then
    printf '315532800\n'
    return 0
  fi
  raw="${raw#"${raw%%[!0]*}"}"
  raw="${raw:-0}"
  if (( ${#raw} > 10 )); then
    printf '4354819198\n'
    return 0
  fi
  if (( raw < 315532800 )); then
    raw=315532800
  elif (( raw > 4354819198 )); then
    raw=4354819198
  fi
  printf '%s\n' "$raw"
}

SOURCE_DATE_EPOCH="$(normalize_source_date_epoch "${SOURCE_DATE_EPOCH:-}")"
export SOURCE_DATE_EPOCH
export CARGO_INCREMENTAL=0
export PYTHONDONTWRITEBYTECODE=1
export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_LINKER=arm-linux-gnueabihf-gcc

CARGO_HOME_EFF="${CARGO_HOME:-/usr/local/cargo}"
RUSTUP_HOME_EFF="${RUSTUP_HOME:-/usr/local/rustup}"

# Fail-closed compression policy: strict single-threaded zstd -19 -T1 whenever CI,
# reproducibility mode, or GitHub Actions is active; optional fast zstd -3 -T0 locally.
FAST_ZSTD_EFF="${FAST_ZSTD:-0}"
if [ "${CI_MODE:-0}" = "1" ] || [ "${REPRO_MODE:-0}" = "1" ] || [ "${GITHUB_ACTIONS:-}" = "true" ]; then
  FAST_ZSTD_EFF=0
fi
export GREENLIGHT_FAST_ZSTD="${FAST_ZSTD_EFF}"

prepare_staged_guest_manifest() {
  local src_dir="$1"
  local stage_dir="$2"
  rm -rf "$stage_dir"

  if [ -z "${RELEASE_VERSION:-}" ] || [[ "$RELEASE_VERSION" == *-local ]]; then
    printf '%s\n' "${src_dir}/mzd-guest.toml"
    return 0
  fi

  local stamped_ver="${RELEASE_VERSION#v}"
  mkdir -p "$stage_dir"
  if [ -d "${src_dir}/assets" ]; then
    cp -a "${src_dir}/assets" "${stage_dir}/assets"
  fi
  cp "${src_dir}/Cargo.toml" "${src_dir}/Cargo.lock" "${stage_dir}/"

  python3 -B - "${src_dir}/mzd-guest.toml" "${stage_dir}/mzd-guest.toml" "$stamped_ver" <<'PY' || return 1
import re, sys
src_path, dst_path, ver = sys.argv[1], sys.argv[2], sys.argv[3]
if not (1 <= len(ver) <= 24) or not re.fullmatch(r"[0-9A-Za-z._+-]+", ver):
    sys.exit(
        f"ERROR: invalid stamped guest version '{ver}' "
        "(must be 1..=24 chars matching [0-9A-Za-z._+-])"
    )
with open(src_path, "r", encoding="utf-8") as fh:
    lines = fh.readlines()
in_guest = False
replaced = 0
out = []
for line in lines:
    stripped = line.strip()
    if stripped.startswith("[") and stripped.endswith("]"):
        in_guest = (stripped == "[guest]")
    elif in_guest and re.match(r'^version\s*=\s*"[^"]*"\s*$', stripped):
        out.append(f'version = "{ver}"\n')
        replaced += 1
        continue
    out.append(line)
if replaced != 1:
    sys.exit(f"ERROR: expected exactly 1 [guest] version field in {src_path}, replaced {replaced}")
with open(dst_path, "w", encoding="utf-8") as fh:
    fh.writelines(out)
PY

  printf '%s\n' "${stage_dir}/mzd-guest.toml"
}

check_elf_abi_and_gates() {
  local src_dir="$1"
  local guest_toml="$2"
  local lock_path="$3"
  local bin_path="$4"

  echo "=== Enforcing ARMv7 ELF ABI + mzd-check 4/4 Gates ==="
  local readelf_h
  readelf_h="$(arm-linux-gnueabihf-readelf -h "$bin_path")"
  grep -Eq 'Machine:[[:space:]]+ARM$' <<< "$readelf_h"

  # Ban hypotf@GLIBC_2.35 and 64-bit libatomic imports explicitly
  local nm_undef
  nm_undef="$(arm-linux-gnueabihf-nm -D -u "$bin_path")"
  if grep -Eq 'hypotf|__atomic_.*_8' <<< "$nm_undef"; then
    echo "ERROR: forbidden hypotf or 64-bit libatomic symbol imported in ${bin_path}!" >&2
    grep -E 'hypotf|__atomic_.*_8' <<< "$nm_undef" >&2
    exit 1
  fi

  mzd-check elf "$bin_path" --max-glibc 2.34
  mzd-check glsl \
    "${src_dir}/crates/greenlight-kodo/src/renderer/shaders.rs" \
    "${src_dir}/crates/greenlight-kodo/src/renderer/vehicle_3d/shaders.rs"
  mzd-check manifest "$guest_toml"

  local pkg_out
  pkg_out="$(mzd-check package "$guest_toml" --lock "$lock_path" --binary "$bin_path" --max-glibc 2.34 2>&1)" || {
    printf '%s\n' "$pkg_out" >&2
    exit 1
  }
  printf '%s\n' "$pkg_out"
  if grep -Fq 'MZD_COMPAT_WARN' <<< "$pkg_out"; then
    echo "ERROR: unexpected MZD_COMPAT_WARN from mzd-check package" >&2
    exit 1
  fi

  local bin_bytes bin_mib
  bin_bytes="$(wc -c < "$bin_path" | tr -d '[:space:]')"
  bin_mib="$(awk -v b="$bin_bytes" 'BEGIN { printf "%.2f", b / 1048576.0 }')"
  echo "Verified greenlightd-armhf: ${bin_bytes} bytes (${bin_mib} MiB, soft cap ${MAX_BINARY_BYTES} bytes)"
  if [ "$bin_bytes" -le 0 ] || [ "$bin_bytes" -gt "$MAX_BINARY_BYTES" ]; then
    echo "ERROR: greenlightd-armhf (${bin_bytes} B) empty or exceeds ${MAX_BINARY_BYTES} B cap" >&2
    exit 1
  fi
}

# --- Mode 1: --elf-only (used by ci.yml armv7-release job) ---
if [ "$ELF_ONLY" = "1" ]; then
  cd /src
  export CARGO_TARGET_DIR="/cache/target"
  export RUSTFLAGS="-C target-cpu=cortex-a9 -C debuginfo=0 --remap-path-prefix=/src=/greenlight --remap-path-prefix=${CARGO_TARGET_DIR}=/target --remap-path-prefix=${CARGO_HOME_EFF}=/cargo --remap-path-prefix=${RUSTUP_HOME_EFF}=/rustup --remap-path-prefix=/usr/local/cargo=/cargo --remap-path-prefix=/usr/local/rustup=/rustup"

  echo "=== ARMv7 Workspace Clippy (--all-features --all-targets -D warnings) ==="
  cargo clippy --locked --target armv7-unknown-linux-gnueabihf --workspace --all-features --all-targets -- -D warnings

  echo "=== ARMv7 Release Build (cortex-a9) ==="
  if [ -n "${RELEASE_VERSION:-}" ]; then
    export GREENLIGHT_RELEASE_VERSION="${RELEASE_VERSION#v}"
  fi
  cargo build --locked --release --target armv7-unknown-linux-gnueabihf -p greenlight-daemon --bin greenlightd

  cp "${CARGO_TARGET_DIR}/armv7-unknown-linux-gnueabihf/release/greenlightd" /out/greenlightd-armhf
  chmod 0755 /out/greenlightd-armhf

  ELF_GUEST_TOML="$(prepare_staged_guest_manifest /src /tmp/elf-guest-stage)"
  check_elf_abi_and_gates /src "$ELF_GUEST_TOML" /src/mzd-kit.lock /out/greenlightd-armhf
  rm -rf /tmp/elf-guest-stage

  (
    cd /out
    LC_ALL=C sha256sum greenlightd-armhf > greenlight-SHA256SUMS.txt
    sha256sum -c greenlight-SHA256SUMS.txt
  )
  chmod 0644 /out/greenlight-SHA256SUMS.txt
  chown "${HOST_UID}:${HOST_GID}" /out/greenlightd-armhf /out/greenlight-SHA256SUMS.txt 2>/dev/null || true
  exit 0
fi

# --- Mode 2: Full Live-USB (warm local, --local-*, or --ci [--repro]) ---
EFF_BASE_PATH="/bundle-cache/${BASE_BUNDLE}"
EFF_CPRXD_PATH="/bundle-cache/${CPRXD_BUNDLE}"
EFF_LOCK_PATH="/src/mzd-kit.lock"

# Local cprxd override: package verified ARMv7 binary + etc/mzd/services.d/cprxd.sh inside Linux Docker
if [ -d /local-cprxd ]; then
  echo "=== Packaging local cprxd ARMv7 layer inside pinned Linux container ==="
  mkdir -p /tmp/local-cprxd-out
  CPRXD_SVC_SH=""
  if [ -d /local-mzd-kit ]; then
    CPRXD_SVC_SH="/local-mzd-kit/bsp/mazda-gen1/layers/cprxd/etc/mzd/services.d/cprxd.sh"
    if [ ! -f "$CPRXD_SVC_SH" ]; then
      echo "ERROR: expected service hook missing at ${CPRXD_SVC_SH}" >&2
      exit 1
    fi
  else
    CPRXD_SVC_SH="/tmp/local-cprxd-out/cprxd.sh"
    python3 -B /src/scripts/lib/cpio_rootfs.py extract-cprxd-svc \
      "/bundle-cache/${CPRXD_BUNDLE}" "$CPRXD_SVC_SH"
  fi
  sh -n "$CPRXD_SVC_SH"

  EFF_CPRXD_PATH="/tmp/local-cprxd-out/cprxd-layer-local.tar.zst"
  /local-cprxd/scripts/package-layer.sh \
    --bin /local-stage/cprxd-armhf \
    --out "$EFF_CPRXD_PATH" \
    --extra "etc/mzd/services.d/cprxd.sh:0755=${CPRXD_SVC_SH}"
fi

# Local mzd-kit override: build matched mzdd + mzdctl & byte-preserving CPIO patch into ephemeral base
if [ -d /local-mzd-kit ]; then
  echo "=== Applying local mzd-kit override from /local-mzd-kit ==="
  mkdir -p /tmp/local-mzd-kit-out
  if [ "$LOCAL_MZDD_PREBUILT" = "1" ]; then
    cp /local-stage/mzdd /tmp/local-mzd-kit-out/mzdd
    cp /local-stage/mzdctl /tmp/local-mzd-kit-out/mzdctl
  else
    (
      cd /local-mzd-kit
      export CARGO_TARGET_DIR="/cache-mzd-kit/target"
      export RUSTFLAGS="-C target-cpu=cortex-a9 -C debuginfo=0 --remap-path-prefix=/local-mzd-kit=/mzd-kit --remap-path-prefix=${CARGO_TARGET_DIR}=/target --remap-path-prefix=${CARGO_HOME_EFF}=/cargo --remap-path-prefix=${RUSTUP_HOME_EFF}=/rustup"
      cargo build --locked --release --target armv7-unknown-linux-gnueabihf -p mzdd --bin mzdd -p mzdctl --bin mzdctl
      cp "${CARGO_TARGET_DIR}/armv7-unknown-linux-gnueabihf/release/mzdd" /tmp/local-mzd-kit-out/mzdd
      cp "${CARGO_TARGET_DIR}/armv7-unknown-linux-gnueabihf/release/mzdctl" /tmp/local-mzd-kit-out/mzdctl
    )
  fi
  chmod 0755 /tmp/local-mzd-kit-out/mzdd /tmp/local-mzd-kit-out/mzdctl

  # Anti-skew & ABI gates on BOTH matched Layer-1 binaries
  mzd-check elf --layer1 /tmp/local-mzd-kit-out/mzdd --max-glibc 2.34
  mzd-check elf /tmp/local-mzd-kit-out/mzdctl --max-glibc 2.34

  LOCAL_DRIVE_DIAG="/local-mzd-kit/bsp/mazda-gen1/init/drive-diag.sh"
  if [ ! -f "$LOCAL_DRIVE_DIAG" ]; then
    echo "ERROR: expected drive-diag.sh missing at ${LOCAL_DRIVE_DIAG}" >&2
    exit 1
  fi
  sh -n "$LOCAL_DRIVE_DIAG"

  EFF_BASE_PATH="/tmp/local-mzd-kit-out/${BASE_BUNDLE}"
  if [ -x /local-mzd-kit/scripts/patch-base-overlay.sh ]; then
    mkdir -p /tmp/local-mzd-kit-out/bins
    cp /tmp/local-mzd-kit-out/mzdd /tmp/local-mzd-kit-out/bins/mzdd
    cp /tmp/local-mzd-kit-out/mzdctl /tmp/local-mzd-kit-out/bins/mzdctl
    /local-mzd-kit/scripts/patch-base-overlay.sh \
      --in-container \
      --base "/bundle-cache/${BASE_BUNDLE}" \
      --bins-dir /tmp/local-mzd-kit-out/bins \
      --init-dir /local-mzd-kit/bsp/mazda-gen1/init \
      --out "$EFF_BASE_PATH"
  else
    python3 -B /src/scripts/lib/cpio_rootfs.py patch-base \
      "/bundle-cache/${BASE_BUNDLE}" \
      "$EFF_BASE_PATH" \
      /tmp/local-mzd-kit-out/mzdd \
      /tmp/local-mzd-kit-out/mzdctl \
      "$LOCAL_DRIVE_DIAG"
  fi
fi

# Generate ephemeral in-container lockfile if either local override is active (never mutates /src/mzd-kit.lock)
if [ -d /local-mzd-kit ] || [ -d /local-cprxd ]; then
  EFF_BASE_SHA="$(sha256sum "$EFF_BASE_PATH" | awk '{print $1}')"
  EFF_CPRXD_SHA="$(sha256sum "$EFF_CPRXD_PATH" | awk '{print $1}')"
  EFF_CPRXD_BN="$(basename "$EFF_CPRXD_PATH")"
  EFF_LOCK_PATH="/tmp/local-mzd-kit.lock"
  cat > "$EFF_LOCK_PATH" <<LOCKEOF
schema = 1
kit_version = "${KIT_VERSION}"
profile = "${LOCK_PROFILE}"
base_bundle = "${BASE_BUNDLE}"
base_sha256 = "${EFF_BASE_SHA}"

[[layers]]
id = "cprxd"
bundle = "${EFF_CPRXD_BN}"
sha256 = "${EFF_CPRXD_SHA}"
LOCKEOF
fi

run_pack_pass() {
  local label="$1"
  local src_dir="$2"
  local tgt_dir="$3"
  local dist_dir="$4"
  local offline_flag="$5"
  local run_checks="$6"

  echo "================================================================="
  echo "=== Build Pass: ${label} (src=${src_dir}, SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH}) ==="
  echo "================================================================="
  rm -rf "$dist_dir"
  mkdir -p "$dist_dir" "$tgt_dir"

  (
    cd "$src_dir"
    export CARGO_TARGET_DIR="$tgt_dir"
    export RUSTFLAGS="-C target-cpu=cortex-a9 -C debuginfo=0 --remap-path-prefix=${src_dir}=/greenlight --remap-path-prefix=${tgt_dir}=/target --remap-path-prefix=${CARGO_HOME_EFF}=/cargo --remap-path-prefix=${RUSTUP_HOME_EFF}=/rustup --remap-path-prefix=/usr/local/cargo=/cargo --remap-path-prefix=/usr/local/rustup=/rustup"

    if [ -n "${RELEASE_VERSION:-}" ]; then
      export GREENLIGHT_RELEASE_VERSION="${RELEASE_VERSION#v}"
    fi
    local cargo_args=(build --locked --release --target armv7-unknown-linux-gnueabihf -p greenlight-daemon --bin greenlightd)
    if [ "$offline_flag" = "1" ]; then
      cargo_args+=(--offline)
    fi
    cargo "${cargo_args[@]}"

    cp "${tgt_dir}/armv7-unknown-linux-gnueabihf/release/greenlightd" "${dist_dir}/greenlightd-armhf"
    chmod 0755 "${dist_dir}/greenlightd-armhf"

    local eff_guest_toml
    eff_guest_toml="$(prepare_staged_guest_manifest "$src_dir" "${dist_dir}/guest-stage")"

    if [ "$run_checks" = "1" ]; then
      check_elf_abi_and_gates "$src_dir" "$eff_guest_toml" "$EFF_LOCK_PATH" "${dist_dir}/greenlightd-armhf"
    fi

    local bundle_mode="legacy"
    local base_probe
    base_probe="$(python3 -B /src/scripts/lib/cpio_rootfs.py probe-base "$EFF_BASE_PATH")"
    echo "=== Base Bundle Capability Probe: ${base_probe} ==="

    local pack_out=""
    if grep -Fq 'unified_capable=1' <<< "$base_probe"; then
      # Single-pass unified Two-Stage pack (zero-gap multi-frame .cpio.zst, no rootfs.tar).
      # Falls back to legacy 2-pass rootfs.tar only if the installed mzd-pack predates unified support.
      if pack_out="$(mzd-pack pack \
        --format live-usb \
        --guest "$eff_guest_toml" \
        --lock "$EFF_LOCK_PATH" \
        --base "$EFF_BASE_PATH" \
        --layer "cprxd=${EFF_CPRXD_PATH}" \
        --binary "${dist_dir}/greenlightd-armhf" \
        --out "${dist_dir}/live-usb" 2>&1)"; then
        bundle_mode="unified"
      elif grep -Fq 'Two-Stage bundle requires --rootfs-dir or --rootfs-tar' <<< "$pack_out"; then
        echo "=== Installed mzd-pack requires legacy rootfs.tar; falling back to 2-pass rootfs.tar ==="
        rm -rf "${dist_dir}/live-usb"
      else
        printf '%s\n' "$pack_out" >&2
        exit 1
      fi
    fi

    if [ "$bundle_mode" = "legacy" ]; then
      # Pass A: stage merged guest-initramfs so rootfs.tar contains exact base+cprxd+guest files
      local stage_ir="${dist_dir}/stage-ir"
      local staged_rootfs_tar="${dist_dir}/staged-rootfs.tar"
      rm -rf "$stage_ir" "$staged_rootfs_tar"
      local stage_extra=()
      local pack_help=""
      pack_help="$(mzd-pack --help 2>&1 || true)"
      if grep -Fq -- '--live-only-no-rootfs' <<< "$pack_help"; then
        stage_extra+=(--live-only-no-rootfs)
      fi
      local stage_out
      stage_out="$(mzd-pack pack \
        --format live-usb \
        --guest "$eff_guest_toml" \
        --lock "$EFF_LOCK_PATH" \
        --base "$EFF_BASE_PATH" \
        --layer "cprxd=${EFF_CPRXD_PATH}" \
        --binary "${dist_dir}/greenlightd-armhf" \
        ${stage_extra[@]+"${stage_extra[@]}"} \
        --out "$stage_ir" 2>&1)" || {
        printf '%s\n' "$stage_out" >&2
        exit 1
      }

      # Build deterministic hardlink-preserving rootfs.tar directly from merged CPIO streams
      python3 -B /src/scripts/lib/cpio_rootfs.py build-rootfs-tar \
        "$EFF_BASE_PATH" \
        "${stage_ir}/guest-initramfs-hw11-fastboot.cpio.zst" \
        "$staged_rootfs_tar"
      rm -rf "$stage_ir"

      # Pass B: canonical mzd-pack with --rootfs-tar (embeds [sha256].rootfs_tar + SHA256SUMS + preserves DRI hardlinks)
      pack_out="$(mzd-pack pack \
        --format live-usb \
        --guest "$eff_guest_toml" \
        --lock "$EFF_LOCK_PATH" \
        --base "$EFF_BASE_PATH" \
        --layer "cprxd=${EFF_CPRXD_PATH}" \
        --binary "${dist_dir}/greenlightd-armhf" \
        --rootfs-tar "$staged_rootfs_tar" \
        --out "${dist_dir}/live-usb" 2>&1)" || {
        printf '%s\n' "$pack_out" >&2
        exit 1
      }
      rm -rf "$staged_rootfs_tar"
    fi
    rm -rf "${dist_dir}/guest-stage"
    printf '%s\n' "$pack_out"
    if grep -Fq 'MZD_COMPAT_WARN' <<< "$pack_out"; then
      echo "ERROR: unexpected MZD_COMPAT_WARN from mzd-pack pack" >&2
      exit 1
    fi

    if [ "$run_checks" = "1" ] && [ -n "${RELEASE_VERSION:-}" ] && [[ "$RELEASE_VERSION" != *-local ]]; then
      local expected_ver="${RELEASE_VERSION#v}"
      if ! grep -Fq "version = \"${expected_ver}\"" "${dist_dir}/live-usb/cmu-boot.toml"; then
        echo "ERROR: cmu-boot.toml missing stamped version = \"${expected_ver}\"" >&2
        exit 1
      fi
    fi

    if [ "${DIAG_MODE:-0}" = "1" ]; then
      : > "${dist_dir}/live-usb/MZD_DRIVE_DIAG"
      chmod 0644 "${dist_dir}/live-usb/MZD_DRIVE_DIAG"
    fi

    mzd-pack verify --dir "${dist_dir}/live-usb"

    if [ "$run_checks" = "1" ]; then
      (cd "${dist_dir}/live-usb" && sha256sum -c SHA256SUMS)
      local req_files=(
        cmu-boot.toml
        zImage
        mzd-stage1.bin
        stage2-overlay.cpio.gz
        slot-initramfs-hw11.cpio.lz4
        guest-initramfs-hw11-fastboot.cpio.zst
        SHA256SUMS
      )
      if [ "$bundle_mode" = "legacy" ]; then
        req_files+=(rootfs.tar)
      else
        local stray_rf
        for stray_rf in "${dist_dir}/live-usb/rootfs.tar" "${dist_dir}/live-usb/boot/rootfs.tar"; do
          if [ -e "$stray_rf" ] || [ -L "$stray_rf" ]; then
            echo "ERROR: unified Live-USB bundle must not contain legacy ${stray_rf#"${dist_dir}/live-usb/"}" >&2
            exit 1
          fi
        done
      fi
      for req in "${req_files[@]}"; do
        [ -s "${dist_dir}/live-usb/${req}" ] || {
          echo "ERROR: missing required Live-USB/Two-Stage payload: ${req}" >&2
          exit 1
        }
      done
      local verify_extra=(--expect-mode "$bundle_mode")
      if [ "${DIAG_MODE:-0}" = "1" ]; then
        verify_extra+=(--expect-diag)
      fi
      python3 -B /src/scripts/lib/verify_bundle.py \
        "$EFF_BASE_PATH" \
        "$EFF_CPRXD_PATH" \
        "${dist_dir}/greenlightd-armhf" \
        "${dist_dir}/live-usb" \
        "${dist_dir}/embedded-sha256.json" \
        "${verify_extra[@]}"
    fi

    # Deterministic USTAR archive; fast multi-threaded zstd -3 -T0 for local dev or
    # strict single-threaded zstd -19 -T1 for CI/repro/release builds.
    local zstd_archive_args=(-19 -T1)
    if [ "${FAST_ZSTD_EFF}" = "1" ]; then
      zstd_archive_args=(-3 -T0)
      echo "=== Compressing Live-USB archive (fast local dev mode: zstd -3 -T0) ==="
    else
      echo "=== Compressing Live-USB archive (strict reproducible mode: zstd -19 -T1) ==="
    fi
    (
      cd "${dist_dir}/live-usb"
      LC_ALL=C ls -A1 | LC_ALL=C sort \
        | tar --format=ustar --sort=name --mtime="@${SOURCE_DATE_EPOCH}" --owner=0 --group=0 --numeric-owner -T - -cf - \
        | zstd "${zstd_archive_args[@]}" --no-progress -o "${dist_dir}/greenlight-${RELEASE_VERSION}-live-usb.tar.zst"
    )
    chmod 0644 "${dist_dir}/greenlight-${RELEASE_VERSION}-live-usb.tar.zst"

    # Round-trip unpack check on .tar.zst (and optional .zip)
    if [ "$run_checks" = "1" ]; then
      rm -rf /tmp/rt-tar
      mkdir -p /tmp/rt-tar
      zstd -dc "${dist_dir}/greenlight-${RELEASE_VERSION}-live-usb.tar.zst" | tar -xf - -C /tmp/rt-tar
      (cd /tmp/rt-tar && sha256sum -c SHA256SUMS >/dev/null)
      if [ "${DIAG_MODE:-0}" = "1" ]; then
        if [ ! -f /tmp/rt-tar/MZD_DRIVE_DIAG ] || [ -L /tmp/rt-tar/MZD_DRIVE_DIAG ] || [ -s /tmp/rt-tar/MZD_DRIVE_DIAG ]; then
          echo "ERROR: round-trip .tar.zst missing empty regular file MZD_DRIVE_DIAG" >&2
          exit 1
        fi
      else
        if [ -e /tmp/rt-tar/MZD_DRIVE_DIAG ] || [ -L /tmp/rt-tar/MZD_DRIVE_DIAG ]; then
          echo "ERROR: unexpected MZD_DRIVE_DIAG in non-diag .tar.zst" >&2
          exit 1
        fi
      fi
      rm -rf /tmp/rt-tar
      echo "[PASS] Round-trip greenlight-${RELEASE_VERSION}-live-usb.tar.zst SHA256SUMS verified"
    fi

    if [ "$MAKE_ZIP" = "1" ]; then
      python3 -B /src/scripts/lib/publish_bundle.py make-zip \
        "${dist_dir}/live-usb" \
        "${dist_dir}/greenlight-${RELEASE_VERSION}-live-usb.zip"
      if [ "$run_checks" = "1" ]; then
        rm -rf /tmp/rt-zip
        mkdir -p /tmp/rt-zip
        python3 -B -c 'import sys, zipfile; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])' \
          "${dist_dir}/greenlight-${RELEASE_VERSION}-live-usb.zip" /tmp/rt-zip
        (cd /tmp/rt-zip && sha256sum -c SHA256SUMS >/dev/null)
        if [ "${DIAG_MODE:-0}" = "1" ]; then
          if [ ! -f /tmp/rt-zip/MZD_DRIVE_DIAG ] || [ -L /tmp/rt-zip/MZD_DRIVE_DIAG ] || [ -s /tmp/rt-zip/MZD_DRIVE_DIAG ]; then
            echo "ERROR: round-trip .zip missing empty regular file MZD_DRIVE_DIAG" >&2
            exit 1
          fi
        else
          if [ -e /tmp/rt-zip/MZD_DRIVE_DIAG ] || [ -L /tmp/rt-zip/MZD_DRIVE_DIAG ]; then
            echo "ERROR: unexpected MZD_DRIVE_DIAG in non-diag .zip" >&2
            exit 1
          fi
        fi
        rm -rf /tmp/rt-zip
        echo "[PASS] Round-trip greenlight-${RELEASE_VERSION}-live-usb.zip SHA256SUMS verified"
      fi
    fi

    rm -rf "${dist_dir}/live-usb"
  )
}

if [ "$REPRO_MODE" = "1" ]; then
  # Prefetch all locked crates once into shared registry so both clean passes execute 100% --offline
  (cd /src && cargo fetch --locked)

  rm -rf /tmp/repro-alpha /tmp/repro-beta /tmp/repro-tgt-alpha /tmp/repro-tgt-beta /tmp/repro-dist-1 /tmp/repro-dist-2
  mkdir -p /tmp/repro-alpha/greenlight /tmp/repro-beta/greenlight
  tar -C /src --exclude=./.git --exclude=./target --exclude=./dist --exclude=./release-assets -cf - . \
    | tar -C /tmp/repro-alpha/greenlight -xf -
  tar -C /src --exclude=./.git --exclude=./target --exclude=./dist --exclude=./release-assets -cf - . \
    | tar -C /tmp/repro-beta/greenlight -xf -

  run_pack_pass "repro-1" /tmp/repro-alpha/greenlight /tmp/repro-tgt-alpha /tmp/repro-dist-1 "1" "1"
  run_pack_pass "repro-2" /tmp/repro-beta/greenlight /tmp/repro-tgt-beta /tmp/repro-dist-2 "1" "0"

  echo "=== Reproducibility Verification (Pass 1 vs Pass 2) ==="
  REPRO_ARTIFACTS=("greenlightd-armhf" "greenlight-${RELEASE_VERSION}-live-usb.tar.zst")
  if [ "$MAKE_ZIP" = "1" ]; then
    REPRO_ARTIFACTS+=("greenlight-${RELEASE_VERSION}-live-usb.zip")
  fi
  for artifact in "${REPRO_ARTIFACTS[@]}"; do
    sha256sum "/tmp/repro-dist-1/${artifact}" "/tmp/repro-dist-2/${artifact}"
    cmp "/tmp/repro-dist-1/${artifact}" "/tmp/repro-dist-2/${artifact}"
  done
  echo "REPRODUCIBILITY GATE: PASS (byte-for-byte identical ARMv7 binary and Live-USB bundle)"
  FINAL_DIST="/tmp/repro-dist-1"
else
  run_pack_pass "warm-local" /src /cache/target /tmp/warm-dist "0" "1"
  FINAL_DIST="/tmp/warm-dist"
fi

cp -f "${FINAL_DIST}/greenlightd-armhf" /out/greenlightd-armhf
cp -f "${FINAL_DIST}/greenlight-${RELEASE_VERSION}-live-usb.tar.zst" "/out/greenlight-${RELEASE_VERSION}-live-usb.tar.zst"
chmod 0755 /out/greenlightd-armhf
chmod 0644 "/out/greenlight-${RELEASE_VERSION}-live-usb.tar.zst"

OUT_FILES=(greenlightd-armhf "greenlight-${RELEASE_VERSION}-live-usb.tar.zst")
if [ "$MAKE_ZIP" = "1" ]; then
  cp -f "${FINAL_DIST}/greenlight-${RELEASE_VERSION}-live-usb.zip" "/out/greenlight-${RELEASE_VERSION}-live-usb.zip"
  chmod 0644 "/out/greenlight-${RELEASE_VERSION}-live-usb.zip"
  OUT_FILES+=("greenlight-${RELEASE_VERSION}-live-usb.zip")
fi
if [ -f "${FINAL_DIST}/embedded-sha256.json" ] && [ "$CI_MODE" != "1" ]; then
  cp -f "${FINAL_DIST}/embedded-sha256.json" "/out/greenlight-${RELEASE_VERSION}-embedded-sha256.json"
  chmod 0644 "/out/greenlight-${RELEASE_VERSION}-embedded-sha256.json"
fi

(
  cd /out
  LC_ALL=C sha256sum "${OUT_FILES[@]}" > greenlight-SHA256SUMS.txt
  sha256sum -c greenlight-SHA256SUMS.txt
)
chmod 0644 /out/greenlight-SHA256SUMS.txt

chown "${HOST_UID}:${HOST_GID}" /out/greenlightd-armhf "/out/greenlight-${RELEASE_VERSION}-live-usb.tar.zst" /out/greenlight-SHA256SUMS.txt 2>/dev/null || true
if [ "$MAKE_ZIP" = "1" ]; then
  chown "${HOST_UID}:${HOST_GID}" "/out/greenlight-${RELEASE_VERSION}-live-usb.zip" 2>/dev/null || true
fi
if [ -f "/out/greenlight-${RELEASE_VERSION}-embedded-sha256.json" ]; then
  chown "${HOST_UID}:${HOST_GID}" "/out/greenlight-${RELEASE_VERSION}-embedded-sha256.json" 2>/dev/null || true
fi
