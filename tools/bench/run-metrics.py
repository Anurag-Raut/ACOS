#!/usr/bin/env python3
import argparse
import json
import math
import os
import re
import shutil
import signal
import subprocess
import sys
import time
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
sys.path.insert(0, str(HERE))

import benchlib
import metrics_compare

SCHEMA = "raydo-metrics-report/1"
MODULE_SCHEMA = "raydo-module-metrics-report/1"
MODULE_INPUTS_SCHEMA = "raydo-module-inputs/1"
MODULE_SAMPLE_SCHEMA = "raydo-module-sample/1"
MODULE_RESULT_SCHEMA = "raydo-module-workload-result/1"
APPS = REPO / "fixtures/build/apps"
BINARIES = ("raydo", "raydo-art", "raydo-mcp", "raydo-netd", "raydo-webview")
MODULE_PHASES = ("cold", "warm")
MODULE_OPTIONAL_PHASES = ("idle", "active")
MODULE_TARGET_MODULES = {
    "matrix": "gms",
    "media": "media.session",
    "keystore": "security.keystore",
}
MODULE_SAMPLE_MIN_MEMORY = ("pss_mib", "anonymous_mib", "shared_mib", "private_mib")
MODULE_MEMORY_KEYS = (
    "pss_mib", "anonymous_mib", "shared_mib", "private_mib",
    "pss_anon_mib", "pss_file_mib", "pss_shmem_mib", "rss_mib",
)
MODULE_FORBIDDEN_KEYS = ("command", "cmd", "argv", "shell", "shell_command")
MODULE_MICROG_LABEL = "gms:microg+spoofed-signature"
MODULE_MICROG_PACKAGES = ("com.android.vending", "com.google.android.gms")
MODULE_MEDIA_AUTO = "first media.session transaction"
MODULE_KEYSTORE_AUTO = "first security.keystore transaction"
WAKEUPS_UNAVAILABLE_REASON = (
    "hardware/scheduler wakeups are not directly measured; "
    "/proc/<pid>/status reports voluntary_ctxt_switches separately and "
    "nonvoluntary_ctxt_switches is CPU preemption"
)

MODULE_INPUTS_ROOT = REPO / ".cache/module-inputs"
MODULE_ARMS = ("matrix", "media", "keystore")
MODULE_MATRIX_ARMS = ("reference", "candidate-off", "scripted-fcm",
                      "microg-installed-unused", "microg-active")
MODULE_FIRST_USE_ARMS = ("pre-auto-unused", "candidate-omitted-unused",
                         "explicit-off", "omitted-first-use",
                         "explicit-attached")
MODULE_RUN_ARMS = {
    "matrix": MODULE_MATRIX_ARMS,
    "media": MODULE_FIRST_USE_ARMS,
    "keystore": MODULE_FIRST_USE_ARMS,
}
MODULE_SILENCE_ARMS = frozenset((
    "candidate-off", "microg-installed-unused", "pre-auto-unused",
    "candidate-omitted-unused", "explicit-off",
))
MODULE_BATCHES = ("1", "2", "3", "4", "5", "6")
MODULE_CONCURRENCIES = (1, 5)
MODULE_REPS = (1, 2, 3, 4, 5)
# Opt-in large-APK arm. It has its own schema and report, so its metrics can
# never enter a pr/release report or an accepted release baseline.
LARGE_APK_ARM = "large-apk"
LARGE_APK_SCHEMA = "raydo-large-apk-report/1"
LARGE_APK_PAD_PREFIX = "assets/raydo-padding/"
LARGE_APK_FIELDS = {
    "launch_strict_ms": ("latency", "ms", "strict launch"),
    "apk_ready_ms": ("latency", "ms", "APK ready (launch-entry to guest-exec)"),
    "controller_peak_rss_mib": ("memory", "MiB", "Session Controller peak RSS"),
}
LARGE_APK_ROLES = ("large", "control")
FIRST_LAUNCH_ARM = "first-launch"
FIRST_LAUNCH_SCHEMA = "raydo-first-launch-report/1"
FIRST_LAUNCH_METRICS = {
    "m3_first_launch_after_install_ms":
        "M3 first launch after install.sh (boot image already built) -> first correct screen",
    "install_boot_image_ms": "boot-image build time inside install.sh",
}
STANDALONE_ARMS = (LARGE_APK_ARM, FIRST_LAUNCH_ARM)
HEX64_RE = re.compile(r"^[0-9a-f]{64}$")


def _arm_expectation(mode, arm):
    """Return the exact observed module/network state required for one arm."""
    if not isinstance(mode, str) or not isinstance(arm, str):
        return None
    target = MODULE_TARGET_MODULES.get(mode)
    if target is None:
        return None
    if mode == "matrix":
        states = {
            "reference": {
                "attached": True, "profile": "scripted", "auto": None,
                "fidelity_label": None,
            },
            "candidate-off": {
                "attached": False, "profile": "off", "auto": None,
                "fidelity_label": None,
            },
            "scripted-fcm": {
                "attached": True, "profile": "scripted", "auto": None,
                "fidelity_label": None,
            },
            "microg-installed-unused": {
                "attached": False, "profile": "off", "auto": None,
                "fidelity_label": None,
                "installed_packages": list(MODULE_MICROG_PACKAGES),
            },
            "microg-active": {
                "attached": True, "profile": "microg", "auto": None,
                "fidelity_label": MODULE_MICROG_LABEL,
            },
        }
    else:
        attached_profile = "scripted" if mode == "media" else "real"
        auto_reason = MODULE_MEDIA_AUTO if mode == "media" else MODULE_KEYSTORE_AUTO
        states = {
            "pre-auto-unused": {
                "attached": False, "profile": "off", "auto": None,
                "fidelity_label": None,
            },
            "candidate-omitted-unused": {
                "attached": False, "profile": "off", "auto": None,
                "fidelity_label": None,
            },
            "explicit-off": {
                "attached": False, "profile": "off", "auto": None,
                "fidelity_label": None,
            },
            "omitted-first-use": {
                "attached": True, "profile": attached_profile,
                "auto": auto_reason, "fidelity_label": None,
            },
            "explicit-attached": {
                "attached": True, "profile": attached_profile, "auto": None,
                "fidelity_label": None,
            },
        }
    state = states.get(arm)
    if state is None:
        return None
    out = dict(state)
    out["target"] = target
    out["silence"] = arm in MODULE_SILENCE_ARMS
    out["network"] = "off"
    return out


def utc_stamp():
    return time.strftime("%Y%m%dT%H%M%SZ", time.gmtime())


def read_version():
    try:
        text = (REPO / "Cargo.toml").read_text()
    except OSError:
        return None
    match = re.search(r'(?m)^version\s*=\s*"([^"]+)"', text)
    return match.group(1) if match else None


def git_value(*args):
    try:
        proc = subprocess.run(["git", *args], cwd=str(REPO), capture_output=True,
                              text=True, timeout=30)
        return proc.stdout.strip() if proc.returncode == 0 else None
    except (OSError, subprocess.SubprocessError):
        return None


def resolve_binary(name, explicit, sibling=None):
    if explicit:
        return Path(explicit).resolve()
    env_map = {
        "raydo": "RAYDO_BIN",
        "raydo-mcp": "RAYDO_MCP_BIN",
        "raydo-art": "RAYDO_ART_BIN",
        "raydo-netd": "RAYDO_NETD_BIN",
        "raydo-webview": "RAYDO_WEBVIEW_BIN",
    }
    if name == "raydo" and sibling is not None:
        candidate = sibling.with_name("raydo")
        if candidate.is_file():
            return candidate
    if name in env_map and os.environ.get(env_map[name]):
        return Path(os.environ[env_map[name]]).resolve()
    directories = []
    if os.environ.get("CARGO_TARGET_DIR"):
        directories.append(Path(os.environ["CARGO_TARGET_DIR"]) / "release")
    directories.extend([REPO / ".cache/target/release", REPO / "target/release",
                        REPO / "target/debug"])
    for directory in directories:
        candidate = directory / name
        if candidate.is_file():
            return candidate.resolve()
    if sibling is not None:
        return sibling.with_name(name).resolve()
    return (directories[0] / name) if directories else (REPO / "target/release" / name).resolve()


def resolve_baseline_raydo(value, candidate_raydo):
    path = Path(value)
    if not path.is_absolute():
        path = (Path.cwd() / path).resolve()
    if path.is_file():
        return path
    if path.is_dir():
        for candidate in (path / "raydo", path / "release/raydo", path / "bin/raydo"):
            if candidate.is_file():
                return candidate.resolve()
    return path


def sha_map(acoses):
    out = {}
    for name, path in acoses.items():
        out[name] = benchlib.sha256_file(path) if path and path.is_file() else None
    return out


def wait_host(wait_seconds, check_lock):
    start = time.monotonic()
    attempts = 0
    gate = None
    while True:
        attempts += 1
        gate = benchlib.host_gate(REPO, check_lock=check_lock)
        if gate.get("ok"):
            break
        remaining = wait_seconds - (time.monotonic() - start)
        if remaining <= 0:
            break
        time.sleep(min(10.0, max(0.0, remaining)))
    gate["wait_host_s"] = round(time.monotonic() - start, 3)
    gate["wait_attempts"] = attempts
    return gate


def write_log(artifacts, name, stdout, stderr):
    log_dir = Path(artifacts) / "logs"
    log_dir.mkdir(parents=True, exist_ok=True)
    path = log_dir / ("%s.log" % name)
    path.write_text("STDOUT:\n" + (stdout or "") + "\nSTDERR:\n" + (stderr or "") + "\n")
    return path


def run_cmd(cmd, artifacts, name, timeout=None, env=None):
    run_env = None
    if env is not None:
        run_env = dict(os.environ)
        run_env.update({k: str(v) for k, v in env.items() if v is not None})
    try:
        proc = subprocess.run([str(part) for part in cmd], cwd=str(REPO),
                              capture_output=True, text=True, timeout=timeout,
                              env=run_env)
        stdout, stderr, rc = proc.stdout, proc.stderr, proc.returncode
    except subprocess.TimeoutExpired as exc:
        stdout = exc.stdout if isinstance(exc.stdout, str) else ""
        stderr = exc.stderr if isinstance(exc.stderr, str) else ""
        stderr = stderr + "\nTIMEOUT after %s s" % timeout
        rc = 124
    except OSError as exc:
        stdout = ""
        stderr = "%s: %s" % (type(exc).__name__, exc)
        rc = 127
    write_log(artifacts, name, stdout, stderr)
    return rc, stdout, stderr


def read_json(path):
    try:
        return json.loads(Path(path).read_text())
    except (OSError, ValueError):
        return None


def infer_metric_type(key, category, block):
    if block.get("metric_type"):
        return block["metric_type"]
    if category == "memory":
        if "pss" in key:
            return "PSS"
        if key.startswith("daemon_"):
            return "RSS_ANON_SHMEM"
        return "CGROUP_ANON_SHMEM"
    if category == "throughput":
        if "s3c" in key or "_net" in key:
            return "CGROUP_ANON_SHMEM"
        return "throughput"
    if category in ("agent_efficiency", "binary", "count", "correctness"):
        return "deterministic"
    return category or "deterministic"


def enrich_metric(key, block):
    out = dict(block or {})
    category = out.get("category") or metrics_compare.infer_category(key, out, None)
    direction = out.get("direction") or metrics_compare.infer_direction(key, category, out)
    samples = metrics_compare.metric_samples(out)
    if not samples and out.get("value") is not None:
        try:
            samples = [float(out["value"])]
        except (TypeError, ValueError):
            samples = []
    if samples:
        summary = benchlib.summary(samples)
        method = out.get("method")
        out.update(summary)
        if method:
            out["method"] = method
        out["value"] = out.get("value", summary.get("p50"))
    else:
        out.setdefault("n", 0)
        for field in ("p50", "p95", "p99", "trimmed_mean", "iqr", "mad",
                      "ci95", "spread_pct"):
            out.setdefault(field, None)
    out["category"] = category
    out["direction"] = direction
    out["unit"] = out.get("unit") or ""
    out["metric_type"] = infer_metric_type(key, category, out)
    if not out.get("state"):
        if category in ("agent_efficiency", "binary", "count", "correctness"):
            out["state"] = "deterministic"
        elif key.startswith("m3_") or key.startswith("m9_"):
            out["state"] = "cold"
        else:
            out["state"] = "warm"
    out.setdefault("lattice", None)
    if not out.get("label"):
        out["label"] = key
    return out


def bench_phase(phase, raydo, artifacts, run_dir, rep, reps, fast_reps, loops, animations,
                env=None, extra_args=()):
    scratch = Path(artifacts) / "scratch" / ("r%d-%s" % (rep, phase))
    if scratch.exists():
        shutil.rmtree(scratch)
    out_dir = Path(run_dir) / ("rep-%d" % rep)
    out_dir.mkdir(parents=True, exist_ok=True)
    out_path = out_dir / ("%s.json" % phase)
    if out_path.exists():
        out_path.unlink()
    cmd = [sys.executable, str(HERE / "raydo_bench.py"), "--phase", phase,
           "--raydo", str(raydo), "--scratch", str(scratch), "--out", str(out_path),
           "--reps", str(reps), "--fast-reps", str(fast_reps),
           "--animations", animations]
    if loops is not None:
        cmd.extend(["--loops", str(loops)])
    cmd.extend(extra_args)
    rc, stdout, stderr = run_cmd(cmd, artifacts, "rep%d-%s" % (rep, phase), env=env)
    if scratch.exists():
        shutil.rmtree(scratch, ignore_errors=True)
    doc = read_json(out_path)
    if doc is None:
        print("run-metrics: phase %s rep %d produced no JSON (rc=%d): %s"
              % (phase, rep, rc, (stderr or "")[-300:]), file=sys.stderr)
    else:
        print("run-metrics: phase %s rep %d rc=%d ok=%s"
              % (phase, rep, rc, doc.get("ok")), flush=True)
    return rc, doc


def merge_bench(raydo, artifacts, run_dir, mode, name="bench_merged"):
    out = Path(artifacts) / ("%s.json" % name)
    md = Path(artifacts) / ("%s.md" % name)
    for stale in (out, md):
        if stale.exists():
            stale.unlink()
    cmd = [sys.executable, str(HERE / "raydo_bench.py"), "--merge",
           "--run-dir", str(run_dir), "--raydo", str(raydo), "--out", str(out),
           "--markdown", str(md), "--mode", mode]
    rc, stdout, stderr = run_cmd(cmd, artifacts, "merge-%s" % Path(run_dir).name)
    doc = read_json(out)
    return rc, doc, stderr


def run_agent_efficiency(artifacts, raydo, mcp):
    out = Path(artifacts) / "agent_efficiency.json"
    if out.exists():
        out.unlink()
    cmd = [sys.executable, str(HERE / "agent_efficiency.py"),
           "--mcp-bin", str(mcp), "--raydo", str(raydo),
           "--artifacts", str(Path(artifacts) / "agent-efficiency"),
           "--out", str(out)]
    rc, stdout, stderr = run_cmd(cmd, artifacts, "agent-efficiency", timeout=600)
    doc = read_json(out)
    print("run-metrics: agent_efficiency rc=%d ok=%s"
          % (rc, doc.get("ok") if isinstance(doc, dict) else None), flush=True)
    if doc is None:
        doc = {"schema": "raydo-agent-efficiency/1", "ok": False, "hard_ok": False,
               "overall_verdict": "INCONCLUSIVE", "metrics": {},
               "failures": [], "errors": ["agent_efficiency produced no JSON (rc=%d): %s"
                                          % (rc, (stderr or "")[-300:])]}
    return rc, doc


def suite_summary_doc(suite_doc):
    m11 = (suite_doc or {}).get("m11") or {}
    summary = (suite_doc or {}).get("summary") or {}
    expressible = summary.get("tasks_expressible")
    verified = summary.get("verified_tasks")
    verified_rate = (verified / expressible) if expressible and verified is not None else None
    return m11, summary, verified_rate


def suite_metric_block(suite_doc):
    m11, summary, verified_rate = suite_summary_doc(suite_doc)
    samples = [float(v) for v in (m11.get("round_m11") or []) if v is not None]
    value = m11.get("m11_tasks_per_gib_min")
    if not samples and value is not None:
        samples = [float(value)]
    false_pass = summary.get("false_pass_count")
    if false_pass is None:
        false_pass = m11.get("false_pass_count")
    ok_correct = (summary.get("task_ok_count") == summary.get("tasks_expressible")
                  and not false_pass and verified_rate == 1.0)
    return {
        "category": "throughput",
        "label": "M11 verified tasks/GiB-min (frozen suite, primary anon+shmem)",
        "unit": "tasks/GiB-min",
        "direction": "higher",
        "metric_type": "CGROUP_ANON_SHMEM",
        "state": "warm",
        "method": m11.get("formula") or "run-suite.sh frozen suite primary anon+shmem",
        "samples": samples,
        "value": value,
        "round_spread_pct": m11.get("round_spread_pct"),
        "gate_eligible": m11.get("gate_eligible"),
        "gate_eligible_reason": m11.get("gate_eligible_reason"),
        "false_pass_count": false_pass,
        "verified_rate": verified_rate,
        "hard_ok": bool(ok_correct) if summary else False,
        "warn_rel": 0.05,
        "warn_abs": 0.0,
        "fail_rel": 0.08,
        "fail_abs": 0.0,
    }


