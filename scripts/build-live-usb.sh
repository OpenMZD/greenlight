#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Single-source-of-truth ARMv7 cross-build, mzd-check 4/4, and deterministic Live-USB builder
# for Greenlight OS, invoked identically by local dev, GitHub Actions CI, and Releases.
#
# Usage:
#   ./scripts/build-live-usb.sh [options]
#
# Options:
#   --ci                     Fail-closed CI/Release mode (forbids --local-*, --serve, --diag, --fast)
#   --elf-only               Build/verify ARMv7 greenlightd ELF + clippy + mzd-check 4/4 only
#   --repro                  Two clean independent passes + byte-for-byte cmp verification (strict zstd -19 -T1)
#   --fast                   Use fast multi-threaded zstd -3 -T0 (default for local dev; forbidden in CI/repro)
#   --strict-zstd            Force deterministic single-threaded zstd -19 -T1 for local dev builds
#   --version <ver>          Release/bundle version (X.Y.Z[-prerelease])
#   --out-dir <dir>          Output directory (default: <repo>/dist; never /tmp on macOS)
#   --meta-out <file>        Optional path to write KEY=VALUE metadata (KIT_VERSION, CPRXD_VERSION)
#   --zip                    Also build flat .zip + round-trip verify SHA256SUMS
#   --diag                   Arm empty MZD_DRIVE_DIAG sentinel at Live-USB root (forbidden with --ci / --elf-only)
#   --serve [dir]            Publish .zip, .tar.zst, SHA256SUMS.txt & index.html (implies --zip)
#   --local-mzd-kit <dir>    Patch local mzd-kit ARMv7 mzdd+mzdctl+drive-diag.sh into base
#   --local-cprxd <dir>      Build & bundle local cprxd ARMv7 layer (packaged inside Linux Docker)
#   --clean                  Remove warm greenlight-cargo-target-armhf Docker volume first
#   -h, --help               Show this help

set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd -P)"
LIB_DIR="${SCRIPT_DIR}/lib"
DOCKERFILE="${SCRIPT_DIR}/Dockerfile.armhf"
LOCK_FILE="${ROOT_DIR}/mzd-kit.lock"

CI_MODE=0
ELF_ONLY=0
REPRO_MODE=0
FORCE_FAST_ZSTD=0
FORCE_STRICT_ZSTD=0
MAKE_ZIP=0
DIAG_MODE=0
SERVE_MODE=0
SERVE_DIR=""
CLEAN_TARGET=0
VERSION=""
OUT_DIR=""
META_OUT=""
LOCAL_MZD_KIT=""
LOCAL_CPRXD=""
CARGO_CACHE_DIR="${GREENLIGHT_CARGO_CACHE_DIR:-}"
# Soft binary size cap (6 MiB; raised from 4 MiB after linking pure-Rust greenlight-sync TLS/Companion/ssh-auth).
MAX_BINARY_BYTES="${MAX_BINARY_BYTES:-6291456}"
BUNDLE_CACHE_DIR="${MZD_BUNDLE_CACHE_DIR:-${XDG_CACHE_HOME:-${HOME}/.cache}/mzd-build}"

usage() {
  awk 'NR==1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "$0" >&2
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
    --fast)
      FORCE_FAST_ZSTD=1
      shift
      ;;
    --strict-zstd)
      FORCE_STRICT_ZSTD=1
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
    --diag)
      DIAG_MODE=1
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

# Track whether caller explicitly pinned SOURCE_DATE_EPOCH for a reproducible local build
USER_SOURCE_DATE_EPOCH_SET=0
if [[ -n "${SOURCE_DATE_EPOCH:-}" ]]; then
  USER_SOURCE_DATE_EPOCH_SET=1
fi

# Fail-closed flag invariants
if [[ "$FORCE_FAST_ZSTD" -eq 1 && "$FORCE_STRICT_ZSTD" -eq 1 ]]; then
  echo "ERROR: --fast cannot be combined with --strict-zstd" >&2
  exit 2
fi
if [[ "$FORCE_FAST_ZSTD" -eq 1 ]]; then
  if [[ "$CI_MODE" -eq 1 || "$REPRO_MODE" -eq 1 || "${GITHUB_ACTIONS:-}" == "true" || "$USER_SOURCE_DATE_EPOCH_SET" -eq 1 ]]; then
    echo "ERROR: --fast cannot be combined with --ci, --repro, GITHUB_ACTIONS=true, or explicit SOURCE_DATE_EPOCH" >&2
    exit 2
  fi
