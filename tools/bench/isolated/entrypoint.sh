#!/bin/bash
# Delegate a container-local cgroup subtree to the host user and exec the command.
set -euo pipefail

UID_NUM="${RAYDO_ISO_UID:-1000}"
GID_NUM="${RAYDO_ISO_GID:-984}"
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
export PATH="/opt/raydo-iso/bin:$PATH"
export RAYDO_CGROUP_ROOT="$CGROUP_ROOT"
export RAYDO_CGROUP_BASE="$BASE"
export RAYDO_METRICS_ISOLATION=container
export HOME="${HOME:?set HOME to the Host home}"
export RAYDO_FONT_DIR="${RAYDO_FONT_DIR:?set RAYDO_FONT_DIR, see run.sh}"

exec setpriv --reuid="$UID_NUM" --regid="$GID_NUM" --clear-groups -- "$@"