def run_suite(artifacts, raydo, raydo_art, rounds, concurrency):
    out = Path(artifacts) / "m11-suite.json"
    if out.exists():
        out.unlink()
    cmd = [str(REPO / "tools/verify/run-suite.sh"), "--frozen",
           "--rounds", str(rounds), "--concurrency", str(concurrency),
           "--raydo", str(raydo), "--raydo-art", str(raydo_art),
           "--out", str(out), "--artifacts", str(Path(artifacts) / "suite-artifacts")]
    if os.environ.get("RAYDO_ART_LOCK_SLOT") != "all":
        cmd = [str(REPO / "tools/art-runtime/run-exclusive.sh"), "--task", "METRICSM11",
               "--exclusive", "--"] + cmd
    rc, stdout, stderr = run_cmd(cmd, artifacts, "m11-suite")
    doc = read_json(out)
    print("run-metrics: m11 suite rc=%d gate_eligible=%s"
          % (rc, ((doc or {}).get("m11") or {}).get("gate_eligible")), flush=True)
    if doc is None:
        doc = {"schema": "raydo-suite/2", "m11": {"gate_eligible": False,
               "gate_eligible_reason": "suite run produced no JSON (rc=%d)" % rc},
               "summary": {"false_pass_count": 0, "tasks_expressible": 0,
                           "task_ok_count": 0, "verified_tasks": 0},
               "workload_sha256": None}
    return rc, doc


def binary_metric_blocks(acoses):
    out = {}
    for name, path in acoses.items():
        if not path or not Path(path).is_file():
            continue
        size = Path(path).stat().st_size
        out["binary_size_bytes.%s" % name] = {
            "category": "binary",
            "label": "binary size: %s" % name,
            "unit": "bytes",
            "direction": "lower",
            "metric_type": "deterministic",
            "state": "deterministic",
            "method": "file size of the release binary",
            "value": size,
            "samples": [size],
            "warn_rel": 0.10,
            "warn_abs": 0.0,
            "fail_rel": None,
            "fail_abs": None,
            "deterministic": True,
        }
    return out


def copy_agent_metrics(report, agent_doc):
    out = {}
    for key, block in (agent_doc.get("metrics") or {}).items():
        out[key] = enrich_metric(key, block)
    return out


def copy_bench_metrics(bench_doc):
    out = {}
    for key, block in (bench_doc.get("metrics") or {}).items():
        out[key] = enrich_metric(key, block)
    return out


def tier_config(args, tier):
    if tier == "pr":
        return {
            "outer_reps": args.reps if args.reps is not None else 3,
            "latency_reps": args.latency_reps if args.latency_reps is not None else 8,
            "fast_reps": args.fast_reps if args.fast_reps is not None else 8,
            "cold_reps": args.cold_reps if args.cold_reps is not None else 0,
            "loops1": args.loops if args.loops is not None else 10,
            "loops5": args.loops if args.loops is not None else None,
            "loops10": args.loops if args.loops is not None else None,
            "phases": ["latency", "loop1"],
            "mode": "quick",
        }
    return {
        "outer_reps": args.reps if args.reps is not None else 3,
        "latency_reps": args.latency_reps if args.latency_reps is not None else 20,
        "fast_reps": args.fast_reps if args.fast_reps is not None else 40,
        "cold_reps": args.cold_reps if args.cold_reps is not None else 10,
        "loops1": args.loops if args.loops is not None else None,
        "loops5": args.loops if args.loops is not None else None,
        "loops10": args.loops if args.loops is not None else None,
        "phases": ["latency", "cold", "memory", "install", "loop1", "loop5", "loop10"],
        "mode": "full",
    }


def run_bench_tier(tier, config, args, raydo, artifacts):
    run_dir = Path(artifacts) / "bench-run"
    if run_dir.exists():
        shutil.rmtree(run_dir, ignore_errors=True)
    errors = []
    phases = config["phases"]
    for rep in range(1, config["outer_reps"] + 1):
        for phase in phases:
            if phase == "latency":
                rc, doc = bench_phase("latency", raydo, artifacts, run_dir, rep,
                                      config["latency_reps"], config["fast_reps"],
                                      None, args.animations)
            elif phase == "cold":
                if not config["cold_reps"]:
                    continue
                rc, doc = bench_phase("cold", raydo, artifacts, run_dir, rep,
                                      config["cold_reps"], config["fast_reps"],
                                      None, args.animations)
            elif phase == "memory":
                rc, doc = bench_phase("memory", raydo, artifacts, run_dir, rep,
                                      config["latency_reps"], config["fast_reps"],
                                      None, args.animations)
            elif phase == "install":
                rc, doc = bench_phase("install", raydo, artifacts, run_dir, rep,
                                      config["latency_reps"], config["fast_reps"],
                                      None, args.animations)
            elif phase == "loop1":
                rc, doc = bench_phase("loop1", raydo, artifacts, run_dir, rep,
                                      config["latency_reps"], config["fast_reps"],
                                      config["loops1"], args.animations)
            elif phase == "loop5":
                rc, doc = bench_phase("loop5", raydo, artifacts, run_dir, rep,
                                      config["latency_reps"], config["fast_reps"],
                                      config["loops5"], args.animations)
            elif phase == "loop10":
                rc, doc = bench_phase("loop10", raydo, artifacts, run_dir, rep,
                                      config["latency_reps"], config["fast_reps"],
                                      config["loops10"], args.animations)
            else:
                continue
            if doc is None:
                errors.append("%s rep %d produced no result (rc=%d)" % (phase, rep, rc))
            elif not doc.get("ok"):
                errors.append("%s rep %d ok=false: %s"
                              % (phase, rep, "; ".join(doc.get("errors") or [])))
    merge_rc, merged, merge_err = merge_bench(raydo, artifacts, run_dir, config["mode"])
    if merged is None:
        errors.append("bench merge failed (rc=%d): %s" % (merge_rc, (merge_err or "")[-300:]))
        merged = {"metrics": {}, "ok": False, "phases": [], "noisy_phases": []}
    elif not merged.get("ok"):
        errors.append("bench merged ok=false: %s" % ", ".join(
            "%s/rep%s" % (r.get("phase"), r.get("rep"))
            for r in merged.get("phases") or [] if not r.get("ok")))
    for row in merged.get("noisy_phases") or []:
        errors.append("noisy phase %s rep %s" % (row.get("phase"), row.get("rep")))
    return merged, errors


def run_ab_tier(args, raydo, baseline_raydo, binaries, artifacts):
    pairs = args.ab_pairs
    run_a = Path(artifacts) / "ab" / "baseline-run"
    run_b = Path(artifacts) / "ab" / "candidate-run"
    for run_dir in (run_a, run_b):
        if run_dir.exists():
            shutil.rmtree(run_dir, ignore_errors=True)
    errors = []
    order = []
    rep_a = 0
    rep_b = 0
    baseline_art = Path(str(baseline_raydo)).with_name("raydo-art")
    arm_envs = {
        "A": {
            "RAYDO_BIN": str(baseline_raydo),
            "RAYDO_ART_BIN": str(baseline_art),
            "RAYDO_MCP_BIN": str(Path(str(baseline_raydo)).with_name("raydo-mcp")),
            "RAYDO_NETD_BIN": str(Path(str(baseline_raydo)).with_name("raydo-netd")),
            "RAYDO_WEBVIEW_BIN": str(Path(str(baseline_raydo)).with_name("raydo-webview")),
        },
        "B": {
            "RAYDO_BIN": str(binaries["raydo"]),
            "RAYDO_ART_BIN": str(binaries["raydo-art"]),
            "RAYDO_MCP_BIN": str(binaries["raydo-mcp"]),
            "RAYDO_NETD_BIN": str(binaries["raydo-netd"]),
            "RAYDO_WEBVIEW_BIN": str(binaries["raydo-webview"]),
        },
    }
    arm_bins = {"A": baseline_raydo, "B": raydo}
    run_dirs = {"A": run_a, "B": run_b}
    counters = {"A": 0, "B": 0}
    for pair in range(1, pairs + 1):
        seq = ["A", "B", "B", "A"] if pair % 2 == 1 else ["B", "A", "A", "B"]
        order.append("".join(seq))
        for arm in seq:
            counters[arm] += 1
            rep = counters[arm]
            binary = arm_bins[arm]
            arm_env = arm_envs[arm]
            for phase in ("latency", "loop1"):
                if phase == "latency":
                    rc, doc = bench_phase("latency", binary, artifacts, run_dirs[arm],
                                          rep, args.latency_reps or 8,
                                          args.fast_reps or 8, None, args.animations,
                                          env=arm_env)
                else:
                    rc, doc = bench_phase("loop1", binary, artifacts, run_dirs[arm],
                                          rep, args.latency_reps or 8,
                                          args.fast_reps or 8, args.loops if args.loops is not None else 10,
                                          args.animations, env=arm_env)
                if doc is None:
                    errors.append("ab %s rep %d %s produced no result" % (arm, rep, phase))
                elif not doc.get("ok"):
                    errors.append("ab %s rep %d %s ok=false" % (arm, rep, phase))
    rc_a, merged_a, err_a = merge_bench(baseline_raydo, artifacts, run_a, "quick",
                                        name="bench_merged_baseline")
    rc_b, merged_b, err_b = merge_bench(raydo, artifacts, run_b, "quick",
                                        name="bench_merged_candidate")
    if rc_a != 0 or merged_a is None:
        errors.append("ab baseline merge failed (rc=%d): %s" % (rc_a, (err_a or "")[-300:]))
        merged_a = {"metrics": {}, "ok": False, "phases": [], "noisy_phases": []}
    elif not merged_a.get("ok"):
        errors.append("ab baseline merged ok=false")
    if rc_b != 0 or merged_b is None:
        errors.append("ab candidate merge failed (rc=%d): %s" % (rc_b, (err_b or "")[-300:]))
        merged_b = {"metrics": {}, "ok": False, "phases": [], "noisy_phases": []}
    elif not merged_b.get("ok"):
        errors.append("ab candidate merged ok=false")
    noisy_a = list(merged_a.get("noisy_phases") or [])
    noisy_b = list(merged_b.get("noisy_phases") or [])
    for row in noisy_a:
        errors.append("ab baseline noisy phase %s rep %s" % (row.get("phase"), row.get("rep")))
    for row in noisy_b:
        errors.append("ab candidate noisy phase %s rep %s" % (row.get("phase"), row.get("rep")))
    return {
        "pairs": pairs,
        "pairs_ok": pairs >= benchlib.MIN_AB_PAIRS,
        "order": order,
        "merged_baseline": merged_a,
        "merged_candidate": merged_b,
        "noisy_baseline": noisy_a,
        "noisy_candidate": noisy_b,
        "errors": errors,
    }


def report_phases(args, tier):
    selected = ([p.strip() for p in (args.phases or "").split(",") if p.strip()]
                if getattr(args, "phases", None) else [])
    if selected:
        return selected
    if tier == "ab":
        return ["ab"]
    return list(tier_config(args, tier)["phases"])


def make_report(args, tier, binaries, acoses, metrics, host_gate, provenance,
                workload, errors, extra):
    isolation = (host_gate or {}).get("isolation")
    notes = [
        "Measured by tools/bench/run-metrics.py; schema raydo-metrics-report/1.",
        "Raw phase logs and JSON stay under .cache/metrics/ and are never committed.",
        "Deterministic agent-efficiency budgets and correctness invariants override statistical tolerances.",
    ]
    if isinstance(isolation, dict) and isolation.get("mode"):
        notes.append(
            "Container-isolated metrics run (%s): the host gate uses cgroup "
            "memory headroom, CPU affinity/cpuset, cgroup CPU pressure and a "
            "container-local process scan, not global loadavg or MemAvailable."
            % isolation["mode"])
    report = {
        "schema": SCHEMA,
        "raydo_version": read_version(),
        "commit": git_value("rev-parse", "HEAD"),
        "branch": git_value("rev-parse", "--abbrev-ref", "HEAD"),
        "utc": benchlib.utc_now(),
        "tier": tier,
        "phases": report_phases(args, tier),
        "host_gate": host_gate,
        "provenance": provenance,
        "workload_sha256": workload,
        "binary_sha256s": sha_map(acoses),
        "metrics": metrics,
        "comparison": None,
        "comparison_summary": None,
        "overall_verdict": "INCONCLUSIVE",
        "exit_code": 2,
        "errors": errors,
        "notes": notes,
        "artifacts": str(Path(args.artifacts).resolve()),
    }
    if isinstance(isolation, dict) and isolation.get("mode"):
        report["isolation"] = isolation
    report.update(extra)
    return report


def apply_comparison(report, compare_path, baseline_doc=None):
    baseline = baseline_doc
    if baseline is None:
        baseline = read_json(compare_path)
    if baseline is None:
        report["errors"].append("cannot read baseline report: %s" % compare_path)
        report["overall_verdict"] = "INCONCLUSIVE"
        report["exit_code"] = 2
        return
    result = metrics_compare.compare_reports(baseline, report)
    report["comparison"] = result["metrics"]
    report["comparison_summary"] = {
        "overall_verdict": result["overall_verdict"],
        "exit_code": result["exit_code"],
        "counts": result["counts"],
        "regressions": result["regressions"],
        "inconclusive": result["inconclusive"],
        "warnings": result["warnings"],
        "baseline": result["baseline"],
        "candidate": result["candidate"],
    }
    report["overall_verdict"] = result["overall_verdict"]
    report["exit_code"] = result["exit_code"]


def finalize_without_baseline(report):
    result = metrics_compare.compare_reports({}, report)
    report["comparison"] = result["metrics"]
    report["comparison_summary"] = {
        "overall_verdict": result["overall_verdict"],
        "exit_code": result["exit_code"],
        "counts": result["counts"],
        "regressions": result["regressions"],
        "inconclusive": result["inconclusive"],
        "warnings": result["warnings"],
        "baseline": result["baseline"],
        "candidate": result["candidate"],
    }
    report["overall_verdict"] = result["overall_verdict"]
    report["exit_code"] = result["exit_code"]
    if report.get("errors") and report["overall_verdict"] in ("PASS", "WARN"):
        report["overall_verdict"] = "INCONCLUSIVE"
        report["exit_code"] = 2


def print_summary(report):
    print("run-metrics: tier=%s verdict=%s exit=%d artifacts=%s"
          % (report.get("tier"), report.get("overall_verdict"),
             int(report.get("exit_code", 2)), report.get("artifacts")))
    comp_summary = report.get("comparison_summary") or {}
    if comp_summary:
        counts = comp_summary.get("counts") or {}
        print("run-metrics: metrics total=%s pass=%s warn=%s regression=%s inconclusive=%s"
              % (counts.get("total"), counts.get("pass"), counts.get("warn"),
                 counts.get("regression"), counts.get("inconclusive")))
        for reason in (comp_summary.get("regressions") or [])[:20]:
            print("  REGRESSION: %s" % reason)
        for reason in (comp_summary.get("inconclusive") or [])[:20]:
            print("  INCONCLUSIVE: %s" % reason)
        for reason in (comp_summary.get("warnings") or [])[:20]:
            print("  WARN: %s" % reason)
    for error in report.get("errors") or []:
        print("  ERROR: %s" % error)


def _is_int(value):
    return isinstance(value, int) and not isinstance(value, bool)


def _is_hex64(value):
    return isinstance(value, str) and bool(HEX64_RE.match(value))


def validate_raw_module_result(result, *, mode, arm, batch_id, concurrency, rep,
                               workload_sha256, expected_hashes=None):
    """Validate the original workload JSON before any sampler normalization."""
    errors = []
    if not isinstance(result, dict):
        return ["workload result must be a JSON object"]
    if result.get("schema") != MODULE_RESULT_SCHEMA:
        errors.append("result schema %r != %s"
                      % (result.get("schema"), MODULE_RESULT_SCHEMA))
    expected_identity = {
        "mode": mode,
        "arm": arm,
        "batch_id": batch_id,
        "concurrency": concurrency,
        "rep": rep,
    }
    for key, expected in expected_identity.items():
        if key not in result:
            errors.append("workload result missing invocation field: %s" % key)
            continue
        value = result.get(key)
        if key in ("concurrency", "rep"):
            if not _is_int(value):
                errors.append("workload result invalid invocation %s: %r"
                              % (key, value))
            elif value != expected:
                errors.append("workload result invocation mismatch: %s %r != requested %r"
                              % (key, value, expected))
        else:
            if not isinstance(value, str) or not value.strip():
                errors.append("workload result invalid invocation %s: %r"
                              % (key, value))
            elif key == "batch_id":
                if value.strip() != str(expected).strip():
                    errors.append("workload result invocation mismatch: %s %r != requested %r"
                                  % (key, value, expected))
            elif value != expected:
                errors.append("workload result invocation mismatch: %s %r != requested %r"
                              % (key, value, expected))
    hashes = {"workload_sha256": workload_sha256}
    if isinstance(expected_hashes, dict):
        hashes.update(expected_hashes)
    if "workload_sha256" not in result:
        errors.append("workload result missing workload_sha256")
    else:
        raw_hash = result.get("workload_sha256")
        if not _is_hex64(raw_hash):
            errors.append("workload result bad workload_sha256: %r" % (raw_hash,))
        elif raw_hash != workload_sha256:
            errors.append("workload result workload_sha256 mismatch: %s != %s"
                          % (raw_hash, workload_sha256))
    for hash_key in ("apk_sha256", "input_hash"):
        expected = hashes.get(hash_key)
        if hash_key in result:
            value = result.get(hash_key)
            if not _is_hex64(value):
                errors.append("workload result bad %s: %r" % (hash_key, value))
            elif expected is not None and value != expected:
                errors.append("workload result %s mismatch: %s != %s"
                              % (hash_key, value, expected))
        elif expected is not None:
            errors.append("workload result missing %s" % hash_key)
    if "failures" not in result:
        errors.append("workload result missing failures array")
    elif not isinstance(result.get("failures"), list):
        errors.append("workload result failures must be a list")
    if "events" not in result:
        errors.append("workload result missing events array")
    elif not isinstance(result.get("events"), list):
        errors.append("workload result events must be a list")
    if "network" not in result:
        errors.append("workload result missing network state")
    elif not isinstance(result.get("network"), str) or not result.get("network").strip():
        errors.append("workload result network must be a nonempty string")
    if not isinstance(result.get("timings"), dict):
        errors.append("workload result missing timings object")
    if not isinstance(result.get("modules"), dict) or not result.get("modules"):
        errors.append("workload result missing modules object")
    return errors