fi
if [[ "$CI_MODE" -eq 1 ]]; then
  if [[ -n "$LOCAL_MZD_KIT" || -n "$LOCAL_CPRXD" || "$SERVE_MODE" -eq 1 || "$DIAG_MODE" -eq 1 ]]; then
    echo "ERROR: --ci forbids --local-mzd-kit, --local-cprxd, --serve, and --diag" >&2
    exit 2
  fi
fi
if [[ "$ELF_ONLY" -eq 1 ]]; then
  if [[ "$MAKE_ZIP" -eq 1 || "$SERVE_MODE" -eq 1 || -n "$LOCAL_MZD_KIT" || -n "$LOCAL_CPRXD" || "$REPRO_MODE" -eq 1 || "$DIAG_MODE" -eq 1 || "$FORCE_FAST_ZSTD" -eq 1 || "$FORCE_STRICT_ZSTD" -eq 1 ]]; then
    echo "ERROR: --elf-only cannot be combined with --zip, --serve, --local-*, --repro, --diag, --fast, or --strict-zstd" >&2
    exit 2
  fi
fi

# Use fast multi-threaded zstd -3 -T0 for local dev builds; keep strict reproducible zstd -19 -T1
# whenever --ci, --repro, --strict-zstd, GITHUB_ACTIONS=true, or explicit SOURCE_DATE_EPOCH is active.
if [[ "$FORCE_STRICT_ZSTD" -eq 1 || "$CI_MODE" -eq 1 || "$REPRO_MODE" -eq 1 || "${GITHUB_ACTIONS:-}" == "true" || "$USER_SOURCE_DATE_EPOCH_SET" -eq 1 ]]; then
  FAST_ZSTD=0
else
  FAST_ZSTD=1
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

if ! grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$' <<< "$VERSION"; then
  echo "ERROR: invalid --version '${VERSION}' (expected X.Y.Z[-prerelease])" >&2
  exit 2
fi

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

if [[ -z "${SOURCE_DATE_EPOCH:-}" ]]; then
  RAW_SOURCE_DATE_EPOCH="$(git -C "${ROOT_DIR}" log -1 --format=%ct 2>/dev/null || true)"
else
  RAW_SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH}"
fi
SOURCE_DATE_EPOCH="$(normalize_source_date_epoch "${RAW_SOURCE_DATE_EPOCH}")"
export SOURCE_DATE_EPOCH

hash_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}

canonicalize_path() {
  python3 -B -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$1"
}

