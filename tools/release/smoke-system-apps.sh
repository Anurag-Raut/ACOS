#!/usr/bin/env bash
# End-to-end installed-prefix smoke test for Raydo system-app modules (v0.6.0 PR 5).
#
# 1. Installs Raydo into a private temporary prefix via tools/release/install.sh.
# 2. Verifies all four system-app APKs (plus com.android.webview.apk) exist
#    under <prefix>/share/raydo/<ver>/.cache/boot/android-34/system-apps/ and are
#    recorded in MANIFEST.txt (with zero escaping symlinks).
# 3. From /tmp with `env -u RAYDO_HOME`, launches a fixture APK via both the
#    installed `raydo` CLI wrapper and the installed `raydo-mcp` wrapper with
#    `system.settings` and `system.launcher` attached (and `system.permissions` /
#    `system.notifications` verified too), asserting clean first_frame launch
#    without GUEST_EXITED or fixtures/build/apps/ errors.
#
# Usage:
#   tools/art-runtime/run-exclusive.sh --task v060-installed-system-apps -- \
#       tools/guard/guarded.sh --mem 6G --time 300 -- \
#       tools/release/smoke-system-apps.sh [--from-target DIR]
set -euo pipefail

SELF_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
REPO=$(cd -- "$SELF_DIR/../.." && pwd)

FROM_TARGET=
PROFILE=release
while [ $# -gt 0 ]; do
    case "$1" in
        --from-target) FROM_TARGET=$2; shift 2 ;;
        --from-target=*) FROM_TARGET=${1#*=}; shift ;;
        --profile) PROFILE=$2; shift 2 ;;
        --profile=*) PROFILE=${1#*=}; shift ;;
        -h|--help)
            sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *)
            printf 'smoke-system-apps: unknown argument: %s\n' "$1" >&2
            exit 2
            ;;
    esac
done
case "$PROFILE" in release|debug) ;; *)
    printf 'smoke-system-apps: --profile must be release|debug (got %s)\n' "$PROFILE" >&2
    exit 2
    ;;
esac

if [ -z "$FROM_TARGET" ]; then
    CAND_TARGET="${CARGO_TARGET_DIR:-$REPO/.cache/target}"
    if [ -x "$CAND_TARGET/$PROFILE/raydo" ] \
        && [ -x "$CAND_TARGET/$PROFILE/raydo-art" ] \
        && [ -x "$CAND_TARGET/$PROFILE/raydo-mcp" ] \
        && [ -x "$CAND_TARGET/$PROFILE/raydo-netd" ] \
        && [ -x "$CAND_TARGET/$PROFILE/raydo-webview" ]; then
        FROM_TARGET="$CAND_TARGET"
    fi
fi

VERSION=$(awk -F'"' '/^\[workspace\.package\]/{w=1} w && /^version *=/{print $2; exit}' "$REPO/Cargo.toml")
[ -n "$VERSION" ] || { printf 'smoke-system-apps: failed to read VERSION\n' >&2; exit 1; }

TMP_ROOT=$(mktemp -d "${TMPDIR:-/tmp}/raydo-sysapps-smoke.XXXXXX")
TMP_PREFIX="$TMP_ROOT/prefix"
TMP_ARTIFACTS="$TMP_ROOT/artifacts"
RUNTIME_BASE="${XDG_RUNTIME_DIR:-${TMPDIR:-/tmp}}"
TMP_RUNTIME=$(mktemp -d "$RUNTIME_BASE/raydo-sa.XXXXXX")
mkdir -p "$TMP_PREFIX" "$TMP_ARTIFACTS"
chmod 700 "$TMP_RUNTIME"

DAEMON_PID=
cleanup() {
    local rc=$?
    if [ -n "${DAEMON_PID:-}" ] && kill -0 "$DAEMON_PID" 2>/dev/null; then
        kill -TERM "$DAEMON_PID" 2>/dev/null || true
        wait "$DAEMON_PID" 2>/dev/null || true
    fi
    rm -rf "$TMP_ROOT" "$TMP_RUNTIME"
    exit "$rc"
}
trap cleanup EXIT INT TERM

printf '[smoke-system-apps] installing into private prefix %s\n' "$TMP_PREFIX"
INSTALL_ARGS=(--prefix "$TMP_PREFIX" --profile "$PROFILE")
if [ -n "$FROM_TARGET" ]; then
    INSTALL_ARGS+=(--from-target "$FROM_TARGET")