def validate_module_relative_path(root, value):
    """Validate one relative module input path under root; reject escapes."""
    if not isinstance(value, str) or not value.strip():
        return None, "input path must be a nonempty string"
    raw = Path(value)
    if raw.is_absolute():
        return None, "input path must be relative: %s" % value
    if any(part == ".." for part in raw.parts):
        return None, "input path must not contain '..': %s" % value
    root_resolved = Path(root).resolve()
    resolved = (root_resolved / raw).resolve()
    try:
        resolved.relative_to(root_resolved)
    except ValueError:
        return None, "input path escapes %s: %s" % (root_resolved, value)
    if resolved == root_resolved:
        return None, "input path must name a file: %s" % value
    return resolved, None


def _validate_module_input_spec(name, spec, root, require_files):
    errors = []
    if not isinstance(spec, dict):
        return ["input %s must be an object with path and sha256" % name], None
    for forbidden in MODULE_FORBIDDEN_KEYS:
        if forbidden in spec:
            errors.append("input %s must not define command hook: %s"
                          % (name, forbidden))
    resolved, path_error = validate_module_relative_path(root, spec.get("path"))
    if path_error:
        errors.append("input %s: %s" % (name, path_error))
    sha = spec.get("sha256")
    if not _is_hex64(sha):
        errors.append("input %s: sha256 must be 64 lowercase hex characters" % name)
    if resolved is not None:
        if require_files and not resolved.is_file():
            errors.append("input %s: missing file %s" % (name, resolved))
        elif resolved.is_file() and _is_hex64(sha):
            actual = benchlib.sha256_file(resolved)
            if actual != sha:
                errors.append("input %s: sha256 mismatch (%s != %s)"
                              % (name, actual, sha))
    info = {"path": str(resolved) if resolved else None, "sha256": sha}
    return errors, info


def validate_module_manifest(manifest, root=MODULE_INPUTS_ROOT, arm=None,
                             require_files=False):
    """Validate the private module-inputs manifest and all relative inputs.

    Returns ``(errors, validated_inputs)``. Rejects unknown arms, wrong arm
    inventories, non-relative or escaping paths, missing files and bad hashes.
    """
    errors = []
    inputs = {}
    if not isinstance(manifest, dict):
        return ["module manifest must be a JSON object"], inputs
    for forbidden in MODULE_FORBIDDEN_KEYS:
        if forbidden in manifest:
            errors.append("module manifest must not define command hook: %s" % forbidden)
    if manifest.get("schema") != MODULE_INPUTS_SCHEMA:
        errors.append("module manifest schema must be %s" % MODULE_INPUTS_SCHEMA)
    if not _is_hex64(manifest.get("workload_sha256")):
        errors.append("module manifest workload_sha256 must be 64 lowercase hex characters")
    raw_inputs = manifest.get("inputs")
    if not isinstance(raw_inputs, dict) or not raw_inputs:
        errors.append("module manifest inputs must be a nonempty object")
    else:
        for name in sorted(raw_inputs):
            if not isinstance(name, str) or not name.strip():
                errors.append("module manifest input name must be nonempty")
                continue
            item_errors, info = _validate_module_input_spec(
                name, raw_inputs[name], root, require_files)
            errors.extend(item_errors)
            inputs[name] = info
    if "workload" in manifest:
        if isinstance(manifest["workload"], dict):
            for forbidden in MODULE_FORBIDDEN_KEYS:
                if forbidden in manifest["workload"]:
                    errors.append("module workload must not define command hook: %s"
                                  % forbidden)
        item_errors, info = _validate_module_input_spec(
            "workload", manifest["workload"], root, require_files)
        errors.extend(item_errors)
        if (isinstance(manifest["workload"], dict)
                and _is_hex64(manifest.get("workload_sha256"))
                and manifest["workload"].get("sha256") != manifest.get("workload_sha256")):
            errors.append("module manifest workload sha256 does not match workload_sha256")
        inputs["workload"] = info
    raw_arms = manifest.get("arms")
    if not isinstance(raw_arms, dict):
        errors.append("module manifest arms must be an object")
        raw_arms = {}
    for key in sorted(raw_arms):
        if key not in MODULE_ARMS:
            errors.append("unknown module arm in manifest: %s" % key)
            continue
        value = raw_arms[key]
        expected = MODULE_RUN_ARMS[key]
        if (not isinstance(value, list)
                or any(not isinstance(v, str) for v in value)
                or len(value) != len(set(value))
                or sorted(value) != sorted(expected)):
            errors.append("module arm %s inventory mismatch: got %r expected %r"
                          % (key, value, list(expected)))
    if arm is not None:
        if not isinstance(arm, str) or arm not in MODULE_ARMS:
            errors.append("unknown module arm: %s" % arm)
        elif arm not in raw_arms:
            errors.append("module manifest does not define arm: %s" % arm)
    return errors, inputs


def load_module_manifest(root=MODULE_INPUTS_ROOT, arm=None, require_files=True):
    """Load and validate the private module-inputs manifest.

    Returns ``(manifest, path, inputs, errors)``. On success ``manifest`` is
    the loaded object, ``inputs`` maps validated input names to paths and
    hashes, and ``errors`` is empty. On failure ``manifest`` is None, ``inputs``
    is empty, and ``errors`` lists every validation problem.
    """
    path = Path(root) / "manifest.json"
    if not path.is_file():
        return None, path, {}, ["missing module inputs manifest: %s" % path]
    try:
        manifest = json.loads(path.read_text())
    except (OSError, ValueError) as exc:
        return None, path, {}, ["cannot read module inputs manifest %s: %s" % (path, exc)]
    errors, inputs = validate_module_manifest(
        manifest, root=root, arm=arm, require_files=require_files)
    if errors:
        return None, path, {}, errors
    return manifest, path, inputs, []


def validate_module_args(args):
    errors = []
    arm = getattr(args, "arm", None)
    if arm not in MODULE_ARMS:
        errors.append("--arm must be one of: %s" % ", ".join(MODULE_ARMS))
    batch = getattr(args, "batch", None)
    batch_id = str(batch).strip() if batch is not None else ""
    if not batch_id:
        errors.append("--batch must be a nonempty batch ID")
    elif arm == "matrix" and batch_id not in MODULE_BATCHES:
        errors.append("--batch for --arm matrix must be 1..6 (got %r)" % batch_id)
    concurrency = getattr(args, "concurrency", None)
    if concurrency not in MODULE_CONCURRENCIES:
        errors.append("--concurrency must be 1 or 5 (got %r)" % (concurrency,))
    reps = getattr(args, "reps", None)
    if not _is_int(reps) or reps not in MODULE_REPS:
        errors.append("--reps must be 1..5 (got %r)" % (reps,))
    if getattr(args, "compare", None):
        errors.append("--compare is not supported for --tier modules")
    if getattr(args, "baseline_raydo", None):
        errors.append("--baseline-raydo is not supported for --tier modules")
    if getattr(args, "phases", None):
        errors.append("--phases is not supported for --tier modules")
    return errors


def validate_module_isolation(mode=None, host_gate=None):
    errors = []
    gate = host_gate if isinstance(host_gate, dict) else None
    if mode is None and gate is not None:
        info = gate.get("isolation")
        mode = info.get("mode") if isinstance(info, dict) else None
    elif mode is None:
        mode = benchlib.isolation_mode()
    if benchlib.normalize_isolation(mode) != "container":
        errors.append("modules tier requires container isolation; Host mode is rejected")
    if gate is not None:
        info = gate.get("isolation")
        gate_mode = info.get("mode") if isinstance(info, dict) else None
        if gate_mode != "container":
            errors.append("modules tier host gate is not container-isolated")
        if gate.get("ok") is not True:
            errors.append("modules tier host gate failed: %s"
                          % "; ".join(gate.get("reasons") or []))
    return errors


def validate_module_identity(identity):
    errors = []
    if not isinstance(identity, dict) or not identity:
        return ["missing module identity tuple"]
    for key in ("runner_commit", "runner_sha256", "manifest_sha256",
                "workload_sha256"):
        value = identity.get(key)
        if not isinstance(value, str) or not value.strip():
            errors.append("module identity %s must be nonempty" % key)
    binaries = identity.get("binary_sha256s")
    if not isinstance(binaries, dict) or not binaries:
        errors.append("module identity binary_sha256s must be a nonempty object")
    else:
        for name, sha in sorted(binaries.items()):
            if not isinstance(name, str) or not name.strip() or not _is_hex64(sha):
                errors.append("module identity binary_sha256s entry invalid: %s" % name)
    return errors


def module_identity(manifest_path, manifest, inputs):
    binary_hashes = {}
    for name, info in sorted((inputs or {}).items()):
        if isinstance(info, dict) and _is_hex64(info.get("sha256")):
            binary_hashes[name] = info["sha256"]
    return {
        "runner_commit": git_value("rev-parse", "HEAD") or "",
        "runner_sha256": benchlib.sha256_file(Path(__file__).resolve()) or "",
        "manifest_sha256": benchlib.sha256_file(manifest_path) or "",
        "workload_sha256": (manifest or {}).get("workload_sha256") or "",
        "binary_sha256s": binary_hashes,
        "image": os.environ.get("RAYDO_ISO_IMAGE", "raydo-iso-base"),
    }


def validate_module_workload_mode(mode):
    if mode not in MODULE_ARMS:
        return "--mode must be one of the MI modes: %s" % ", ".join(MODULE_ARMS)
    return None


def parse_proc_stat_text(text):
    """Parse /proc/<pid>/stat without assuming a comm without spaces/parens."""
    left = text.find("(")
    right = text.rfind(")")
    if left < 0 or right < left:
        raise ValueError("malformed proc stat")
    pid = int(text[:left].strip())
    comm = text[left + 1:right]
    fields = text[right + 1:].split()
    if len(fields) < 20:
        raise ValueError("short proc stat")
    utime = int(fields[11])
    stime = int(fields[12])
    return {
        "pid": pid,
        "comm": comm,
        "state": fields[0],
        "ppid": int(fields[1]),
        "utime_ticks": utime,
        "stime_ticks": stime,
        "cpu_ticks": utime + stime,
        "start_time": int(fields[19]),
    }


def read_proc_stat(pid, proc_root="/proc"):
    try:
        text = (Path(proc_root) / str(int(pid)) / "stat").read_text()
    except (OSError, ValueError) as exc:
        return None, "missing PID %s: %s" % (pid, exc)
    try:
        return parse_proc_stat_text(text), None
    except (ValueError, IndexError) as exc:
        return None, "malformed PID %s stat: %s" % (pid, exc)


def parse_smaps_rollup_text(text):
    values = {}
    keys = {
        "Rss": "rss_kib",
        "Pss": "pss_kib",
        "Pss_Anon": "pss_anon_kib",
        "Pss_File": "pss_file_kib",
        "Pss_Shmem": "pss_shmem_kib",
        "Shared_Clean": "shared_clean_kib",
        "Shared_Dirty": "shared_dirty_kib",
        "Private_Clean": "private_clean_kib",
        "Private_Dirty": "private_dirty_kib",
        "Anonymous": "anonymous_kib",
    }
    for line in text.splitlines():
        if ":" not in line:
            continue
        name, rest = line.split(":", 1)
        key = keys.get(name.strip())
        if key is None:
            continue
        parts = rest.split()
        if not parts:
            continue
        try:
            values[key] = int(parts[0])
        except ValueError:
            continue
    for required in ("pss_kib", "anonymous_kib"):
        if required not in values:
            raise ValueError("smaps_rollup missing %s" % required)
    values["shared_kib"] = (values.get("shared_clean_kib", 0)
                            + values.get("shared_dirty_kib", 0))
    values["private_kib"] = (values.get("private_clean_kib", 0)
                             + values.get("private_dirty_kib", 0))
    values.setdefault("rss_kib", 0)
    return values


def parse_proc_status_counters(text):
    """Parse voluntary and involuntary context switches without conflating them."""
    voluntary = 0
    nonvoluntary = 0
    rss_kib = 0
    for line in text.splitlines():
        if line.startswith("voluntary_ctxt_switches:"):
            voluntary = int(line.split()[1])
        elif line.startswith("nonvoluntary_ctxt_switches:"):
            nonvoluntary = int(line.split()[1])
        elif line.startswith("VmRSS:"):
            rss_kib = int(line.split()[1])
    return {
        "voluntary_ctxt_switches": voluntary,
        "nonvoluntary_ctxt_switches": nonvoluntary,
        "rss_kib": rss_kib,
    }


def _snapshot_metrics(stats, smaps, counters):
    return {
        "pss_mib": round(smaps["pss_kib"] / 1024.0, 3),
        "anonymous_mib": round(smaps["anonymous_kib"] / 1024.0, 3),
        "shared_mib": round(smaps["shared_kib"] / 1024.0, 3),
        "private_mib": round(smaps["private_kib"] / 1024.0, 3),
        "pss_anon_mib": round(smaps.get("pss_anon_kib", 0) / 1024.0, 3),
        "pss_file_mib": round(smaps.get("pss_file_kib", 0) / 1024.0, 3),
        "pss_shmem_mib": round(smaps.get("pss_shmem_kib", 0) / 1024.0, 3),
        "rss_mib": round(smaps.get("rss_kib", 0) / 1024.0, 3),
        "cpu_ticks": stats["cpu_ticks"],
        "voluntary_ctxt_switches": counters["voluntary_ctxt_switches"],
        "nonvoluntary_ctxt_switches": counters["nonvoluntary_ctxt_switches"],
        "wakeups": None,
        "wakeups_unavailable_reason": WAKEUPS_UNAVAILABLE_REASON,
    }


def read_process_snapshot(pid, proc_root="/proc", expected_start_time=None):
    """Read one process snapshot and verify PID/start-time identity across reads."""
    stats, error = read_proc_stat(pid, proc_root=proc_root)
    if error:
        return None, error
    base = Path(proc_root) / str(int(pid))
    try:
        smaps = parse_smaps_rollup_text((base / "smaps_rollup").read_text())
    except (OSError, ValueError) as exc:
        return None, "missing smaps_rollup for PID %d: %s" % (int(pid), exc)
    try:
        counters = parse_proc_status_counters((base / "status").read_text())
    except (OSError, ValueError) as exc:
        return None, "missing status for PID %d: %s" % (int(pid), exc)
    stats_after, error_after = read_proc_stat(pid, proc_root=proc_root)
    if error_after:
        return None, "missing PID %d after snapshot: %s" % (int(pid), error_after)
    if stats_after["start_time"] != stats["start_time"]:
        return None, ("PID %d start_time changed during snapshot: %d != %d"
                      % (int(pid), stats["start_time"], stats_after["start_time"]))
    if expected_start_time is not None and stats["start_time"] != expected_start_time:
        return None, ("PID %d start_time %d != registered Session start_time %d"
                      % (int(pid), stats["start_time"], expected_start_time))
    return {
        "pid": int(pid),
        "start_time": stats["start_time"],
        "comm": stats["comm"],
        "metrics": _snapshot_metrics(stats, smaps, counters),
    }, None


def resolve_module_cgroup_path(root, value):
    if not isinstance(value, str) or not value.strip():
        return None, None, "cgroup path must be a nonempty string"
    root_resolved = Path(root).resolve()
    raw = Path(value)
    candidate = raw if raw.is_absolute() else (root_resolved / raw)
    try:
        resolved = candidate.resolve()
        rel = resolved.relative_to(root_resolved)
    except (OSError, ValueError):
        return None, None, "cgroup path escapes %s: %s" % (root_resolved, value)
    if str(rel) in (".", ""):
        return None, None, "cgroup path must name a cgroup: %s" % value
    return resolved, rel.as_posix(), None


def read_proc_cgroup_rel(pid, cgroup_root="/sys/fs/cgroup", proc_root="/proc"):
    root = Path(cgroup_root).resolve()
    path = Path(proc_root) / str(int(pid)) / "cgroup"
    rels = []
    try:
        lines = path.read_text().splitlines()
    except OSError:
        return [], "missing cgroup for PID %s" % pid
    for line in lines:
        parts = line.split(":", 2)
        if len(parts) != 3:
            continue
        rel = parts[2].strip().lstrip("/")
        if not rel:
            continue
        try:
            full = (root / rel).resolve()
            rel_norm = full.relative_to(root).as_posix()
        except (OSError, ValueError):
            rel_norm = rel
        rels.append(rel_norm)
    if not rels:
        return [], "empty cgroup membership for PID %s" % pid
    return rels, None


def read_cgroup_int_file(path):
    try:
        text = Path(path).read_text().strip()
    except OSError:
        return None
    if not text or text == "max":
        return None
    try:
        return int(text)
    except ValueError:
        return None


def _cgroup_member(rel, allowed):
    for root_rel in allowed:
        if rel == root_rel or rel.startswith(root_rel + "/"):
            return True
    return False