reject_tmp_mount() {
  local p="$1"
  local label="$2"
  [[ "$(uname -s)" == "Darwin" ]] || return 0
  case "$p" in
    /tmp|/tmp/*|/private/tmp|/private/tmp/*)
      echo "ERROR: refusing to Docker bind-mount ${label} under /tmp (${p}) on macOS/Colima; use a directory under \$HOME or <repo>/dist" >&2
      exit 2
      ;;
  esac
}

# Validate canonical --out-dir BEFORE mkdir -p so rejected /tmp paths are never created on disk
OUT_DIR="${OUT_DIR:-${ROOT_DIR}/dist}"
OUT_DIR_CANON="$(canonicalize_path "$OUT_DIR")"
reject_tmp_mount "$OUT_DIR_CANON" "--out-dir"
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
LOCK_ENV="$(python3 -B "${LIB_DIR}/lockfile.py" "$LOCK_FILE")"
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

# Content-hashed pinned Docker builder image (zero stale :latest drift)
DOCKERFILE_SHA12="$(hash_file "$DOCKERFILE" | cut -c1-12)"
IMAGE="${GREENLIGHT_ARMHF_IMAGE:-greenlight-armhf:${DOCKERFILE_SHA12}}"

if ! docker image inspect "$IMAGE" >/dev/null 2>&1; then
  echo "=== Building pinned ARMv7 builder image ${IMAGE} from scripts/Dockerfile.armhf ==="
  docker build -f "$DOCKERFILE" -t "$IMAGE" "$SCRIPT_DIR"
fi

if [[ -n "$CARGO_CACHE_DIR" ]]; then
  CARGO_CACHE_CANON="$(canonicalize_path "$CARGO_CACHE_DIR")"
  reject_tmp_mount "$CARGO_CACHE_CANON" "GREENLIGHT_CARGO_CACHE_DIR"
  mkdir -p "${CARGO_CACHE_DIR}/registry" "${CARGO_CACHE_DIR}/git" "${CARGO_CACHE_DIR}/target"
  CARGO_CACHE_DIR="$(cd "$CARGO_CACHE_DIR" && pwd -P)"
  reject_tmp_mount "$CARGO_CACHE_DIR" "GREENLIGHT_CARGO_CACHE_DIR"
  if [[ "$CLEAN_TARGET" -eq 1 ]]; then
    echo "=== Cleaning host Cargo target cache ${CARGO_CACHE_DIR}/target ==="
    rm -rf "${CARGO_CACHE_DIR}/target"
    mkdir -p "${CARGO_CACHE_DIR}/target"
  fi
  CARGO_REGISTRY_MOUNT="${CARGO_CACHE_DIR}/registry"
  CARGO_GIT_MOUNT="${CARGO_CACHE_DIR}/git"
  CARGO_TARGET_MOUNT="${CARGO_CACHE_DIR}/target"
else
  if [[ "$CLEAN_TARGET" -eq 1 ]]; then
    echo "=== Cleaning warm target volume greenlight-cargo-target-armhf ==="
    docker volume rm -f greenlight-cargo-target-armhf >/dev/null 2>&1 || true
  fi

  # Ensure shared/warm named Docker volumes exist
  for vol in mzd-cargo-registry mzd-cargo-git greenlight-cargo-target-armhf; do
    docker volume create "$vol" >/dev/null
  done
  CARGO_REGISTRY_MOUNT="mzd-cargo-registry"
  CARGO_GIT_MOUNT="mzd-cargo-git"
  CARGO_TARGET_MOUNT="greenlight-cargo-target-armhf"
fi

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

LOCAL_MZDD_PREBUILT=0

# Only prepare /bundle-cache and local overrides when packing Live-USB (not --elf-only)
if [[ "$ELF_ONLY" -eq 0 ]]; then
  BUNDLE_CACHE_CANON="$(canonicalize_path "$BUNDLE_CACHE_DIR")"
  reject_tmp_mount "$BUNDLE_CACHE_CANON" "MZD_BUNDLE_CACHE_DIR"
  mkdir -p "$BUNDLE_CACHE_DIR"
  BUNDLE_CACHE_DIR="$(cd "$BUNDLE_CACHE_DIR" && pwd -P)"
  reject_tmp_mount "$BUNDLE_CACHE_DIR" "MZD_BUNDLE_CACHE_DIR"

  fetch_verified_bundle \
    "$BASE_BUNDLE" \
    "https://github.com/aeharding/mzd-kit/releases/download/v${KIT_VERSION}/${BASE_BUNDLE}" \
    "$BASE_SHA256"

  # Always verify & cache locked cprxd bundle (also supplies canonical etc/mzd/services.d/cprxd.sh for --local-cprxd)
  fetch_verified_bundle \
    "$CPRXD_BUNDLE" \
    "https://github.com/aeharding/cprxd/releases/download/v${CPRXD_VERSION}/${CPRXD_BUNDLE}" \
    "$CPRXD_SHA256"

  if [[ -n "$LOCAL_MZD_KIT" || -n "$LOCAL_CPRXD" ]]; then
    LOCAL_STAGE_DIR="${OUT_DIR}/.local-stage-$$"
    mkdir -p "$LOCAL_STAGE_DIR"
  fi

  # Cross-compile local cprxd ARMv7 binary via cprxd's own pinned Docker builder (libdbus-1-dev:armhf);
  # layer packaging + ABI check + etc/mzd/services.d/cprxd.sh bundling runs inside our pinned Linux container.
  if [[ -n "$LOCAL_CPRXD" ]]; then
    echo "=== Cross-compiling local cprxd ARMv7 binary from ${LOCAL_CPRXD} ==="
    if [[ ! -x "${LOCAL_CPRXD}/scripts/build-armhf.sh" || ! -x "${LOCAL_CPRXD}/scripts/package-layer.sh" ]]; then
      echo "ERROR: ${LOCAL_CPRXD}/scripts/{build-armhf.sh,package-layer.sh} must exist and be executable" >&2
      exit 1
    fi
    if grep -q -- '--out-dir' "${LOCAL_CPRXD}/scripts/build-armhf.sh"; then
      CPRXD_BUILD_ARGS=(--out-dir "${LOCAL_STAGE_DIR}")
      [[ "$CLEAN_TARGET" -eq 1 ]] && CPRXD_BUILD_ARGS+=(--clean)
      "${LOCAL_CPRXD}/scripts/build-armhf.sh" "${CPRXD_BUILD_ARGS[@]}"
    else
      "${LOCAL_CPRXD}/scripts/build-armhf.sh" "${LOCAL_STAGE_DIR}/cprxd-armhf"
    fi
    [[ -s "${LOCAL_STAGE_DIR}/cprxd-armhf" ]] || {
      echo "ERROR: local cprxd binary was not produced at ${LOCAL_STAGE_DIR}/cprxd-armhf" >&2
      exit 1
    }
  fi

  # Optional host-side mzd-kit prebuild helper if present
  if [[ -n "$LOCAL_MZD_KIT" && -x "${LOCAL_MZD_KIT}/scripts/build-armhf-bins.sh" ]]; then
    echo "=== Building local mzd-kit ARMv7 bins via ${LOCAL_MZD_KIT}/scripts/build-armhf-bins.sh ==="
    MZD_KIT_BUILD_ARGS=(--targets "mzdd,mzdctl" --out-dir "${LOCAL_STAGE_DIR}")
    [[ "$CLEAN_TARGET" -eq 1 ]] && MZD_KIT_BUILD_ARGS+=(--clean)
    "${LOCAL_MZD_KIT}/scripts/build-armhf-bins.sh" "${MZD_KIT_BUILD_ARGS[@]}"
    if [[ -s "${LOCAL_STAGE_DIR}/mzdd" && -s "${LOCAL_STAGE_DIR}/mzdctl" ]]; then
      LOCAL_MZDD_PREBUILT=1
    else
      echo "ERROR: build-armhf-bins.sh must emit matched mzdd and mzdctl in ${LOCAL_STAGE_DIR}" >&2
      exit 1
    fi
  fi
fi

# Assemble Docker bind mounts (source strictly :ro; named volumes or host dir for Cargo cache)
DOCKER_ARGS=(
  run --rm
  -v "${ROOT_DIR}:/src:ro"
  -v "${OUT_DIR}:/out:rw"
  -v "${CARGO_REGISTRY_MOUNT}:/usr/local/cargo/registry"
  -v "${CARGO_GIT_MOUNT}:/usr/local/cargo/git"
  -v "${CARGO_TARGET_MOUNT}:/cache/target"
  -e "CI_MODE=${CI_MODE}"
  -e "ELF_ONLY=${ELF_ONLY}"
  -e "REPRO_MODE=${REPRO_MODE}"
  -e "FAST_ZSTD=${FAST_ZSTD}"
  -e "GITHUB_ACTIONS=${GITHUB_ACTIONS:-}"
  -e "MAKE_ZIP=${MAKE_ZIP}"
  -e "DIAG_MODE=${DIAG_MODE}"
  -e "RELEASE_VERSION=${VERSION}"
  -e "SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH}"
  -e "MAX_BINARY_BYTES=${MAX_BINARY_BYTES}"
  -e "KIT_VERSION=${KIT_VERSION}"
  -e "LOCK_PROFILE=${LOCK_PROFILE}"
  -e "BASE_BUNDLE=${BASE_BUNDLE}"
  -e "BASE_SHA256=${BASE_SHA256}"
  -e "CPRXD_VERSION=${CPRXD_VERSION}"
  -e "CPRXD_BUNDLE=${CPRXD_BUNDLE}"
  -e "CPRXD_SHA256=${CPRXD_SHA256}"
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
if [[ -n "$LOCAL_CPRXD" ]]; then
  DOCKER_ARGS+=(-v "${LOCAL_CPRXD}:/local-cprxd:ro")
fi
if [[ -n "$LOCAL_STAGE_DIR" ]]; then
  DOCKER_ARGS+=(-v "${LOCAL_STAGE_DIR}:/local-stage:rw")
fi

START_TS="$(date +%s)"
docker "${DOCKER_ARGS[@]}" "$IMAGE" bash /src/scripts/lib/build-armhf-inner.sh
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

  python3 -B "${LIB_DIR}/publish_bundle.py" render-index \
    "$SERVE_DIR" "$VERSION" "$ZST_NAME" "$ZIP_NAME" "$ZST_SHA" "$ZIP_SHA" \
    "${OUT_DIR}/greenlight-${VERSION}-embedded-sha256.json"

  PREVIEW_HOST="${PREVIEW_HOST:-$(hostname)}"
  PREVIEW_PORT="${PREVIEW_PORT:-8787}"
  SERVE_SLUG="$(basename "$SERVE_DIR")"
  echo "=== Published Live-USB Preview ==="
  echo "  Directory: ${SERVE_DIR}"
  echo "  Index:     http://${PREVIEW_HOST}:${PREVIEW_PORT}/${SERVE_SLUG}/"
  echo "  ZIP:       http://${PREVIEW_HOST}:${PREVIEW_PORT}/${SERVE_SLUG}/${ZIP_NAME}"
  echo "  TAR.ZST:   http://${PREVIEW_HOST}:${PREVIEW_PORT}/${SERVE_SLUG}/${ZST_NAME}"
fi
