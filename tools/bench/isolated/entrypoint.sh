#!/bin/bash
# Delegate a container-local cgroup subtree to the host user and exec the command.
set -euo pipefail

UID_NUM="${ACOS_ISO_UID:-1000}"
GID_NUM="${ACOS_ISO_GID:-984}"
CGROUP_ROOT=/sys/fs/cgroup
BASE="$CGROUP_ROOT/bench"

mkdir -p "$BASE/main"
# Move every visible process into /bench/main so the delegation parents stay
# empty and can accept the controller subtree plus transient scopes.
for path in /proc/[0-9]*; do
    pid="${path#/proc/}"
    echo "$pid" > "$BASE/main/cgroup.procs" 2>/dev/null || true
done

echo "+cpu +memory +pids +cpuset" > "$CGROUP_ROOT/cgroup.subtree_control"
echo "+cpu +memory +pids +cpuset" > "$BASE/cgroup.subtree_control"

# The cgroupfs ownership check covers both source and destination scopes.
find "$BASE" -exec chown "$UID_NUM:$GID_NUM" {} + 2>/dev/null || true

RUNTIME_DIR="/run/user/$UID_NUM"
mkdir -p "$RUNTIME_DIR" /tmp
chown "$UID_NUM:$GID_NUM" "$RUNTIME_DIR"
chmod 700 "$RUNTIME_DIR"

export XDG_RUNTIME_DIR="$RUNTIME_DIR"
export PATH="/opt/acos-iso/bin:$PATH"
export ACOS_CGROUP_ROOT="$CGROUP_ROOT"
export ACOS_CGROUP_BASE="$BASE"
export ACOS_METRICS_ISOLATION=container
export HOME="${HOME:-/home/Qui}"
export ACOS_FONT_DIR="${ACOS_FONT_DIR:-/home/Qui/Projects/acos/.cache/boot/android-34/fonts}"

exec setpriv --reuid="$UID_NUM" --regid="$GID_NUM" --clear-groups -- "$@"
