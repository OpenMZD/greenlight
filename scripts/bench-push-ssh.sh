#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Rapid bench iteration helper for Greenlight OS over standing all-interface Developer Mode SSH.
#
# Streams a verified ARMv7 greenlightd ELF over a single SSH connection into tmpfs on the CMU,
# verifies exact byte count and SHA-256, atomically swaps /bin/mzd-guest via tmpfs bind-mount
# (zero internal eMMC p4 writes; reboot restores the installed image), and restarts mzd-guest
# via the Layer-1 supervisor while waiting for /run/mzd/healthy to clear and return.
#
# Operational caveats:
# - Installed p4 CMUs run supervise.sh with --crash-rescue-stock (3 exits with uptime < 30 s
#   inside 30 s trigger mzd-boot recovery / kexec-stock, and repeated rapid exits back off up
#   to 15 s). Leave >= 30 s between restarts or pass --wait-healthy 30 when iterating rapidly.
# - On Live-USB Try boots with RAM-only ephemeral SSH keys, restarting mzd-guest restarts
#   standing sshd so subsequent SSH connections may require re-approval on screen.
#
# Usage:
#   ./scripts/bench-push-ssh.sh --host <cmu-ip-or-host> [options]
#
# Options:
#   -H, --host <host>          Target CMU IPv4 or hostname (or set CMU_SSH_HOST)
#   -u, --user <user>          SSH username (default: root, or CMU_SSH_USER)
#   -p, --port <port>          SSH TCP port (default: 22, or CMU_SSH_PORT)
#   -i, --identity <path>      SSH private key path (optional; or CMU_SSH_KEY)
#       --known-hosts <path>   Explicit known_hosts file (default: OpenSSH default)
#       --ephemeral-host-key   Opt-in for Live-USB boots with per-boot ephemeral SSH host keys
#       --binary <path>        Pre-built ARMv7 greenlightd ELF to push (default: dist/greenlightd-armhf)
#       --build                Build ARMv7 greenlightd via scripts/build-live-usb.sh --elf-only first
#       --out-dir <dir>        Output directory for --build (default: <repo>/dist/bench-ssh)
#       --remote-bin <path>    Canonical target binary path on CMU (default: /bin/mzd-guest)
#       --wait-healthy <sec>   Seconds to wait for respawn and /run/mzd/healthy (default: 15; 0 skips)
#       --no-restart           Stage and swap binary without restarting mzd-guest
#       --dry-run              Validate args and ELF locally and print the SSH plan without connecting
#   -h, --help                 Show this help

set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd -P)"

SSH_HOST="${CMU_SSH_HOST:-}"
SSH_USER="${CMU_SSH_USER:-root}"
SSH_PORT="${CMU_SSH_PORT:-22}"
SSH_IDENTITY="${CMU_SSH_KEY:-}"
KNOWN_HOSTS_FILE=""
EPHEMERAL_HOST_KEY=0
BIN_PATH=""
BUILD_FIRST=0
OUT_DIR=""
REMOTE_BIN="/bin/mzd-guest"
WAIT_HEALTHY=15
DO_RESTART=1
DRY_RUN=0