def _sum_metrics(rows, key):
    return round(sum((row.get("metrics", {}).get(key) or 0.0) for row in rows), 3)


class ModuleSampler:
    """Session-cgroup and PID-start-time sampler for the MI workload tier.

    The sampler reads only paths resolved from the validated manifest/result.
    Every process is identified by ``(pid, start_time)`` and checked against the
    Session cgroup membership from ``/proc/<pid>/cgroup``. A PID reused with a
    different start time, a duplicate PID, or a missing PID rejects the sample.
    """

    def __init__(self, cgroup_root=None, proc_root="/proc", interval=0.05):
        self.cgroup_root = Path(cgroup_root
                                or os.environ.get("RAYDO_CGROUP_ROOT")
                                or "/sys/fs/cgroup").resolve()
        self.proc_root = Path(proc_root)
        self.interval = float(interval)
        self.sessions = {}
        self.session_cgroups = {}
        self.concurrency = None
        self.errors = []
        self._error_set = set()
        self._registered_raw = {}
        self.ticks = []
        self.processes = {}
        self.last_process_counters = {}
        self.pid_owner = {}
        self.host_pid = None
        self.clean_exit_check = None
        self.host_peak = {
            "cpu_ticks": 0, "voluntary_ctxt_switches": 0, "wakeups": None,
            "wakeups_unavailable_reason": WAKEUPS_UNAVAILABLE_REASON,
            "pss_mib": 0.0, "rss_mib": 0.0, "anonymous_mib": 0.0,
            "shared_mib": 0.0, "private_mib": 0.0, "pids": 0, "samples": 0,
        }
        self.session_peaks = {}
        self.session_first_seen = {}
        self.session_last_seen = {}
        self.session_observed = set()
        self.cgroup_peaks = {}

    def add_error(self, message):
        if message and message not in self._error_set:
            self._error_set.add(message)
            self.errors.append(message)

    def _exiting_cleanly(self):
        if self.clean_exit_check is None:
            return False
        try:
            return bool(self.clean_exit_check())
        except Exception:
            return False

    @staticmethod
    def _missing_proc_error(message):
        return any(token in (message or "")
                   for token in ("missing PID", "missing smaps_rollup",
                                 "missing status", "missing cgroup"))

    def register_sessions(self, specs, concurrency=None):
        if not isinstance(specs, list):
            self.add_error("progress sessions must be a list")
            return
        if concurrency is not None:
            if self.concurrency is not None and self.concurrency != concurrency:
                self.add_error("progress concurrency changed: %r != %r"
                               % (concurrency, self.concurrency))
                return
            self.concurrency = concurrency
        for spec in specs:
            if not isinstance(spec, dict):
                self.add_error("progress session entry must be an object")
                continue
            session = spec.get("session")
            if not _is_int(session) or session < 0:
                self.add_error("progress invalid session index: %r" % (session,))
                continue
            if concurrency is not None and session >= concurrency:
                self.add_error("progress session %d exceeds concurrency %d"
                               % (session, concurrency))
                continue
            raw_cgroups = spec.get("cgroups")
            if raw_cgroups is None and "cgroup" in spec:
                raw_cgroups = [spec.get("cgroup")]
            if not isinstance(raw_cgroups, list) or not raw_cgroups:
                self.add_error("progress session %d has no cgroup" % session)
                continue
            if session in self._registered_raw:
                if self._registered_raw[session] == raw_cgroups:
                    continue
                self.add_error("progress session %d cgroup changed" % session)
                continue
            resolved = []
            bad_path = False
            for raw in raw_cgroups:
                path, rel, err = resolve_module_cgroup_path(self.cgroup_root, raw)
                if err:
                    self.add_error("progress session %d: %s" % (session, err))
                    bad_path = True
                    continue
                resolved.append((path, rel))
            if bad_path or not resolved:
                continue
            self._registered_raw[session] = list(raw_cgroups)
            self.sessions[session] = resolved
            self.session_cgroups[session] = [rel for _, rel in resolved]

    def _proc_cgroup_membership(self, pid):
        rels, err = read_proc_cgroup_rel(pid, self.cgroup_root, self.proc_root)
        if err:
            return False, err
        return rels, None

    def _sample_host(self, exclude_pids, now_ns):
        if self.host_pid is None:
            return {}
        root_pid = int(self.host_pid)
        rows = {}
        try:
            names = os.listdir(self.proc_root)
        except OSError as exc:
            if self._exiting_cleanly() and self._missing_proc_error(str(exc)):
                return {}
            self.add_error("cannot scan proc root: %s" % exc)
            return {}
        for name in names:
            if not name.isdigit():
                continue
            pid = int(name)
            stats, _ = read_proc_stat(pid, self.proc_root)
            if stats is None:
                continue
            rows[pid] = stats
        if root_pid not in rows:
            if self._exiting_cleanly():
                return {}
            self.add_error("missing host PID %d" % root_pid)
            return {}
        children = {}
        for pid, stats in rows.items():
            children.setdefault(stats["ppid"], []).append(pid)
        selected = []
        stack = [root_pid]
        seen = set()
        while stack:
            pid = stack.pop()
            if pid in seen:
                continue
            seen.add(pid)
            stack.extend(children.get(pid, []))
            if pid in exclude_pids:
                continue
            selected.append(pid)
        total = {
            "cpu_ticks": 0, "voluntary_ctxt_switches": 0, "wakeups": None,
            "wakeups_unavailable_reason": WAKEUPS_UNAVAILABLE_REASON,
            "pss_mib": 0.0, "rss_mib": 0.0, "anonymous_mib": 0.0,
            "shared_mib": 0.0, "private_mib": 0.0,
            "pids": len(selected), "samples": 1,
        }
        for pid in selected:
            snap, err = read_process_snapshot(pid, self.proc_root)
            if err:
                if self._exiting_cleanly() and self._missing_proc_error(err):
                    continue
                if pid == root_pid:
                    self.add_error("missing host PID %d: %s" % (pid, err))
                continue
            metrics = snap["metrics"]
            total["cpu_ticks"] += metrics["cpu_ticks"]
            total["voluntary_ctxt_switches"] += metrics["voluntary_ctxt_switches"]
            for key in ("pss_mib", "rss_mib", "anonymous_mib",
                        "shared_mib", "private_mib"):
                total[key] += metrics[key]
        for key in ("cpu_ticks", "voluntary_ctxt_switches", "pids", "samples"):
            total[key] = int(total[key])
        for key in ("pss_mib", "rss_mib", "anonymous_mib",
                    "shared_mib", "private_mib"):
            total[key] = round(total[key], 3)
        for key in ("cpu_ticks", "voluntary_ctxt_switches", "pss_mib", "rss_mib",
                    "anonymous_mib", "shared_mib", "private_mib", "pids"):
            self.host_peak[key] = max(self.host_peak.get(key, 0) or 0, total[key])
        self.host_peak["wakeups"] = None
        self.host_peak["wakeups_unavailable_reason"] = WAKEUPS_UNAVAILABLE_REASON
        self.host_peak["samples"] = int(self.host_peak.get("samples", 0)) + 1
        return total

    def sample_once(self, now_ns=None):
        now = time.monotonic_ns() if now_ns is None else int(now_ns)
        tick = {"t_ns": now, "sessions": {}, "host": {}, "registered": bool(self.sessions),
                "valid": False, "observations": {}}
        if not self.sessions:
            return tick
        errors_before = len(self.errors)
        seen_tick = set()
        session_complete = {}
        tick_observations = {}
        for session in sorted(self.sessions):
            entries = self.sessions[session]
            allowed = self.session_cgroups[session]
            pids = []
            cgroup_ok = True
            for cg_path, _rel in entries:
                procs_path = cg_path / "cgroup.procs"
                try:
                    lines = procs_path.read_text().splitlines()
                except OSError as exc:
                    if self._exiting_cleanly():
                        cgroup_ok = False
                        continue
                    self.add_error("missing Session %d cgroup %s: %s"
                                   % (session, cg_path, exc))
                    cgroup_ok = False
                    continue
                for line in lines:
                    line = line.strip()
                    if not line:
                        continue
                    try:
                        pid = int(line)
                    except ValueError:
                        self.add_error("bad PID in Session %d cgroup: %r"
                                       % (session, line))
                        cgroup_ok = False
                        continue
                    if pid in pids:
                        self.add_error("duplicate PID %d in Session %d cgroup"
                                       % (pid, session))
                        cgroup_ok = False
                        continue
                    pids.append(pid)
            session_rows = []
            for pid in sorted(pids):
                if pid in seen_tick:
                    self.add_error("duplicate PID %d across Session cgroups" % pid)
                    continue
                seen_tick.add(pid)
                stats, err = read_proc_stat(pid, self.proc_root)
                if err:
                    if self._exiting_cleanly() and self._missing_proc_error(err):
                        continue
                    self.add_error("Session %d: %s" % (session, err))
                    continue
                start_time = stats["start_time"]
                prev = self.pid_owner.get(pid)
                if prev is not None:
                    prev_session, prev_start = prev
                    if prev_start != start_time:
                        self.add_error("recycled PID %d: start_time %d != %d"
                                       % (pid, start_time, prev_start))
                        continue
                    if prev_session != session:
                        self.add_error("duplicate PID %d in Session %d and %d"
                                       % (pid, prev_session, session))
                        continue
                else:
                    self.pid_owner[pid] = (session, start_time)
                rels, cg_err = self._proc_cgroup_membership(pid)
                if cg_err:
                    if self._exiting_cleanly() and self._missing_proc_error(cg_err):
                        continue
                    self.add_error("Session %d PID %d: %s" % (session, pid, cg_err))
                    continue
                if not any(_cgroup_member(rel, allowed) for rel in rels):
                    self.add_error("PID %d cgroup %s is not in Session %d cgroup %s"
                                   % (pid, ",".join(rels), session,
                                      ",".join(allowed)))
                    continue
                expected_start = prev[1] if prev is not None else start_time
                snap, snap_err = read_process_snapshot(
                    pid, self.proc_root, expected_start_time=expected_start)
                if snap_err:
                    if self._exiting_cleanly() and self._missing_proc_error(snap_err):
                        continue
                    self.add_error("Session %d PID %d: %s"
                                   % (session, pid, snap_err))
                    continue
                snap["cgroup"] = rels[0]
                snap["session"] = session
                key = (session, pid, start_time)
                rec = self.processes.get(key)
                cpu_ticks = snap["metrics"]["cpu_ticks"]
                voluntary = snap["metrics"]["voluntary_ctxt_switches"]
                last = self.last_process_counters.get(key)
                if last is not None:
                    if cpu_ticks < last[0] or voluntary < last[1]:
                        self.add_error("non-monotonic counters for PID %d" % pid)
                        continue
                self.last_process_counters[key] = (cpu_ticks, voluntary)
                tick_observations[key] = {
                    "t_ns": now,
                    "cpu_ticks": cpu_ticks,
                    "voluntary_ctxt_switches": voluntary,
                    "nonvoluntary_ctxt_switches":
                        snap["metrics"]["nonvoluntary_ctxt_switches"],
                }
                if rec is None:
                    rec = {
                        "pid": pid, "start_time": start_time, "session": session,
                        "comm": snap["comm"], "cgroup": snap["cgroup"],
                        "samples": 0, "first_seen_ns": now, "last_seen_ns": now,
                        "metrics": {},
                        "cpu_ticks_total": 0,
                        "voluntary_ctxt_switches_total": 0,
                        "nonvoluntary_ctxt_switches_total": 0,
                    }
                    self.processes[key] = rec
                rec["last_seen_ns"] = now
                for metric in MODULE_MEMORY_KEYS:
                    rec["metrics"][metric] = max(
                        rec["metrics"].get(metric, 0.0),
                        snap["metrics"][metric])
                rec["cpu_ticks_total"] = snap["metrics"]["cpu_ticks"]
                rec["voluntary_ctxt_switches_total"] = (
                    snap["metrics"]["voluntary_ctxt_switches"])
                rec["nonvoluntary_ctxt_switches_total"] = (
                    snap["metrics"]["nonvoluntary_ctxt_switches"])
                rec["samples"] += 1
                session_rows.append(snap)
            if session_rows:
                self.session_first_seen.setdefault(session, now)
                self.session_last_seen[session] = now
                self.session_observed.add(session)
            row = {
                "metrics": {
                    key: _sum_metrics(session_rows, key)
                    for key in MODULE_MEMORY_KEYS
                },
                "pids": len(session_rows),
                "expected_pids": len(pids),
            }
            session_complete[session] = (
                cgroup_ok and len(pids) > 0 and len(session_rows) == len(pids))
            peaks = self.session_peaks.setdefault(session, {})
            for key in MODULE_MEMORY_KEYS:
                peaks[key] = max(peaks.get(key, 0) or 0, row["metrics"][key])
            peaks["max_pids"] = max(peaks.get("max_pids", 0), row["pids"])
            tick["sessions"][session] = row
            for cg_path, _rel in entries:
                mem_peak = read_cgroup_int_file(cg_path / "memory.peak")
                pids_peak = read_cgroup_int_file(cg_path / "pids.peak")
                cg_peak = self.cgroup_peaks.setdefault(session, {})
                if mem_peak is not None:
                    cg_peak["memory_peak_mib"] = round(mem_peak / (1024.0 * 1024.0), 3)
                if pids_peak is not None:
                    cg_peak["pids_peak"] = pids_peak
        tick["host"] = self._sample_host(seen_tick, now)
        expected_sessions = (set(range(self.concurrency))
                             if _is_int(self.concurrency) else set(self.sessions))
        tick["valid"] = (
            len(self.errors) == errors_before
            and set(self.sessions) == expected_sessions
            and all(session_complete.get(s, False) for s in expected_sessions))
        if tick["valid"]:
            tick["observations"] = tick_observations
        self.ticks.append(tick)
        return tick

    def poll_progress(self, path, concurrency=None):
        path = Path(path)
        if not path.is_file():
            return False
        try:
            doc = json.loads(path.read_text())
        except (OSError, ValueError):
            return False
        if not isinstance(doc, dict) or "sessions" not in doc:
            self.add_error("progress JSON missing sessions")
            return False
        self.register_sessions(doc.get("sessions"), concurrency=concurrency)
        return True

    def _phase_counter_deltas(self, start, end, expected):
        """Sum CPU and voluntary switch deltas over adjacent valid phase ticks.

        Only adjacent sample ticks that are both concurrently valid and inside
        the phase bounds form an interval. Each process must keep the same
        ``(session, pid, start_time)`` key in both ticks and the interval must
        be positive. Returns the totals and the set of Sessions with at least
        one measurable interval.
        """
        totals = {"cpu_ticks": 0, "voluntary_ctxt_switches": 0}
        covered = set()
        if start is None or end is None or not expected:
            return totals, covered
        previous = None
        for tick in self.ticks:
            in_phase = (
                tick.get("valid")
                and start <= tick["t_ns"] <= end
                and set(tick["sessions"]) >= expected
                and all(tick["sessions"].get(s, {}).get("pids", 0) > 0
                        for s in expected))
            if not in_phase:
                previous = None
                continue
            if previous is not None:
                dt = tick["t_ns"] - previous["t_ns"]
                if dt > 0:
                    prev_obs = previous.get("observations") or {}
                    curr_obs = tick.get("observations") or {}
                    for key in sorted(set(prev_obs) & set(curr_obs)):
                        if key[0] not in expected:
                            continue
                        prev = prev_obs[key]
                        curr = curr_obs[key]
                        for field in ("cpu_ticks", "voluntary_ctxt_switches"):
                            delta = curr[field] - prev[field]
                            if delta > 0:
                                totals[field] += delta
                        covered.add(key[0])
            previous = tick
        return totals, covered

    def _phase_metrics(self, bounds, concurrency=None):
        start = bounds[0] if bounds else None
        end = bounds[1] if bounds else None
        expected = (set(range(concurrency)) if _is_int(concurrency)
                    else set(self.sessions))
        rows = []
        if start is not None and end is not None:
            rows = [
                tick for tick in self.ticks
                if tick.get("valid") and start <= tick["t_ns"] <= end
                and set(tick["sessions"]) >= expected
                and all(tick["sessions"].get(s, {}).get("pids", 0) > 0
                        for s in expected)
            ]
        peak = {key: 0 for key in MODULE_MEMORY_KEYS}
        for tick in rows:
            totals = {key: 0 for key in MODULE_MEMORY_KEYS}
            for session in expected:
                session_row = tick["sessions"].get(session) or {}
                for key in MODULE_MEMORY_KEYS:
                    totals[key] += session_row.get("metrics", {}).get(key, 0) or 0
            for key in MODULE_MEMORY_KEYS:
                peak[key] = max(peak[key], round(totals[key], 3))
        out = {key: peak[key] for key in MODULE_MEMORY_KEYS}
        deltas, covered = self._phase_counter_deltas(start, end, expected)
        counters_complete = bool(expected) and expected <= covered
        out["counters_complete"] = counters_complete
        if counters_complete:
            out["cpu_ticks"] = int(deltas["cpu_ticks"])
            out["voluntary_ctxt_switches"] = int(
                deltas["voluntary_ctxt_switches"])
        else:
            out["cpu_ticks"] = None
            out["voluntary_ctxt_switches"] = None
        out["wakeups"] = None
        out["wakeups_unavailable_reason"] = WAKEUPS_UNAVAILABLE_REASON
        out["samples"] = len(rows)
        if start is not None:
            out["start_monotonic_ns"] = start
        if end is not None:
            out["end_monotonic_ns"] = end
        return out

    def build_sample(self, result, *, mode, arm, batch_id, concurrency, rep,
                     workload_sha256, expected_hashes=None):
        raw_errors = validate_raw_module_result(
            result, mode=mode, arm=arm, batch_id=batch_id,
            concurrency=concurrency, rep=rep,
            workload_sha256=workload_sha256,
            expected_hashes=expected_hashes)
        for error in raw_errors:
            self.add_error(error)
        result = result if isinstance(result, dict) else {}
        timings = result.get("timings") if isinstance(result.get("timings"), dict) else {}
        result_phases = timings.get("phases") if isinstance(timings.get("phases"), dict) else {}
        phase_names = list(MODULE_PHASES) + [
            phase for phase in MODULE_OPTIONAL_PHASES
            if phase in result_phases
        ]
        bounds = {}
        phases_out = {}
        for phase in phase_names:
            spec = result_phases.get(phase)
            start = end = None
            if isinstance(spec, dict):
                if _is_int(spec.get("start_monotonic_ns")):
                    start = spec["start_monotonic_ns"]
                if _is_int(spec.get("end_monotonic_ns")):
                    end = spec["end_monotonic_ns"]
            bounds[phase] = (start, end)
            phases_out[phase] = self._phase_metrics((start, end), concurrency)
        session_rows = []
        pids_out = []
        for (session, pid, start_time), rec in sorted(self.processes.items()):
            pid_metrics = dict(rec.get("metrics") or {})
            pid_metrics.update({
                "cpu_ticks": rec.get("cpu_ticks_total", 0),
                "voluntary_ctxt_switches": rec.get(
                    "voluntary_ctxt_switches_total", 0),
                "nonvoluntary_ctxt_switches": rec.get(
                    "nonvoluntary_ctxt_switches_total", 0),
                "wakeups": None,
                "wakeups_unavailable_reason": WAKEUPS_UNAVAILABLE_REASON,
            })
            pids_out.append({
                "pid": pid,
                "start_time": start_time,
                "session": session,
                "comm": rec.get("comm"),
                "cgroup": rec.get("cgroup"),
                "samples": rec.get("samples", 0),
                "first_seen_ns": rec.get("first_seen_ns"),
                "last_seen_ns": rec.get("last_seen_ns"),
                "metrics": pid_metrics,
            })
        for session in range(concurrency if _is_int(concurrency) else 0):
            peaks = self.session_peaks.get(session)
            if peaks is None:
                session_rows.append({
                    "session": session,
                    "cgroups": self.session_cgroups.get(session, []),
                    "metrics": {},
                    "lifecycle": {},
                })
                continue
            metrics = {
                key: peaks.get(key, 0) for key in MODULE_MEMORY_KEYS
            }
            session_processes = [
                rec for (rec_session, _pid, _start), rec in self.processes.items()
                if rec_session == session
            ]
            cpu_total = int(sum(rec.get("cpu_ticks_total", 0)
                                for rec in session_processes))
            voluntary_total = int(sum(rec.get("voluntary_ctxt_switches_total", 0)
                                      for rec in session_processes))
            lifecycle = dict(self.cgroup_peaks.get(session, {}))
            lifecycle.update({
                "pss_peak_mib": metrics["pss_mib"],
                "anonymous_peak_mib": metrics["anonymous_mib"],
                "shared_peak_mib": metrics["shared_mib"],
                "private_peak_mib": metrics["private_mib"],
                "cpu_ticks_total": cpu_total,
                "voluntary_ctxt_switches_total": voluntary_total,
                "wakeups_total": None,
                "wakeups_unavailable_reason": WAKEUPS_UNAVAILABLE_REASON,
                "max_processes": peaks.get("max_pids", 0),
                "first_seen_ns": self.session_first_seen.get(session),
                "last_seen_ns": self.session_last_seen.get(session),
            })
            session_rows.append({
                "session": session,
                "cgroups": self.session_cgroups.get(session, []),
                "metrics": metrics,
                "lifecycle": lifecycle,
            })
        valid_ticks = [tick for tick in self.ticks if tick.get("valid")]
        if _is_int(concurrency):
            expected_sessions = set(range(concurrency))
            pids_complete = (
                not self.errors
                and set(self.sessions) == expected_sessions
                and bool(self.processes)
                and bool(valid_ticks)
                and all(any(tick["sessions"].get(s, {}).get("pids", 0) > 0
                            for tick in valid_ticks)
                        for s in expected_sessions)
            )
        else:
            pids_complete = False
        raw_failures = result.get("failures")
        failures = []
        if "failures" not in result:
            failures.append("workload result missing failures array")
        elif not isinstance(raw_failures, list):
            failures.append("workload result failures must be a list")
        else:
            failures.extend(raw_failures)
        for error in raw_errors:
            if error not in failures:
                failures.append(error)
        for error in self.errors:
            if error not in failures:
                failures.append(error)
        host = dict(self.host_peak)
        sample = {
            "sample_schema": MODULE_SAMPLE_SCHEMA,
            "mode": result.get("mode"),
            "arm": result.get("arm"),
            "batch_id": result.get("batch_id"),
            "concurrency": result.get("concurrency"),
            "rep": result.get("rep"),
            "requested": {
                "mode": mode,
                "arm": arm,
                "batch_id": batch_id,
                "concurrency": concurrency,
                "rep": rep,
            },
            "verdict": result.get("verdict"),
            "label": result.get("label"),
            "workload_sha256": result.get("workload_sha256"),
            "timings": timings,
            "events": result.get("events"),
            "phases": phases_out,
            "modules": result.get("modules"),
            "network": result.get("network"),
            "retries": result.get("retries"),
            "off_work": result.get("off_work"),
            "egress_attempts": result.get("egress_attempts"),
            "failures": failures,
            "pids": pids_out,
            "pid_set_complete": bool(pids_complete),
            "sessions": session_rows,
            "host_costs": host,
            "sampler_errors": list(self.errors),
            "sampler_ticks": len(self.ticks),
        }
        for key in ("apk_sha256", "input_hash"):
            if key in result:
                sample[key] = result.get(key)
        return sample


