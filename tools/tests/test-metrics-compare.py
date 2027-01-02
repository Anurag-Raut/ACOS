#!/usr/bin/env python3
import importlib.util
import json
import math
import os
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
sys.path.insert(0, str(REPO / "tools/bench"))

import benchlib
import metrics_compare

PASSES = 0
FAILURES = 0


def check(name, cond, detail=""):
    global PASSES, FAILURES
    if cond:
        PASSES += 1
        print("PASS %s" % name)
    else:
        FAILURES += 1
        print("FAIL %s%s" % (name, (" -- " + detail) if detail else ""))


def report(metrics=None, **extra):
    doc = {
        "schema": "raydo-metrics-report/1",
        "raydo_version": "test",
        "commit": "abc123",
        "tier": "pr",
        "metrics": metrics or {},
    }
    doc.update(extra)
    return doc


def series(center, width=1.0, n=21):
    half = max(1, n // 2)
    return [center + (i - half) * (width / half) for i in range(n)]


def test_stats_helpers():
    xs = [1.0, 2.0, 3.0, 4.0, 5.0]
    check("iqr", abs(benchlib.iqr(xs) - 2.0) < 1e-9, str(benchlib.iqr(xs)))
    check("mad", abs(benchlib.mad(xs) - 1.0) < 1e-9, str(benchlib.mad(xs)))
    check("trimmed_mean", abs(benchlib.trimmed_mean(xs, 0.2) - 3.0) < 1e-9,
          str(benchlib.trimmed_mean(xs, 0.2)))
    s = benchlib.summary(xs)
    check("summary p50", s["p50"] == 3.0, str(s))
    check("summary iqr/mad", s["iqr"] == 2.0 and s["mad"] == 1.0, str(s))
    check("summary ci95 list", isinstance(s["ci95"], list) and len(s["ci95"]) == 2, str(s))
    mw = benchlib.mann_whitney_u([1, 2, 3, 4, 5], [10, 11, 12, 13, 14])
    check("mann_whitney distinct p small", mw["p"] < 0.05, str(mw))
    check("mann_whitney method recorded", bool(mw["method"]), str(mw))
    same = benchlib.mann_whitney_u([1, 2, 3], [1, 2, 3])
    check("mann_whitney identical not distinct", same["p"] > 0.05, str(same))
    empty = benchlib.mann_whitney_u([], [1, 2])
    check("mann_whitney empty", empty["p"] is None, str(empty))
    boot = benchlib.bootstrap_diff_ci([1, 2, 3], [10, 11, 12], resamples=200)
    check("bootstrap diff estimate", abs(boot["estimate"] - 9.0) < 1e-9, str(boot))
    check("bootstrap ci brackets estimate",
          boot["ci95_low"] <= boot["estimate"] <= boot["ci95_high"], str(boot))
    check("bootstrap aliases", boot["low"] == boot["ci95_low"]
          and boot["high"] == boot["ci95_high"], str(boot))
    boot2 = benchlib.bootstrap_diff_ci([1, 2, 3], [10, 11, 12], resamples=200)
    check("bootstrap deterministic", boot == boot2)


def test_four_state_verdicts():
    base_vals = series(100.0, 1.0)
    same = metrics_compare.evaluate_metric(
        "m4_launch_strict_ms",
        {"samples": base_vals},
        {"samples": series(100.5, 1.0)})
    check("PASS verdict", same["verdict"] == "PASS", str(same))
    warn = metrics_compare.evaluate_metric(
        "m4_launch_strict_ms",
        {"samples": base_vals},
        {"samples": series(115.0, 1.0)})
    check("WARN verdict", warn["verdict"] == "WARN", str(warn))
    reg = metrics_compare.evaluate_metric(
        "m4_launch_strict_ms",
        {"samples": base_vals},
        {"samples": series(140.0, 1.0)})
    check("REGRESSION verdict", reg["verdict"] == "REGRESSION", str(reg))
    check("REGRESSION has statistical support",
          reg.get("statistically_distinct") is True
          and reg["bootstrap_diff"]["ci95_low"] > 0, str(reg))
    inc = metrics_compare.evaluate_metric(
        "m4_launch_strict_ms",
        {"samples": base_vals},
        {"samples": [200.0, 1.0, 2.0]})
    check("INCONCLUSIVE on spread", inc["verdict"] == "INCONCLUSIVE", str(inc))
    insuff = metrics_compare.evaluate_metric(
        "m4_launch_strict_ms",
        {"samples": [100.0]},
        {"samples": [101.0]})
    check("INCONCLUSIVE on few samples", insuff["verdict"] == "INCONCLUSIVE", str(insuff))


def test_practical_thresholds():
    base = {"samples": series(100.0, 0.2)}
    small = metrics_compare.evaluate_metric(
        "m4_launch_strict_ms", base, {"samples": series(108.0, 0.2)})
    check("small latency delta practical PASS", small["verdict"] == "PASS", str(small))
    large = metrics_compare.evaluate_metric(
        "m4_launch_strict_ms", base, {"samples": series(130.0, 0.2)})
    check("large latency delta REGRESSION", large["verdict"] == "REGRESSION", str(large))
    mem_base = {"samples": series(100.0, 0.05)}
    mem_small = metrics_compare.evaluate_metric(
        "m1_idle_mem_mib", mem_base, {"samples": series(101.0, 0.05)})
    check("memory below abs floor PASS", mem_small["verdict"] == "PASS", str(mem_small))
    mem_bad = metrics_compare.evaluate_metric(
        "m1_idle_mem_mib", mem_base, {"samples": series(106.0, 0.05)})
    check("memory over fail budget REGRESSION",
          mem_bad["verdict"] == "REGRESSION", str(mem_bad))
    imp = metrics_compare.evaluate_metric(
        "m4_launch_strict_ms", base, {"samples": series(70.0, 0.2)})
    check("improvement is not regression", imp["verdict"] == "PASS", str(imp))
    high_base = {"category": "throughput", "direction": "higher",
                 "samples": series(100.0, 0.2)}
    high_bad = metrics_compare.evaluate_metric(
        "loop_n1_tasks_per_s", high_base, {"samples": series(80.0, 0.2)})
    check("higher-is-better regression", high_bad["verdict"] == "REGRESSION",
          str(high_bad))
    high_ok = metrics_compare.evaluate_metric(
        "loop_n1_tasks_per_s", high_base, {"samples": series(120.0, 0.2)})
    check("higher-is-better improvement", high_ok["verdict"] == "PASS",
          str(high_ok))


def test_lattice_metrics():
    base = {"samples": [100.0 + 0.1 * i for i in range(120)]}
    same = metrics_compare.evaluate_metric(
        "m4_launch_fast_ms", base, {"samples": [100.0 + 0.1 * i for i in range(120)]})
    check("lattice pass", same["verdict"] == "PASS" and "lattice" in same, str(same))
    worse = metrics_compare.evaluate_metric(
        "m4_launch_fast_ms", base, {"samples": [130.0 + 0.1 * i for i in range(120)]})
    check("lattice regression", worse["verdict"] == "REGRESSION", str(worse))
    check("lattice trimmed mean used",
          worse["lattice"]["delta_pct"] > 20.0, str(worse["lattice"]))
    mixed = {"samples": [100.0] * 102 + [116.67] * 18}
    base_const = {"samples": [100.0] * 120}
    shift = metrics_compare.evaluate_metric(
        "m4_launch_fast_ms", base_const, mixed)
    check("lattice slot shift WARN",
          shift["verdict"] == "WARN" and shift["lattice"]["slot_shift"] is True,
          str(shift))


def test_host_and_m11_gates():
    base = report({"mcp_counter_launch_bytes": {"samples": [1000.0]}})
    cand = report({"mcp_counter_launch_bytes": {"samples": [1000.0]}},
                  host_gate={"ok": False, "reasons": ["loadavg1 high"]})
    res = metrics_compare.compare_reports(base, cand)
    check("host gate false INCONCLUSIVE", res["overall_verdict"] == "INCONCLUSIVE"
          and res["exit_code"] == 2, str(res))
    base2 = report({"mcp_counter_launch_bytes": {"samples": [1000.0]}},
                   m11={"gate_eligible": False, "m11_tasks_per_gib_min": 100.0,
                        "gate_eligible_reason": "frozen inputs required"})
    cand2 = report({"mcp_counter_launch_bytes": {"samples": [1000.0]}},
                   m11={"gate_eligible": True, "m11_tasks_per_gib_min": 100.0})
    res2 = metrics_compare.compare_reports(base2, cand2)
    check("m11 gate_eligible false INCONCLUSIVE",
          res2["overall_verdict"] == "INCONCLUSIVE" and res2["exit_code"] == 2,
          str(res2))
    cand3 = report({"mcp_counter_launch_bytes": {"samples": [1000.0]}},
                   gate_eligible=False)
    res3 = metrics_compare.compare_reports(base, cand3)
    check("candidate gate_eligible false INCONCLUSIVE",
          res3["overall_verdict"] == "INCONCLUSIVE", str(res3))


def test_hard_violations_override():
    base = report({"mcp_counter_launch_bytes": {"samples": [3000.0]}})
    cand = report({"mcp_counter_launch_bytes": {"samples": [4100.0]}})
    res = metrics_compare.compare_reports(base, cand)
    check("hard ceiling REGRESSION even with small delta",
          res["overall_verdict"] == "REGRESSION" and res["exit_code"] == 1, str(res))
    missing = metrics_compare.evaluate_metric(
        "mcp_counter_launch_bytes", None,
        {"samples": [5000.0], "hard_ceiling": 4096, "hard_mode": "<"})
    check("missing baseline but ceiling violation REGRESSION",
          missing["verdict"] == "REGRESSION", str(missing))
    non_blocking = metrics_compare.evaluate_metric(
        "mcp_counter_launch_bytes", None, {"samples": [1000.0]})
    check("missing baseline without violation non-blocking",
          non_blocking["verdict"] == "PASS"
          and non_blocking["missing_baseline"] is True, str(non_blocking))
    cand_fp = report({"mcp_counter_launch_bytes": {"samples": [1000.0]}},
                     correctness={"false_pass_count": 1})
    res_fp = metrics_compare.compare_reports(base, cand_fp)
    check("correctness false_pass REGRESSION",
          res_fp["overall_verdict"] == "REGRESSION", str(res_fp))
    tree = metrics_compare.evaluate_metric(
        "tree_cap_compliance", None,
        {"samples": [0.0], "violations": ["page_size=41 > 40"],
         "hard_ceiling": 1.0, "hard_mode": ">="})
    check("hard compliance violation", tree["verdict"] == "REGRESSION", str(tree))


def test_agent_deterministic_metrics():
    base = {"samples": [1000.0]}
    ok = metrics_compare.evaluate_metric(
        "mcp_help_skeleton_bytes", base, {"samples": [1050.0]})
    check("deterministic within budget PASS", ok["verdict"] == "PASS", str(ok))
    warn = metrics_compare.evaluate_metric(
        "covered_occlusion_ratio",
        {"samples": [0.66], "direction": "higher"},
        {"samples": [0.62], "direction": "higher"})
    check("deterministic warn", warn["verdict"] == "WARN", str(warn))
    reg = metrics_compare.evaluate_metric(
        "mcp_help_skeleton_bytes", base,
        {"samples": [1200.0]})
    check("deterministic fail", reg["verdict"] == "REGRESSION", str(reg))
    covered_base = {"samples": [0.66], "direction": "higher"}
    covered_ok = metrics_compare.evaluate_metric(
        "covered_occlusion_ratio", covered_base,
        {"samples": [0.67], "direction": "higher"})
    check("covered ratio direction higher",
          covered_ok["direction"] == "higher" and covered_ok["verdict"] == "PASS",
          str(covered_ok))


def test_cli_exit_codes():
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        base = tmp / "base.json"
        cand_ok = tmp / "ok.json"
        cand_reg = tmp / "reg.json"
        cand_inc = tmp / "inc.json"
        base.write_text(json.dumps(report({"mcp_counter_launch_bytes": {"samples": [1000.0]}})))
        cand_ok.write_text(json.dumps(report({"mcp_counter_launch_bytes": {"samples": [1000.0]}})))
        cand_reg.write_text(json.dumps(report({"mcp_counter_launch_bytes": {"samples": [2000.0]}})))
        cand_inc.write_text(json.dumps(report({"mcp_counter_launch_bytes": {"samples": [1000.0]}},
                                              host_gate={"ok": False})))
        out = tmp / "cmp.json"
        rc0 = metrics_compare.main(["--baseline", str(base), "--candidate", str(cand_ok),
                                    "--out", str(out), "--quiet"])
        check("cli PASS exit 0", rc0 == 0, str(rc0))
        check("cli writes out", out.exists(), str(out))
        rc1 = metrics_compare.main(["--baseline", str(base), "--candidate", str(cand_reg),
                                    "--quiet"])
        check("cli REGRESSION exit 1", rc1 == 1, str(rc1))
        rc2 = metrics_compare.main(["--baseline", str(base), "--candidate", str(cand_inc),
                                    "--quiet"])
        check("cli INCONCLUSIVE exit 2", rc2 == 2, str(rc2))
        check("cli missing file exit 2",
              metrics_compare.main(["--baseline", str(tmp / "none.json"),
                                    "--candidate", str(cand_ok)]) == 2)


def test_validation_before_scoring():
    base_metric = {"samples": [1000.0]}
    res_missing = metrics_compare.compare_reports(
        report({"mcp_counter_launch_bytes": base_metric}), report({}))
    check("M1-1 missing candidate metric INCONCLUSIVE",
          res_missing["overall_verdict"] == "INCONCLUSIVE"
          and res_missing["exit_code"] == 2, str(res_missing))
    empty = metrics_compare.evaluate_metric(
        "mcp_counter_launch_bytes", base_metric, {})
    check("M1-2 empty candidate block INCONCLUSIVE",
          empty["verdict"] == "INCONCLUSIVE", str(empty))
    null = metrics_compare.evaluate_metric(
        "mcp_counter_launch_bytes", base_metric, None)
    check("M1-3 null candidate block INCONCLUSIVE",
          null["verdict"] == "INCONCLUSIVE", str(null))
    non_dict = metrics_compare.evaluate_metric(
        "mcp_counter_launch_bytes", base_metric, "bad")
    check("M1-4 non-object candidate block INCONCLUSIVE",
          non_dict["verdict"] == "INCONCLUSIVE", str(non_dict))
    hard_missing = metrics_compare.evaluate_metric(
        "mcp_counter_launch_bytes", base_metric,
        {"hard_ok": False, "samples": []})
    check("M1-5 hard violation survives missing value",
          hard_missing["verdict"] == "REGRESSION", str(hard_missing))
    hard_base_missing = metrics_compare.evaluate_metric(
        "mcp_counter_launch_bytes", {"samples": []},
        {"hard_ok": False, "samples": [5000.0]})
    check("M1-6 hard violation survives missing baseline value",
          hard_base_missing["verdict"] == "REGRESSION", str(hard_base_missing))
    missing_value = metrics_compare.evaluate_metric(
        "mcp_counter_launch_bytes", base_metric, {"samples": []})
    check("M1-7 missing candidate value INCONCLUSIVE",
          missing_value["verdict"] == "INCONCLUSIVE", str(missing_value))
    bad_samples = metrics_compare.evaluate_metric(
        "mcp_counter_launch_bytes", base_metric,
        {"samples": ["bad", None, float("nan"), float("inf")]})
    check("M1-8 invalid samples INCONCLUSIVE",
          bad_samples["verdict"] == "INCONCLUSIVE", str(bad_samples))
    no_base = metrics_compare.evaluate_metric(
        "mcp_counter_launch_bytes", None, base_metric)
    check("M1-9 missing baseline stays invariant-only PASS",
          no_base["verdict"] == "PASS"
          and no_base["missing_baseline"] is True, str(no_base))


def test_directional_bootstrap_higher_better():
    base = {"category": "throughput", "direction": "higher",
            "samples": [99.0, 100.0, 101.0]}
    reg = metrics_compare.evaluate_metric(
        "loop_n1_tasks_per_s", base, {"samples": [79.0, 80.0, 81.0]})
    check("M2 higher-is-better lower CI REGRESSION",
          reg["verdict"] == "REGRESSION"
          and reg["bootstrap_diff"]["ci95_high"] < 0, str(reg))
    ok = metrics_compare.evaluate_metric(
        "loop_n1_tasks_per_s", base, {"samples": [119.0, 120.0, 121.0]})
    check("M2 higher-is-better higher CI PASS",
          ok["verdict"] == "PASS", str(ok))


def test_m11_verdict_vs_bar():
    metric = {"mcp_counter_launch_bytes": {"samples": [1000.0]}}
    base = report(metric, m11={"gate_eligible": True, "verdict_vs_bar": "PASS"})
    cand_fail = report(metric, m11={"gate_eligible": True, "verdict_vs_bar": "FAIL"})
    res = metrics_compare.compare_reports(base, cand_fail)
    check("M4 M11 verdict_vs_bar FAIL REGRESSION",
          res["overall_verdict"] == "REGRESSION" and res["exit_code"] == 1,
          str(res))
    cand_scope = report(metric, m11={"gate_eligible": True,
                                     "verdict_vs_bar": "SCOPE_MISMATCH"})
    res_scope = metrics_compare.compare_reports(base, cand_scope)
    check("M4 M11 scope mismatch INCONCLUSIVE",
          res_scope["overall_verdict"] == "INCONCLUSIVE", str(res_scope))


def test_m7_samples_and_classification():
    no_raw = metrics_compare.evaluate_metric(
        "m4_launch_fast_ms", {"p50": 100.0}, {"p50": 200.0})
    check("M7 lattice requires raw samples",
          no_raw["verdict"] == "INCONCLUSIVE"
          and any("raw samples" in r for r in no_raw["reasons"]), str(no_raw))
    base = {"samples": series(100.0, 0.2), "rep_p50": [100.0, 100.0, 100.0]}
    cand = {"samples": series(100.4, 0.2), "rep_p50": [110.0, 110.0, 110.0]}
    rep = metrics_compare.evaluate_metric("m4_launch_strict_ms", base, cand)
    check("M7 strict metric uses median of rep_p50s",
          rep.get("value_source") == "rep_p50_median"
          and abs(rep["candidate"]["value"] - 110.0) < 1e-9, str(rep))
    policy = metrics_compare.policy_for("mcp_overhead_ms", {}, None)
    check("M7 mcp_overhead_ms classified latency non-deterministic",
          policy["category"] == "latency"
          and policy["deterministic"] is False
          and policy["min_samples"] == 1, str(policy))
    zero = metrics_compare.evaluate_metric(
        "m4_launch_strict_ms", {"samples": [-1.0, 0.0, 1.0]},
        {"samples": [-1.0, 0.0, 1.0]})
    check("M7 zero-median spread INCONCLUSIVE",
          zero["verdict"] == "INCONCLUSIVE"
          and any("zero median" in r for r in zero["reasons"]), str(zero))


def main():
    for name, fn in sorted(globals().items()):
        if name.startswith("test_") and callable(fn):
            fn()
    print("\n%d passed, %d failed" % (PASSES, FAILURES))
    return 1 if FAILURES else 0


if __name__ == "__main__":
    raise SystemExit(main())