usage() {
  awk 'NR==1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "$0" >&2
  exit "${1:-2}"
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    -H|--host)
      [[ $# -ge 2 ]] || usage 2
      SSH_HOST="$2"
      shift 2
      ;;
    -u|--user)
      [[ $# -ge 2 ]] || usage 2
      SSH_USER="$2"
      shift 2
      ;;
    -p|--port)
      [[ $# -ge 2 ]] || usage 2
      SSH_PORT="$2"
      shift 2
      ;;
    -i|--identity)
      [[ $# -ge 2 ]] || usage 2
      SSH_IDENTITY="$2"
      shift 2
      ;;
    --known-hosts)
      [[ $# -ge 2 ]] || usage 2
      KNOWN_HOSTS_FILE="$2"
      shift 2
      ;;
    --ephemeral-host-key)
      EPHEMERAL_HOST_KEY=1
      shift
      ;;
    --binary)
      [[ $# -ge 2 ]] || usage 2
      BIN_PATH="$2"
      shift 2
      ;;
    --build)
      BUILD_FIRST=1
      shift
      ;;
    --out-dir)
      [[ $# -ge 2 ]] || usage 2
      OUT_DIR="$2"
      shift 2
      ;;
    --remote-bin)
      [[ $# -ge 2 ]] || usage 2
      REMOTE_BIN="$2"
      shift 2
      ;;
    --wait-healthy)
      [[ $# -ge 2 ]] || usage 2
      WAIT_HEALTHY="$2"
      shift 2
      ;;
    --no-restart)
      DO_RESTART=0
      shift
      ;;
    --dry-run)
      DRY_RUN=1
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

# Fail-closed argument validation (no option injection or non-canonical/unsafe paths)
if [[ -z "$SSH_HOST" ]]; then
  echo "ERROR: missing target host (pass --host <cmu-ip-or-host> or set CMU_SSH_HOST)" >&2
  exit 2
fi
if [[ "$SSH_HOST" == -* ]] || ! grep -Eq '^[A-Za-z0-9.:_-]+$' <<< "$SSH_HOST"; then
  echo "ERROR: invalid --host value: ${SSH_HOST}" >&2
  exit 2
fi
if [[ "$SSH_USER" == -* ]] || ! grep -Eq '^[A-Za-z0-9._-]+$' <<< "$SSH_USER"; then
  echo "ERROR: invalid --user value: ${SSH_USER}" >&2
  exit 2
fi
if ! grep -Eq '^[0-9]+$' <<< "$SSH_PORT" || (( 10#$SSH_PORT < 1 || 10#$SSH_PORT > 65535 )); then
  echo "ERROR: invalid --port value: ${SSH_PORT} (expected 1..65535)" >&2
  exit 2
fi
SSH_PORT="$((10#$SSH_PORT))"

if ! grep -Eq '^[0-9]+$' <<< "$WAIT_HEALTHY" || (( 10#$WAIT_HEALTHY > 120 )); then
  echo "ERROR: invalid --wait-healthy value: ${WAIT_HEALTHY} (expected 0..120)" >&2
  exit 2
fi
WAIT_HEALTHY="$((10#$WAIT_HEALTHY))"

if ! grep -Eq '^/[A-Za-z0-9._/-]+$' <<< "$REMOTE_BIN" \
  || [[ "$REMOTE_BIN" == *".."* || "$REMOTE_BIN" == *"//"* || "$REMOTE_BIN" == *"/./"* || "$REMOTE_BIN" == *"/." || "$REMOTE_BIN" == */ ]]; then
  echo "ERROR: invalid or non-canonical --remote-bin path: ${REMOTE_BIN}" >&2
  exit 2
fi

if [[ "$BUILD_FIRST" -eq 1 && -n "$BIN_PATH" ]]; then
  echo "ERROR: --build cannot be combined with --binary" >&2
  exit 2
fi
if [[ "$EPHEMERAL_HOST_KEY" -eq 1 && -n "$KNOWN_HOSTS_FILE" ]]; then
  echo "ERROR: --ephemeral-host-key cannot be combined with --known-hosts" >&2
  exit 2
fi
if [[ -n "$SSH_IDENTITY" && ( ! -f "$SSH_IDENTITY" || ! -r "$SSH_IDENTITY" ) ]]; then
  echo "ERROR: SSH identity file not readable: ${SSH_IDENTITY}" >&2
  exit 2
fi

if [[ "$BUILD_FIRST" -eq 1 ]]; then
  OUT_DIR="${OUT_DIR:-${ROOT_DIR}/dist/bench-ssh}"
  if [[ "$DRY_RUN" -eq 1 ]]; then
    BIN_PATH="${OUT_DIR}/greenlightd-armhf"
  else
    echo "=== Building ARMv7 greenlightd (--elf-only -> ${OUT_DIR}) ==="
    "${SCRIPT_DIR}/build-live-usb.sh" --elf-only --out-dir "$OUT_DIR"
    BIN_PATH="${OUT_DIR}/greenlightd-armhf"
  fi
elif [[ -z "$BIN_PATH" ]]; then
  BIN_PATH="${ROOT_DIR}/dist/greenlightd-armhf"
fi

hash_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}

verify_arm32_elf() {
  python3 -B - "$1" <<'PY'
import pathlib, struct, sys

p = pathlib.Path(sys.argv[1])
data = p.read_bytes()
if len(data) < 52:
    sys.exit(f"ERROR: binary too small to be a valid ELF ({len(data)} bytes): {p}")
if data[:4] != b"\x7fELF":
    sys.exit(f"ERROR: not an ELF binary (missing magic): {p}")
ei_class, ei_data = data[4], data[5]
if ei_class != 1 or ei_data != 1:
    sys.exit(f"ERROR: expected 32-bit little-endian ARM ELF (class={ei_class}, data={ei_data}): {p}")
e_type, e_machine = struct.unpack_from("<HH", data, 16)
if e_machine != 40:
    sys.exit(f"ERROR: expected EM_ARM (40), got e_machine={e_machine} (refusing to push non-ARMv7 binary): {p}")
if e_type not in (2, 3):
    sys.exit(f"ERROR: expected executable or PIE ELF (e_type={e_type}): {p}")
PY
}

LOCAL_SHA="dry-run-build-pending"
LOCAL_BYTES="0"
if [[ "$DRY_RUN" -eq 0 || "$BUILD_FIRST" -eq 0 ]]; then
  if [[ ! -f "$BIN_PATH" || ! -s "$BIN_PATH" ]]; then
    echo "ERROR: ARMv7 binary not found or empty: ${BIN_PATH} (pass --build or --binary <path>)" >&2
    exit 1
  fi
  verify_arm32_elf "$BIN_PATH"
  LOCAL_SHA="$(hash_file "$BIN_PATH")"
  LOCAL_BYTES="$(wc -c < "$BIN_PATH" | tr -d '[:space:]')"
fi

SSH_OPTS=(
  -o BatchMode=yes
  -o ConnectTimeout=10
  -o ServerAliveInterval=5
  -o ServerAliveCountMax=3
  -p "$SSH_PORT"
)
if [[ "$EPHEMERAL_HOST_KEY" -eq 1 ]]; then
  SSH_OPTS+=(-o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null)
else
  SSH_OPTS+=(-o StrictHostKeyChecking=accept-new)
  if [[ -n "$KNOWN_HOSTS_FILE" ]]; then
    SSH_OPTS+=(-o "UserKnownHostsFile=${KNOWN_HOSTS_FILE}")
  fi
fi
if [[ -n "$SSH_IDENTITY" ]]; then
  SSH_OPTS+=(-i "$SSH_IDENTITY" -o IdentitiesOnly=yes)
fi

# Remote POSIX sh payload executed on BusyBox /bin/sh over a single SSH session.
# Stdin carries the raw ARMv7 ELF binary; positional args ($1..$5) carry verified metadata.
read -r -d '' REMOTE_SCRIPT <<'REMOTE_EOF' || true
set -eu
EXP_SHA="$1"
EXP_BYTES="$2"
REMOTE_BIN="$3"
DO_RESTART="$4"
WAIT_HEALTHY="$5"
BIN_NAME="$(basename "$REMOTE_BIN")"

if [ "$(id -u)" -ne 0 ]; then
  echo "ERROR: remote SSH session must run as root (uid=$(id -u))" >&2
  exit 1
fi
if [ ! -f "$REMOTE_BIN" ]; then
  echo "ERROR: remote target binary does not exist: $REMOTE_BIN" >&2
  exit 1
fi

STAGE_DIR="/tmp/greenlight-ssh-push"
if [ -L "$STAGE_DIR" ]; then
  echo "ERROR: refusing symlink staging directory: $STAGE_DIR" >&2
  exit 1
fi
mkdir -p "$STAGE_DIR"
chmod 0700 "$STAGE_DIR"

NEW_BIN="${STAGE_DIR}/greenlightd.${$}.stage"
LIVE_BIN="${STAGE_DIR}/greenlightd.${$}.live"
PAUSED_SUP_PID=""
MOUNTED_LIVE=0
SWAP_VERIFIED=0

cleanup() {
  if [ "$MOUNTED_LIVE" -eq 1 ] && [ "$SWAP_VERIFIED" -ne 1 ]; then
    umount -l "$REMOTE_BIN" 2>/dev/null || umount "$REMOTE_BIN" 2>/dev/null || true
    rm -f "$LIVE_BIN" 2>/dev/null || true
  fi
  if [ -n "$PAUSED_SUP_PID" ] && [ -d "/proc/$PAUSED_SUP_PID" ]; then
    kill -CONT "$PAUSED_SUP_PID" 2>/dev/null || true
  fi
  rm -f "$NEW_BIN" 2>/dev/null || true
}
trap cleanup EXIT INT TERM HUP

cat > "$NEW_BIN"
exec </dev/null

GOT_BYTES="$(wc -c < "$NEW_BIN" | tr -d ' \t\r\n')"
if [ "$GOT_BYTES" != "$EXP_BYTES" ]; then
  echo "ERROR: uploaded byte count mismatch (expected $EXP_BYTES, got $GOT_BYTES)" >&2
  exit 1
fi
GOT_SHA="$(sha256sum "$NEW_BIN" | awk '{print $1}')"
if [ "$GOT_SHA" != "$EXP_SHA" ]; then
  echo "ERROR: uploaded SHA-256 mismatch (expected $EXP_SHA, got $GOT_SHA)" >&2
  exit 1
fi
chmod 0755 "$NEW_BIN"
mv -f "$NEW_BIN" "$LIVE_BIN"

proc_is_alive() {
  pid="$1"
  [ -n "$pid" ] && [ -r "/proc/$pid/stat" ] || return 1
  pstate="$(sed 's/^.*)[[:space:]]*//' "/proc/$pid/stat" 2>/dev/null | awk '{print $1}')"
  [ -n "$pstate" ] && [ "$pstate" != "Z" ] && [ "$pstate" != "X" ]
}

read_pid_file() {
  pfile="$1"
  [ -r "$pfile" ] || return 0
  p="$(head -n 1 "$pfile" 2>/dev/null | tr -d ' \t\r\n')"
  case "$p" in
    ""|*[!0-9]*) return 0 ;;
  esac
  if [ "$p" -gt 1 ] && proc_is_alive "$p"; then
    printf '%s\n' "$p"
  fi
}

proc_age_secs() {
  pid="$1"
  [ -r /proc/uptime ] && [ -r "/proc/$pid/stat" ] || return 0
  up_s="$(awk '{print int($1)}' /proc/uptime 2>/dev/null || true)"
  st_ticks="$(sed 's/^.*)[[:space:]]*//' "/proc/$pid/stat" 2>/dev/null | awk '{print $20}')"
  case "$up_s:$st_ticks" in
    *[!0-9:]*) return 0 ;;
  esac
  [ -n "$up_s" ] && [ -n "$st_ticks" ] || return 0
  start_s=$((st_ticks / 100))
  if [ "$up_s" -ge "$start_s" ]; then
    printf '%s\n' "$((up_s - start_s))"
  fi
}

# Pause supervise.sh BEFORE sampling OLD_PID so mzd-guest cannot respawn mid-swap.
SUP_PID="$(read_pid_file /run/mzd-init/supervise-mzd-guest.pid)"
if [ -n "$SUP_PID" ]; then
  kill -STOP "$SUP_PID" 2>/dev/null || true
  PAUSED_SUP_PID="$SUP_PID"
fi

OLD_PID="$(read_pid_file /run/mzd-init/mzd-guest.pid)"
if [ -z "$OLD_PID" ] && command -v pidof >/dev/null 2>&1; then
  cand_pidof="$(pidof "$BIN_NAME" 2>/dev/null | awk '{print $1}' || true)"
  if [ -n "$cand_pidof" ] && proc_is_alive "$cand_pidof"; then
    OLD_PID="$cand_pidof"
  fi
fi

if [ "$DO_RESTART" = "1" ] && [ -z "$SUP_PID" ]; then
  echo "ERROR: supervise-mzd-guest is not running (cannot restart safely; pass --no-restart to stage only)" >&2
  rm -f "$LIVE_BIN"
  exit 1
fi

SWAP_MODE=""
if awk -v t="$REMOTE_BIN" '$2 == t { found = 1 } END { exit !found }' /proc/mounts; then
  umount -l "$REMOTE_BIN" 2>/dev/null || umount "$REMOTE_BIN"
fi
if mount --bind "$LIVE_BIN" "$REMOTE_BIN" 2>/dev/null; then
  SWAP_MODE="bind-tmpfs"
  MOUNTED_LIVE=1
else
  # Fallback strictly for Live-USB rootfs/tmpfs; never mutate persistent ext4/vfat partitions.
  TARGET_FSTYPE="$(awk -v d="$(dirname "$REMOTE_BIN")" '
    {
      mp = $2
      if (d == mp || mp == "/" || index(d, mp "/") == 1) {
        if (length(mp) >= best_len) {
          best_len = length(mp)
          best_fs = $3
        }
      }
    }
    END { print best_fs }
  ' /proc/mounts)"
  case "$TARGET_FSTYPE" in
    rootfs|tmpfs)
      mv -f "$LIVE_BIN" "$REMOTE_BIN"
      SWAP_MODE="tmpfs-mv"
      ;;
    *)
      echo "ERROR: mount --bind failed and refusing direct write on non-tmpfs filesystem (${TARGET_FSTYPE:-unknown})" >&2
      rm -f "$LIVE_BIN"
      exit 1
      ;;
  esac
fi

ACTIVE_SHA="$(sha256sum "$REMOTE_BIN" | awk '{print $1}')"
if [ "$ACTIVE_SHA" != "$EXP_SHA" ]; then
  echo "ERROR: post-swap verification failed for $REMOTE_BIN (got $ACTIVE_SHA)" >&2
  exit 1
fi
SWAP_VERIFIED=1

for stale in "${STAGE_DIR}"/greenlightd.*.live; do
  [ -e "$stale" ] || continue
  [ "$stale" = "$LIVE_BIN" ] && continue
  rm -f "$stale" 2>/dev/null || true
done

if [ "$DO_RESTART" != "1" ]; then
  if [ -n "$PAUSED_SUP_PID" ]; then
    kill -CONT "$PAUSED_SUP_PID" 2>/dev/null || true
    PAUSED_SUP_PID=""
  fi
  printf 'BENCH_PUSH_OK: remote_bin=%s sha256=%s bytes=%s swap_mode=%s restart=skipped\n' \
    "$REMOTE_BIN" "$ACTIVE_SHA" "$GOT_BYTES" "$SWAP_MODE"
  exit 0
fi

# Warn when restarting rapidly under supervise.sh --crash-rescue-stock (3 exits < 30 s triggers recovery).
if [ -n "$SUP_PID" ] && [ -r "/proc/$SUP_PID/cmdline" ]; then
  if tr '\0' ' ' < "/proc/$SUP_PID/cmdline" 2>/dev/null | grep -Fq -- '--crash-rescue-stock'; then
    if [ -n "$OLD_PID" ]; then
      OLD_AGE_S="$(proc_age_secs "$OLD_PID")"
      if [ -n "$OLD_AGE_S" ] && [ "$OLD_AGE_S" -lt 30 ]; then
        echo "WARN: mzd-guest uptime is ${OLD_AGE_S}s (< 30s) under --crash-rescue-stock; 3 rapid restarts within 30s trigger recovery" >&2
      fi
    fi
  fi
fi

# Keep supervise.sh paused while stopping OLD_PID and observing mzdd clear /run/mzd/healthy on EOF,
# preventing false-positive healthy=1 reads on a stale marker before the new binary starts.
HEALTHY_CLEARED=0
if [ -n "$OLD_PID" ] && proc_is_alive "$OLD_PID"; then
  kill -TERM "$OLD_PID" 2>/dev/null || true
  i=0
  while [ "$i" -lt 30 ] && proc_is_alive "$OLD_PID"; do
    if command -v usleep >/dev/null 2>&1; then
      usleep 100000
      i=$((i + 1))
    else
      sleep 1
      i=$((i + 10))
    fi
  done
  if proc_is_alive "$OLD_PID"; then
    kill -KILL "$OLD_PID" 2>/dev/null || true
    j=0
    while [ "$j" -lt 10 ] && proc_is_alive "$OLD_PID"; do
      if command -v usleep >/dev/null 2>&1; then
        usleep 100000
        j=$((j + 1))
      else
        sleep 1
        j=$((j + 10))
      fi
    done
  fi
  k=0
  while [ "$k" -lt 20 ]; do
    if [ ! -e /run/mzd/healthy ]; then
      HEALTHY_CLEARED=1
      break
    fi
    if command -v usleep >/dev/null 2>&1; then
      usleep 100000
      k=$((k + 1))
    else
      sleep 1
      k=$((k + 10))
    fi
  done
else
  if [ -e /run/mzd/healthy ]; then
    echo "ERROR: /run/mzd/healthy exists but no live $BIN_NAME PID was found to restart" >&2
    exit 1
  fi
  HEALTHY_CLEARED=1
fi

if [ -n "$PAUSED_SUP_PID" ]; then
  kill -CONT "$PAUSED_SUP_PID" 2>/dev/null || true
  PAUSED_SUP_PID=""
fi

if [ "$WAIT_HEALTHY" = "0" ]; then
  printf 'BENCH_PUSH_OK: remote_bin=%s sha256=%s bytes=%s swap_mode=%s old_pid=%s wait_healthy=skipped\n' \
    "$REMOTE_BIN" "$ACTIVE_SHA" "$GOT_BYTES" "$SWAP_MODE" "${OLD_PID:-0}"
  exit 0
fi

NEW_PID=""
HEALTHY=0
ticks=$((WAIT_HEALTHY * 5))
t=0
while [ "$t" -lt "$ticks" ]; do
  if [ "$HEALTHY_CLEARED" -ne 1 ] && [ ! -e /run/mzd/healthy ]; then
    HEALTHY_CLEARED=1
  fi
  cand="$(read_pid_file /run/mzd-init/mzd-guest.pid)"
  if [ -n "$cand" ] && [ "$cand" != "$OLD_PID" ]; then
    NEW_PID="$cand"
    if [ "$HEALTHY_CLEARED" -eq 1 ] && [ -f /run/mzd/healthy ]; then
      HEALTHY=1
      break
    fi
  fi
  if command -v usleep >/dev/null 2>&1; then
    usleep 200000
    t=$((t + 1))
  else
    sleep 1
    t=$((t + 5))
  fi
done

if [ "$HEALTHY" -ne 1 ]; then
  echo "ERROR: mzd-guest did not become healthy within ${WAIT_HEALTHY}s (old_pid=${OLD_PID:-0} new_pid=${NEW_PID:-0} healthy_cleared=${HEALTHY_CLEARED})" >&2
  if [ -r /tmp/mzd-guest.log ]; then
    echo "--- tail -n 25 /tmp/mzd-guest.log ---" >&2
    tail -n 25 /tmp/mzd-guest.log >&2 || true
  fi
  exit 1
fi

printf 'BENCH_PUSH_OK: remote_bin=%s sha256=%s bytes=%s swap_mode=%s old_pid=%s new_pid=%s healthy=1\n' \
  "$REMOTE_BIN" "$ACTIVE_SHA" "$GOT_BYTES" "$SWAP_MODE" "${OLD_PID:-0}" "${NEW_PID:-0}"
REMOTE_EOF

if [[ "$DRY_RUN" -eq 1 ]]; then
  echo "=== bench-push-ssh.sh DRY RUN ==="
  echo "  target:       ${SSH_USER}@${SSH_HOST}:${SSH_PORT}"
  echo "  binary:       ${BIN_PATH} (${LOCAL_BYTES} bytes, sha256=${LOCAL_SHA})"
  echo "  remote_bin:   ${REMOTE_BIN}"
  echo "  restart:      ${DO_RESTART} (wait_healthy=${WAIT_HEALTHY}s)"
  echo "  ssh_opts:     ${SSH_OPTS[*]}"
  exit 0
fi

START_TS="$(date +%s)"
echo "=== Pushing ARMv7 greenlightd (${LOCAL_BYTES} B, sha256=${LOCAL_SHA:0:12}) -> ${SSH_USER}@${SSH_HOST}:${SSH_PORT} (${REMOTE_BIN}) ==="

REMOTE_CMD="$(python3 -B -c 'import shlex, sys; print("sh -c " + " ".join(shlex.quote(a) for a in sys.argv[1:]))' \
  "$REMOTE_SCRIPT" "_" "$LOCAL_SHA" "$LOCAL_BYTES" "$REMOTE_BIN" "$DO_RESTART" "$WAIT_HEALTHY")"

ssh "${SSH_OPTS[@]}" -- "${SSH_USER}@${SSH_HOST}" "$REMOTE_CMD" < "$BIN_PATH"

END_TS="$(date +%s)"
echo "=== Bench SSH Push Complete ($((END_TS - START_TS))s) ==="
