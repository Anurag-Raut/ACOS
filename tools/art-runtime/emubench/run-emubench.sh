#!/usr/bin/env bash
#
# run-emubench.sh -- drive the EMUBENCH stock-emulator baseline (N=1/2/4).
#
# Owner direction 2026-11-18: the stock Android emulator is a tracked baseline
# for every Raydo release gate.  ADR-0015 is relaxed for this benchmark only:
# N=1, 2 and 4 concurrent instances, <= 2048 MiB guest RAM each, only while host
# usage stays under the 90 % ceiling (the harness checks MemAvailable before
# every start and aborts the N if that start would cross 85 %), always shut down
# (the harness stops every instance in a finally + SIGINT/SIGTERM handler, and
# this driver verifies and force-kills leftovers by PID -- never `pkill -f`).
#
# Each phase is its own exclusive lock acquisition (the lock is never held for
# more than ~10 min), each under tools/guard/guarded.sh with a hard MemoryMax.
#
#   tools/art-runtime/emubench/run-emubench.sh                 # all four phases
#   tools/art-runtime/emubench/run-emubench.sh n1-warm n2      # selected phases
#   tools/art-runtime/emubench/run-emubench.sh n1-warm-tree     # re-measure one row
#   tools/art-runtime/emubench/run-emubench.sh --smoke         # wiring check, NOT a claim
#   tools/art-runtime/emubench/run-emubench.sh --self-test     # harness unit checks
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
PY="$ROOT/tools/art-runtime/emubench/emu_bench.py"
MAIN_ROOT="$(bash "$ROOT/tools/dev/main-root.sh")"
EXCL="$MAIN_ROOT/tools/art-runtime/run-exclusive.sh"
GUARD="$ROOT/tools/guard/guarded.sh"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
DATE="$(date -u +%Y-%m-%d)"
OUT="$ROOT/.cache/emubench/$STAMP"
EV="$ROOT/results/handoff/EMUBENCH"
JSON="$ROOT/results/bench/emubench-$DATE.json"
PROC_DIR="${EMUBENCH_PROC_DIR:-/proc}"
SDK_QEMU_DIR="${EMUBENCH_SDK_QEMU_DIR:-$HOME/Android/Sdk/emulator/qemu/linux-x86_64}"
ADB_BIN="${EMUBENCH_ADB_BIN:-/usr/bin/adb}"
AVD_HOME_DIR="${EMUBENCH_AVD_HOME:-$ROOT/.cache/avd}"
CLEANUP_GRACE_SECS="${EMUBENCH_CLEANUP_GRACE_SECS:-5}"
CLEANUP_TERM_SECS="${EMUBENCH_CLEANUP_TERM_SECS:-3}"
CLEANUP_KILL_SECS="${EMUBENCH_CLEANUP_KILL_SECS:-1}"
unset ANDROID_SERIAL

log() { printf '[emubench %s] %s\n' "$(date -u +%H:%M:%SZ)" "$*"; }

init_run_id() {
    local u=""
    if [ -r /proc/sys/kernel/random/uuid ]; then
        u="$(tr -dc 'a-f0-9' < /proc/sys/kernel/random/uuid 2>/dev/null | head -c 12 || true)"
    fi
    RUN_ID="emubench-${STAMP}-$$-${u:-${RANDOM:-0}}"
    export RAYDO_EMUBENCH_RUN_ID="$RUN_ID"
}

