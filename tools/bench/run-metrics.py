#!/usr/bin/env python3
import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
sys.path.insert(0, str(HERE))

import benchlib
import metrics_compare

SCHEMA = "acos-metrics-report/1"
APPS = REPO / "fixtures/build/apps"
BINARIES = ("acos", "acos-art", "acos-mcp", "acos-netd", "acos-webview")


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
        "acos": "ACOS_BIN",
        "acos-mcp": "ACOS_MCP_BIN",
        "acos-art": "ACOS_ART_BIN",
        "acos-netd": "ACOS_NETD_BIN",
        "acos-webview": "ACOS_WEBVIEW_BIN",
    }
    if name == "acos" and sibling is not None:
        candidate = sibling.with_name("acos")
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


def resolve_baseline_acos(value, candidate_acos):
    path = Path(value)
    if not path.is_absolute():
        path = (Path.cwd() / path).resolve()
    if path.is_file():
        return path
    if path.is_dir():
        for candidate in (path / "acos", path / "release/acos", path / "bin/acos"):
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


def bench_phase(phase, acos, artifacts, run_dir, rep, reps, fast_reps, loops, animations, env=None):
    scratch = Path(artifacts) / "scratch" / ("r%d-%s" % (rep, phase))
    if scratch.exists():
        shutil.rmtree(scratch)
    out_dir = Path(run_dir) / ("rep-%d" % rep)
    out_dir.mkdir(parents=True, exist_ok=True)
    out_path = out_dir / ("%s.json" % phase)
    if out_path.exists():
        out_path.unlink()
    cmd = [sys.executable, str(HERE / "acos_bench.py"), "--phase", phase,
           "--acos", str(acos), "--scratch", str(scratch), "--out", str(out_path),
           "--reps", str(reps), "--fast-reps", str(fast_reps),
           "--animations", animations]
    if loops is not None:
        cmd.extend(["--loops", str(loops)])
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


def merge_bench(acos, artifacts, run_dir, mode, name="bench_merged"):
    out = Path(artifacts) / ("%s.json" % name)
    md = Path(artifacts) / ("%s.md" % name)
    for stale in (out, md):
        if stale.exists():
            stale.unlink()
    cmd = [sys.executable, str(HERE / "acos_bench.py"), "--merge",
           "--run-dir", str(run_dir), "--acos", str(acos), "--out", str(out),
           "--markdown", str(md), "--mode", mode]
    rc, stdout, stderr = run_cmd(cmd, artifacts, "merge-%s" % Path(run_dir).name)
    doc = read_json(out)
    return rc, doc, stderr