fi
"$REPO/tools/release/install.sh" "${INSTALL_ARGS[@]}" >"$TMP_ROOT/install.log" 2>&1 || {
    cat "$TMP_ROOT/install.log" >&2 || true
    exit 1
}

DEST="$TMP_PREFIX/share/raydo/$VERSION"
SYSAPPS_DIR="$DEST/.cache/boot/android-34/system-apps"
MANIFEST="$DEST/MANIFEST.txt"

[ -f "$MANIFEST" ] || { printf 'smoke-system-apps: missing %s\n' "$MANIFEST" >&2; exit 1; }

REQUIRED_APKS=(
    "com.android.webview.apk"
    "com.raydo.launcher.apk"
    "com.android.settings.apk"
    "com.android.permissioncontroller.apk"
    "com.android.systemui.apk"
)

for pkg_apk in "${REQUIRED_APKS[@]}"; do
    rel=".cache/boot/android-34/system-apps/$pkg_apk"
    full="$SYSAPPS_DIR/$pkg_apk"
    [ -f "$full" ] && [ ! -L "$full" ] && [ -s "$full" ] || {
        printf 'smoke-system-apps: missing or invalid regular file %s\n' "$full" >&2
        exit 1
    }
    grep -Fxq "$rel" "$MANIFEST" || {
        printf 'smoke-system-apps: %s missing from %s\n' "$rel" "$MANIFEST" >&2
        exit 1
    }
    printf '[smoke-system-apps] verified %s in %s\n' "$rel" "$MANIFEST"
done

# Copy a fixture APK outside the checkout so no path resolves into the repo.
FIXTURE_APK=$(readlink -f -- "$REPO/fixtures/build/apps/settings-probe.apk" 2>/dev/null || true)
if [ -z "$FIXTURE_APK" ] || [ ! -f "$FIXTURE_APK" ]; then
    RAYDO_APP_ONLY="settings-probe" "$REPO/tools/build/build-apps.sh"
    FIXTURE_APK=$(readlink -f -- "$REPO/fixtures/build/apps/settings-probe.apk")
fi
APP_APK="$TMP_ROOT/app.apk"
cp -f -- "$FIXTURE_APK" "$APP_APK"

# 1) Verify via installed `raydo` CLI wrapper from /tmp with RAYDO_HOME unset.
CLI_SOCK="$TMP_RUNTIME/cli.sock"
(
    cd /
    exec env -u RAYDO_HOME -u RAYDO_BIN -u RAYDO_SESSION_DAEMON \
        -u RAYDO_ART_SYSROOT -u RAYDO_ART_BIN -u RAYDO_BOOT_DIR -u RAYDO_FONT_DIR \
        -u RAYDO_WEBVIEW_PROVIDER_APK -u RAYDO_WEBVIEW_BIN \
        -u RAYDO_LAUNCHER_APK -u RAYDO_SETTINGS_APK \
        -u RAYDO_PERMISSION_CONTROLLER_APK -u RAYDO_SYSTEMUI_APK \
        RAYDO_RUNTIME_DIR="$TMP_RUNTIME" \
        RAYDO_SESSION_SOCKET="$CLI_SOCK" \
        "$TMP_PREFIX/bin/raydo" serve --socket "$CLI_SOCK" --owner-pid "$$" \
        >"$TMP_ROOT/cli-serve.log" 2>"$TMP_ROOT/cli-serve.err"
) &
DAEMON_PID=$!

for _ in $(seq 1 50); do
    if [ -S "$CLI_SOCK" ]; then
        break
    fi
    sleep 0.1
done
[ -S "$CLI_SOCK" ] || {
    printf 'smoke-system-apps: CLI daemon socket did not appear at %s\n' "$CLI_SOCK" >&2
    cat "$TMP_ROOT/cli-serve.err" >&2 || true
    exit 1
}