scan_qemu_procs() {
    local mode="$1"
    python3 -I - "$PROC_DIR" "$SDK_QEMU_DIR" "$AVD_HOME_DIR" "${RUN_ID:-}" "$mode" <<'PY'
import os
import re
import sys
from pathlib import Path

proc_dir = Path(sys.argv[1])
sdk_qemu_dir = sys.argv[2]
avd_home_dir = sys.argv[3]
run_id = sys.argv[4]
mode = sys.argv[5]

expected_exes = {
    os.path.realpath(os.path.join(sdk_qemu_dir, "qemu-system-x86_64")),
    os.path.realpath(os.path.join(sdk_qemu_dir, "qemu-system-x86_64-headless")),
}
expected_names = {"qemu-system-x86_64", "qemu-system-x86_64-headless"}
avd_home_real = os.path.realpath(avd_home_dir)
my_uid = os.getuid()
self_pid = os.getpid()

for entry in sorted(proc_dir.iterdir(), key=lambda p: int(p.name) if p.name.isdigit() else -1):
    if not entry.name.isdigit():
        continue
    pid = int(entry.name)
    if pid == self_pid:
        continue
    try:
        st_uid = entry.stat().st_uid
        raw_cmd = (entry / "cmdline").read_bytes()
    except OSError:
        continue
    if not raw_cmd:
        continue
    parts = raw_cmd[:-1].split(b"\0") if raw_cmd.endswith(b"\0") else raw_cmd.split(b"\0")
    args = [a.decode("utf-8", "replace") for a in parts]
    arg0_base = os.path.basename(args[0]) if args and args[0] else ""
    try:
        comm = (entry / "comm").read_text(encoding="utf-8", errors="replace").strip()
    except OSError:
        comm = ""
    exe_readable = False
    exe_deleted = False
    exe_real = None
    exe_base = ""
    try:
        exe_raw = os.readlink(entry / "exe")
        exe_readable = True
        if exe_raw.endswith(" (deleted)"):
            exe_deleted = True
            exe_base = os.path.basename(exe_raw[:-10])
        else:
            exe_real = os.path.realpath(exe_raw)
            exe_base = os.path.basename(exe_real)
    except OSError:
        pass
    is_sdk_exe = bool(exe_real and exe_real in expected_exes)

    env_readable = False
    env_map = {}
    try:
        raw_env = (entry / "environ").read_bytes()
        env_readable = True
        for item in raw_env.split(b"\0"):
            if b"=" in item:
                k, v = item.split(b"=", 1)
                env_map[k.decode("utf-8", "replace")] = v.decode("utf-8", "replace")
    except OSError:
        pass
    proc_run_id = env_map.get("RAYDO_EMUBENCH_RUN_ID") if env_readable else None
    has_our_run_id = bool(run_id and env_readable and proc_run_id == run_id)
    has_qemu_arg = any("qemu-system-x86_64" in a for a in args)

    is_qemu_candidate = (
        exe_base in expected_names
        or arg0_base in expected_names
        or (comm == "qemu-system-x86" and has_qemu_arg)
        or (has_our_run_id and has_qemu_arg)
    )
    if not is_qemu_candidate:
        continue

    if mode == "all":
        print(pid)
        continue

    avd_arg = None
    port_arg = None
    for i, a in enumerate(args):
        if a == "-avd" and i + 1 < len(args):
            avd_arg = args[i + 1]
        elif a == "-port" and i + 1 < len(args):
            port_arg = args[i + 1]
    valid_port = port_arg if (port_arg and re.fullmatch(r"55[0-9]{2}", port_arg)) else "-"
    avd_env = env_map.get("ANDROID_AVD_HOME", "") if env_readable else ""
    avd_env_match = bool(avd_env and (avd_env == avd_home_dir or os.path.realpath(avd_env) == avd_home_real))
    looks_like_emubench = avd_env_match or (avd_arg in {"emb-1", "emb-2", "emb-3", "emb-4"})

    if st_uid == my_uid and is_sdk_exe and has_our_run_id:
        print(f"owned\t{pid}\t{valid_port}\tok")
    elif st_uid != my_uid:
        if looks_like_emubench or has_our_run_id or (sdk_qemu_dir and args and args[0].startswith(sdk_qemu_dir + "/")):
            print(f"ambiguous\t{pid}\t-\tother_uid_emubench")
        else:
            print(f"unrelated\t{pid}\t-\tother_uid")
    elif has_our_run_id:
        reason = "deleted_exe" if exe_deleted else ("unreadable_exe" if not exe_readable else f"unexpected_exe:{exe_real}")
        print(f"ambiguous\t{pid}\t-\t{reason}")
    elif not exe_readable or exe_deleted or not env_readable:
        reason = "deleted_exe" if exe_deleted else ("unreadable_exe" if not exe_readable else "unreadable_env")
        print(f"ambiguous\t{pid}\t-\t{reason}")
    elif is_sdk_exe or looks_like_emubench:
        reason = "missing_run_id" if not proc_run_id else f"mismatched_run_id:{proc_run_id}"
        print(f"ambiguous\t{pid}\t-\t{reason}")
    else:
        print(f"unrelated\t{pid}\t-\texe:{exe_real}")
PY
}

qemu_pids() {
    scan_qemu_procs all
}

hostline() { log "host: $(free -m | awk '/^Mem:/ {printf "avail=%s MiB used=%s MiB", $7, $3}') load1=$(cut -d' ' -f1 /proc/loadavg)"; }

