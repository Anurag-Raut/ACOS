#!/usr/bin/env python3
"""Run one Android CTS module on Raydo or an API 34 emulator and write a result JSON."""
import argparse
import json
import os
import re
import subprocess
import sys
import time
from collections import Counter
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent.parent


def parse_am_instrument_text(raw):
    tests = {}
    order = []
    cls = ""
    test = ""
    stack = None
    for line in raw.splitlines():
        if line.startswith("INSTRUMENTATION_STATUS: "):
            key, _, value = line[len("INSTRUMENTATION_STATUS: "):].partition("=")
            if key == "class":
                cls = value
            elif key == "test":
                test = value
                stack = None
            elif key == "stack":
                stack = value
        elif line.startswith("INSTRUMENTATION_STATUS_CODE:"):
            try:
                code = int(line.split(":", 1)[1].strip())
            except ValueError:
                continue
            if not test:
                continue
            name = f"{cls}#{test}"
            if name not in tests:
                tests[name] = {"class": cls, "method": test, "status": "running"}
                order.append(name)
            if code != 1:
                status = {0: "passed", -1: "error", -2: "failed", -3: "ignored", -4: "assumption_failed"}.get(code, f"code{code}")
                tests[name]["status"] = status
                if stack:
                    tests[name]["stack"] = stack
                stack = None
    return [tests[name] for name in order]


def summarize(module, tests, expected, outcome, seconds, extra=None):
    counts = Counter(test["status"] for test in tests)
    result = {
        "module": module,
        "outcome": outcome,
        "seconds": round(seconds, 2),
        "expected": expected,
        "tests": len(tests),
        "counts": dict(counts),
        "passed": counts.get("passed", 0),
        "failed": counts.get("failed", 0) + counts.get("error", 0),
        "skipped": counts.get("ignored", 0) + counts.get("assumption_failed", 0),
        "not_run": (expected - len(tests)) if expected is not None else None,
    }
    if extra:
        result.update(extra)
    return result


def run_raydo(args):
    artifacts = Path(args.artifacts or (REPO / ".cache/cts/runs" / args.module))
    artifacts.mkdir(parents=True, exist_ok=True)
    cmd = [
        str(REPO / "tools/guard/guarded.sh"), "--mem", args.memory, "--time", str(args.timeout + 50), "--",
        args.raydo, "test", "--json", "--test", args.apk,
        "--timeout", str(args.timeout),
        "--artifacts", str(artifacts),
    ]
    if args.classes:
        cmd += ["-e", "class", ",".join(args.classes)]
    else:
        cmd += ["-e", "package", args.package]
    if args.app:
        cmd += ["--app", args.app]
    if args.runner:
        cmd += ["--runner", args.runner]
    for apk in args.extra_apk:
        cmd += ["--extra-apk", apk]
    for service in args.service:
        cmd += ["--service", service]
    cmd += ["--animations", args.animations]
    env = dict(os.environ)
    if args.sysroot:
        env["RAYDO_ART_SYSROOT"] = args.sysroot
    if args.runtime_dir:
        env["RAYDO_RUNTIME_DIR"] = args.runtime_dir
    started = time.time()
    try:
        proc = subprocess.run(cmd, env=env, capture_output=True, timeout=args.timeout + 70)
        stdout = proc.stdout.decode("utf-8", "replace")
        stderr = proc.stderr.decode("utf-8", "replace")
    except subprocess.TimeoutExpired as exc:
        stdout = (exc.stdout or b"").decode("utf-8", "replace")
        stderr = (exc.stderr or b"").decode("utf-8", "replace")
        elapsed = time.time() - started
        result = summarize(args.module, [], None, "harness_timeout", elapsed, {"error": "harness timeout"})
        write_result(artifacts, result, stdout, stderr)
        return result
    elapsed = time.time() - started
    try:
        envelope = json.loads(stdout)
    except json.JSONDecodeError:
        result = summarize(args.module, [], None, "no_json", elapsed, {"error": "raydo test produced no JSON", "stderr_tail": stderr[-500:]})
        write_result(artifacts, result, stdout, stderr)
        return result
    report = envelope.get("result") or {}
    tests = report.get("tests") or []
    expected = report.get("expected")
    outcome = report.get("outcome", "unknown")
    if envelope.get("ok") is False and outcome == "not_started":
        outcome = "not_started"
    result = summarize(args.module, tests, expected, outcome, elapsed, {
        "ok": envelope.get("ok"),
        "error": envelope.get("error"),
        "reason": report.get("reason"),
        "code": envelope.get("status"),
        "report_path": str(artifacts / "instrumentation.json"),
    })
    write_result(artifacts, result, stdout, stderr)
    return result