def module_workload_argv(workload_path, *, mode, arm, concurrency, rep, batch_id,
                         manifest_path, progress_path, result_path):
    """Build the fixed workload argv; accept only validated MI modes and arms."""
    mode_error = validate_module_workload_mode(mode)
    if mode_error:
        raise ValueError(mode_error)
    if arm not in MODULE_RUN_ARMS[mode]:
        raise ValueError("arm %r is not an MI arm for mode %s" % (arm, mode))
    if concurrency not in MODULE_CONCURRENCIES:
        raise ValueError("concurrency must be 1 or 5")
    if not _is_int(rep) or rep < 1:
        raise ValueError("rep must be a positive integer")
    if not isinstance(batch_id, str) or not batch_id.strip():
        raise ValueError("batch ID must be nonempty")
    return [
        str(workload_path),
        "--mode", mode,
        "--arm", arm,
        "--concurrency", str(concurrency),
        "--rep", str(rep),
        "--batch", batch_id.strip(),
        "--manifest", str(manifest_path),
        "--progress", str(progress_path),
        "--out", str(result_path),
    ]


def run_module_workload(argv, sampler, progress_path, result_path, artifacts,
                        name, timeout=600.0):
    """Run one validated MI workload mode and sample its Session cgroups."""
    progress_path = Path(progress_path)
    result_path = Path(result_path)
    for stale in (progress_path, result_path):
        if stale.exists():
            stale.unlink()
    try:
        proc = subprocess.Popen(
            [str(part) for part in argv], cwd=str(REPO),
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            start_new_session=True)
    except OSError as exc:
        write_log(artifacts, name, "", "%s: %s" % (type(exc).__name__, exc))
        return 127, False, "", "%s: %s" % (type(exc).__name__, exc)
    sampler.host_pid = proc.pid
    sampler.clean_exit_check = lambda: proc.poll() == 0
    timed_out = False
    deadline = time.monotonic() + float(timeout)
    try:
        while True:
            sampler.poll_progress(progress_path)
            if proc.poll() is not None:
                break
            if time.monotonic() >= deadline:
                timed_out = True
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except OSError:
                    proc.kill()
                break
            sampler.sample_once()
            if proc.poll() is not None:
                break
            if time.monotonic() >= deadline:
                timed_out = True
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except OSError:
                    proc.kill()
                break
            time.sleep(sampler.interval)
        try:
            stdout, stderr = proc.communicate(
                timeout=max(0.1, deadline - time.monotonic()))
        except subprocess.TimeoutExpired:
            timed_out = True
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except OSError:
                proc.kill()
            stdout, stderr = proc.communicate()
    except Exception:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except OSError:
            pass
        raise
    finally:
        sampler.clean_exit_check = None
    if timed_out:
        stderr = (stderr or "") + "\nTIMEOUT after %s s" % timeout
    write_log(artifacts, name, stdout, stderr)
    sampler.poll_progress(progress_path)
    return (124 if timed_out else int(proc.returncode)), timed_out, stdout or "", stderr or ""


def _is_number(value):
    return (isinstance(value, (int, float)) and not isinstance(value, bool)
            and math.isfinite(float(value)))


def _validate_phase_timings(timings, errors):
    phases = timings.get("phases") if isinstance(timings, dict) else None
    if not isinstance(phases, dict):
        errors.append("missing cold/warm phase timing")
        return
    phase_names = list(MODULE_PHASES) + [
        phase for phase in MODULE_OPTIONAL_PHASES if phase in phases
    ]
    bounds = {}
    for phase in phase_names:
        entry = phases.get(phase)
        if not isinstance(entry, dict):
            errors.append("missing %s phase timing" % phase)
            continue
        start = entry.get("start_monotonic_ns")
        end = entry.get("end_monotonic_ns")
        if not _is_int(start) or start < 0:
            errors.append("missing or invalid %s start_monotonic_ns" % phase)
        if not _is_int(end) or end < 0:
            errors.append("missing or invalid %s end_monotonic_ns" % phase)
        if _is_int(start) and _is_int(end):
            if end < start:
                errors.append("negative phase timing: %s end %d < start %d"
                              % (phase, end, start))
            bounds[phase] = (start, end)
    if all(phase in bounds for phase in MODULE_PHASES):
        if bounds["cold"][1] > bounds["warm"][0]:
            errors.append("phase timing overlap: cold ends after warm starts")


def _validate_events(sample, mode, arm, errors):
    if "events" not in sample:
        errors.append("missing events array")
        return
    events = sample.get("events")
    if not isinstance(events, list):
        errors.append("events must be a list")
        return
    expectation = _arm_expectation(mode, arm)
    if expectation is not None:
        if expectation["silence"] and events:
            errors.append("unexpected events for silence arm %s" % arm)
        elif not expectation["silence"] and not events:
            errors.append("empty events for active arm %s" % arm)
    previous = None
    dispatched = {}
    called = set()
    for index, event in enumerate(events):
        if not isinstance(event, dict):
            errors.append("event %d is not an object" % index)
            continue
        kind = event.get("kind")
        ident = event.get("id")
        stamp = event.get("monotonic_ns")
        if kind not in ("dispatch", "callback"):
            errors.append("event %d has invalid kind: %r" % (index, kind))
        if not isinstance(ident, str) or not ident.strip():
            errors.append("event %d has missing id" % index)
        if not _is_int(stamp) or stamp < 0:
            errors.append("event %d has invalid monotonic_ns" % index)
        else:
            if previous is not None and stamp < previous:
                errors.append("negative event timing: event %d monotonic_ns %d < %d"
                              % (index, stamp, previous))
            previous = stamp
        if not isinstance(ident, str) or not ident.strip():
            continue
        if kind == "dispatch":
            if ident in dispatched or ident in called:
                errors.append("duplicate dispatch ID: %s" % ident)
            dispatched[ident] = stamp if _is_int(stamp) else None
        elif kind == "callback":
            if ident in called:
                errors.append("duplicate callback ID: %s" % ident)
            elif ident not in dispatched:
                errors.append("unpaired callback ID: %s" % ident)
            else:
                dispatch_stamp = dispatched.get(ident)
                if (_is_int(dispatch_stamp) and _is_int(stamp)
                        and stamp < dispatch_stamp):
                    errors.append("negative callback timing for %s: %d < %d"
                                  % (ident, stamp, dispatch_stamp))
            called.add(ident)
    for ident in sorted(dispatched):
        if ident not in called:
            errors.append("unpaired dispatch ID: %s" % ident)


def _sample_network_state(sample):
    value = sample.get("network")
    if isinstance(value, str):
        return value.strip().lower()
    if isinstance(value, dict):
        for key in ("state", "profile", "mode"):
            candidate = value.get(key)
            if isinstance(candidate, str):
                return candidate.strip().lower()
    return None


def _validate_modules(sample, mode, arm, errors):
    modules = sample.get("modules")
    target = (MODULE_TARGET_MODULES.get(mode) if isinstance(mode, str) else None)
    if not isinstance(modules, dict) or not modules:
        errors.append("absent modules: module status missing")
        return
    if target and target not in modules:
        errors.append("absent module: missing target module %s" % target)
    for name, entry in sorted(modules.items()):
        if not isinstance(name, str) or not name.strip():
            errors.append("module status has empty name")
            continue
        if not isinstance(entry, dict):
            errors.append("module %s status is not an object" % name)
            continue
        if entry.get("id") != name:
            errors.append("module %s id mismatch: %r" % (name, entry.get("id")))
        attached = entry.get("attached")
        if not isinstance(attached, bool):
            errors.append("module %s attached must be a boolean" % name)
        label = entry.get("label")
        if not isinstance(label, str) or not label.strip():
            errors.append("missing module label for %s" % name)
        elif attached is True:
            low = label.strip().lower()
            if low in ("off", "detached") or ":off(" in low or low.endswith(":off"):
                errors.append("wrong label for attached module %s: %r" % (name, label))
        profile = entry.get("profile")
        if not isinstance(profile, str) or not profile.strip():
            errors.append("module %s profile must be a nonempty string" % name)
        elif attached is True and profile.strip() == "off":
            errors.append("wrong label for attached module %s: profile off" % name)
    expectation = _arm_expectation(mode, arm)
    if expectation is None:
        errors.append("no module expectation for arm: %r" % (arm,))
        return
    target_entry = modules.get(expectation["target"])
    if isinstance(target_entry, dict):
        name = expectation["target"]
        if target_entry.get("attached") is not expectation["attached"]:
            errors.append("arm %s: module %s attached=%r expected %r"
                          % (arm, name, target_entry.get("attached"),
                             expectation["attached"]))
        profile = target_entry.get("profile")
        if profile != expectation["profile"]:
            errors.append("arm %s: module %s profile=%r expected %r"
                          % (arm, name, profile, expectation["profile"]))
        expected_fidelity = expectation["fidelity_label"]
        fidelity = target_entry.get("fidelity_label")
        if expected_fidelity is None:
            if fidelity not in (None, "") and not (
                    isinstance(fidelity, str) and not fidelity.strip()):
                errors.append("arm %s: module %s has active fidelity_label %r"
                              % (arm, name, fidelity))
        elif fidelity != expected_fidelity:
            errors.append("arm %s: module %s fidelity_label=%r expected %r"
                          % (arm, name, fidelity, expected_fidelity))
        expected_auto = expectation["auto"]
        auto = target_entry.get("auto")
        if expected_auto is None:
            if auto not in (None, "") and not (
                    isinstance(auto, str) and not auto.strip()):
                errors.append("arm %s: module %s unexpected auto reason %r"
                              % (arm, name, auto))
        elif auto != expected_auto:
            errors.append("arm %s: module %s auto=%r expected %r"
                          % (arm, name, auto, expected_auto))
        if "installed_packages" in expectation:
            packages = target_entry.get("installed_packages")
            if (not isinstance(packages, list)
                    or any(not isinstance(p, str) or not p.strip() for p in packages)
                    or sorted(packages) != sorted(expectation["installed_packages"])):
                errors.append("arm %s: module %s installed_packages=%r expected %r"
                              % (arm, name, packages,
                                 expectation["installed_packages"]))
    network_state = _sample_network_state(sample)
    if network_state is None:
        errors.append("missing network state")
    elif network_state != expectation["network"]:
        errors.append("arm %s: network state %r expected %r"
                      % (arm, network_state, expectation["network"]))


def _validate_phase_metrics(sample, errors):
    phases = sample.get("phases")
    if not isinstance(phases, dict):
        errors.append("missing cold/warm phase metrics")
        return
    timings = sample.get("timings")
    timed_phases = (timings.get("phases")
                    if isinstance(timings, dict) and isinstance(timings.get("phases"), dict)
                    else {})
    phase_names = list(MODULE_PHASES) + [
        phase for phase in MODULE_OPTIONAL_PHASES
        if phase in phases or phase in timed_phases
    ]
    for phase in phase_names:
        entry = phases.get(phase)
        if not isinstance(entry, dict):
            errors.append("missing %s phase metrics" % phase)
            continue
        samples = entry.get("samples")
        if not _is_int(samples) or samples < 1:
            errors.append("empty %s phase sample set" % phase)
        if entry.get("counters_complete") is False:
            errors.append("incomplete %s phase counter coverage" % phase)
        for key in MODULE_SAMPLE_MIN_MEMORY + ("cpu_ticks",
                                               "voluntary_ctxt_switches"):
            value = entry.get(key)
            if not _is_number(value) or value < 0:
                errors.append("invalid %s phase %s: %r" % (phase, key, value))
        if entry.get("wakeups") is not None:
            errors.append("invalid %s phase wakeups: %r (wakeups must be null/unavailable)"
                          % (phase, entry.get("wakeups")))
        reason = entry.get("wakeups_unavailable_reason")
        if not isinstance(reason, str) or not reason.strip():
            errors.append("missing %s phase wakeups_unavailable_reason" % phase)
        for key in ("start_monotonic_ns", "end_monotonic_ns"):
            if key in entry and not _is_int(entry.get(key)):
                errors.append("invalid %s phase %s" % (phase, key))