def run_agent_efficiency(artifacts, acos, mcp):
    out = Path(artifacts) / "agent_efficiency.json"
    if out.exists():
        out.unlink()
    cmd = [sys.executable, str(HERE / "agent_efficiency.py"),
           "--mcp-bin", str(mcp), "--acos", str(acos),
           "--artifacts", str(Path(artifacts) / "agent-efficiency"),
           "--out", str(out)]
    rc, stdout, stderr = run_cmd(cmd, artifacts, "agent-efficiency", timeout=600)
    doc = read_json(out)
    print("run-metrics: agent_efficiency rc=%d ok=%s"
          % (rc, doc.get("ok") if isinstance(doc, dict) else None), flush=True)
    if doc is None:
        doc = {"schema": "acos-agent-efficiency/1", "ok": False, "hard_ok": False,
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


def run_suite(artifacts, acos, acos_art, rounds, concurrency):
    out = Path(artifacts) / "m11-suite.json"
    if out.exists():
        out.unlink()
    cmd = [str(REPO / "tools/verify/run-suite.sh"), "--frozen",
           "--rounds", str(rounds), "--concurrency", str(concurrency),
           "--acos", str(acos), "--acos-art", str(acos_art),
           "--out", str(out), "--artifacts", str(Path(artifacts) / "suite-artifacts")]
    if os.environ.get("ACOS_ART_LOCK_SLOT") != "all":
        cmd = [str(REPO / "tools/art-runtime/run-exclusive.sh"), "--task", "METRICSM11",
               "--exclusive", "--"] + cmd
    rc, stdout, stderr = run_cmd(cmd, artifacts, "m11-suite")
    doc = read_json(out)
    print("run-metrics: m11 suite rc=%d gate_eligible=%s"
          % (rc, ((doc or {}).get("m11") or {}).get("gate_eligible")), flush=True)
    if doc is None:
        doc = {"schema": "acos-suite/2", "m11": {"gate_eligible": False,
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


def run_bench_tier(tier, config, args, acos, artifacts):
    run_dir = Path(artifacts) / "bench-run"
    if run_dir.exists():
        shutil.rmtree(run_dir, ignore_errors=True)
    errors = []
    phases = config["phases"]
    for rep in range(1, config["outer_reps"] + 1):
        for phase in phases:
            if phase == "latency":
                rc, doc = bench_phase("latency", acos, artifacts, run_dir, rep,
                                      config["latency_reps"], config["fast_reps"],
                                      None, args.animations)
            elif phase == "cold":
                if not config["cold_reps"]:
                    continue
                rc, doc = bench_phase("cold", acos, artifacts, run_dir, rep,
                                      config["cold_reps"], config["fast_reps"],
                                      None, args.animations)
            elif phase == "memory":
                rc, doc = bench_phase("memory", acos, artifacts, run_dir, rep,
                                      config["latency_reps"], config["fast_reps"],
                                      None, args.animations)
            elif phase == "install":
                rc, doc = bench_phase("install", acos, artifacts, run_dir, rep,
                                      config["latency_reps"], config["fast_reps"],
                                      None, args.animations)
            elif phase == "loop1":
                rc, doc = bench_phase("loop1", acos, artifacts, run_dir, rep,
                                      config["latency_reps"], config["fast_reps"],
                                      config["loops1"], args.animations)
            elif phase == "loop5":
                rc, doc = bench_phase("loop5", acos, artifacts, run_dir, rep,
                                      config["latency_reps"], config["fast_reps"],
                                      config["loops5"], args.animations)
            elif phase == "loop10":
                rc, doc = bench_phase("loop10", acos, artifacts, run_dir, rep,
                                      config["latency_reps"], config["fast_reps"],
                                      config["loops10"], args.animations)
            else:
                continue
            if doc is None:
                errors.append("%s rep %d produced no result (rc=%d)" % (phase, rep, rc))
            elif not doc.get("ok"):
                errors.append("%s rep %d ok=false: %s"
                              % (phase, rep, "; ".join(doc.get("errors") or [])))
    merge_rc, merged, merge_err = merge_bench(acos, artifacts, run_dir, config["mode"])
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


def run_ab_tier(args, acos, baseline_acos, binaries, artifacts):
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
    baseline_art = Path(str(baseline_acos)).with_name("acos-art")
    arm_envs = {
        "A": {
            "ACOS_BIN": str(baseline_acos),
            "ACOS_ART_BIN": str(baseline_art),
            "ACOS_MCP_BIN": str(Path(str(baseline_acos)).with_name("acos-mcp")),
            "ACOS_NETD_BIN": str(Path(str(baseline_acos)).with_name("acos-netd")),
            "ACOS_WEBVIEW_BIN": str(Path(str(baseline_acos)).with_name("acos-webview")),
        },
        "B": {
            "ACOS_BIN": str(binaries["acos"]),
            "ACOS_ART_BIN": str(binaries["acos-art"]),
            "ACOS_MCP_BIN": str(binaries["acos-mcp"]),
            "ACOS_NETD_BIN": str(binaries["acos-netd"]),
            "ACOS_WEBVIEW_BIN": str(binaries["acos-webview"]),
        },
    }
    arm_bins = {"A": baseline_acos, "B": acos}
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
    rc_a, merged_a, err_a = merge_bench(baseline_acos, artifacts, run_a, "quick",
                                        name="bench_merged_baseline")
    rc_b, merged_b, err_b = merge_bench(acos, artifacts, run_b, "quick",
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
        "Measured by tools/bench/run-metrics.py; schema acos-metrics-report/1.",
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
        "acos_version": read_version(),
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


def publication_refusal(report, args, kind):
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


def main(argv=None):
    parser = argparse.ArgumentParser(description="ACOS unified metrics runner")
    parser.add_argument("--tier", choices=["pr", "release", "ab"], default="pr")
    parser.add_argument("--acos")
    parser.add_argument("--acos-art")
    parser.add_argument("--acos-mcp")
    parser.add_argument("--acos-netd")
    parser.add_argument("--acos-webview")
    parser.add_argument("--baseline-acos")
    parser.add_argument("--compare")
    parser.add_argument("--accept-baseline")
    parser.add_argument("--emit-release")
    parser.add_argument("--allow-partial-baseline", action="store_true")
    parser.add_argument("--out")
    parser.add_argument("--artifacts")
    parser.add_argument("--wait-host", type=float, default=120.0)
    parser.add_argument("--animations", choices=["on", "off"],
                        default=os.environ.get("ACOS_BENCH_ANIMATIONS", "on"))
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
    args = parser.parse_args(argv)
    stamp = utc_stamp()
    base_artifacts = Path(args.artifacts) if args.artifacts else (REPO / ".cache/metrics" / stamp)
    base_artifacts.mkdir(parents=True, exist_ok=True)
    args.artifacts = str(base_artifacts)
    out_path = Path(args.out) if args.out else (base_artifacts / "report.json")
    acos = resolve_binary("acos", args.acos)
    acos_art = resolve_binary("acos-art", args.acos_art, sibling=acos)
    acos_mcp = resolve_binary("acos-mcp", args.acos_mcp, sibling=acos)
    acos_netd = resolve_binary("acos-netd", args.acos_netd, sibling=acos)
    acos_webview = resolve_binary("acos-webview", args.acos_webview, sibling=acos)
    acoses = {"acos": acos, "acos-art": acos_art, "acos-mcp": acos_mcp,
              "acos-netd": acos_netd, "acos-webview": acos_webview}
    baseline_acos = None
    baseline_art = None
    if args.tier == "ab":
        if not args.baseline_acos:
            print("run-metrics: --tier ab requires --baseline-acos", file=sys.stderr)
            return 2
        baseline_acos = resolve_baseline_acos(args.baseline_acos, acos)
        baseline_art = Path(str(baseline_acos)).with_name("acos-art")
    for env_key, path in (("ACOS_BIN", acos), ("ACOS_ART_BIN", acos_art),
                          ("ACOS_MCP_BIN", acos_mcp), ("ACOS_NETD_BIN", acos_netd),
                          ("ACOS_WEBVIEW_BIN", acos_webview)):
        os.environ[env_key] = str(path)
    required = [acos, acos_art]
    if args.tier in ("pr", "release"):
        required.append(acos_mcp)
        for apk in ("counter.apk", "covered-screens.apk", "tree-cap.apk"):
            required.append(APPS / apk)
    if args.tier == "release":
        required.append(APPS / "form-validation.apk")
    if args.tier == "ab":
        required.append(baseline_acos)
    missing = [str(p) for p in required if not Path(p).is_file()]
    if args.tier == "ab" and baseline_acos is not None:
        baseline_art = Path(str(baseline_acos)).with_name("acos-art")
        if not baseline_art.is_file():
            missing.append(str(baseline_art))
    if missing:
        print("run-metrics: missing prerequisite(s): %s" % ", ".join(missing), file=sys.stderr)
        return 2
    check_lock = os.environ.get("ACOS_ART_LOCK_SLOT") != "all"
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
        report = make_report(args, args.tier, acos, acoses, metrics, host_gate,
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
        ab_result = run_ab_tier(args, acos, baseline_acos, acoses, base_artifacts)
        errors.extend(ab_result["errors"])
        metrics = copy_bench_metrics(ab_result["merged_candidate"])
        base_metrics = copy_bench_metrics(ab_result["merged_baseline"])
        report = make_report(args, args.tier, acos, acoses, metrics, host_gate,
                             provenance, workload, errors,
                             {"ab": {"pairs": ab_result["pairs"],
                                     "pairs_ok": ab_result["pairs_ok"],
                                     "order": ab_result["order"]},
                              "noisy_phases": ab_result["noisy_candidate"]})
        baseline_doc = dict(report)
        baseline_doc["metrics"] = base_metrics
        baseline_doc["noisy_phases"] = ab_result["noisy_baseline"]
        baseline_doc["binary_sha256s"] = sha_map({"acos": baseline_acos,
                                                  "acos-art": baseline_art})
        baseline_binaries = [p for p in (baseline_acos, baseline_art)
                             if p and Path(p).is_file()]
        baseline_doc["provenance"] = benchlib.provenance(
            REPO, binaries=baseline_binaries, profile="release", gate=host_gate,
            engine="art", extra={"tier": "ab", "arm": "baseline",
                                 "artifacts": str(base_artifacts),
                                 "baseline_acos": str(baseline_acos)})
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
            merged, bench_errors = run_bench_tier("pr", config, args, acos, base_artifacts)
            errors.extend(bench_errors)
            metrics.update(copy_bench_metrics(merged))
            extra["noisy_phases"] = merged.get("noisy_phases") or []
            if not selected_phases:
                agent_rc, agent_doc = run_agent_efficiency(base_artifacts, acos, acos_mcp)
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
            report = make_report(args, "pr", acos, acoses, metrics, host_gate,
                                 provenance, workload, errors, extra)
        else:
            config = tier_config(args, "release")
            if selected_phases:
                config["phases"] = selected_phases
            merged, bench_errors = run_bench_tier("release", config, args, acos, base_artifacts)
            errors.extend(bench_errors)
            metrics.update(copy_bench_metrics(merged))
            extra["noisy_phases"] = merged.get("noisy_phases") or []
            if not selected_phases:
                agent_rc, agent_doc = run_agent_efficiency(base_artifacts, acos, acos_mcp)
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
                suite_rc, suite_doc = run_suite(base_artifacts, acos, acos_art,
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
            report = make_report(args, "release", acos, acoses, metrics, host_gate,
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
