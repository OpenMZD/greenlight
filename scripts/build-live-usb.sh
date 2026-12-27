#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Single-source-of-truth ARMv7 cross-build, mzd-check 4/4, and deterministic Live-USB builder
# for Greenlight OS — invoked identically by local dev, GitHub Actions CI, and Releases.
#
# Usage:
#   ./scripts/build-live-usb.sh [options]
#
# Options:
#   --ci                     Fail-closed CI/Release mode (forbids --local-*, --serve)
#   --elf-only               Build/verify ARMv7 greenlightd ELF + clippy + mzd-check 4/4 only
#   --repro                  Two clean independent passes + byte-for-byte cmp verification
#   --version <ver>          Release/bundle version (X.Y.Z[-prerelease])
#   --out-dir <dir>          Output directory (default: <repo>/dist; never /tmp on macOS)
#   --meta-out <file>        Optional path to write KEY=VALUE metadata (KIT_VERSION, CPRXD_VERSION)
#   --zip                    Also build flat .zip + round-trip verify SHA256SUMS
#   --serve [dir]            Publish .zip, .tar.zst, SHA256SUMS.txt & index.html (implies --zip)
#   --local-mzd-kit <dir>    Patch local mzd-kit ARMv7 mzdd+mzdctl+drive-diag.sh into base
#   --local-cprxd <dir>      Build & bundle local cprxd ARMv7 layer
#   --clean                  Remove warm greenlight-cargo-target-armhf Docker volume first
#   -h, --help               Show this help

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd -P)"
DOCKERFILE="${SCRIPT_DIR}/Dockerfile.armhf"
LOCK_FILE="${ROOT_DIR}/mzd-kit.lock"

CI_MODE=0
ELF_ONLY=0
REPRO_MODE=0
MAKE_ZIP=0
SERVE_MODE=0
SERVE_DIR=""
CLEAN_TARGET=0
VERSION=""
OUT_DIR=""
META_OUT=""
LOCAL_MZD_KIT=""
LOCAL_CPRXD=""
MAX_BINARY_BYTES="${MAX_BINARY_BYTES:-4194304}"
BUNDLE_CACHE_DIR="${MZD_BUNDLE_CACHE_DIR:-${XDG_CACHE_HOME:-${HOME}/.cache}/mzd-build}"