def validate_module_sample(sample, *, arm, concurrency, reps, workload_sha256,
                           batch_id, expected_arms):
    """Validate one module sample: invocation, labels, verdict, timings, PIDs, costs."""
    errors = []
    if not isinstance(sample, dict):
        return ["sample is not an object"]
    if "sample_schema" in sample and sample.get("sample_schema") != MODULE_SAMPLE_SCHEMA:
        errors.append("bad sample schema: %r" % (sample.get("sample_schema"),))
    sample_arm = sample.get("arm")
    if not isinstance(sample_arm, str) or sample_arm not in expected_arms:
        errors.append("unknown or missing arm: %r" % (sample_arm,))
    if "mode" not in sample:
        errors.append("missing mode")
    elif sample.get("mode") != arm:
        errors.append("mode mismatch: sample %r != report %r"
                      % (sample.get("mode"), arm))
    for forbidden in MODULE_FORBIDDEN_KEYS:
        if forbidden in sample:
            errors.append("module sample must not carry shell command field: %s"
                          % forbidden)
    requested = sample.get("requested")
    if not isinstance(requested, dict):
        errors.append("missing requested invocation")
    else:
        for key in ("mode", "arm", "batch_id", "concurrency", "rep"):
            if key not in requested:
                errors.append("missing requested invocation field: %s" % key)
        if requested.get("mode") != arm:
            errors.append("requested mode mismatch: %r != %r"
                          % (requested.get("mode"), arm))
        if requested.get("arm") != sample_arm:
            errors.append("swapped result: result arm %r != requested arm %r"
                          % (sample_arm, requested.get("arm")))
        if str(requested.get("batch_id") or "").strip() != batch_id:
            errors.append("requested batch_id %r does not match report batch_id %r"
                          % (requested.get("batch_id"), batch_id))
        if requested.get("concurrency") != concurrency:
            errors.append("requested concurrency %r does not match report %r"
                          % (requested.get("concurrency"), concurrency))
        if requested.get("rep") != sample.get("rep"):
            errors.append("requested rep %r does not match result rep %r"
                          % (requested.get("rep"), sample.get("rep")))
    if "batch_id" not in sample:
        errors.append("missing batch_id")
    elif str(sample.get("batch_id") or "").strip() != batch_id:
        errors.append("sample batch_id %r does not match report batch_id %r"
                      % (sample.get("batch_id"), batch_id))
    sample_concurrency = sample.get("concurrency")
    if not _is_int(sample_concurrency) or sample_concurrency not in MODULE_CONCURRENCIES:
        errors.append("invalid or missing sample concurrency: %r" % (sample_concurrency,))
    elif sample_concurrency != concurrency:
        errors.append("mixed concurrency: sample %r != report %r"
                      % (sample_concurrency, concurrency))
    rep = sample.get("rep")
    if not _is_int(rep) or rep < 1 or rep > reps:
        errors.append("invalid or missing rep: %r" % (rep,))
    if sample.get("verdict") != "PASS":
        errors.append("failed verdict: %r" % (sample.get("verdict"),))
    label = sample.get("label")
    if not isinstance(label, str) or not label.strip():
        errors.append("missing label")
    _validate_modules(sample, arm, sample_arm, errors)
    sample_hash = sample.get("workload_sha256")
    if not _is_hex64(sample_hash):
        errors.append("bad workload hash: %r" % (sample_hash,))
    elif sample_hash != workload_sha256:
        errors.append("workload hash mismatch: %s != %s"
                      % (sample_hash, workload_sha256))
    for hash_key in ("apk_sha256", "input_hash"):
        if hash_key in sample and not _is_hex64(sample.get(hash_key)):
            errors.append("bad %s: %r" % (hash_key, sample.get(hash_key)))
    timings = sample.get("timings")
    if not isinstance(timings, dict):
        errors.append("missing timing")
    else:
        inject = timings.get("inject_monotonic_ns")
        app = timings.get("app_monotonic_ns")
        if not _is_int(inject) or inject < 0:
            errors.append("missing or invalid inject_monotonic_ns")
        if not _is_int(app) or app < 0:
            errors.append("missing or invalid app_monotonic_ns")
        if _is_int(inject) and _is_int(app) and app < inject:
            errors.append("negative timing: app_monotonic_ns %d < inject_monotonic_ns %d"
                          % (app, inject))
        _validate_phase_timings(timings, errors)
    _validate_events(sample, arm, sample_arm, errors)
    _validate_phase_metrics(sample, errors)
    for key in ("retries", "off_work", "egress_attempts"):
        value = sample.get(key)
        if not _is_int(value) or value < 0:
            errors.append("missing or invalid %s: %r" % (key, value))
    pids = sample.get("pids")
    if not isinstance(pids, list) or not pids:
        errors.append("incomplete PID set: missing or empty pids")
    else:
        seen = set()
        seen_pids = {}
        sessions_seen = set()
        for index, entry in enumerate(pids):
            if not isinstance(entry, dict):
                errors.append("incomplete PID set: entry %d is not an object" % index)
                continue
            pid = entry.get("pid")
            start = entry.get("start_time")
            session = entry.get("session")
            if not _is_int(pid) or pid <= 0:
                errors.append("incomplete PID set: bad pid at entry %d" % index)
            if not _is_int(start) or start <= 0:
                errors.append("incomplete PID set: missing start_time at entry %d" % index)
            if not _is_int(session) or session < 0 or session >= concurrency:
                errors.append("incomplete PID set: bad session at entry %d" % index)
            else:
                sessions_seen.add(session)
            key = (pid, start)
            if key in seen:
                errors.append("incomplete PID set: duplicate pid/start_time %r" % (key,))
            elif _is_int(pid) and pid in seen_pids:
                previous_start = seen_pids[pid]
                if previous_start != start:
                    errors.append("incomplete PID set: recycled PID %d start_time %r != %r"
                                  % (pid, start, previous_start))
                else:
                    errors.append("incomplete PID set: duplicate PID %d" % pid)
            if _is_int(pid):
                seen_pids[pid] = start
            seen.add(key)
            metrics = entry.get("metrics")
            if not isinstance(metrics, dict):
                errors.append("incomplete PID set: invalid metrics at entry %d" % index)
            else:
                for key_name in MODULE_SAMPLE_MIN_MEMORY + ("cpu_ticks",
                                                            "voluntary_ctxt_switches"):
                    value = metrics.get(key_name)
                    if value is None or not _is_number(value) or value < 0:
                        errors.append("incomplete PID set: invalid metric %s at entry %d"
                                      % (key_name, index))
                if metrics.get("wakeups") is not None:
                    errors.append("incomplete PID set: wakeups must be null/unavailable at entry %d"
                                  % index)
        missing_sessions = [s for s in range(concurrency) if s not in sessions_seen]
        if missing_sessions:
            errors.append("incomplete PID set: missing session(s) %s" % missing_sessions)
    if sample.get("pid_set_complete") is not True:
        errors.append("incomplete PID set: pid_set_complete is not true")
    session_rows = sample.get("sessions")
    if not isinstance(session_rows, list) or len(session_rows) != concurrency:
        errors.append("incomplete per-Session metrics: expected %d session rows"
                      % concurrency)
    else:
        seen_rows = set()
        for row in session_rows:
            if not isinstance(row, dict):
                errors.append("invalid per-Session metrics row")
                continue
            session = row.get("session")
            metrics = row.get("metrics")
            if not _is_int(session) or session < 0 or session >= concurrency:
                errors.append("invalid session index in metrics: %r" % (session,))
            else:
                if session in seen_rows:
                    errors.append("duplicate per-Session metrics: %d" % session)
                seen_rows.add(session)
            if not isinstance(metrics, dict) or not metrics:
                errors.append("missing per-Session metrics for session %r" % (session,))
            elif "host" in metrics or "host_costs" in metrics:
                errors.append("Host costs must be separate from Session metrics")
            else:
                for key_name in MODULE_MEMORY_KEYS:
                    value = metrics.get(key_name)
                    if value is None or not _is_number(value) or value < 0:
                        errors.append("missing per-Session %s for session %r"
                                      % (key_name, session))
            lifecycle = row.get("lifecycle")
            if not isinstance(lifecycle, dict) or not lifecycle:
                errors.append("missing per-Session lifecycle metrics for session %r"
                              % (session,))
            else:
                for key_name in ("cpu_ticks_total", "voluntary_ctxt_switches_total"):
                    value = lifecycle.get(key_name)
                    if value is None or not _is_number(value) or value < 0:
                        errors.append("missing per-Session lifecycle %s for session %r"
                                      % (key_name, session))
                if lifecycle.get("wakeups_total") is not None:
                    errors.append("per-Session wakeups_total must be null/unavailable")
                reason = lifecycle.get("wakeups_unavailable_reason")
                if not isinstance(reason, str) or not reason.strip():
                    errors.append("missing per-Session wakeups_unavailable_reason")
        missing_rows = [s for s in range(concurrency) if s not in seen_rows]
        if missing_rows:
            errors.append("incomplete per-Session metrics: missing session(s) %s"
                          % missing_rows)
    host_costs = sample.get("host_costs", sample.get("host"))
    if not isinstance(host_costs, dict) or not host_costs:
        errors.append("missing separate Host costs")
    else:
        if host_costs.get("wakeups") is not None:
            errors.append("Host wakeups must be null/unavailable")
        reason = host_costs.get("wakeups_unavailable_reason")
        if not isinstance(reason, str) or not reason.strip():
            errors.append("missing Host wakeups_unavailable_reason")
        value = host_costs.get("voluntary_ctxt_switches")
        if value is None or not _is_number(value) or value < 0:
            errors.append("missing or invalid Host voluntary_ctxt_switches")
    if "failures" not in sample:
        errors.append("missing failures array")
    else:
        failures = sample.get("failures")
        if not isinstance(failures, list):
            errors.append("failures must be a list")
        elif failures:
            errors.append("sample failures: %s" % "; ".join(str(f) for f in failures))
    return errors


def validate_module_report(report):
    errors = []
    if not isinstance(report, dict):
        return ["module report is not an object"]
    if report.get("schema") != MODULE_SCHEMA:
        errors.append("bad module report schema: %r" % (report.get("schema"),))
    if report.get("tier") != "modules":
        errors.append("module report tier must be modules")
    if report.get("isolation") != "container":
        errors.append("Host mode rejected: isolation is %r, require 'container'"
                      % (report.get("isolation"),))
    batch_id = report.get("batch_id")
    if not isinstance(batch_id, str) or not batch_id.strip():
        errors.append("missing batch_id")
    errors.extend(validate_module_identity(report.get("identity")))
    if not _is_hex64(report.get("workload_sha256")):
        errors.append("bad workload hash in report: %r" % (report.get("workload_sha256"),))
    for key in ("complete", "errors", "failures", "off_work", "egress_attempts",
                "retries", "arms", "arm", "concurrency", "reps"):
        if key not in report:
            errors.append("missing module report field: %s" % key)
    if "errors" in report and not isinstance(report.get("errors"), list):
        errors.append("module report errors must be a list")
    arms = report.get("arms")
    if not isinstance(arms, dict):
        errors.append("module report arms must be an object")
    else:
        report_arm = report.get("arm")
        controls = (MODULE_RUN_ARMS.get(report_arm, ())
                    if isinstance(report_arm, str) else ())
        for control in controls:
            entry = arms.get(control)
            if not isinstance(entry, dict) or not isinstance(entry.get("samples"), list):
                errors.append("missing arm samples: %s" % control)
    return errors


def build_module_report(args, manifest, host_gate, identity, samples,
                        collection_errors=None, provenance=None):
    """Aggregate fixture or live module samples into one honest MI report."""
    errors = list(collection_errors or [])
    errors.extend(validate_module_args(args))
    arm = getattr(args, "arm", None)
    batch_id = str(getattr(args, "batch", "") or "").strip()
    concurrency = getattr(args, "concurrency", None)
    reps = getattr(args, "reps", None)
    expected_arms = (MODULE_RUN_ARMS.get(arm, ())
                     if isinstance(arm, str) else ())
    manifest = manifest if isinstance(manifest, dict) else {}
    workload_sha256 = manifest.get("workload_sha256")
    if not _is_hex64(workload_sha256):
        errors.append("bad workload hash in manifest: %r" % (workload_sha256,))
    gate = host_gate if isinstance(host_gate, dict) else {}
    gate_info = gate.get("isolation") if isinstance(gate.get("isolation"), dict) else {}
    gate_mode = gate_info.get("mode")
    isolation = gate_mode if gate_mode else "host"
    errors.extend(validate_module_isolation(host_gate=gate))
    errors.extend(validate_module_identity(identity))
    arms_out = {}
    for control in expected_arms:
        arms_out[control] = {
            "arm": control,
            "samples": [],
            "valid_samples": 0,
            "required_samples": reps if _is_int(reps) else None,
            "complete": False,
        }
    off_work = 0
    egress_attempts = 0
    retries = 0
    failures = []
    if not isinstance(samples, list):
        errors.append("module samples must be a list")
        samples = []
    if not samples:
        errors.append("no module samples")
    valid_reps = {control: [] for control in expected_arms}
    for index, sample in enumerate(samples):
        sample_errors = validate_module_sample(
            sample, arm=arm, concurrency=concurrency, reps=reps,
            workload_sha256=workload_sha256, batch_id=batch_id,
            expected_arms=expected_arms)
        sample_arm = sample.get("arm") if isinstance(sample, dict) else None
        arm_key = sample_arm if isinstance(sample_arm, str) else None
        record = dict(sample) if isinstance(sample, dict) else {"value": sample}
        record["valid"] = not sample_errors
        if sample_errors:
            record["validation_errors"] = list(sample_errors)
            for error in sample_errors:
                errors.append("sample %d (%s): %s" % (index, sample_arm, error))
        if arm_key in arms_out:
            arms_out[arm_key]["samples"].append(record)
        if not sample_errors and arm_key in arms_out:
            arms_out[arm_key]["valid_samples"] += 1
            valid_reps[arm_key].append(sample.get("rep"))
        if isinstance(sample, dict):
            for key in ("off_work", "egress_attempts", "retries"):
                value = sample.get(key)
                if _is_int(value) and value >= 0:
                    if key == "off_work":
                        off_work += value
                    elif key == "egress_attempts":
                        egress_attempts += value
                    else:
                        retries += value
            sample_failures = sample.get("failures", [])
            if isinstance(sample_failures, list):
                failures.extend(sample_failures)
    for control in expected_arms:
        entry = arms_out[control]
        reps_seen = valid_reps[control]
        exact_reps = (len(reps_seen) == reps
                      and len(set(reps_seen)) == len(reps_seen)
                      and set(reps_seen) == set(range(1, (reps or 0) + 1)))
        entry["complete"] = exact_reps and entry["valid_samples"] == reps
        if not entry["complete"]:
            errors.append("arm %s: %d/%s verified samples (reps=%r)"
                          % (control, entry["valid_samples"], reps, reps_seen))
    if off_work:
        errors.append("off_work is %d, require 0" % off_work)
    if egress_attempts:
        errors.append("egress_attempts is %d, require 0" % egress_attempts)
    if retries:
        errors.append("retries is %d, require 0" % retries)
    report = {
        "schema": MODULE_SCHEMA,
        "raydo_version": read_version(),
        "commit": git_value("rev-parse", "HEAD"),
        "branch": git_value("rev-parse", "--abbrev-ref", "HEAD"),
        "utc": benchlib.utc_now(),
        "tier": "modules",
        "arm": arm,
        "batch_id": batch_id,
        "concurrency": concurrency,
        "reps": reps,
        "identity": identity,
        "workload_sha256": workload_sha256,
        "host_gate": host_gate,
        "provenance": provenance,
        "isolation": isolation,
        "complete": False,
        "errors": errors,
        "failures": failures,
        "off_work": off_work,
        "egress_attempts": egress_attempts,
        "retries": retries,
        "arms": arms_out,
        "metrics": {},
        "comparison": None,
        "comparison_summary": None,
        "overall_verdict": "INCONCLUSIVE",
        "exit_code": 2,
        "notes": [
            "Measured by tools/bench/run-metrics.py; schema %s." % MODULE_SCHEMA,
            "Module tier keeps release metrics separate; complete requires all "
            "required verified samples, container isolation, zero off_work, zero "
            "egress_attempts and zero retries.",
            "Raw module inputs and reports stay under .cache/ and are never committed.",
        ],
        "artifacts": (str(Path(args.artifacts).resolve())
                      if getattr(args, "artifacts", None) else None),
    }
    report_errors = validate_module_report(report)
    for error in report_errors:
        if error not in report["errors"]:
            report["errors"].append(error)
    arms_complete = bool(expected_arms) and all(
        arms_out[control]["complete"] for control in expected_arms)
    complete = (not report["errors"] and arms_complete
                and isolation == "container" and bool(batch_id.strip())
                and not off_work and not egress_attempts)
    report["complete"] = complete
    report["overall_verdict"] = "PASS" if complete else "INCONCLUSIVE"
    report["exit_code"] = 0 if complete else 2
    return report