printf '[smoke-system-apps] running installed raydo launch from / (env -u RAYDO_HOME)\n'
if ! (
    cd / && env -u RAYDO_HOME -u RAYDO_BIN -u RAYDO_SESSION_DAEMON \
        -u RAYDO_ART_SYSROOT -u RAYDO_ART_BIN -u RAYDO_BOOT_DIR -u RAYDO_FONT_DIR \
        -u RAYDO_WEBVIEW_PROVIDER_APK -u RAYDO_WEBVIEW_BIN \
        -u RAYDO_LAUNCHER_APK -u RAYDO_SETTINGS_APK \
        -u RAYDO_PERMISSION_CONTROLLER_APK -u RAYDO_SYSTEMUI_APK \
        RAYDO_RUNTIME_DIR="$TMP_RUNTIME" \
        RAYDO_SESSION_SOCKET="$CLI_SOCK" \
        "$TMP_PREFIX/bin/raydo" launch --engine art "$APP_APK" \
        --service system.settings:real \
        --service system.launcher:real \
        --service system.permissions:real \
        --service system.notifications:real \
        --json >"$TMP_ROOT/cli-launch.json" 2>"$TMP_ROOT/cli-launch.err"
); then
    printf 'smoke-system-apps: raydo launch exited non-zero\n' >&2
    tail -n 10 "$TMP_ROOT/cli-serve.err" >&2 || true
    cat "$TMP_ROOT/cli-launch.err" >&2 || true
    python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(json.dumps(d.get("error") or d, indent=2))' "$TMP_ROOT/cli-launch.json" >&2 || cat "$TMP_ROOT/cli-launch.json" >&2 || true
    exit 1
fi

if grep -qE 'GUEST_EXITED|fixtures/build/apps/' "$TMP_ROOT/cli-launch.json" "$TMP_ROOT/cli-launch.err"; then
    printf 'smoke-system-apps: CLI launch hit forbidden error:\n' >&2
    cat "$TMP_ROOT/cli-launch.json" "$TMP_ROOT/cli-launch.err" >&2
    exit 1
fi

CLI_SID=$(python3 - "$TMP_ROOT/cli-launch.json" <<'PYEOF'
import json, sys
env = json.load(open(sys.argv[1]))
assert env.get("status") == "pass", f"CLI launch failed: {env}"
assert env.get("ok") is True, f"CLI launch not ok: {env}"
res = env.get("result") or {}
assert res.get("stage_reached") == "first_frame", f"stage_reached mismatch: {res}"
print(env.get("session_id") or res.get("session_id") or "")
PYEOF
)
[ -n "$CLI_SID" ] || { printf 'smoke-system-apps: missing session_id from CLI launch\n' >&2; exit 1; }

(
    cd / && env -u RAYDO_HOME -u RAYDO_BIN -u RAYDO_SESSION_DAEMON \
        -u RAYDO_ART_SYSROOT -u RAYDO_ART_BIN -u RAYDO_BOOT_DIR -u RAYDO_FONT_DIR \
        -u RAYDO_WEBVIEW_PROVIDER_APK -u RAYDO_WEBVIEW_BIN \
        -u RAYDO_LAUNCHER_APK -u RAYDO_SETTINGS_APK \
        -u RAYDO_PERMISSION_CONTROLLER_APK -u RAYDO_SYSTEMUI_APK \
        RAYDO_RUNTIME_DIR="$TMP_RUNTIME" \
        RAYDO_SESSION_SOCKET="$CLI_SOCK" \
        "$TMP_PREFIX/bin/raydo" session destroy --session "$CLI_SID" --json >/dev/null
)
kill -TERM "$DAEMON_PID" 2>/dev/null || true
wait "$DAEMON_PID" 2>/dev/null || true
DAEMON_PID=

printf '[smoke-system-apps] running installed raydo-mcp launch from / (env -u RAYDO_HOME)\n'
python3 - "$TMP_PREFIX/bin/raydo-mcp" "$APP_APK" "$TMP_RUNTIME" "$TMP_ROOT" "$TMP_ARTIFACTS" <<'PYEOF'
import json
import os
import select
import subprocess
import sys
import time