def write_result(artifacts, result, stdout, stderr):
    artifacts.mkdir(parents=True, exist_ok=True)
    (artifacts / "result.json").write_text(json.dumps(result, indent=2) + "\n")
    (artifacts / "raydo-test.json").write_text(stdout)
    (artifacts / "raydo-test.err").write_text(stderr)


def adb(args, port, serial, timeout):
    env = dict(os.environ, ANDROID_ADB_SERVER_PORT=str(port))
    proc = subprocess.run(["adb", "-s", serial] + args, env=env, capture_output=True, timeout=timeout)
    return proc.returncode, proc.stdout.decode("utf-8", "replace"), proc.stderr.decode("utf-8", "replace")


def run_emulator(args):
    artifacts = Path(args.artifacts or (REPO / ".cache/cts/emulator" / args.module))
    artifacts.mkdir(parents=True, exist_ok=True)
    apks = ([args.app] if args.app else []) + [args.apk] + list(args.extra_apk)
    for apk in apks:
        rc, stdout, stderr = adb(["install", "-r", "-t", apk], args.adb_port, args.serial, 180)
        if rc != 0 or "Success" not in stdout:
            result = summarize(args.module, [], None, "install_failed", 0.0, {"error": stderr[-500:] or stdout[-500:]})
            (artifacts / "result.json").write_text(json.dumps(result, indent=2) + "\n")
            return result
    runner = args.runner or f"{args.package}/androidx.test.runner.AndroidJUnitRunner"
    selector = ["-e", "class", ",".join(args.classes)] if args.classes else ["-e", "package", args.package]
    started = time.time()
    try:
        rc, stdout, stderr = adb(
            ["shell", "am", "instrument", "-w", "-r"] + selector + [runner],
            args.adb_port, args.serial, args.timeout + 30)
    except subprocess.TimeoutExpired as exc:
        stdout = (exc.stdout or b"").decode("utf-8", "replace")
        stderr = (exc.stderr or b"").decode("utf-8", "replace")
        rc = -1
    try:
        adb(["shell", "am", "force-stop", args.package], args.adb_port, args.serial, 60)
    except subprocess.TimeoutExpired:
        pass
    elapsed = time.time() - started
    (artifacts / "raw.txt").write_text(stdout + "\n" + stderr)
    tests = parse_am_instrument_text(stdout)
    announced = [int(value) for value in re.findall(r"INSTRUMENTATION_STATUS: numtests=(\d+)", stdout)]
    expected = max([len(tests)] + announced)
    outcome = "finished" if "INSTRUMENTATION_CODE:" in stdout else ("timed_out" if rc == -1 else "crashed")
    result = summarize(args.module, tests, expected, outcome, elapsed, {
        "adb_rc": rc,
        "crash": "Process crashed" in stdout,
        "finished": "INSTRUMENTATION_CODE:" in stdout,
    })
    (artifacts / "result.json").write_text(json.dumps(result, indent=2) + "\n")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mode", choices=["raydo", "emulator"], default="raydo")
    parser.add_argument("--module", required=True)
    parser.add_argument("--apk", required=True)
    parser.add_argument("--app")
    parser.add_argument("--package", required=True)
    parser.add_argument("--class", dest="classes", action="append", default=[])
    parser.add_argument("--runner")
    parser.add_argument("--extra-apk", action="append", default=[])
    parser.add_argument("--service", action="append", default=[])
    parser.add_argument("--animations", choices=["on", "off"], default="on")
    parser.add_argument("--timeout", type=int, default=570)
    parser.add_argument("--artifacts")
    parser.add_argument("--raydo", default=str(REPO / "target/debug/raydo"))
    parser.add_argument("--memory", default="4G")
    parser.add_argument("--sysroot", default=os.environ.get("RAYDO_ART_SYSROOT"))
    parser.add_argument("--runtime-dir", default=os.environ.get("RAYDO_RUNTIME_DIR"))
    parser.add_argument("--adb-port", type=int, default=int(os.environ.get("ANDROID_ADB_SERVER_PORT", "5037")))
    parser.add_argument("--serial", default=os.environ.get("ANDROID_SERIAL", "emulator-5554"))
    args = parser.parse_args()
    result = run_raydo(args) if args.mode == "raydo" else run_emulator(args)
    print(json.dumps(result))
    return 0


if __name__ == "__main__":
    sys.exit(main())