def collect_module_samples(args, manifest, inputs_root=MODULE_INPUTS_ROOT,
                           manifest_path=None):
    """Run the pinned MI workload through the live Session sampler.

    The workload path is resolved only from the validated private manifest.
    The sampler passes fixed MI mode/arm arguments (never a shell command) and
    samples Session cgroups, PID start times, smaps_rollup, CPU and wakeups.
    """
    mode = getattr(args, "arm", None)
    mode_error = validate_module_workload_mode(mode)
    if mode_error:
        return [], [mode_error]
    root = Path(inputs_root)
    manifest_errors, inputs = validate_module_manifest(
        manifest, root=root, arm=mode, require_files=True)
    if manifest_errors:
        return [], ["manifest validation failed: %s" % e for e in manifest_errors]
    workload_info = inputs.get("workload")
    if not isinstance(workload_info, dict) or not workload_info.get("path"):
        return [], ["missing module workload input in manifest"]
    workload_path = Path(workload_info["path"])
    if not workload_path.is_file():
        return [], ["missing module workload file: %s" % workload_path]
    if not os.access(str(workload_path), os.X_OK):
        return [], ["module workload is not executable: %s" % workload_path]
    if manifest_path is None:
        manifest_path = root / "manifest.json"
    manifest_path = Path(manifest_path)
    concurrency = getattr(args, "concurrency", None)
    reps = getattr(args, "reps", None)
    batch_id = str(getattr(args, "batch", "") or "").strip()
    art_root = Path(getattr(args, "artifacts", None)
                    or (REPO / ".cache/metrics")) / "modules"
    art_root.mkdir(parents=True, exist_ok=True)
    samples = []
    errors = []
    controls = MODULE_RUN_ARMS[mode]
    for rep in range(1, int(reps or 0) + 1):
        for control in controls:
            run_dir = art_root / ("rep-%d-%s" % (rep, control))
            run_dir.mkdir(parents=True, exist_ok=True)
            progress_path = run_dir / "progress.json"
            result_path = run_dir / "result.json"
            for artifact in (progress_path, result_path):
                if artifact.exists():
                    artifact.unlink()
            sampler = ModuleSampler(interval=0.05)
            try:
                argv = module_workload_argv(
                    workload_path, mode=mode, arm=control,
                    concurrency=concurrency, rep=rep, batch_id=batch_id,
                    manifest_path=manifest_path, progress_path=progress_path,
                    result_path=result_path)
            except ValueError as exc:
                errors.append("arm %s rep %d: %s" % (control, rep, exc))
                continue
            rc, timed_out, _stdout, stderr = run_module_workload(
                argv, sampler, progress_path, result_path, art_root,
                "rep%d-%s" % (rep, control))
            if timed_out:
                errors.append("arm %s rep %d workload timed out" % (control, rep))
            elif rc != 0:
                errors.append("arm %s rep %d workload exited %d: %s"
                              % (control, rep, rc, (stderr or "")[-200:]))
            result = read_json(result_path)
            if not isinstance(result, dict):
                errors.append("arm %s rep %d produced no result JSON"
                              % (control, rep))
                continue
            if result.get("schema") != MODULE_RESULT_SCHEMA:
                errors.append("arm %s rep %d result schema %r != %s"
                              % (control, rep, result.get("schema"),
                                 MODULE_RESULT_SCHEMA))
            expected_hashes = {}
            for hash_key in ("apk_sha256", "input_hash"):
                if hash_key in manifest:
                    expected_hashes[hash_key] = manifest.get(hash_key)
            sample = sampler.build_sample(
                result, mode=mode, arm=control, batch_id=batch_id,
                concurrency=concurrency, rep=rep,
                workload_sha256=manifest.get("workload_sha256"),
                expected_hashes=expected_hashes)
            samples.append(sample)
    if not samples and not errors:
        errors.append("no module samples collected")
    return samples, errors


def run_modules_tier(args, out_path, base_artifacts):
    arg_errors = validate_module_args(args)
    if arg_errors:
        for error in arg_errors:
            print("run-metrics: %s" % error, file=sys.stderr)
        return 2
    iso_errors = validate_module_isolation(mode=benchlib.isolation_mode())
    if iso_errors:
        for error in iso_errors:
            print("run-metrics: %s" % error, file=sys.stderr)
        return 2
    manifest, manifest_path, inputs, manifest_errors = load_module_manifest(
        MODULE_INPUTS_ROOT, arm=args.arm, require_files=True)
    if manifest is None:
        for error in manifest_errors:
            print("run-metrics: %s" % error, file=sys.stderr)
        return 2
    check_lock = os.environ.get("RAYDO_ART_LOCK_SLOT") != "all"
    host_gate = wait_host(args.wait_host, check_lock)
    gate_errors = validate_module_isolation(
        mode=benchlib.isolation_mode(), host_gate=host_gate)
    identity = module_identity(manifest_path, manifest, inputs)
    provenance = benchlib.provenance(
        REPO, binaries=[], profile="release", gate=host_gate, engine="art",
        extra={"tier": "modules", "arm": args.arm, "batch_id": str(args.batch),
               "concurrency": args.concurrency, "reps": args.reps,
               "artifacts": str(base_artifacts),
               "wait_host_s": host_gate.get("wait_host_s"),
               "wait_attempts": host_gate.get("wait_attempts")})
    if gate_errors:
        report = build_module_report(
            args, manifest, host_gate, identity, [],
            collection_errors=list(gate_errors), provenance=provenance)
        benchlib.write_json(out_path, report)
        print_summary(report)
        if getattr(args, "json", False):
            print(json.dumps(report, indent=2, sort_keys=True))
        return 2
    samples, collection_errors = collect_module_samples(
        args, manifest, manifest_path=manifest_path)
    report = build_module_report(
        args, manifest, host_gate, identity, samples,
        collection_errors=list(collection_errors),
        provenance=provenance)
    benchlib.write_json(out_path, report)
    refused = []
    if getattr(args, "accept_baseline", None):
        reason = publication_refusal(report, args, "accept-baseline")
        if reason:
            refused.append(reason)
    if getattr(args, "emit_release", None):
        reason = publication_refusal(report, args, "emit-release")
        if reason:
            refused.append(reason)
    if refused:
        for reason in refused:
            print("run-metrics: %s" % reason, file=sys.stderr)
        report["errors"].extend(refused)
        report["complete"] = False
        report["overall_verdict"] = "INCONCLUSIVE"
        report["exit_code"] = 2
        benchlib.write_json(out_path, report)
    print_summary(report)
    if getattr(args, "json", False):
        print(json.dumps(report, indent=2, sort_keys=True))
    return int(report.get("exit_code", 2))


def publication_refusal(report, args, kind):
    if report.get("tier") == "modules":
        return "%s refused: tier modules never publishes release artifacts" % kind
    if report.get("errors"):
        return "%s refused: report has errors (%s)" % (kind, report["errors"][0])
    if report.get("overall_verdict") != "PASS":
        return "%s refused: overall verdict %s" % (kind, report.get("overall_verdict"))
    gate = report.get("host_gate") or {}
    if gate.get("ok") is not True:
        return "%s refused: host gate not ok" % kind
    summary = report.get("comparison_summary") or {}
    counts = summary.get("counts") or {}
    if counts.get("warn") or counts.get("regression") or counts.get("inconclusive"):
        return "%s refused: counts %s" % (kind, counts)
    if report.get("noisy_phases"):
        return "%s refused: %d noisy phase(s)" % (kind, len(report["noisy_phases"]))
    if kind == "accept-baseline":
        if report.get("tier") != "release" and not args.allow_partial_baseline:
            return "accept-baseline refused: tier %s is not release" % report.get("tier")
        if getattr(args, "phases", None) and not getattr(
                args, "allow_partial_baseline", False):
            return ("accept-baseline refused: --phases selects a partial run "
                    "(phases=%s); pass --allow-partial-baseline to accept it"
                    % ",".join(report.get("phases") or []))
    if kind == "emit-release":
        if report.get("tier") != "release":
            return "emit-release refused: tier %s is not release" % report.get("tier")
        suite = report.get("m11") or {}
        if suite.get("gate_eligible") is not True:
            return ("emit-release refused: M11 gate_eligible=%s (%s)"
                    % (suite.get("gate_eligible"), suite.get("gate_eligible_reason") or "-"))
    return None


def validate_standalone_args(args):
    errors = []
    if args.tier != "pr":
        errors.append("--arm %s runs alone; do not combine it with --tier %s"
                      % (args.arm, args.tier))
    for flag in ("accept_baseline", "emit_release", "baseline_raydo", "phases",
                 "batch", "concurrency"):
        if getattr(args, flag) is not None:
            errors.append("--%s is not supported for --arm %s"
                          % (flag.replace("_", "-"), args.arm))
    for flag in ("reps", "latency_reps"):
        value = getattr(args, flag)
        if value is not None and value < 1:
            errors.append("--%s must be at least 1" % flag.replace("_", "-"))
    return errors


def standalone_baseline(args, schema, fixture):
    """Read `--compare` for a standalone arm; return (baseline, problems)."""
    baseline = read_json(args.compare)
    if not isinstance(baseline, dict) or baseline.get("schema") != schema:
        return None, ["--compare needs an %s report" % schema]
    problems = []
    if baseline.get("fixture") != fixture:
        problems.append("--compare baseline used different APKs")
    if baseline.get("animations") != args.animations:
        problems.append("--compare baseline used animations=%s, this run uses %s"
                        % (baseline.get("animations"), args.animations))
    return baseline, problems


def finish_standalone_report(args, out_path, report, baseline):
    if baseline is not None:
        apply_comparison(report, args.compare, baseline_doc=baseline)
    else:
        finalize_without_baseline(report)
    benchlib.write_json(out_path, report)
    print_summary(report)
    if args.json:
        print(json.dumps(report, indent=2, sort_keys=True))
    return int(report["exit_code"])


def large_apk_fixture(large, control):
    """Describe the fixture pair; raise ValueError unless they differ by padding only.

    A stale or foreign large APK would turn a code difference into a false size
    cost, so every other entry (signatures aside) must match the control APK.
    """
    def content(path):
        with zipfile.ZipFile(path) as archive:
            infos = [i for i in archive.infolist() if not i.filename.startswith("META-INF/")]
        pads = [i for i in infos if i.filename.startswith(LARGE_APK_PAD_PREFIX)]
        code = {i.filename: (i.CRC, i.file_size) for i in infos if i not in pads}
        return code, pads

    large_code, pads = content(large)
    control_code, control_pads = content(control)
    if control_pads or large_code != control_code:
        raise ValueError("%s is not a padded copy of %s; rebuild it with "
                         "tools/build/make-large-apk.py" % (large, control))
    if not pads or any(i.compress_type != zipfile.ZIP_STORED for i in pads):
        raise ValueError("%s has no STORED padding entries" % large)
    return {
        "large_sha256": benchlib.sha256_file(large),
        "large_bytes": Path(large).stat().st_size,
        "control_sha256": benchlib.sha256_file(control),
        "control_bytes": Path(control).stat().st_size,
        "padding_bytes": sum(i.file_size for i in pads),
    }


def large_apk_metrics(docs):
    """Pool the phase rows of every rep into `large_apk_<role>_<field>` metrics."""
    out = {}
    for role in LARGE_APK_ROLES:
        for field, (category, unit, label) in LARGE_APK_FIELDS.items():
            reps = [[row[field] for row in doc.get("rows") or [] if row["arm"] == role]
                    for doc in docs]
            key = "large_apk_%s_%s" % (role, field)
            out[key] = enrich_metric(key, {
                "category": category, "unit": unit, "direction": "lower",
                "metric_type": "RSS" if category == "memory" else category,
                "label": "%s: %s APK" % (label, role),
                "samples": [v for rep in reps for v in rep],
                "rep_p50s": [benchlib.summary(rep)["p50"] for rep in reps if rep],
            })
    return out


def large_apk_size_cost(metrics, fixture):
    """Large minus control medians: what the extra APK bytes cost."""
    out = {"extra_mib": round((fixture["large_bytes"] - fixture["control_bytes"])
                              / (1024.0 * 1024.0), 3)}
    for field in LARGE_APK_FIELDS:
        large, control = (metrics["large_apk_%s_%s" % (role, field)]["p50"]
                          for role in LARGE_APK_ROLES)
        out[field] = (round(large - control, 3)
                      if large is not None and control is not None else None)
    return out


def validate_large_apk_report(report, samples):
    """Return schema errors; `samples` is the expected sample count per metric."""
    errors = []
    if report.get("schema") != LARGE_APK_SCHEMA:
        errors.append("schema must be %s" % LARGE_APK_SCHEMA)
    fixture = report.get("fixture") or {}
    for key in ("large_sha256", "control_sha256"):
        if not _is_hex64(fixture.get(key)):
            errors.append("fixture.%s is not a SHA-256" % key)
    if report.get("animations") not in ("on", "off"):
        errors.append("animations must be on or off")
    expected = {"large_apk_%s_%s" % (role, field)
                for role in LARGE_APK_ROLES for field in LARGE_APK_FIELDS}
    metrics = report.get("metrics") or {}
    if set(metrics) != expected:
        errors.append("metric ids differ: %s" % sorted(set(metrics) ^ expected))
    for key in sorted(expected & set(metrics)):
        values = metrics[key].get("samples") or []
        if len(values) != samples:
            errors.append("%s has %d samples, expected %d" % (key, len(values), samples))
        if not all(_is_number(v) and v > 0 for v in values):
            errors.append("%s has a non-positive or non-numeric sample" % key)
    return errors


def run_large_apk_arm(args, out_path, artifacts):
    """Measure the padded APK against counter.apk and write a separate report.

    Returns the exit code. A bad fixture, a failed host gate, a failed launch or
    a missing sample never yields PASS.
    """
    raydo = resolve_binary("raydo", args.raydo)
    acoses = {"raydo": raydo, "raydo-art": resolve_binary("raydo-art", args.raydo_art, sibling=raydo)}
    large = Path(args.large_apk).resolve()
    control = APPS / "counter.apk"
    problems = validate_standalone_args(args)
    missing = [str(p) for p in (*acoses.values(), control, large) if not p.is_file()]
    if missing:
        problems.append("missing prerequisite(s): %s (build the large APK with "
                        "tools/build/make-large-apk.py)" % ", ".join(missing))
    fixture = baseline = None
    if not problems:
        try:
            fixture = large_apk_fixture(large, control)
        except (OSError, ValueError, zipfile.BadZipFile) as exc:
            problems.append(str(exc))
    if fixture and args.compare:
        baseline, compare_problems = standalone_baseline(args, LARGE_APK_SCHEMA, fixture)
        problems.extend(compare_problems)
    if problems:
        for problem in problems:
            print("run-metrics: %s" % problem, file=sys.stderr)
        return 2
    for name, env_key in (("raydo", "RAYDO_BIN"), ("raydo-art", "RAYDO_ART_BIN")):
        os.environ[env_key] = str(acoses[name])
    host_gate = wait_host(args.wait_host, os.environ.get("RAYDO_ART_LOCK_SLOT") != "all")
    outer_reps = args.reps or 3
    launches = args.latency_reps or 10
    docs, errors = [], []
    if host_gate.get("ok"):
        for rep in range(1, outer_reps + 1):
            rc, doc = bench_phase(LARGE_APK_ARM, raydo, artifacts, Path(artifacts) / "bench-run",
                                  rep, launches, launches, None, args.animations,
                                  extra_args=("--large-apk", str(large)))
            docs.append(doc or {})
            if not (doc or {}).get("ok"):
                errors.append("%s rep %d failed (rc=%d): %s" % (
                    LARGE_APK_ARM, rep, rc, "; ".join((doc or {}).get("errors") or ["no result"])))
    else:
        errors.append("host gate failed: %s" % "; ".join(host_gate.get("reasons") or []))
    provenance = benchlib.provenance(REPO, binaries=list(acoses.values()), profile="release",
                                     gate=host_gate, engine="art",
                                     extra={"arm": LARGE_APK_ARM, "artifacts": str(artifacts)})
    metrics = large_apk_metrics(docs)
    report = make_report(args, LARGE_APK_ARM, raydo, acoses, metrics, host_gate, provenance,
                         fixture["large_sha256"], errors, {
                             "schema": LARGE_APK_SCHEMA,
                             "phases": [LARGE_APK_ARM],
                             "fixture": fixture,
                             "animations": args.animations,
                             "size_cost": large_apk_size_cost(metrics, fixture),
                             "notes": ["Opt-in large-APK arm; not part of the release metric set.",
                                       "Large and control APKs carry the same code; size_cost is "
                                       "the median difference."],
                         })
    errors.extend(validate_large_apk_report(report, outer_reps * launches))
    print("run-metrics: size cost %s" % json.dumps(report["size_cost"], sort_keys=True))
    return finish_standalone_report(args, out_path, report, baseline)