mcp_bin, app_apk, runtime_dir, tmp_root, artifacts_dir = sys.argv[1:6]
env = {k: v for k, v in os.environ.items() if k not in {
    "RAYDO_HOME",
    "RAYDO_BIN",
    "RAYDO_ART_SYSROOT",
    "RAYDO_ART_BIN",
    "RAYDO_BOOT_DIR",
    "RAYDO_FONT_DIR",
    "RAYDO_WEBVIEW_PROVIDER_APK",
    "RAYDO_WEBVIEW_BIN",
    "RAYDO_SESSION_SOCKET",
    "RAYDO_SESSION_DAEMON",
    "RAYDO_LAUNCHER_APK",
    "RAYDO_SETTINGS_APK",
    "RAYDO_PERMISSION_CONTROLLER_APK",
    "RAYDO_SYSTEMUI_APK",
}}
env["RAYDO_RUNTIME_DIR"] = runtime_dir
env["RAYDO_ALLOWED_ROOTS"] = tmp_root
env["RAYDO_ARTIFACTS_DIR"] = artifacts_dir

proc = subprocess.Popen(
    [mcp_bin],
    cwd="/",
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    env=env,
    bufsize=0,
)
buf = b""
next_id = 1

def rpc(method, params=None, timeout=180.0):
    global next_id, buf
    rid = next_id
    next_id += 1
    frame = {"jsonrpc": "2.0", "id": rid, "method": method}
    if params is not None:
        frame["params"] = params
    proc.stdin.write((json.dumps(frame) + "\n").encode())
    proc.stdin.flush()
    deadline = time.monotonic() + timeout
    while True:
        while b"\n" not in buf:
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise RuntimeError(f"timeout waiting for {method}")
            ready, _, _ = select.select([proc.stdout], [], [], rem)
            if not ready:
                raise RuntimeError(f"timeout waiting for {method}")
            chunk = os.read(proc.stdout.fileno(), 1 << 20)
            if not chunk:
                raise RuntimeError(f"raydo-mcp closed stdout (rc={proc.poll()})")
            buf += chunk
        line, buf = buf.split(b"\n", 1)
        line = line.strip()
        if not line:
            continue
        msg = json.loads(line)
        if msg.get("id") == rid:
            assert "error" not in msg, f"{method} error: {msg}"
            return msg["result"]

def notify(method, params=None):
    frame = {"jsonrpc": "2.0", "method": method}
    if params is not None:
        frame["params"] = params
    proc.stdin.write((json.dumps(frame) + "\n").encode())
    proc.stdin.flush()

sid = None
try:
    init = rpc("initialize", {
        "protocolVersion": "2025-03-26",
        "capabilities": {},
        "clientInfo": {"name": "smoke-system-apps", "version": "1"},
    })
    assert init["serverInfo"]["name"] == "raydo-mcp", init
    notify("notifications/initialized")

    res = rpc("tools/call", {
        "name": "raydo_launch",
        "arguments": {
            "apk": app_apk,
            "services": [
                {"id": "system.settings", "profile": "real"},
                {"id": "system.launcher", "profile": "real"},
                {"id": "system.permissions", "profile": "real"},
                {"id": "system.notifications", "profile": "real"},
            ],
        },
    })
    raw_text = res["content"][0]["text"]
    assert "GUEST_EXITED" not in raw_text, raw_text
    assert "fixtures/build/apps/" not in raw_text, raw_text
    env_reply = json.loads(raw_text)
    assert env_reply.get("status") == "pass", f"raydo_launch failed: {env_reply}"
    assert env_reply.get("ok") is True, f"raydo_launch not ok: {env_reply}"
    result = env_reply.get("result") or {}
    assert result.get("stage_reached") == "first_frame", result
    sid = env_reply.get("session_id") or result.get("session_id")
    assert sid, f"missing session_id: {env_reply}"

    destroy_res = rpc("tools/call", {
        "name": "raydo_destroy",
        "arguments": {"session_id": sid},
    })
    destroy_env = json.loads(destroy_res["content"][0]["text"])
    assert destroy_env.get("status") == "pass", destroy_env
    sid = None
finally:
    if sid:
        try:
            rpc("tools/call", {"name": "raydo_destroy", "arguments": {"session_id": sid}}, timeout=30.0)
        except Exception:
            pass
    try:
        proc.stdin.close()
    except OSError:
        pass
    try:
        proc.wait(timeout=30)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait()
    stderr_out = proc.stderr.read().decode(errors="replace")
    assert "GUEST_EXITED" not in stderr_out, stderr_out
    assert "fixtures/build/apps/" not in stderr_out, stderr_out
PYEOF

printf '[smoke-system-apps] PASS: installed prefix verified for all 4 system apps + raydo & raydo-mcp\n'