usage() {
  sed -n '2,24p' "$0" >&2
  exit "${1:-2}"
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --ci)
      CI_MODE=1
      shift
      ;;
    --elf-only)
      ELF_ONLY=1
      shift
      ;;
    --repro)
      REPRO_MODE=1
      shift
      ;;
    --version)
      [[ $# -ge 2 ]] || usage 2
      VERSION="$2"
      shift 2
      ;;
    --out-dir)
      [[ $# -ge 2 ]] || usage 2
      OUT_DIR="$2"
      shift 2
      ;;
    --meta-out)
      [[ $# -ge 2 ]] || usage 2
      META_OUT="$2"
      shift 2
      ;;
    --zip)
      MAKE_ZIP=1
      shift
      ;;
    --serve)
      SERVE_MODE=1
      MAKE_ZIP=1
      if [[ $# -ge 2 && "$2" != --* ]]; then
        SERVE_DIR="$2"
        shift 2
      else
        shift
      fi
      ;;
    --local-mzd-kit)
      [[ $# -ge 2 ]] || usage 2
      LOCAL_MZD_KIT="$2"
      shift 2
      ;;
    --local-cprxd)
      [[ $# -ge 2 ]] || usage 2
      LOCAL_CPRXD="$2"
      shift 2
      ;;
    --clean)
      CLEAN_TARGET=1
      shift
      ;;
    -h|--help)
      usage 0
      ;;
    *)
      echo "ERROR: unknown option: $1" >&2
      usage 2
      ;;
  esac
done

# Fail-closed flag invariants
if [[ "$CI_MODE" -eq 1 ]]; then
  if [[ -n "$LOCAL_MZD_KIT" || -n "$LOCAL_CPRXD" || "$SERVE_MODE" -eq 1 ]]; then
    echo "ERROR: --ci forbids --local-mzd-kit, --local-cprxd, and --serve" >&2
    exit 2
  fi
fi
if [[ "$ELF_ONLY" -eq 1 ]]; then
  if [[ "$MAKE_ZIP" -eq 1 || "$SERVE_MODE" -eq 1 || -n "$LOCAL_MZD_KIT" || -n "$LOCAL_CPRXD" || "$REPRO_MODE" -eq 1 ]]; then
    echo "ERROR: --elf-only cannot be combined with --zip, --serve, --local-*, or --repro" >&2
    exit 2
  fi
fi

# Resolve default version from root Cargo.toml
if [[ -z "$VERSION" ]]; then
  CARGO_VER="$(sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)"/\1/p' "${ROOT_DIR}/Cargo.toml" | head -n 1)"
  if [[ -z "$CARGO_VER" ]]; then
    echo "ERROR: could not read workspace version from ${ROOT_DIR}/Cargo.toml" >&2
    exit 1
  fi
  if [[ "$CI_MODE" -eq 1 ]]; then
    VERSION="${CARGO_VER}"
  else
    VERSION="${CARGO_VER}-local"
  fi
fi

if ! printf '%s' "$VERSION" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$'; then
  echo "ERROR: invalid --version '${VERSION}' (expected X.Y.Z[-prerelease])" >&2
  exit 2
fi

hash_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}

reject_tmp_mount() {
  local p="$1"
  local label="$2"
  case "$p" in
    /tmp|/tmp/*|/private/tmp|/private/tmp/*)
      echo "ERROR: refusing to Docker bind-mount ${label} under /tmp (${p}); use a directory under \$HOME or <repo>/dist" >&2
      exit 2
      ;;
  esac
}

OUT_DIR="${OUT_DIR:-${ROOT_DIR}/dist}"
mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd -P)"
reject_tmp_mount "$OUT_DIR" "--out-dir"

if [[ -n "$LOCAL_MZD_KIT" ]]; then
  [[ -d "$LOCAL_MZD_KIT" ]] || { echo "ERROR: --local-mzd-kit not a directory: ${LOCAL_MZD_KIT}" >&2; exit 2; }
  LOCAL_MZD_KIT="$(cd "$LOCAL_MZD_KIT" && pwd -P)"
  reject_tmp_mount "$LOCAL_MZD_KIT" "--local-mzd-kit"
fi
if [[ -n "$LOCAL_CPRXD" ]]; then
  [[ -d "$LOCAL_CPRXD" ]] || { echo "ERROR: --local-cprxd not a directory: ${LOCAL_CPRXD}" >&2; exit 2; }
  LOCAL_CPRXD="$(cd "$LOCAL_CPRXD" && pwd -P)"
  reject_tmp_mount "$LOCAL_CPRXD" "--local-cprxd"
fi

# Parse mzd-kit.lock fail-closed (never eval inside command substitution)
LOCK_ENV="$(python3 - "$LOCK_FILE" <<'PYEOF'
import re
import shlex
import sys

path = sys.argv[1]
top = {}
layers = []
cur = None
with open(path, "r", encoding="utf-8") as fh:
    for lineno, raw in enumerate(fh, 1):
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        if line == "[[layers]]":
            cur = {}
            layers.append(cur)
            continue
        m = re.match(r'^([A-Za-z0-9_]+)\s*=\s*(.+)$', line)
        if not m:
            raise SystemExit(f"mzd-kit.lock:{lineno}: malformed entry: {line}")
        k, v = m.group(1), m.group(2).strip()
        if v.startswith('"') and v.endswith('"') and len(v) >= 2:
            val = v[1:-1]
        else:
            val = v
        (cur if cur is not None else top)[k] = val

if top.get("schema") != "1":
    raise SystemExit(f"unsupported mzd-kit.lock schema: {top.get('schema')!r}")
kit_ver = top.get("kit_version", "")
profile = top.get("profile", "")
base_bundle = top.get("base_bundle", "")
base_sha = top.get("base_sha256", "")
if not re.match(r'^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$', kit_ver):
    raise SystemExit(f"invalid kit_version: {kit_ver!r}")
if base_bundle != f"mzd-kit-base-{kit_ver}.tar.zst":
    raise SystemExit(f"unexpected base_bundle {base_bundle!r} for kit_version {kit_ver!r}")
if not re.match(r'^[0-9a-f]{64}$', base_sha):
    raise SystemExit(f"invalid base_sha256: {base_sha!r}")

cprxd = [l for l in layers if l.get("id") == "cprxd"]
if len(cprxd) != 1:
    raise SystemExit(f"expected exactly 1 cprxd layer in mzd-kit.lock, found {len(cprxd)}")
cprxd_bundle = cprxd[0].get("bundle", "")
cprxd_sha = cprxd[0].get("sha256", "")
cm = re.match(r'^cprxd-layer-([0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?)\.tar\.zst$', cprxd_bundle)
if not cm:
    raise SystemExit(f"unexpected cprxd layer bundle name: {cprxd_bundle!r}")
cprxd_ver = cm.group(1)
if not re.match(r'^[0-9a-f]{64}$', cprxd_sha):
    raise SystemExit(f"invalid cprxd sha256: {cprxd_sha!r}")

for name, value in [
    ("KIT_VERSION", kit_ver),
    ("LOCK_PROFILE", profile),
    ("BASE_BUNDLE", base_bundle),
    ("BASE_SHA256", base_sha),
    ("CPRXD_VERSION", cprxd_ver),
    ("CPRXD_BUNDLE", cprxd_bundle),
    ("CPRXD_SHA256", cprxd_sha),
]:
    print(f"{name}={shlex.quote(value)}")
PYEOF
)"
eval "$LOCK_ENV"

if [[ -n "$META_OUT" ]]; then
  mkdir -p "$(dirname "$META_OUT")"
  cat > "$META_OUT" <<EOF
KIT_VERSION=${KIT_VERSION}
CPRXD_VERSION=${CPRXD_VERSION}
BASE_BUNDLE=${BASE_BUNDLE}
CPRXD_BUNDLE=${CPRXD_BUNDLE}
VERSION=${VERSION}
EOF
fi

# Content-hashed pinned Docker builder image (zero stale :latest drift!)
DOCKERFILE_SHA12="$(hash_file "$DOCKERFILE" | cut -c1-12)"
IMAGE="${GREENLIGHT_ARMHF_IMAGE:-greenlight-armhf:${DOCKERFILE_SHA12}}"

if ! docker image inspect "$IMAGE" >/dev/null 2>&1; then
  echo "=== Building pinned ARMv7 builder image ${IMAGE} from scripts/Dockerfile.armhf ==="
  docker build -f "$DOCKERFILE" -t "$IMAGE" "$SCRIPT_DIR"
fi

if [[ "$CLEAN_TARGET" -eq 1 ]]; then
  echo "=== Cleaning warm target volume greenlight-cargo-target-armhf ==="
  docker volume rm -f greenlight-cargo-target-armhf >/dev/null 2>&1 || true
fi

# Ensure shared/warm named Docker volumes exist
for vol in mzd-cargo-registry mzd-cargo-git greenlight-cargo-target-armhf; do
  docker volume create "$vol" >/dev/null
done

# Cache & fail-closed SHA-256 verify locked bundles when packing Live-USB
mkdir -p "$BUNDLE_CACHE_DIR"
BUNDLE_CACHE_DIR="$(cd "$BUNDLE_CACHE_DIR" && pwd -P)"
reject_tmp_mount "$BUNDLE_CACHE_DIR" "MZD_BUNDLE_CACHE_DIR"

fetch_verified_bundle() {
  local name="$1"
  local url="$2"
  local expected_sha="$3"
  local dst="${BUNDLE_CACHE_DIR}/${name}"
  if [[ -f "$dst" ]]; then
    local got_sha
    got_sha="$(hash_file "$dst")"
    if [[ "$got_sha" == "$expected_sha" ]]; then
      echo "[CACHE HIT] ${name} (sha256=${got_sha})"
      return 0
    fi
    echo "[CACHE STALE] ${name} sha256=${got_sha} != expected ${expected_sha}; re-downloading..." >&2
    rm -f "$dst"
  fi
  local tmp="${dst}.tmp.$$"
  trap 'rm -f "$tmp"' RETURN
  echo "[DOWNLOAD] ${url}"
  curl -fsSL --proto '=https' --tlsv1.2 --retry 3 --retry-delay 2 -o "$tmp" "$url"
  local actual_sha
  actual_sha="$(hash_file "$tmp")"
  if [[ "$actual_sha" != "$expected_sha" ]]; then
    echo "ERROR: ${name} SHA-256 mismatch: expected ${expected_sha}, got ${actual_sha}" >&2
    rm -f "$tmp"
    exit 1
  fi
  mv -f "$tmp" "$dst"
  trap - RETURN
  echo "[VERIFIED] ${name} (sha256=${actual_sha})"
}

LOCAL_STAGE_DIR=""
cleanup_local_stage() {
  if [[ -n "$LOCAL_STAGE_DIR" && -d "$LOCAL_STAGE_DIR" ]]; then
    rm -rf "$LOCAL_STAGE_DIR"
  fi
}
trap cleanup_local_stage EXIT

LOCAL_CPRXD_LAYER_NAME=""
LOCAL_MZDD_PREBUILT=0

if [[ "$ELF_ONLY" -eq 0 ]]; then
  fetch_verified_bundle \
    "$BASE_BUNDLE" \
    "https://github.com/aeharding/mzd-kit/releases/download/v${KIT_VERSION}/${BASE_BUNDLE}" \
    "$BASE_SHA256"

  if [[ -z "$LOCAL_CPRXD" ]]; then
    fetch_verified_bundle \
      "$CPRXD_BUNDLE" \
      "https://github.com/aeharding/cprxd/releases/download/v${CPRXD_VERSION}/${CPRXD_BUNDLE}" \
      "$CPRXD_SHA256"
  fi

  if [[ -n "$LOCAL_MZD_KIT" || -n "$LOCAL_CPRXD" ]]; then
    LOCAL_STAGE_DIR="${OUT_DIR}/.local-stage-$$"
    mkdir -p "$LOCAL_STAGE_DIR"
  fi

  # Optional host-side local cprxd layer build (uses cprxd's own pinned Dockerfile.armhf + libdbus-1-dev:armhf)
  if [[ -n "$LOCAL_CPRXD" ]]; then
    echo "=== Building local cprxd ARMv7 layer from ${LOCAL_CPRXD} ==="
    LOCAL_CPRXD_LAYER_NAME="cprxd-layer-local.tar.zst"
    if [[ -x "${LOCAL_CPRXD}/scripts/build-armhf.sh" ]] && grep -q -- '--layer' "${LOCAL_CPRXD}/scripts/build-armhf.sh"; then
      "${LOCAL_CPRXD}/scripts/build-armhf.sh" --layer "${LOCAL_STAGE_DIR}/${LOCAL_CPRXD_LAYER_NAME}"
    elif [[ -x "${LOCAL_CPRXD}/scripts/build-armhf.sh" && -x "${LOCAL_CPRXD}/scripts/package-layer.sh" ]]; then
      "${LOCAL_CPRXD}/scripts/build-armhf.sh" "${LOCAL_STAGE_DIR}/cprxd-armhf"
      CPRXD_SVC_ARGS=()
      if [[ -f "${LOCAL_CPRXD}/packaging/cprxd.sh" ]]; then
        CPRXD_SVC_ARGS+=(--extra "etc/mzd/services.d/cprxd.sh:0755=${LOCAL_CPRXD}/packaging/cprxd.sh")
      fi
      "${LOCAL_CPRXD}/scripts/package-layer.sh" \
        --bin "${LOCAL_STAGE_DIR}/cprxd-armhf" \
        --out "${LOCAL_STAGE_DIR}/${LOCAL_CPRXD_LAYER_NAME}" \
        "${CPRXD_SVC_ARGS[@]}"
    else
      echo "ERROR: ${LOCAL_CPRXD}/scripts/build-armhf.sh not found or not executable" >&2
      exit 1
    fi
    [[ -s "${LOCAL_STAGE_DIR}/${LOCAL_CPRXD_LAYER_NAME}" ]] || {
      echo "ERROR: local cprxd layer was not produced at ${LOCAL_STAGE_DIR}/${LOCAL_CPRXD_LAYER_NAME}" >&2
      exit 1
    }
  fi

  # Optional host-side mzd-kit prebuild helper if present
  if [[ -n "$LOCAL_MZD_KIT" && -x "${LOCAL_MZD_KIT}/scripts/build-armhf-bins.sh" ]]; then
    echo "=== Building local mzd-kit ARMv7 bins via ${LOCAL_MZD_KIT}/scripts/build-armhf-bins.sh ==="
    "${LOCAL_MZD_KIT}/scripts/build-armhf-bins.sh" "${LOCAL_STAGE_DIR}"
    if [[ -s "${LOCAL_STAGE_DIR}/mzdd" && -s "${LOCAL_STAGE_DIR}/mzdctl" ]]; then
      LOCAL_MZDD_PREBUILT=1
    else
      echo "ERROR: build-armhf-bins.sh must emit matched mzdd and mzdctl in ${LOCAL_STAGE_DIR}" >&2
      exit 1
    fi
  fi
fi

# Assemble Docker bind mounts (source strictly :ro; named volumes for Cargo cache)
DOCKER_ARGS=(
  run --rm -i
  -v "${ROOT_DIR}:/src:ro"
  -v "${OUT_DIR}:/out:rw"
  -v "mzd-cargo-registry:/usr/local/cargo/registry"
  -v "mzd-cargo-git:/usr/local/cargo/git"
  -v "greenlight-cargo-target-armhf:/cache/target"
  -e "CI_MODE=${CI_MODE}"
  -e "ELF_ONLY=${ELF_ONLY}"
  -e "REPRO_MODE=${REPRO_MODE}"
  -e "MAKE_ZIP=${MAKE_ZIP}"
  -e "RELEASE_VERSION=${VERSION}"
  -e "MAX_BINARY_BYTES=${MAX_BINARY_BYTES}"
  -e "KIT_VERSION=${KIT_VERSION}"
  -e "LOCK_PROFILE=${LOCK_PROFILE}"
  -e "BASE_BUNDLE=${BASE_BUNDLE}"
  -e "BASE_SHA256=${BASE_SHA256}"
  -e "CPRXD_VERSION=${CPRXD_VERSION}"
  -e "CPRXD_BUNDLE=${CPRXD_BUNDLE}"
  -e "CPRXD_SHA256=${CPRXD_SHA256}"
  -e "LOCAL_CPRXD_LAYER_NAME=${LOCAL_CPRXD_LAYER_NAME}"
  -e "LOCAL_MZDD_PREBUILT=${LOCAL_MZDD_PREBUILT}"
  -e "HOST_UID=$(id -u)"
  -e "HOST_GID=$(id -g)"
)

if [[ "$ELF_ONLY" -eq 0 ]]; then
  DOCKER_ARGS+=(-v "${BUNDLE_CACHE_DIR}:/bundle-cache:ro")
fi
if [[ -n "$LOCAL_MZD_KIT" ]]; then
  docker volume create mzd-kit-cargo-target-armhf >/dev/null
  DOCKER_ARGS+=(
    -v "${LOCAL_MZD_KIT}:/local-mzd-kit:ro"
    -v "mzd-kit-cargo-target-armhf:/cache-mzd-kit/target"
  )
fi
if [[ -n "$LOCAL_STAGE_DIR" ]]; then
  DOCKER_ARGS+=(-v "${LOCAL_STAGE_DIR}:/local-stage:rw")
fi

START_TS="$(date +%s)"

docker "${DOCKER_ARGS[@]}" "$IMAGE" bash -euo pipefail -s <<'CONTAINER_EOF'
export TZ=UTC
export LC_ALL=C
export SOURCE_DATE_EPOCH=0
export CARGO_INCREMENTAL=0
export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_LINKER=arm-linux-gnueabihf-gcc

CARGO_HOME_EFF="${CARGO_HOME:-/usr/local/cargo}"
RUSTUP_HOME_EFF="${RUSTUP_HOME:-/usr/local/rustup}"

check_elf_abi_and_gates() {
  local src_dir="$1"
  local lock_path="$2"
  local bin_path="$3"

  echo "=== Enforcing ARMv7 ELF ABI + mzd-check 4/4 Gates ==="
  arm-linux-gnueabihf-readelf -h "$bin_path" | grep -Eq 'Machine:[[:space:]]+ARM$'

  # Ban hypotf@GLIBC_2.35 and 64-bit libatomic imports explicitly
  local nm_undef
  nm_undef="$(arm-linux-gnueabihf-nm -D -u "$bin_path")"
  if printf '%s\n' "$nm_undef" | grep -Eq 'hypotf|__atomic_.*_8'; then
    echo "ERROR: forbidden hypotf or 64-bit libatomic symbol imported in ${bin_path}!" >&2
    printf '%s\n' "$nm_undef" | grep -E 'hypotf|__atomic_.*_8' >&2
    exit 1
  fi

  mzd-check elf "$bin_path" --max-glibc 2.34
  mzd-check glsl "${src_dir}/crates/greenlight-kodo/src/renderer/shaders.rs"
  mzd-check manifest "${src_dir}/mzd-guest.toml"

  local pkg_out
  pkg_out="$(mzd-check package "${src_dir}/mzd-guest.toml" --lock "$lock_path" --binary "$bin_path" --max-glibc 2.34 2>&1)" || {
    printf '%s\n' "$pkg_out" >&2
    exit 1
  }
  printf '%s\n' "$pkg_out"
  if printf '%s\n' "$pkg_out" | grep -q 'MZD_COMPAT_WARN'; then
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

  echo "=== ARMv7 Workspace Check & Clippy (--all-features --all-targets -D warnings) ==="
  cargo check --locked --target armv7-unknown-linux-gnueabihf --workspace --all-features
  cargo clippy --locked --target armv7-unknown-linux-gnueabihf --workspace --all-features --all-targets -- -D warnings

  echo "=== ARMv7 Release Build (cortex-a9) ==="
  cargo build --locked --release --target armv7-unknown-linux-gnueabihf -p greenlight-daemon --bin greenlightd

  cp "${CARGO_TARGET_DIR}/armv7-unknown-linux-gnueabihf/release/greenlightd" /out/greenlightd-armhf
  chmod 0755 /out/greenlightd-armhf

  check_elf_abi_and_gates /src /src/mzd-kit.lock /out/greenlightd-armhf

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

if [ -n "$LOCAL_CPRXD_LAYER_NAME" ]; then
  EFF_CPRXD_PATH="/local-stage/${LOCAL_CPRXD_LAYER_NAME}"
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
      cd /local-mzd-kit/mzdd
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

  LOCAL_DRIVE_DIAG=""
  if [ -f /local-mzd-kit/board/mazda-gen1/initramfs/etc/mzd/init/drive-diag.sh ]; then
    LOCAL_DRIVE_DIAG="/local-mzd-kit/board/mazda-gen1/initramfs/etc/mzd/init/drive-diag.sh"
    sh -n "$LOCAL_DRIVE_DIAG"
  fi

  EFF_BASE_PATH="/tmp/local-mzd-kit-out/${BASE_BUNDLE}"
  if [ -x /local-mzd-kit/scripts/patch-base-overlay.sh ]; then
    /local-mzd-kit/scripts/patch-base-overlay.sh \
      --base "/bundle-cache/${BASE_BUNDLE}" \
      --mzdd /tmp/local-mzd-kit-out/mzdd \
      --mzdctl /tmp/local-mzd-kit-out/mzdctl \
      ${LOCAL_DRIVE_DIAG:+--drive-diag "$LOCAL_DRIVE_DIAG"} \
      --out "$EFF_BASE_PATH"
  else
    python3 - "/bundle-cache/${BASE_BUNDLE}" "$EFF_BASE_PATH" \
      /tmp/local-mzd-kit-out/mzdd /tmp/local-mzd-kit-out/mzdctl "$LOCAL_DRIVE_DIAG" <<'PYEOF'
from __future__ import annotations
import hashlib, io, json, pathlib, subprocess, sys, tarfile

orig_base, out_base, mzdd_p, mzdctl_p, diag_p = sys.argv[1:6]

def sha256_bytes(b: bytes) -> str:
    return hashlib.sha256(b).hexdigest()

def patch_newc_cpio(raw: bytes, replacements: dict[str, bytes]) -> bytes:
    out = bytearray()
    pos, n = 0, len(raw)
    seen = {k: 0 for k in replacements}
    while pos < n:
        pad_start = pos
        while pos < n and raw[pos] == 0:
            pos += 1
        if pos >= n:
            out.extend(raw[pad_start:n])
            break
        if pos > pad_start:
            out.extend(raw[pad_start:pos])
        if raw[pos:pos + 6] not in (b"070701", b"070702"):
            raise RuntimeError(f"Unexpected CPIO magic {raw[pos:pos+6]!r} at offset {pos}")
        while pos + 110 <= n:
            hdr = raw[pos:pos + 110]
            if hdr[0:6] not in (b"070701", b"070702"):
                raise RuntimeError(f"Bad CPIO entry magic {hdr[0:6]!r} at offset {pos}")
            filesize = int(hdr[54:62], 16)
            namesize = int(hdr[94:102], 16)
            name_start = pos + 110
            name_raw = raw[name_start:name_start + namesize]
            name = name_raw[:-1].decode("utf-8", "surrogateescape")
            data_start = (name_start + namesize + 3) & ~3
            next_pos = (data_start + filesize + 3) & ~3
            norm = name.lstrip("./")
            if norm in replacements:
                seen[norm] += 1
                new_data = replacements[norm]
                new_hdr = bytearray(hdr)
                new_hdr[0:6] = b"070701"
                new_hdr[54:62] = f"{len(new_data):08x}".encode("ascii")
                new_hdr[102:110] = b"00000000"
                out.extend(new_hdr)
                out.extend(name_raw)
                npad = (-(110 + namesize)) & 3
                if npad:
                    out.extend(b"\x00" * npad)
                out.extend(new_data)
                dpad = (-len(new_data)) & 3
                if dpad:
                    out.extend(b"\x00" * dpad)
            else:
                out.extend(raw[pos:next_pos])
            pos = next_pos
            if name == "TRAILER!!!":
                break
    for k, c in seen.items():
        if c != 1:
            raise RuntimeError(f"Expected exactly 1 CPIO match for {k!r}, got {c}")
    return bytes(out)

repl = {
    "bin/mzdd": pathlib.Path(mzdd_p).read_bytes(),
    "usr/bin/mzdctl": pathlib.Path(mzdctl_p).read_bytes(),
}
if diag_p:
    repl["etc/mzd/init/drive-diag.sh"] = pathlib.Path(diag_p).read_bytes()

raw_tar = subprocess.check_output(["zstd", "-dc", orig_base])
files = {}
prefix = None
with tarfile.open(fileobj=io.BytesIO(raw_tar), mode="r:") as tf:
    for m in tf.getmembers():
        if not m.isfile():
            continue
        parts = m.name.lstrip("./").split("/", 1)
        if len(parts) != 2:
            raise RuntimeError(f"Unexpected tar member {m.name!r}")
        prefix = parts[0] if prefix is None else prefix
        if prefix != parts[0]:
            raise RuntimeError(f"Mixed prefixes in base tarball: {prefix!r} vs {parts[0]!r}")
        files[parts[1]] = (m.mode, tf.extractfile(m).read())

ir_key = "initramfs/initramfs-hw11-fastboot.cpio.zst"
orig_ir_cpio = subprocess.check_output(["zstd", "-dc"], input=files[ir_key][1])
patched_ir_cpio = patch_newc_cpio(orig_ir_cpio, repl)
patched_ir_zst = subprocess.check_output(["zstd", "-19", "-T1", "-q", "-c"], input=patched_ir_cpio)
files[ir_key] = (0o644, patched_ir_zst)

manifest = json.loads(files["manifest.json"][1].decode("utf-8"))
manifest["components"]["initramfs"]["bytes"] = len(patched_ir_zst)
manifest["components"]["initramfs"]["sha256"] = sha256_bytes(patched_ir_zst)
files["manifest.json"] = (0o644, (json.dumps(manifest, indent=2, sort_keys=True) + "\n").encode("utf-8"))
files["SHA256SUMS"] = (
    0o644,
    "".join(f"{sha256_bytes(files[k][1])}  {k}\n" for k in sorted(files) if k != "SHA256SUMS").encode("utf-8"),
)

tar_buf = io.BytesIO()
with tarfile.open(fileobj=tar_buf, mode="w:", format=tarfile.USTAR_FORMAT) as tf:
    dirs = {prefix}
    for rel in files:
        cur = (pathlib.PurePosixPath(prefix) / rel).parent
        while str(cur) not in (".", "/"):
            dirs.add(str(cur))
            cur = cur.parent
    for d in sorted(dirs):
        ti = tarfile.TarInfo(name=d)
        ti.type = tarfile.DIRTYPE
        ti.mode = 0o755
        ti.uid = ti.gid = 0
        ti.uname = ti.gname = "root"
        ti.mtime = 0
        tf.addfile(ti)
    for rel in sorted(files):
        mode, data = files[rel]
        ti = tarfile.TarInfo(name=f"{prefix}/{rel}")
        ti.type = tarfile.REGTYPE
        ti.mode = mode
        ti.size = len(data)
        ti.uid = ti.gid = 0
        ti.uname = ti.gname = "root"
        ti.mtime = 0
        tf.addfile(ti, io.BytesIO(data))

subprocess.run(["zstd", "-19", "-T1", "-f", "-q", "-o", out_base], input=tar_buf.getvalue(), check=True)
print(f"[PATCHED BASE] {out_base} sha256={hashlib.sha256(pathlib.Path(out_base).read_bytes()).hexdigest()}")
PYEOF
  fi
fi

# Generate ephemeral in-container lockfile if either local override is active (NEVER mutates /src/mzd-kit.lock!)
if [ -d /local-mzd-kit ] || [ -n "$LOCAL_CPRXD_LAYER_NAME" ]; then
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

materialize_rootfs_dir() {
  local base_tar="$1"
  local final_ir="$2"
  local rootfs_dir="$3"

  python3 - "$base_tar" "$final_ir" "$rootfs_dir" <<'PYEOF'
from __future__ import annotations
import io, os, pathlib, shutil, stat, subprocess, sys, tarfile

base_tar, final_ir, rootfs_dir = sys.argv[1:4]
root = pathlib.Path(rootfs_dir)
if root.exists():
    shutil.rmtree(root)
root.mkdir(parents=True, exist_ok=True)

# Resolve exact leading zstd stream byte length from base tarball
base_raw = subprocess.check_output(["zstd", "-dc", base_tar])
base_ir_zst_len = None
with tarfile.open(fileobj=io.BytesIO(base_raw), mode="r:") as tf:
    for m in tf.getmembers():
        if m.isfile() and m.name.lstrip("./").endswith("initramfs/initramfs-hw11-fastboot.cpio.zst"):
            base_ir_zst_len = m.size
            break
if base_ir_zst_len is None:
    raise RuntimeError(f"initramfs-hw11-fastboot.cpio.zst missing from {base_tar}")

dir_modes: dict[pathlib.Path, int] = {}

def safe_dst(norm: str) -> pathlib.Path:
    parts = pathlib.PurePosixPath(norm).parts
    if not parts or any(p in ("", ".", "..", "/") for p in parts):
        raise RuntimeError(f"Unsafe CPIO path: {norm!r}")
    return root.joinpath(*parts)

def write_reg(dst: pathlib.Path, perm: int, data: bytes) -> None:
    dst.parent.mkdir(parents=True, exist_ok=True)
    if dst.is_symlink() or dst.is_file():
        dst.unlink()
    elif dst.is_dir():
        shutil.rmtree(dst)
    dst.write_bytes(data)
    os.chmod(dst, perm)

def unpack_cpio_streams(cpio_bytes: bytes) -> None:
    p, ln = 0, len(cpio_bytes)
    while p < ln:
        while p < ln and cpio_bytes[p] == 0:
            p += 1
        if p >= ln:
            break
        stream_base = p
        if cpio_bytes[p:p + 6] not in (b"070701", b"070702"):
            raise RuntimeError(f"Unexpected CPIO magic at offset {p}: {cpio_bytes[p:p+6]!r}")
        # Track SVR4 newc hardlink groups (nlink > 1) per stream
        pending_links: dict[tuple[int, int, int], list[tuple[pathlib.Path, int]]] = {}
        while p + 110 <= ln:
            hdr = cpio_bytes[p:p + 110]
            if hdr[0:6] not in (b"070701", b"070702"):
                raise RuntimeError(f"Bad CPIO entry magic at offset {p}: {hdr[0:6]!r}")
            ino = int(hdr[6:14], 16)
            mode = int(hdr[14:22], 16)
            nlink = int(hdr[38:46], 16)
            filesize = int(hdr[54:62], 16)
            devmaj = int(hdr[62:70], 16)
            devmin = int(hdr[70:78], 16)
            namesize = int(hdr[94:102], 16)
            name_start = p + 110
            name = cpio_bytes[name_start:name_start + namesize - 1].decode("utf-8", "surrogateescape")
            data_start = stream_base + (((name_start - stream_base) + namesize + 3) & ~3)
            data_end = data_start + filesize
            p = stream_base + (((data_end - stream_base) + 3) & ~3)
            if name == "TRAILER!!!":
                for entries in pending_links.values():
                    for ldst, lperm in entries:
                        write_reg(ldst, lperm, b"")
                break
            norm = name.lstrip("./")
            if not norm or norm == ".":
                continue
            ftype = stat.S_IFMT(mode)
            perm = stat.S_IMODE(mode)
            if ftype in (stat.S_IFCHR, stat.S_IFBLK, stat.S_IFIFO, stat.S_IFSOCK):
                # Skip special nodes (TarTreePolicy::OsRootfs; kernel devtmpfs populates /dev)
                continue
            dst = safe_dst(norm)
            if ftype == stat.S_IFDIR:
                if dst.is_symlink() or dst.is_file():
                    dst.unlink()
                dst.mkdir(parents=True, exist_ok=True)
                dir_modes[dst] = perm
            elif ftype == stat.S_IFLNK:
                target = cpio_bytes[data_start:data_end].decode("utf-8", "surrogateescape")
                dst.parent.mkdir(parents=True, exist_ok=True)
                if dst.is_symlink() or dst.is_file():
                    dst.unlink()
                elif dst.is_dir():
                    shutil.rmtree(dst)
                os.symlink(target, dst)
            elif ftype == stat.S_IFREG:
                data = cpio_bytes[data_start:data_end]
                if nlink > 1:
                    key = (devmaj, devmin, ino)
                    if filesize == 0:
                        pending_links.setdefault(key, []).append((dst, perm))
                    else:
                        for ldst, lperm in pending_links.pop(key, []):
                            write_reg(ldst, lperm, data)
                        write_reg(dst, perm, data)
                else:
                    write_reg(dst, perm, data)

blob = pathlib.Path(final_ir).read_bytes()
lead_cpio = subprocess.check_output(["zstd", "-dc"], input=blob[:base_ir_zst_len])
unpack_cpio_streams(lead_cpio)
ov_start = (base_ir_zst_len + 3) & ~3
if ov_start < len(blob):
    unpack_cpio_streams(blob[ov_start:])

# Apply directory permissions and zero mtimes bottom-up for 100% deterministic mzd-pack --rootfs-dir
all_paths = sorted(root.rglob("*"), key=lambda x: len(x.parts), reverse=True)
for item in all_paths:
    if not item.is_symlink() and item.is_dir() and item in dir_modes:
        os.chmod(item, dir_modes[item])
    os.utime(item, (0, 0), follow_symlinks=False)
os.utime(root, (0, 0), follow_symlinks=False)
PYEOF
}

verify_multistream_initramfs_and_rootfs() {
  local base_tar="$1"
  local cprxd_tar="$2"
  local guest_bin="$3"
  local live_usb_dir="$4"
  local receipt_json="$5"

  python3 - "$base_tar" "$cprxd_tar" "$guest_bin" "$live_usb_dir" "$receipt_json" <<'PYEOF'
from __future__ import annotations
import hashlib, io, json, pathlib, re, subprocess, sys, tarfile

base_tar, cprxd_tar, guest_bin, live_usb_dir, receipt_json = sys.argv[1:6]
usb = pathlib.Path(live_usb_dir)
final_ir = usb / "guest-initramfs-hw11-fastboot.cpio.zst"
rootfs_tar = usb / "rootfs.tar"
boot_toml = usb / "cmu-boot.toml"
sums_file = usb / "SHA256SUMS"

def sha256_bytes(b: bytes) -> str:
    return hashlib.sha256(b).hexdigest()

def sha256_file(p: pathlib.Path) -> str:
    h = hashlib.sha256()
    with open(p, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()

def scan_cpio_streams(cpio_bytes: bytes, start_idx: int, targets: set[str], results: dict):
    p, ln, s_idx = 0, len(cpio_bytes), start_idx
    while p < ln:
        while p < ln and cpio_bytes[p] == 0:
            p += 1
        if p >= ln:
            break
        stream_base = p
        if cpio_bytes[p:p + 6] not in (b"070701", b"070702"):
            raise RuntimeError(f"Unexpected CPIO magic at offset {p}: {cpio_bytes[p:p+6]!r}")
        while p + 110 <= ln:
            hdr = cpio_bytes[p:p + 110]
            if hdr[0:6] not in (b"070701", b"070702"):
                raise RuntimeError(f"Bad CPIO entry magic at offset {p}: {hdr[0:6]!r}")
            mode = int(hdr[14:22], 16)
            filesize = int(hdr[54:62], 16)
            namesize = int(hdr[94:102], 16)
            name_start = p + 110
            name = cpio_bytes[name_start:name_start + namesize - 1].decode("utf-8", "replace")
            data_start = stream_base + (((name_start - stream_base) + namesize + 3) & ~3)
            data_end = data_start + filesize
            p = stream_base + (((data_end - stream_base) + 3) & ~3)
            if name == "TRAILER!!!":
                s_idx += 1
                break
            norm = name.lstrip("./")
            if norm in targets:
                results[norm].append((s_idx, oct(mode), filesize, sha256_bytes(cpio_bytes[data_start:data_end])))
    return s_idx

# 1. Extract expected base initramfs zstd length & exact SHA-256 of bin/mzdd, usr/bin/mzdctl, drive-diag.sh
base_raw = subprocess.check_output(["zstd", "-dc", base_tar])
base_ir_zst = None
with tarfile.open(fileobj=io.BytesIO(base_raw), mode="r:") as tf:
    for m in tf.getmembers():
        if m.isfile() and m.name.lstrip("./").endswith("initramfs/initramfs-hw11-fastboot.cpio.zst"):
            base_ir_zst = tf.extractfile(m).read()
            break
if base_ir_zst is None:
    raise RuntimeError(f"initramfs-hw11-fastboot.cpio.zst missing from {base_tar}")

base_targets = {"bin/mzdd", "usr/bin/mzdctl", "etc/mzd/init/drive-diag.sh"}
base_found = {t: [] for t in base_targets}
base_cpio = subprocess.check_output(["zstd", "-dc"], input=base_ir_zst)
scan_cpio_streams(base_cpio, 0, base_targets, base_found)
expected = {}
for t in sorted(base_targets):
    if len(base_found[t]) != 1:
        raise RuntimeError(f"Expected exactly 1 {t} in base initramfs, got {base_found[t]}")
    expected[t] = base_found[t][0][3]

# 2. Extract expected usr/bin/cprxd SHA-256 from cprxd layer tarball
cprxd_raw = subprocess.check_output(["zstd", "-dc", cprxd_tar])
cprxd_sha = None
with tarfile.open(fileobj=io.BytesIO(cprxd_raw), mode="r:") as tf:
    for m in tf.getmembers():
        if m.isfile() and m.name.lstrip("./").endswith("usr/bin/cprxd"):
            cprxd_sha = sha256_bytes(tf.extractfile(m).read())
            break
if cprxd_sha is None:
    raise RuntimeError(f"usr/bin/cprxd missing from {cprxd_tar}")
expected["usr/bin/cprxd"] = cprxd_sha

# 3. Expected bin/mzd-guest SHA-256 = built greenlightd-armhf
expected["bin/mzd-guest"] = sha256_bytes(pathlib.Path(guest_bin).read_bytes())

# 4. Scan ALL concatenated streams in final guest-initramfs-hw11-fastboot.cpio.zst
blob = final_ir.read_bytes()
all_targets = set(expected.keys())
found = {t: [] for t in all_targets}
lead_cpio = subprocess.check_output(["zstd", "-dc"], input=blob[:len(base_ir_zst)])
next_idx = scan_cpio_streams(lead_cpio, 0, all_targets, found)
ov_start = (len(base_ir_zst) + 3) & ~3
if ov_start < len(blob):
    scan_cpio_streams(blob[ov_start:], next_idx, all_targets, found)

print("=== Multi-Stream Initramfs Verification (5/5, 0 Duplicates) ===")
verified = {}
for k in sorted(expected.keys()):
    hits = found[k]
    if len(hits) != 1:
        raise RuntimeError(f"Expected EXACTLY 1 occurrence of {k} across all CPIO streams, got {hits}")
    s_idx, mode_oct, sz, got_sha = hits[0]
    if got_sha != expected[k]:
        raise RuntimeError(f"SHA mismatch for {k} in initramfs: got {got_sha}, expected {expected[k]}")
    verified[k] = got_sha
    print(f"  [PASS] initramfs {k:28s} stream={s_idx} mode={mode_oct} bytes={sz:>9d} sha256={got_sha}")

# 5. Verify rootfs.tar presence, [sha256].rootfs_tar in cmu-boot.toml, SHA256SUMS, and all 5 targets inside rootfs.tar!
if not rootfs_tar.is_file() or rootfs_tar.stat().st_size == 0:
    raise RuntimeError(f"rootfs.tar missing or empty in {live_usb_dir}")
rf_sha = sha256_file(rootfs_tar)

toml_text = boot_toml.read_text(encoding="utf-8")
m_toml = re.search(r'^rootfs_tar\s*=\s*"([0-9a-f]{64})"\s*$', toml_text, re.M)
if not m_toml or m_toml.group(1) != rf_sha:
    raise RuntimeError(f"cmu-boot.toml [sha256].rootfs_tar mismatch (got {m_toml.group(1) if m_toml else None!r}, actual {rf_sha})")

sums_text = sums_file.read_text(encoding="utf-8")
if f"{rf_sha}  rootfs.tar" not in sums_text.splitlines():
    raise RuntimeError(f"rootfs.tar ({rf_sha}) missing from SHA256SUMS")

rf_found: dict[str, list[tuple[str, int, str]]] = {t: [] for t in all_targets}
sh_ok = False
with tarfile.open(rootfs_tar, mode="r:") as tf:
    for m in tf.getmembers():
        norm = m.name.lstrip("./")
        if norm == "bin/sh" and (m.issym() or (m.isfile() and m.size > 0)):
            sh_ok = True
        if m.isfile() and norm in rf_found:
            data = tf.extractfile(m).read()
            rf_found[norm].append((oct(m.mode), len(data), sha256_bytes(data)))

if not sh_ok:
    raise RuntimeError("rootfs.tar sanity failed: bin/sh missing or empty (hardlink/symlink unpack bug)")

print(f"=== Two-Stage rootfs.tar Verification (5/5, 0 Duplicates, sha256={rf_sha}) ===")
for k in sorted(expected.keys()):
    hits = rf_found[k]
    if len(hits) != 1:
        raise RuntimeError(f"Expected EXACTLY 1 occurrence of {k} in rootfs.tar, got {hits}")
    mode_oct, sz, got_sha = hits[0]
    if got_sha != expected[k]:
        raise RuntimeError(f"SHA mismatch for {k} in rootfs.tar: got {got_sha}, expected {expected[k]}")
    print(f"  [PASS] rootfs.tar {k:27s} mode={mode_oct} bytes={sz:>9d} sha256={got_sha}")

verified["rootfs.tar"] = rf_sha
if receipt_json:
    pathlib.Path(receipt_json).write_text(json.dumps(verified, indent=2, sort_keys=True) + "\n")
PYEOF
}

run_pack_pass() {
  local label="$1"
  local src_dir="$2"
  local tgt_dir="$3"
  local dist_dir="$4"
  local offline_flag="$5"
  local run_checks="$6"

  echo "================================================================="
  echo "=== Build Pass: ${label} (src=${src_dir}) ==="
  echo "================================================================="
  rm -rf "$dist_dir"
  mkdir -p "$dist_dir" "$tgt_dir"

  (
    cd "$src_dir"
    export CARGO_TARGET_DIR="$tgt_dir"
    export RUSTFLAGS="-C target-cpu=cortex-a9 -C debuginfo=0 --remap-path-prefix=${src_dir}=/greenlight --remap-path-prefix=${tgt_dir}=/target --remap-path-prefix=${CARGO_HOME_EFF}=/cargo --remap-path-prefix=${RUSTUP_HOME_EFF}=/rustup --remap-path-prefix=/usr/local/cargo=/cargo --remap-path-prefix=/usr/local/rustup=/rustup"

    local cargo_args=(build --locked --release --target armv7-unknown-linux-gnueabihf -p greenlight-daemon --bin greenlightd)
    if [ "$offline_flag" = "1" ]; then
      cargo_args+=(--offline)
    fi
    cargo "${cargo_args[@]}"

    cp "${tgt_dir}/armv7-unknown-linux-gnueabihf/release/greenlightd" "${dist_dir}/greenlightd-armhf"
    chmod 0755 "${dist_dir}/greenlightd-armhf"

    if [ "$run_checks" = "1" ]; then
      check_elf_abi_and_gates "$src_dir" "$EFF_LOCK_PATH" "${dist_dir}/greenlightd-armhf"
    fi

    # Pass A: stage merged 3-stream guest-initramfs so rootfs_tree contains exact base+cprxd+guest files
    local stage_ir="${dist_dir}/stage-ir"
    local rootfs_tree="${dist_dir}/rootfs-tree"
    rm -rf "$stage_ir" "$rootfs_tree"
    local stage_out
    stage_out="$(mzd-pack pack \
      --format live-usb \
      --guest "${src_dir}/mzd-guest.toml" \
      --lock "$EFF_LOCK_PATH" \
      --base "$EFF_BASE_PATH" \
      --layer "cprxd=${EFF_CPRXD_PATH}" \
      --binary "${dist_dir}/greenlightd-armhf" \
      --out "$stage_ir" 2>&1)" || {
      printf '%s\n' "$stage_out" >&2
      exit 1
    }
    materialize_rootfs_dir \
      "$EFF_BASE_PATH" \
      "${stage_ir}/guest-initramfs-hw11-fastboot.cpio.zst" \
      "$rootfs_tree"
    rm -rf "$stage_ir"

    # Pass B: canonical mzd-pack with --rootfs-dir (TarTreePolicy::OsRootfs -> rootfs.tar + [sha256].rootfs_tar)
    local pack_out
    pack_out="$(mzd-pack pack \
      --format live-usb \
      --guest "${src_dir}/mzd-guest.toml" \
      --lock "$EFF_LOCK_PATH" \
      --base "$EFF_BASE_PATH" \
      --layer "cprxd=${EFF_CPRXD_PATH}" \
      --binary "${dist_dir}/greenlightd-armhf" \
      --rootfs-dir "$rootfs_tree" \
      --out "${dist_dir}/live-usb" 2>&1)" || {
      printf '%s\n' "$pack_out" >&2
      exit 1
    }
    rm -rf "$rootfs_tree"
    printf '%s\n' "$pack_out"
    if printf '%s\n' "$pack_out" | grep -q 'MZD_COMPAT_WARN'; then
      echo "ERROR: unexpected MZD_COMPAT_WARN from mzd-pack pack" >&2
      exit 1
    fi

    mzd-pack verify --dir "${dist_dir}/live-usb"

    if [ "$run_checks" = "1" ]; then
      (cd "${dist_dir}/live-usb" && sha256sum -c SHA256SUMS)
      for req in cmu-boot.toml zImage mzd-stage1.bin stage2-overlay.cpio.gz slot-initramfs-hw11.cpio.lz4 guest-initramfs-hw11-fastboot.cpio.zst rootfs.tar SHA256SUMS; do
        [ -s "${dist_dir}/live-usb/${req}" ] || {
          echo "ERROR: missing required Live-USB/Two-Stage payload: ${req}" >&2
          exit 1
        }
      done
      verify_multistream_initramfs_and_rootfs \
        "$EFF_BASE_PATH" \
        "$EFF_CPRXD_PATH" \
        "${dist_dir}/greenlightd-armhf" \
        "${dist_dir}/live-usb" \
        "${dist_dir}/embedded-sha256.json"
    fi

    # Deterministic USTAR + single-threaded zstd archive (bit-identical across local & CI)
    (
      cd "${dist_dir}/live-usb"
      LC_ALL=C ls -A1 | LC_ALL=C sort \
        | tar --format=ustar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner -T - -cf - \
        | zstd -19 -T1 --no-progress -o "${dist_dir}/greenlight-${RELEASE_VERSION}-live-usb.tar.zst"
    )
    chmod 0644 "${dist_dir}/greenlight-${RELEASE_VERSION}-live-usb.tar.zst"

    # Round-trip unpack check on .tar.zst (and optional .zip)
    if [ "$run_checks" = "1" ]; then
      rm -rf /tmp/rt-tar
      mkdir -p /tmp/rt-tar
      zstd -dc "${dist_dir}/greenlight-${RELEASE_VERSION}-live-usb.tar.zst" | tar -xf - -C /tmp/rt-tar
      (cd /tmp/rt-tar && sha256sum -c SHA256SUMS >/dev/null)
      rm -rf /tmp/rt-tar
      echo "[PASS] Round-trip greenlight-${RELEASE_VERSION}-live-usb.tar.zst SHA256SUMS verified"
    fi

    if [ "$run_checks" = "1" ] && [ "$MAKE_ZIP" = "1" ]; then
      python3 - "${dist_dir}/live-usb" "${dist_dir}/greenlight-${RELEASE_VERSION}-live-usb.zip" <<'PYEOF'
import os, pathlib, sys, zipfile
usb_dir = pathlib.Path(sys.argv[1])
zip_path = pathlib.Path(sys.argv[2])
entries = sorted((p for p in usb_dir.rglob("*") if p.is_file()), key=lambda p: p.relative_to(usb_dir).as_posix())
with zipfile.ZipFile(zip_path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
    for p in entries:
        rel = p.relative_to(usb_dir).as_posix()
        zi = zipfile.ZipInfo(filename=rel, date_time=(1980, 1, 1, 0, 0, 0))
        zi.external_attr = 0o644 << 16
        zf.writestr(zi, p.read_bytes())
os.chmod(zip_path, 0o644)
PYEOF
      rm -rf /tmp/rt-zip
      mkdir -p /tmp/rt-zip
      python3 -c 'import sys, zipfile; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])' \
        "${dist_dir}/greenlight-${RELEASE_VERSION}-live-usb.zip" /tmp/rt-zip
      (cd /tmp/rt-zip && sha256sum -c SHA256SUMS >/dev/null)
      rm -rf /tmp/rt-zip
      echo "[PASS] Round-trip greenlight-${RELEASE_VERSION}-live-usb.zip SHA256SUMS verified"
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
  for artifact in "greenlightd-armhf" "greenlight-${RELEASE_VERSION}-live-usb.tar.zst"; do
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
CONTAINER_EOF

END_TS="$(date +%s)"
ELAPSED="$((END_TS - START_TS))"
echo "=== Build Complete (${ELAPSED}s) -> ${OUT_DIR} ==="
cat "${OUT_DIR}/greenlight-SHA256SUMS.txt"

# Optional --serve publishing (host-side preview directory)
if [[ "$SERVE_MODE" -eq 1 ]]; then
  SERVE_DIR="${SERVE_DIR:-${HOME}/.local/share/mini-preview/greenlight-usb}"
  mkdir -p "$SERVE_DIR"
  SERVE_DIR="$(cd "$SERVE_DIR" && pwd -P)"
  ZST_NAME="greenlight-${VERSION}-live-usb.tar.zst"
  ZIP_NAME="greenlight-${VERSION}-live-usb.zip"
  rm -f "${SERVE_DIR}"/greenlight-*-live-usb.tar.zst "${SERVE_DIR}"/greenlight-*-live-usb.zip
  cp -f "${OUT_DIR}/${ZST_NAME}" "${SERVE_DIR}/${ZST_NAME}"
  cp -f "${OUT_DIR}/${ZIP_NAME}" "${SERVE_DIR}/${ZIP_NAME}"
  ZST_SHA="$(hash_file "${SERVE_DIR}/${ZST_NAME}")"
  ZIP_SHA="$(hash_file "${SERVE_DIR}/${ZIP_NAME}")"
  printf '%s  %s\n%s  %s\n' "$ZST_SHA" "$ZST_NAME" "$ZIP_SHA" "$ZIP_NAME" > "${SERVE_DIR}/SHA256SUMS.txt"

  python3 - "$SERVE_DIR" "$VERSION" "$ZST_NAME" "$ZIP_NAME" "$ZST_SHA" "$ZIP_SHA" \
    "${OUT_DIR}/greenlight-${VERSION}-embedded-sha256.json" <<'PYEOF'
import json, pathlib, sys
serve_dir = pathlib.Path(sys.argv[1])
version, zst_name, zip_name, zst_sha, zip_sha, emb_path = sys.argv[2:8]
zst_mb = (serve_dir / zst_name).stat().st_size / (1024 * 1024)
zip_mb = (serve_dir / zip_name).stat().st_size / (1024 * 1024)
embedded = {}
ep = pathlib.Path(emb_path)
if ep.is_file():
    embedded = json.loads(ep.read_text(encoding="utf-8"))
rows = [
    f"<tr><td>{zip_name}</td><td><code>{zip_sha}</code></td></tr>",
    f"<tr><td>{zst_name}</td><td><code>{zst_sha}</code></td></tr>",
]
for k in sorted(embedded):
    rows.append(f"<tr><td>{k}</td><td><code>{embedded[k]}</code></td></tr>")
html = f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Greenlight OS {version} — Live-USB Bundle</title>
<style>
  body {{ font-family: -apple-system, BlinkMacSystemFont, sans-serif; background:#0b0f17; color:#e5ecf6; max-width:860px; margin:32px auto; padding:0 20px; line-height:1.5; }}
  .card {{ background:#131b29; border:1px solid #243248; border-radius:12px; padding:18px 20px; margin:16px 0; }}
  .btn {{ display:inline-block; background:#2563eb; color:#fff; text-decoration:none; font-weight:600; padding:10px 16px; border-radius:8px; margin-right:10px; margin-top:6px; }}
  .btn.sec {{ background:#1e293b; border:1px solid #334155; }}
  code, pre {{ font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size:0.86rem; background:#0a0e16; border:1px solid #1f2b3e; border-radius:6px; }}
  code {{ padding:2px 5px; }} pre {{ padding:12px; overflow-x:auto; }}
  table {{ width:100%; border-collapse:collapse; font-size:0.86rem; }}
  th, td {{ text-align:left; padding:7px 8px; border-bottom:1px solid #1f2b3e; word-break:break-all; }}
</style>
</head>
<body>
  <h1>Greenlight OS {version} — Verified Live-USB Bundle</h1>
  <p>mzd-check 4/4 PASS &middot; mzd-pack verify PASS &middot; 5/5 embedded binary SHA-256 verified &middot; Zero duplicate CPIO entries</p>
  <div class="card">
    <h2 style="margin-top:0">Direct Downloads</h2>
    <a class="btn" href="{zip_name}" download>Download ZIP ({zip_mb:.1f} MiB)</a>
    <a class="btn sec" href="{zst_name}" download>Download .tar.zst ({zst_mb:.1f} MiB)</a>
    <a class="btn sec" href="SHA256SUMS.txt" download>SHA256SUMS.txt</a>
  </div>
  <div class="card">
    <h2 style="margin-top:0">Verified Component Receipts</h2>
    <table>
      <tr><th>Artifact / Embedded Path</th><th>SHA-256</th></tr>
      {''.join(rows)}
    </table>
  </div>
</body>
</html>
"""
(serve_dir / "index.html").write_text(html, encoding="utf-8")
PYEOF

  PREVIEW_HOST="${PREVIEW_HOST:-$(hostname)}"
  PREVIEW_PORT="${PREVIEW_PORT:-8787}"
  SERVE_SLUG="$(basename "$SERVE_DIR")"
  echo "=== Published Live-USB Preview ==="
  echo "  Directory: ${SERVE_DIR}"
  echo "  Index:     http://${PREVIEW_HOST}:${PREVIEW_PORT}/${SERVE_SLUG}/"
  echo "  ZIP:       http://${PREVIEW_HOST}:${PREVIEW_PORT}/${SERVE_SLUG}/${ZIP_NAME}"
  echo "  TAR.ZST:   http://${PREVIEW_HOST}:${PREVIEW_PORT}/${SERVE_SLUG}/${ZST_NAME}"
fi