def run_first_launch_arm(args, out_path, artifacts):
    """Measure the first launch of a fresh install and write a separate report.

    Each rep is one new `install.sh` prefix (about 1.7 GB, deleted afterwards)
    and one launch. A rep without a boot-image cache hit adds no sample, so the
    report cannot pass.
    """
    raydo = resolve_binary("raydo", args.raydo)
    acoses = {name: raydo.with_name(name) for name in BINARIES}
    control = APPS / "counter.apk"
    problems = validate_standalone_args(args)
    if any(getattr(args, n.replace("-", "_")) for n in BINARIES[1:]) or args.latency_reps:
        problems.append("--arm first-launch installs the siblings of --raydo and launches once "
                        "per install; it takes only --raydo and --reps")
    if raydo.parent.name not in ("release", "debug"):
        problems.append("--raydo must be in a cargo release/ or debug/ directory")
    missing = [str(p) for p in (*acoses.values(), control) if not p.is_file()]
    if not shutil.which("javac"):
        missing.append("javac (a fresh install compiles its guest code; the metrics "
                       "container has none, so run this arm on the Host)")
    if missing:
        problems.append("missing prerequisite(s): %s" % ", ".join(missing))
    fixture = baseline = None
    if not problems:
        fixture = {"control_sha256": benchlib.sha256_file(control)}
        if args.compare:
            baseline, problems = standalone_baseline(args, FIRST_LAUNCH_SCHEMA, fixture)
    if problems:
        for problem in problems:
            print("run-metrics: %s" % problem, file=sys.stderr)
        return 2
    host_gate = wait_host(args.wait_host, os.environ.get("RAYDO_ART_LOCK_SLOT") != "all")
    reps = args.reps or 5
    rows, errors = [], []
    if host_gate.get("ok"):
        for rep in range(1, reps + 1):
            rc, doc = bench_phase(FIRST_LAUNCH_ARM, raydo, artifacts, Path(artifacts) / "bench-run",
                                  rep, 1, 1, None, args.animations)
            doc = doc or {}
            rows.extend(doc.get("rows") or [])
            if not doc.get("ok"):
                errors.append("%s rep %d failed (rc=%d): %s" % (
                    FIRST_LAUNCH_ARM, rep, rc, "; ".join(doc.get("errors") or ["no result"])))
    else:
        errors.append("host gate failed: %s" % "; ".join(host_gate.get("reasons") or []))
    if len(rows) != reps:
        errors.append("%d of %d first launches measured" % (len(rows), reps))
    metrics = {
        key: enrich_metric(key, {
            "category": "latency", "unit": "ms", "direction": "lower",
            "metric_type": "latency", "state": "cold", "label": label,
            "samples": [row[key] for row in rows],
        }) for key, label in FIRST_LAUNCH_METRICS.items()}
    provenance = benchlib.provenance(REPO, binaries=list(acoses.values()),
                                     profile=raydo.parent.name, gate=host_gate, engine="art",
                                     extra={"arm": FIRST_LAUNCH_ARM, "artifacts": str(artifacts)})
    report = make_report(args, FIRST_LAUNCH_ARM, raydo, acoses, metrics, host_gate, provenance,
                         fixture["control_sha256"], errors, {
                             "schema": FIRST_LAUNCH_SCHEMA,
                             "phases": [FIRST_LAUNCH_ARM],
                             "fixture": fixture,
                             "animations": args.animations,
                             "notes": ["Opt-in first-launch arm; not part of the release metric set.",
                                       "m3_cold_start_ms keeps its definition: it still includes the "
                                       "boot-image build. install_boot_image_ms shows where that "
                                       "cost moved."],
                         })
    return finish_standalone_report(args, out_path, report, baseline)


def build_parser():
    parser = argparse.ArgumentParser(description="Raydo unified metrics runner")
    parser.add_argument("--tier", choices=["pr", "release", "ab", "modules"],
                        default="pr")
    parser.add_argument("--raydo")
    parser.add_argument("--raydo-art")
    parser.add_argument("--raydo-mcp")
    parser.add_argument("--raydo-netd")
    parser.add_argument("--raydo-webview")
    parser.add_argument("--baseline-raydo")
    parser.add_argument("--compare")
    parser.add_argument("--accept-baseline")
    parser.add_argument("--emit-release")
    parser.add_argument("--allow-partial-baseline", action="store_true")
    parser.add_argument("--arm", choices=MODULE_ARMS + STANDALONE_ARMS,
                        help="a --tier modules arm, or a standalone arm (%s)"
                             % ", ".join(STANDALONE_ARMS))
    parser.add_argument("--large-apk", default=str(APPS / "counter-large.apk"),
                        help="padded APK for --arm large-apk")
    parser.add_argument("--batch")
    parser.add_argument("--concurrency", type=int)
    parser.add_argument("--out")
    parser.add_argument("--artifacts")
    parser.add_argument("--wait-host", type=float, default=120.0)
    parser.add_argument("--animations", choices=["on", "off"],
                        default=os.environ.get("RAYDO_BENCH_ANIMATIONS", "on"))
    parser.add_argument("--reps", type=int)
    parser.add_argument("--latency-reps", type=int)
    parser.add_argument("--fast-reps", type=int)
    parser.add_argument("--cold-reps", type=int)
    parser.add_argument("--loops", type=int)
    parser.add_argument("--phases", help="comma-separated bench phases (e.g. cold,memory)")
    parser.add_argument("--m11-rounds", type=int, default=3)
    parser.add_argument("--m11-concurrency", type=int, default=10)
    parser.add_argument("--ab-pairs", type=int, default=3)
    parser.add_argument("--json", action="store_true")
    return parser


def main(argv=None):
    args = build_parser().parse_args(argv)
    stamp = utc_stamp()
    base_artifacts = Path(args.artifacts) if args.artifacts else (REPO / ".cache/metrics" / stamp)
    base_artifacts.mkdir(parents=True, exist_ok=True)
    args.artifacts = str(base_artifacts)
    out_path = Path(args.out) if args.out else (base_artifacts / "report.json")
    if args.tier == "modules":
        return run_modules_tier(args, out_path, base_artifacts)
    if args.arm == LARGE_APK_ARM:
        return run_large_apk_arm(args, out_path, base_artifacts)
    if args.arm == FIRST_LAUNCH_ARM:
        return run_first_launch_arm(args, out_path, base_artifacts)
    raydo = resolve_binary("raydo", args.raydo)
    raydo_art = resolve_binary("raydo-art", args.raydo_art, sibling=raydo)
    raydo_mcp = resolve_binary("raydo-mcp", args.raydo_mcp, sibling=raydo)
    raydo_netd = resolve_binary("raydo-netd", args.raydo_netd, sibling=raydo)
    raydo_webview = resolve_binary("raydo-webview", args.raydo_webview, sibling=raydo)
    acoses = {"raydo": raydo, "raydo-art": raydo_art, "raydo-mcp": raydo_mcp,
              "raydo-netd": raydo_netd, "raydo-webview": raydo_webview}
    baseline_raydo = None
    baseline_art = None
    if args.tier == "ab":
        if not args.baseline_raydo:
            print("run-metrics: --tier ab requires --baseline-raydo", file=sys.stderr)
            return 2
        baseline_raydo = resolve_baseline_raydo(args.baseline_raydo, raydo)
        baseline_art = Path(str(baseline_raydo)).with_name("raydo-art")
    for env_key, path in (("RAYDO_BIN", raydo), ("RAYDO_ART_BIN", raydo_art),
                          ("RAYDO_MCP_BIN", raydo_mcp), ("RAYDO_NETD_BIN", raydo_netd),
                          ("RAYDO_WEBVIEW_BIN", raydo_webview)):
        os.environ[env_key] = str(path)
    required = [raydo, raydo_art]
    if args.tier in ("pr", "release"):
        required.append(raydo_mcp)
        for apk in ("counter.apk", "covered-screens.apk", "tree-cap.apk"):
            required.append(APPS / apk)
    if args.tier == "release":
        required.append(APPS / "form-validation.apk")
    if args.tier == "ab":
        required.append(baseline_raydo)
    missing = [str(p) for p in required if not Path(p).is_file()]
    if args.tier == "ab" and baseline_raydo is not None:
        baseline_art = Path(str(baseline_raydo)).with_name("raydo-art")
        if not baseline_art.is_file():
            missing.append(str(baseline_art))
    if missing:
        print("run-metrics: missing prerequisite(s): %s" % ", ".join(missing), file=sys.stderr)
        return 2
    check_lock = os.environ.get("RAYDO_ART_LOCK_SLOT") != "all"
    host_gate = wait_host(args.wait_host, check_lock)
    provenance = benchlib.provenance(
        REPO, binaries=[p for p in acoses.values() if p and Path(p).is_file()],
        profile="release", gate=host_gate, engine="art",
        extra={"tier": args.tier, "artifacts": str(base_artifacts),
               "wait_host_s": host_gate.get("wait_host_s"),
               "wait_attempts": host_gate.get("wait_attempts")})
    frozen_path = REPO / "scenarios/suite/frozen-inputs.json"
    workload = benchlib.sha256_file(frozen_path) if frozen_path.is_file() else None
    errors = []
    metrics = {}
    if not host_gate.get("ok"):
        report = make_report(args, args.tier, raydo, acoses, metrics, host_gate,
                             provenance, workload,
                             ["host gate failed after %.1fs: %s"
                              % (host_gate.get("wait_host_s") or 0.0,
                                 "; ".join(host_gate.get("reasons") or []))], {})
        report["overall_verdict"] = "INCONCLUSIVE"
        report["exit_code"] = 2
        benchlib.write_json(out_path, report)
        print_summary(report)
        if args.json:
            print(json.dumps(report, indent=2, sort_keys=True))
        return 2
    extra = {}
    if args.tier == "ab":
        ab_result = run_ab_tier(args, raydo, baseline_raydo, acoses, base_artifacts)
        errors.extend(ab_result["errors"])
        metrics = copy_bench_metrics(ab_result["merged_candidate"])
        base_metrics = copy_bench_metrics(ab_result["merged_baseline"])
        report = make_report(args, args.tier, raydo, acoses, metrics, host_gate,
                             provenance, workload, errors,
                             {"ab": {"pairs": ab_result["pairs"],
                                     "pairs_ok": ab_result["pairs_ok"],
                                     "order": ab_result["order"]},
                              "noisy_phases": ab_result["noisy_candidate"]})
        baseline_doc = dict(report)
        baseline_doc["metrics"] = base_metrics
        baseline_doc["noisy_phases"] = ab_result["noisy_baseline"]
        baseline_doc["binary_sha256s"] = sha_map({"raydo": baseline_raydo,
                                                  "raydo-art": baseline_art})
        baseline_binaries = [p for p in (baseline_raydo, baseline_art)
                             if p and Path(p).is_file()]
        baseline_doc["provenance"] = benchlib.provenance(
            REPO, binaries=baseline_binaries, profile="release", gate=host_gate,
            engine="art", extra={"tier": "ab", "arm": "baseline",
                                 "artifacts": str(base_artifacts),
                                 "baseline_raydo": str(baseline_raydo)})
        benchlib.write_json(Path(base_artifacts) / "ab" / "baseline_report.json", baseline_doc)
        benchlib.write_json(Path(base_artifacts) / "ab" / "candidate_report.json", report)
        apply_comparison(report, None, baseline_doc=baseline_doc)
        if not ab_result["pairs_ok"]:
            report["overall_verdict"] = "INCONCLUSIVE"
            report["exit_code"] = 2
            report.setdefault("comparison_summary", {}).setdefault("inconclusive", []).append(
                "ABBA requires >= %d pairs" % benchlib.MIN_AB_PAIRS)
    else:
        selected_phases = ([p.strip() for p in args.phases.split(",") if p.strip()]
                           if getattr(args, "phases", None) else None)
        if args.tier == "pr":
            config = tier_config(args, "pr")
            if selected_phases:
                config["phases"] = selected_phases
            merged, bench_errors = run_bench_tier("pr", config, args, raydo, base_artifacts)
            errors.extend(bench_errors)
            metrics.update(copy_bench_metrics(merged))
            extra["noisy_phases"] = merged.get("noisy_phases") or []
            if not selected_phases:
                agent_rc, agent_doc = run_agent_efficiency(base_artifacts, raydo, raydo_mcp)
                metrics.update(copy_agent_metrics({}, agent_doc))
                extra["agent_efficiency"] = {
                    "ok": agent_doc.get("ok"),
                    "hard_ok": agent_doc.get("hard_ok"),
                    "overall_verdict": agent_doc.get("overall_verdict"),
                    "failures": agent_doc.get("failures") or [],
                    "errors": agent_doc.get("errors") or [],
                    "binary_sha256": agent_doc.get("binary_sha256"),
                    "mcp_binary_sha256": agent_doc.get("mcp_binary_sha256"),
                }
                if agent_rc != 0 and agent_doc.get("errors"):
                    errors.extend("agent_efficiency: %s" % e for e in agent_doc["errors"])
            report = make_report(args, "pr", raydo, acoses, metrics, host_gate,
                                 provenance, workload, errors, extra)
        else:
            config = tier_config(args, "release")
            if selected_phases:
                config["phases"] = selected_phases
            merged, bench_errors = run_bench_tier("release", config, args, raydo, base_artifacts)
            errors.extend(bench_errors)
            metrics.update(copy_bench_metrics(merged))
            extra["noisy_phases"] = merged.get("noisy_phases") or []
            if not selected_phases:
                agent_rc, agent_doc = run_agent_efficiency(base_artifacts, raydo, raydo_mcp)
                metrics.update(copy_agent_metrics({}, agent_doc))
                extra["agent_efficiency"] = {
                    "ok": agent_doc.get("ok"),
                    "hard_ok": agent_doc.get("hard_ok"),
                    "overall_verdict": agent_doc.get("overall_verdict"),
                    "failures": agent_doc.get("failures") or [],
                    "errors": agent_doc.get("errors") or [],
                    "binary_sha256": agent_doc.get("binary_sha256"),
                    "mcp_binary_sha256": agent_doc.get("mcp_binary_sha256"),
                }
                if agent_rc != 0 and agent_doc.get("errors"):
                    errors.extend("agent_efficiency: %s" % e for e in agent_doc["errors"])
                suite_rc, suite_doc = run_suite(base_artifacts, raydo, raydo_art,
                                                args.m11_rounds, args.m11_concurrency)
                if suite_rc != 0:
                    errors.append("run-suite.sh exited %d" % suite_rc)
                m11_block = suite_metric_block(suite_doc)
                metrics["m11_tasks_per_gib_min"] = enrich_metric("m11_tasks_per_gib_min", m11_block)
                for key, block in binary_metric_blocks(acoses).items():
                    metrics[key] = enrich_metric(key, block)
                m11 = suite_doc.get("m11") or {}
                summary = suite_doc.get("summary") or {}
                m11_extract = {
                    "m11_tasks_per_gib_min": m11.get("m11_tasks_per_gib_min"),
                    "m11_median": m11.get("m11_median"),
                    "round_m11": m11.get("round_m11"),
                    "rounds": m11.get("rounds"),
                    "round_spread_pct": m11.get("round_spread_pct"),
                    "n_concurrent": m11.get("n_concurrent"),
                    "gate_eligible": m11.get("gate_eligible"),
                    "gate_eligible_reason": m11.get("gate_eligible_reason"),
                    "false_pass_count": m11.get("false_pass_count"),
                    "required_tasks_per_gib_min": m11.get("required_tasks_per_gib_min"),
                    "verdict_vs_bar": m11.get("verdict_vs_bar"),
                    "scope_check": m11.get("scope_check"),
                    "workload_sha256": suite_doc.get("workload_sha256"),
                }
                expressible = summary.get("tasks_expressible")
                verified = summary.get("verified_tasks")
                extra["m11"] = m11_extract
                extra["correctness"] = {
                    "ok": bool(summary.get("task_ok_count") == expressible
                               and not summary.get("false_pass_count")),
                    "false_pass_count": summary.get("false_pass_count"),
                    "false_fail_count": summary.get("false_fail_count"),
                    "verified_tasks": verified,
                    "tasks_expressible": expressible,
                    "verified_rate": (verified / expressible) if expressible and verified is not None else None,
                    "task_ok_count": summary.get("task_ok_count"),
                }
                if suite_doc.get("workload_sha256"):
                    workload = suite_doc["workload_sha256"]
            report = make_report(args, "release", raydo, acoses, metrics, host_gate,
                                 provenance, workload, errors, extra)
            if metrics.get("m11_tasks_per_gib_min", {}).get("hard_ok") is False:
                report["errors"].append("M11/correctness invariant failed")
        if args.compare:
            apply_comparison(report, args.compare)
        else:
            finalize_without_baseline(report)
    benchlib.write_json(out_path, report)
    refused = []
    if args.accept_baseline:
        reason = publication_refusal(report, args, "accept-baseline")
        if reason:
            refused.append(reason)
        else:
            accept_path = Path(args.accept_baseline)
            if not accept_path.is_absolute():
                accept_path = (Path.cwd() / accept_path).resolve()
            benchlib.write_json(accept_path, report)
            print("run-metrics: accepted baseline %s" % accept_path)
    if args.emit_release:
        reason = publication_refusal(report, args, "emit-release")
        if reason:
            refused.append(reason)
        else:
            release_version = (args.emit_release[1:] if args.emit_release.startswith("v")
                               else args.emit_release)
            render_cmd = [sys.executable, str(HERE / "render_metrics_md.py"),
                          "--report", str(out_path), "--version", release_version,
                          "--out", str(REPO / "results/metrics" / ("v%s.md" % release_version)),
                          "--readme", str(REPO / "results/metrics/README.md"),
                          "--update-readme", "--print-diff"]
            rc, stdout, stderr = run_cmd(render_cmd, base_artifacts, "render-metrics")
            if stdout:
                print(stdout.rstrip())
            if rc != 0:
                print("run-metrics: render_metrics_md failed rc=%d: %s"
                      % (rc, (stderr or "")[-300:]), file=sys.stderr)
                refused.append("render_metrics_md failed rc=%d" % rc)
    if refused:
        for reason in refused:
            print("run-metrics: %s" % reason, file=sys.stderr)
            report.setdefault("errors", []).append(reason)
        report["overall_verdict"] = "INCONCLUSIVE"
        report["exit_code"] = 2
        benchlib.write_json(out_path, report)
    print_summary(report)
    if args.json:
        print(json.dumps(report, indent=2, sort_keys=True))
    return int(report.get("exit_code", 2))


if __name__ == "__main__":
    raise SystemExit(main())