leftover_cleanup() {
    local scan_out
    if ! scan_out="$(scan_qemu_procs classify)"; then
        log "FAIL unable to inspect $PROC_DIR for qemu processes"
        return 1
    fi
    local owned_pids=() owned_ports=() ambiguous=() unrelated=()
    local kind pid port info
    while IFS=$'\t' read -r kind pid port info; do
        [ -n "$kind" ] || continue
        case "$kind" in
            owned)
                owned_pids+=("$pid")
                owned_ports+=("$port")
                ;;
            ambiguous)
                ambiguous+=("${pid}(${info})")
                ;;
            unrelated)
                unrelated+=("${pid}(${info})")
                ;;
        esac
    done <<< "$scan_out"

    if [ ${#unrelated[@]} -gt 0 ]; then
        log "skipping unrelated qemu process(es) not owned by this invocation: ${unrelated[*]}"
    fi

    if [ ${#owned_pids[@]} -gt 0 ]; then
        log "LEFTOVER owned qemu after the run: ${owned_pids[*]} -- shutting down"
        local i p pt
        for i in "${!owned_pids[@]}"; do
            pt="${owned_ports[$i]}"
            if [ -n "$pt" ] && [ "$pt" != "-" ]; then
                env -u ANDROID_SERIAL "$ADB_BIN" -s "emulator-$pt" emu kill >/dev/null 2>&1 || true
            fi
        done
        sleep "$CLEANUP_GRACE_SECS"
        local alive_term=() term_out
        if ! term_out="$(scan_qemu_procs classify)"; then
            log "FAIL unable to inspect $PROC_DIR before SIGTERM"
            return 1
        fi
        while IFS=$'\t' read -r kind pid port info; do
            [ "$kind" = "owned" ] && alive_term+=("$pid")
        done <<< "$term_out"
        for p in "${alive_term[@]}"; do
            kill -TERM "$p" 2>/dev/null || true
        done
        if [ ${#alive_term[@]} -gt 0 ]; then
            sleep "$CLEANUP_TERM_SECS"
        fi
        local alive_kill=() kill_out
        if ! kill_out="$(scan_qemu_procs classify)"; then
            log "FAIL unable to inspect $PROC_DIR before SIGKILL"
            return 1
        fi
        while IFS=$'\t' read -r kind pid port info; do
            [ "$kind" = "owned" ] && alive_kill+=("$pid")
        done <<< "$kill_out"
        for p in "${alive_kill[@]}"; do
            kill -KILL "$p" 2>/dev/null || true
        done
        if [ ${#alive_kill[@]} -gt 0 ]; then
            sleep "$CLEANUP_KILL_SECS"
        fi
    fi

    local rem_out rem_owned=() rem_ambiguous=()
    if ! rem_out="$(scan_qemu_procs classify)"; then
        log "FAIL unable to inspect $PROC_DIR after cleanup"
        return 1
    fi
    while IFS=$'\t' read -r kind pid port info; do
        [ -n "$kind" ] || continue
        case "$kind" in
            owned) rem_owned+=("$pid") ;;
            ambiguous) rem_ambiguous+=("${pid}(${info})") ;;
        esac
    done <<< "$rem_out"

    if [ ${#rem_ambiguous[@]} -gt 0 ]; then
        log "FAIL ambiguous qemu leftover(s) left untouched (refusing unverified kill): ${rem_ambiguous[*]}"
        return 1
    fi
    if [ ${#rem_owned[@]} -gt 0 ]; then
        log "FAILED to shut down owned qemu: ${rem_owned[*]}"
        return 1
    fi
    if [ ${#owned_pids[@]} -gt 0 ]; then
        log "leftover owned emulators shut down"
    fi
    return 0
}

preflight() {
    log "=== EMUBENCH preflight (stamp $STAMP) ==="
    hostline
    local avail; avail="$(free -m | awk '/^Mem:/ {print $7}')"
    [ "${avail:-0}" -gt 16384 ] || { log "too little RAM (${avail} MiB), need > 16 GiB"; exit 1; }
    local used_pct; used_pct="$(df --output=pcent / | tail -1 | tr -dc '0-9')"
    [ "${used_pct:-100}" -lt 86 ] || { log "disk ${used_pct}% used (stop at 86%)"; exit 1; }
    local q
    if ! q="$(qemu_pids)"; then
        log "unable to inspect $PROC_DIR for running qemu processes"
        exit 1
    fi
    [ -z "$q" ] || { log "an emulator is already running: $q"; exit 1; }
    log "adb devices: $(env -u ANDROID_SERIAL "$ADB_BIN" devices | sed '1d' | tr '\n' ';') (only emulator-55xx is ever addressed)"
    python3 -I "$PY" --setup-avds || exit 1
}

run_phase() {
    local ph="$1" tmo="$2"
    local extra=()
    [ "$SMOKE" -eq 1 ] && extra+=(--smoke)
    log "=== phase $ph (guarded --mem 24G --time ${tmo}s) ==="
    hostline
    "$EXCL" --task EMUBENCH --exclusive -- \
        "$GUARD" --mem 24G --time "$tmo" -- \
        python3 -I "$PY" --phase "$ph" --out "$OUT/$ph" \
        --json "$OUT/phase-$ph.json" "${extra[@]}"
    local rc=$?
    log "phase $ph rc=$rc"
    hostline
    leftover_cleanup || rc=1
    cp -f "$OUT/phase-$ph.json" "$EV/raw/" 2>/dev/null || true
    return "$rc"
}

if [ "${EMUBENCH_SOURCE_ONLY:-0}" = "1" ]; then
    return 0 2>/dev/null || exit 0
fi

SMOKE=0
PHASES=()
for a in "$@"; do
    case "$a" in
        --smoke) SMOKE=1 ;;
        --self-test) exec python3 -I "$PY" --self-test ;;
        -h|--help) sed -n '2,20p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0 ;;
        n1-cold|n1-warm|n1-warm-tree|n2|n4) PHASES+=("$a") ;;
        *) echo "run-emubench.sh: unknown argument $a" >&2; exit 2 ;;
    esac
done
[ ${#PHASES[@]} -gt 0 ] || PHASES=(n1-cold n1-warm n2 n4)
[ "$SMOKE" -eq 1 ] && { PHASES=(n1-cold n1-warm n2); JSON=""; }

mkdir -p "$OUT" "$EV/raw" "$EV/logs" "$EV/scripts" "$(dirname "$JSON")"
DRV="$EV/logs/driver-$STAMP.log"
exec > >(tee -a "$DRV") 2>&1

init_run_id
preflight
RC=0
# n1-warm-tree is the one-row re-measure (MEASUREMENT: the warm-launch row at
# the settled-tree boundary both sides now share).
declare -A TMO=([n1-cold]=900 [n1-warm]=900 [n1-warm-tree]=600 [n2]=900 [n4]=1200)
for ph in "${PHASES[@]}"; do
    run_phase "$ph" "${TMO[$ph]}" || RC=1
done

if [ "$SMOKE" -eq 0 ]; then
    log "=== merge -> $JSON ==="
    python3 -I "$PY" --merge --json "$JSON" "$OUT"/phase-*.json || RC=1
    cp -f "$OUT"/phase-*.json "$EV/raw/" 2>/dev/null || true
    cp -f "$PY" "$ROOT/tools/art-runtime/emubench/run-emubench.sh" "$EV/scripts/" 2>/dev/null || true
fi

log "=== postflight: no emulator may be left running ==="
leftover_cleanup || RC=1
qleft_owned=()
qleft_ambiguous=()
qleft_unrelated=()
if qleft_out="$(scan_qemu_procs classify)"; then
    while IFS=$'\t' read -r kind pid port info; do
        [ -n "$kind" ] || continue
        case "$kind" in
            owned) qleft_owned+=("$pid") ;;
            ambiguous) qleft_ambiguous+=("${pid}(${info})") ;;
            unrelated) qleft_unrelated+=("${pid}(${info})") ;;
        esac
    done <<< "$qleft_out"
else
    log "FAIL unable to inspect $PROC_DIR in postflight"
    RC=1
fi
if [ ${#qleft_owned[@]} -eq 0 ] && [ ${#qleft_ambiguous[@]} -eq 0 ]; then
    if [ ${#qleft_unrelated[@]} -gt 0 ]; then
        log "PASS no owned or ambiguous qemu-system process is running (unrelated left untouched: ${qleft_unrelated[*]})"
    else
        log "PASS no owned or ambiguous qemu-system process is running"
    fi
else
    log "FAIL owned/ambiguous qemu still running: owned=[${qleft_owned[*]}] ambiguous=[${qleft_ambiguous[*]}]"
    RC=1
fi
hostline
log "artifacts: $OUT ; ${JSON:-<smoke, no merged json>} ; log $DRV"
exit "$RC"
