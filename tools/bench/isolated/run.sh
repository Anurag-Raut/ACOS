#!/usr/bin/env bash
# Run tools/bench/metrics.sh inside a resource-allocated Docker container.
# Arguments are forwarded to tools/bench/metrics.sh.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
MAIN_ROOT="${ACOS_MAIN_ROOT:-}"
if [ -z "$MAIN_ROOT" ]; then
    common="$(git -C "$WT" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || true)"
    if [ -n "$common" ] && [ "$(basename "$common")" = ".git" ]; then
        MAIN_ROOT="$(dirname "$common")"
    fi
fi
MAIN_ROOT="${MAIN_ROOT:-/home/Qui/Projects/acos}"

IMAGE="${ACOS_ISO_IMAGE:-acos-iso-base}"
CPUSET="${ACOS_ISO_CPUSET:-0-23}"
CPUS="${ACOS_ISO_CPUS:-24}"
MEMORY="${ACOS_ISO_MEMORY:-40g}"
CPU_SHARES="${ACOS_ISO_CPU_SHARES:-10240}"
HOSTNAME="${ACOS_ISO_HOSTNAME:-acos-metrics-iso}"
UID_NUM="$(id -u)"
GID_NUM="$(id -g)"
HOST_HOME="${HOME:?HOME is required}"
SDK="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOST_HOME/Android/Sdk}}"
FONT_DIR="${ACOS_FONT_DIR:-$MAIN_ROOT/.cache/boot/android-34/fonts}"
WEBVIEW_CACHE="${ACOS_WEBVIEW_CACHE:-$MAIN_ROOT/.cache/webview}"

if ! docker image inspect "$IMAGE" >/dev/null 2>&1; then
    docker build -t "$IMAGE" -f "$SCRIPT_DIR/Dockerfile" "$SCRIPT_DIR"
fi

mkdir -p "$HOST_HOME/.cache/acos"
mounts=()
mount_paths=()
add_mount() {
    local path="$1" mode="$2" existing
    [ -e "$path" ] || return 0
    for existing in "${mount_paths[@]}"; do
        [ "$existing" = "$path" ] && return 0
    done
    mount_paths+=("$path")
    mounts+=(-v "$path:$path:$mode")
}

add_mount "$WT" rw
add_mount "$MAIN_ROOT/.git" ro
add_mount "$HOST_HOME/.cache/acos" rw
add_mount "$MAIN_ROOT/.cache" rw
add_mount "$MAIN_ROOT/fixtures/build" ro
add_mount "$SDK" ro
mounts+=(
    -v "$SCRIPT_DIR/entrypoint.sh:/opt/acos-iso/entrypoint.sh:ro"
    -v "$SCRIPT_DIR/systemd-run:/opt/acos-iso/bin/systemd-run:ro"
)

env_args=(
    -e "HOME=$HOST_HOME"
    -e "ACOS_ISO_UID=$UID_NUM"
    -e "ACOS_ISO_GID=$GID_NUM"
    -e "ACOS_FONT_DIR=$FONT_DIR"
    -e "ANDROID_HOME=$SDK"
    -e "ANDROID_SDK_ROOT=$SDK"
    -e "GIT_OPTIONAL_LOCKS=0"
)
if [ -d "$WEBVIEW_CACHE" ]; then
    case "$WEBVIEW_CACHE" in
        "$MAIN_ROOT/.cache"/*) ;;
        *) add_mount "$WEBVIEW_CACHE" rw ;;
    esac
    env_args+=(-e "ACOS_WEBVIEW_CACHE=$WEBVIEW_CACHE")
fi
for name in ACOS_METRICS_TIME ACOS_METRICS_MEM ACOS_WALL_MAX_SECS \
            ACOS_ART_LOCK_SLOT ACOS_ART_LOCKDIR ACOS_BOOT_IMAGE_CACHE; do
    if [ "${!name+x}" = x ]; then
        env_args+=(-e "$name=${!name}")
    fi
done

exec docker run --rm \
    --privileged --cgroupns=private \
    --memory="$MEMORY" --memory-swap="$MEMORY" \
    --cpuset-cpus="$CPUSET" --cpus="$CPUS" --cpu-shares="$CPU_SHARES" \
    --hostname "$HOSTNAME" \
    "${mounts[@]}" "${env_args[@]}" \
    -w "$WT" "$IMAGE" \
    /opt/acos-iso/entrypoint.sh bash "$WT/tools/bench/metrics.sh" "$@"
