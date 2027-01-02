#!/usr/bin/env python3
import argparse
import json
import math
import statistics
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import benchlib
import bench_lattice

FAST_LATTICE = {
    "m4_launch_fast_ms",
    "m6_reset_fast_ms",
    "m8_tap_counter_fast_ms",
    "m8_tap_form_fast_ms",
}

HARD_SPREAD = 1.0
SLOT_SHIFT_MIN_N = 30

LATENCY_POLICIES = {
    "m3_cold_start_ms": {"warn_rel": 0.05, "warn_abs": 50.0, "fail_rel": 0.10, "fail_abs": 150.0},
    "m3_cold_start_cached_boot_ms": {"warn_rel": 0.05, "warn_abs": 20.0, "fail_rel": 0.10, "fail_abs": 60.0},
    "m4_launch_strict_ms": {"warn_rel": 0.05, "warn_abs": 10.0, "fail_rel": 0.10, "fail_abs": 25.0},
    "m8_tap_counter_strict_ms": {"warn_rel": 0.05, "warn_abs": 15.0, "fail_rel": 0.10, "fail_abs": 30.0},
    "m8_tap_form_strict_ms": {"warn_rel": 0.05, "warn_abs": 15.0, "fail_rel": 0.10, "fail_abs": 30.0},
    "m8_type_form_strict_ms": {"warn_rel": 0.05, "warn_abs": 15.0, "fail_rel": 0.10, "fail_abs": 30.0},
    "m7_tree_strict_ms": {"warn_rel": 0.05, "warn_abs": 2.0, "fail_rel": 0.10, "fail_abs": 5.0},
    "m7_tree_fast_ms": {"warn_rel": 0.05, "warn_abs": 2.0, "fail_rel": 0.10, "fail_abs": 2.0},
    "m5_screenshot_ms": {"warn_rel": 0.05, "warn_abs": 2.0, "fail_rel": 0.10, "fail_abs": 3.0},
    "m6_reset_strict_ms": {"warn_rel": 0.05, "warn_abs": 10.0, "fail_rel": 0.10, "fail_abs": 25.0},
    "teardown_ms": {"warn_rel": 0.10, "warn_abs": 3.0, "fail_rel": 0.20, "fail_abs": 5.0},
    "teardown_wall_ms": {"warn_rel": 0.10, "warn_abs": 3.0, "fail_rel": 0.20, "fail_abs": 5.0},
    "m9_apk_ready_ms": {"warn_rel": 0.0, "warn_abs": 10.0, "fail_rel": 0.0, "fail_abs": 20.0},
    "mcp_overhead_ms": {"warn_rel": 0.0, "warn_abs": 3.0, "fail_rel": 0.0, "fail_abs": 8.0, "min_samples": 1},
}

MEMORY_POLICIES = {
    "m1_idle_mem_mib": {"warn_rel": 0.03, "warn_abs": 2.0, "fail_rel": 0.05, "fail_abs": 3.5},
    "m2_per_session_anon_shmem_n1": {"warn_rel": 0.03, "warn_abs": 1.5, "fail_rel": 0.05, "fail_abs": 2.5},
    "m2_per_session_anon_shmem_n5": {"warn_rel": 0.03, "warn_abs": 1.5, "fail_rel": 0.05, "fail_abs": 2.5},
    "m2_per_session_anon_shmem_n10": {"warn_rel": 0.03, "warn_abs": 1.5, "fail_rel": 0.05, "fail_abs": 2.5},
    "daemon_netd_anon_shmem_mib": {"warn_rel": 0.05, "warn_abs": 2.0, "fail_rel": 0.10, "fail_abs": 4.0},
    "daemon_webview_anon_shmem_mib": {"warn_rel": 0.05, "warn_abs": 5.0, "fail_rel": 0.10, "fail_abs": 12.0},
    "m1_idle_pss_mib": {"warn_rel": 0.15, "warn_abs": 10.0, "fail_rel": None, "fail_abs": None, "diagnostic": True},
    "m2_per_session_pss_n1": {"warn_rel": 0.15, "warn_abs": 10.0, "fail_rel": None, "fail_abs": None, "diagnostic": True},
    "m2_per_session_pss_n5": {"warn_rel": 0.15, "warn_abs": 10.0, "fail_rel": None, "fail_abs": None, "diagnostic": True},
    "m2_per_session_pss_n10": {"warn_rel": 0.15, "warn_abs": 10.0, "fail_rel": None, "fail_abs": None, "diagnostic": True},
}

AGENT_POLICIES = {
    "mcp_counter_launch_bytes": {"hard_ceiling": 4096, "hard_mode": "<", "warn_rel": 0.05, "warn_abs": 128.0, "fail_rel": 0.05, "fail_abs": 128.0},
    "mcp_counter_launch_tokens": {"hard_ceiling": 1024, "hard_mode": "<", "warn_rel": 0.05, "warn_abs": 32.0, "fail_rel": 0.05, "fail_abs": 32.0},
    "mcp_counter_observe_bytes": {"hard_ceiling": 4096, "hard_mode": "<", "warn_rel": 0.05, "warn_abs": 128.0, "fail_rel": 0.05, "fail_abs": 128.0},
    "mcp_counter_tree_bytes": {"hard_ceiling": 8192, "hard_mode": "<", "warn_rel": 0.05, "warn_abs": 128.0, "fail_rel": 0.05, "fail_abs": 128.0},
    "mcp_counter_tap_bytes": {"hard_ceiling": 6144, "hard_mode": "<", "warn_rel": 0.05, "warn_abs": 128.0, "fail_rel": 0.05, "fail_abs": 128.0},
    "mcp_help_skeleton_bytes": {"hard_ceiling": 3072, "hard_mode": "<", "warn_rel": 0.05, "warn_abs": 128.0, "fail_rel": 0.05, "fail_abs": 128.0},
    "mcp_help_max_topic_bytes": {"hard_ceiling": 12800, "hard_mode": "<=", "warn_rel": 0.05, "warn_abs": 256.0, "fail_rel": 0.05, "fail_abs": 256.0},
    "covered_occlusion_ratio": {"direction": "higher", "warn_rel": 0.0, "warn_abs": 0.03, "fail_rel": 0.0, "fail_abs": 0.05},
    "tree_cap_compliance": {"hard_ceiling": 1.0, "hard_mode": ">=", "warn_rel": 0.0, "warn_abs": 0.0, "fail_rel": 0.0, "fail_abs": 0.0},
}

BINARY_POLICIES = {
    "binary_size_bytes.raydo": {"warn_rel": 0.10, "warn_abs": 0.0, "fail_rel": None, "fail_abs": None},
    "binary_size_bytes.raydo-art": {"warn_rel": 0.10, "warn_abs": 0.0, "fail_rel": None, "fail_abs": None},
    "binary_size_bytes.raydo-mcp": {"warn_rel": 0.10, "warn_abs": 0.0, "fail_rel": None, "fail_abs": None},
    "binary_size_bytes.raydo-netd": {"warn_rel": 0.10, "warn_abs": 0.0, "fail_rel": None, "fail_abs": None},
    "binary_size_bytes.raydo-webview": {"warn_rel": 0.10, "warn_abs": 0.0, "fail_rel": None, "fail_abs": None},
}


def _clean(values):
    out = []
    for value in values or []:
        if value is None:
            continue
        try:
            f = float(value)
        except (TypeError, ValueError):
            continue
        if math.isfinite(f):
            out.append(f)
    return out


def metric_samples(block):
    if not isinstance(block, dict):
        return []
    for key in ("samples", "values", "raw_samples"):
        values = _clean(block.get(key))
        if values:
            return values
    lattice = block.get("lattice")
    if isinstance(lattice, dict):
        values = _clean(lattice.get("samples"))
        if values:
            return values
    if block.get("value") is not None:
        values = _clean([block.get("value")])
        if values:
            return values
    if block.get("p50") is not None:
        values = _clean([block.get("p50")])
        if values:
            return values
    if block.get("median") is not None:
        values = _clean([block.get("median")])
        if values:
            return values
    return []


def explicit_samples(block):
    if not isinstance(block, dict):
        return []
    for key in ("samples", "values", "raw_samples"):
        values = _clean(block.get(key))
        if values:
            return values
    lattice = block.get("lattice")
    if isinstance(lattice, dict):
        return _clean(lattice.get("samples"))
    return []


def rep_p50_samples(block):
    if not isinstance(block, dict):
        return []
    for key in ("rep_p50s", "rep_p50"):
        values = _clean(block.get(key))
        if values:
            return values
    return []


def normalize_metrics(doc):
    metrics = (doc or {}).get("metrics")
    if isinstance(metrics, dict):
        return metrics
    if isinstance(metrics, list):
        out = {}
        for item in metrics:
            if isinstance(item, dict) and item.get("id"):
                out[item["id"]] = item
        return out
    return {}


def infer_category(metric_id, block, base_block):
    for source in (block, base_block):
        if isinstance(source, dict) and source.get("category"):
            return source["category"]
    key = metric_id.lower()
    if key.endswith("_ms"):
        return "latency"
    if key.startswith(("mcp_", "covered_", "tree_cap_")) or "agent" in key:
        return "agent_efficiency"
    if key.startswith("binary_size"):
        return "binary"
    if key.startswith(("loop_", "m11_")):
        return "throughput"
    if key.startswith(("cpu_", "wakeups_")):
        return "cpu" if key.startswith("cpu_") else "wakeups"
    if key.startswith(("m1_", "m2_", "daemon_")) or "mem" in key or "pss" in key:
        return "memory"
    if key.endswith("_ms"):
        return "latency"
    return "generic"


def infer_direction(metric_id, category, block):
    for source in (block,):
        if isinstance(source, dict) and source.get("direction"):
            return str(source["direction"]).lower()
    key = metric_id.lower()
    if category == "throughput" or "compliance" in key or "verified" in key or "ratio" in key:
        return "higher"
    if category in ("latency", "memory", "cpu", "wakeups", "binary", "agent_efficiency"):
        return "lower"
    return "lower"


def policy_for(metric_id, block, base_block):
    block = block if isinstance(block, dict) else {}
    base_block = base_block if isinstance(base_block, dict) else {}
    category = infer_category(metric_id, block, base_block)
    direction = infer_direction(metric_id, category, block)
    policy = {
        "category": category,
        "direction": direction,
        "unit": (block or {}).get("unit") or (base_block or {}).get("unit"),
        "metric_type": (block or {}).get("metric_type") or category,
        "warn_rel": 0.05,
        "warn_abs": 0.0,
        "fail_rel": 0.10,
        "fail_abs": 0.0,
        "diagnostic": False,
        "deterministic": False,
        "min_samples": None,
    }
    if metric_id in LATENCY_POLICIES:
        policy.update(LATENCY_POLICIES[metric_id])
    elif metric_id in MEMORY_POLICIES:
        policy.update(MEMORY_POLICIES[metric_id])
    elif metric_id in AGENT_POLICIES:
        policy.update(AGENT_POLICIES[metric_id])
    elif metric_id in BINARY_POLICIES:
        policy.update(BINARY_POLICIES[metric_id])
    elif category == "memory":
        policy.update({"warn_rel": 0.03, "warn_abs": 2.0, "fail_rel": 0.05, "fail_abs": 3.5})
    elif category in ("cpu", "wakeups"):
        policy.update({"warn_rel": 0.15, "warn_abs": 0.2, "fail_rel": 0.25, "fail_abs": 0.5})
    elif category == "throughput":
        policy.update({"warn_rel": 0.05, "warn_abs": 0.0, "fail_rel": 0.08, "fail_abs": 0.0})
    elif category == "latency":
        policy.update({"warn_rel": 0.05, "warn_abs": 10.0, "fail_rel": 0.10, "fail_abs": 25.0})
    elif category in ("agent_efficiency", "binary", "count", "correctness"):
        policy["deterministic"] = True
    if category == "agent_efficiency":
        policy["deterministic"] = True
    if category == "binary":
        policy["deterministic"] = True
    if metric_id.startswith(("covered_", "tree_cap_")):
        policy["deterministic"] = True
    for source in (block, base_block):
        if not isinstance(source, dict):
            continue
        for key in ("warn_rel", "warn_abs", "fail_rel", "fail_abs", "deterministic",
                    "min_samples", "hard_ceiling", "hard_mode", "diagnostic"):
            if key in source and source[key] is not None:
                policy[key] = source[key]
            if key == "hard_mode" and "hard_ceiling_op" in source and source["hard_ceiling_op"] is not None:
                policy["hard_mode"] = source["hard_ceiling_op"]
            if key == "hard_ceiling" and "hard_ceiling_op" in source and source["hard_ceiling_op"] is not None:
                policy["hard_mode"] = source["hard_ceiling_op"]
    if policy["min_samples"] is None:
        policy["min_samples"] = 1 if policy["deterministic"] else 2
    return policy


def summarize_block(metric_id, block, base_block):
    values = metric_samples(block)
    base_values = metric_samples(base_block)
    if values:
        summary = benchlib.summary(values)
    else:
        summary = {
            "n": 0, "p50": None, "p95": None, "p99": None, "mean": None,
            "min": None, "max": None, "spread": None, "spread_pct": None,
            "trimmed_mean": None, "iqr": None, "mad": None, "ci95": None,
            "ci95_low": None, "ci95_high": None,
        }
        for key in ("p50", "median", "p95", "p99", "mean", "trimmed_mean", "iqr", "mad", "spread_pct"):
            source_key = "p50" if key == "median" else key
            if isinstance(block, dict) and block.get(source_key) is not None:
                summary["p50" if source_key == "median" else key] = block.get(source_key)
        if summary.get("median") is None:
            summary["median"] = summary.get("p50")
    if base_values:
        base_summary = benchlib.summary(base_values)
    else:
        base_summary = {"n": 0, "p50": None, "p95": None}
        if isinstance(base_block, dict):
            base_summary["p50"] = base_block.get("p50", base_block.get("median"))
            base_summary["p95"] = base_block.get("p95")
    return values, base_values, summary, base_summary


def hard_violation(metric_id, block, policy):
    reasons = []
    if not isinstance(block, dict):
        return reasons
    for key in ("invariant_ok", "hard_ok", "correctness_ok"):
        if block.get(key) is False:
            reasons.append("%s=false" % key)
    if block.get("violations"):
        reasons.append("violations=%s" % block.get("violations"))
    if block.get("false_pass_count", 0) and float(block.get("false_pass_count")) > 0:
        reasons.append("false_pass_count=%s" % block.get("false_pass_count"))
    if block.get("false_pass", 0) and float(block.get("false_pass")) > 0:
        reasons.append("false_pass=%s" % block.get("false_pass"))
    if block.get("verified_rate") is not None and float(block.get("verified_rate")) < 1.0:
        reasons.append("verified_rate=%s" % block.get("verified_rate"))
    ceiling = policy.get("hard_ceiling")
    if ceiling is None and isinstance(block, dict):
        ceiling = block.get("hard_ceiling")
    if ceiling is not None:
        values = metric_samples(block)
        if values:
            value = max(values) if str(policy.get("hard_mode", "<")) in ("<", "<=") else min(values)
            mode = policy.get("hard_mode") or "<"
            ceiling = float(ceiling)
            failed = False
            if mode == "<":
                failed = not (value < ceiling)
            elif mode == "<=":
                failed = not (value <= ceiling)
            elif mode == ">":
                failed = not (value > ceiling)
            elif mode == ">=":
                failed = not (value >= ceiling)
            if failed:
                reasons.append("hard_ceiling %s %s%s" % (value, mode, ceiling))
    return reasons


def evaluate_lattice(metric_id, values, base_values):
    union = list(values) + list(base_values)
    measured = bench_lattice.estimate_frame_period(union)
    period = measured or bench_lattice.DEFAULT_FRAME_PERIOD_MS
    origin = min(union)
    det_a = bench_lattice.slot_detail(base_values, period=period, origin=origin)
    det_b = bench_lattice.slot_detail(values, period=period, origin=origin)
    trim_a = bench_lattice.trimmed_mean(base_values, 0.05)
    trim_b = bench_lattice.trimmed_mean(values, 0.05)
    delta = trim_b - trim_a if trim_a is not None and trim_b is not None else None
    pct = (100.0 * delta / trim_a) if trim_a else None
    fsa = det_a.get("first_slot_share")
    fsb = det_b.get("first_slot_share")
    first_delta_pp = (100.0 * (fsb - fsa)) if fsa is not None and fsb is not None else None
    slot_shift = bool(first_delta_pp is not None and abs(first_delta_pp) >= bench_lattice.SLOT_SHIFT_PP
                      and len(values) >= SLOT_SHIFT_MIN_N
                      and len(base_values) >= SLOT_SHIFT_MIN_N)
    worse = bool(delta is not None and delta > bench_lattice.LATTICE_GATE_ABS_MS
                 and pct is not None and pct > bench_lattice.LATTICE_GATE_PCT)
    better = bool(delta is not None and -delta > bench_lattice.LATTICE_GATE_ABS_MS
                  and pct is not None and -pct > bench_lattice.LATTICE_GATE_PCT)
    verdict = "REGRESSION" if worse else ("IMPROVED" if better else "PASS")
    return {
        "period_ms": round(period, 3),
        "period_source": "measured" if measured else "fallback",
        "origin_ms": round(origin, 3),
        "trimmed_baseline": trim_a,
        "trimmed_candidate": trim_b,
        "delta": round(delta, 3) if delta is not None else None,
        "delta_pct": round(pct, 2) if pct is not None else None,
        "first_slot_share_baseline": fsa,
        "first_slot_share_candidate": fsb,
        "first_slot_delta_pp": round(first_delta_pp, 1) if first_delta_pp is not None else None,
        "slot_shift": slot_shift,
        "verdict": verdict,
    }


def evaluate_metric(metric_id, base_block, cand_block):
    policy = policy_for(metric_id, cand_block, base_block)
    direction = policy["direction"]
    out = {
        "metric_id": metric_id,
        "category": policy["category"],
        "metric_type": policy["metric_type"],
        "unit": policy["unit"],
        "direction": direction,
        "deterministic": bool(policy["deterministic"]),
        "verdict": "PASS",
        "reasons": [],
        "warnings": [],
        "hard_violations": [],
        "missing_baseline": base_block is None,
    }
    if cand_block is None:
        out["verdict"] = "INCONCLUSIVE"
        out["reasons"].append("candidate metric missing")
        return out
    if not isinstance(cand_block, dict):
        out["verdict"] = "INCONCLUSIVE"
        out["reasons"].append("candidate metric is not an object")
        return out
    if base_block is not None and not isinstance(base_block, dict):
        out["verdict"] = "INCONCLUSIVE"
        out["reasons"].append("baseline metric is not an object")
        return out
    out["hard_violations"] = hard_violation(metric_id, cand_block, policy)
    if out["hard_violations"]:
        out["verdict"] = "REGRESSION"
        out["reasons"].extend(out["hard_violations"])
    if base_block is not None:
        mismatches = []
        cand_unit = cand_block.get("unit")
        base_unit = base_block.get("unit")
        if cand_unit is not None and base_unit is not None:
            if str(cand_unit).strip() != str(base_unit).strip():
                mismatches.append("unit mismatch (%s vs %s)" % (cand_unit, base_unit))
        cand_mtype = cand_block.get("metric_type")
        base_mtype = base_block.get("metric_type")
        if cand_mtype is not None and base_mtype is not None:
            if str(cand_mtype).strip().upper() != str(base_mtype).strip().upper():
                mismatches.append("metric_type mismatch (%s vs %s)" % (cand_mtype, base_mtype))
        cand_dir = cand_block.get("direction")
        base_dir = base_block.get("direction")
        if cand_dir is not None and base_dir is not None:
            if str(cand_dir).strip().lower() != str(base_dir).strip().lower():
                mismatches.append("direction mismatch (%s vs %s)" % (cand_dir, base_dir))
        if mismatches:
            out["reasons"].extend(mismatches)
            if not out["hard_violations"]:
                out["verdict"] = "INCONCLUSIVE"
            return out
        if base_block.get("gate_eligible") is False:
            out["reasons"].append("baseline metric gate_eligible=false")
            if not out["hard_violations"]:
                out["verdict"] = "INCONCLUSIVE"
            return out
    if cand_block.get("gate_eligible") is False:
        out["reasons"].append("candidate metric gate_eligible=false")
        if not out["hard_violations"]:
            out["verdict"] = "INCONCLUSIVE"
        return out
    values, base_values, summary, base_summary = summarize_block(
        metric_id, cand_block, base_block)
    rep_base = rep_p50_samples(base_block)
    rep_cand = rep_p50_samples(cand_block)
    out["candidate"] = {
        "n": summary.get("n"),
        "value": summary.get("p50"),
        "p50": summary.get("p50"),
        "p95": summary.get("p95"),
        "p99": summary.get("p99"),
        "mean": summary.get("mean"),
        "trimmed_mean": summary.get("trimmed_mean"),
        "iqr": summary.get("iqr"),
        "mad": summary.get("mad"),
        "spread_pct": summary.get("spread_pct"),
        "ci95": summary.get("ci95"),
        "samples": values,
        "rep_p50s": rep_cand,
    }
    out["baseline"] = {
        "n": base_summary.get("n"),
        "value": base_summary.get("p50"),
        "p50": base_summary.get("p50"),
        "p95": base_summary.get("p95"),
        "p99": base_summary.get("p99"),
        "mean": base_summary.get("mean"),
        "trimmed_mean": base_summary.get("trimmed_mean"),
        "iqr": base_summary.get("iqr"),
        "mad": base_summary.get("mad"),
        "spread_pct": base_summary.get("spread_pct"),
        "ci95": base_summary.get("ci95"),
        "samples": base_values,
        "rep_p50s": rep_base,
    }
    if base_block is None:
        if summary.get("p50") is None and not out["hard_violations"]:
            out["verdict"] = "INCONCLUSIVE"
            out["reasons"].append("missing candidate measurement")
            return out
        out["reasons"].append("no baseline row; invariant checks only")
        return out
    if policy.get("diagnostic"):
        out["diagnostic"] = True
    is_lattice = metric_id in FAST_LATTICE or isinstance(cand_block.get("lattice"), dict)
    if policy["deterministic"] or is_lattice:
        base_value = base_summary.get("p50")
        cand_value = summary.get("p50")
    elif len(rep_base) >= 2 and len(rep_cand) >= 2:
        base_value = statistics.median(rep_base)
        cand_value = statistics.median(rep_cand)
        out["value_source"] = "rep_p50_median"
    else:
        base_value = base_summary.get("p50")
        cand_value = summary.get("p50")
    if cand_value is None or base_value is None:
        if out["hard_violations"]:
            out["verdict"] = "REGRESSION"
            return out
        out["verdict"] = "INCONCLUSIVE"
        out["reasons"].append("missing measurement value")
        return out
    out["candidate"]["value"] = cand_value
    out["candidate"]["p50"] = cand_value
    out["baseline"]["value"] = base_value
    out["baseline"]["p50"] = base_value
    raw_delta = cand_value - base_value
    out["delta"] = raw_delta
    out["delta_pct"] = (100.0 * raw_delta / abs(base_value)) if base_value else None
    worse_delta = raw_delta if direction == "lower" else -raw_delta
    worse_abs = max(0.0, worse_delta)
    out["worse_abs"] = worse_abs
    out["worse_pct"] = (100.0 * worse_abs / abs(base_value)) if base_value else None
    if out["hard_violations"]:
        out["verdict"] = "REGRESSION"
        return out
    if is_lattice:
        raw_values = explicit_samples(cand_block)
        raw_base = explicit_samples(base_block)
        if len(raw_values) < 2 or len(raw_base) < 2:
            out["verdict"] = "INCONCLUSIVE"
            out["reasons"].append("lattice metric requires raw samples")
            return out
        lat = evaluate_lattice(metric_id, raw_values, raw_base)
        out["lattice"] = lat
        out["delta"] = lat["delta"]
        out["delta_pct"] = lat["delta_pct"]
        if lat["verdict"] == "REGRESSION":
            out["verdict"] = "REGRESSION"
            out["reasons"].append("lattice trimmed mean worse by %.2f ms (%.2f%%)"
                                  % (lat["delta"], lat["delta_pct"]))
        elif lat["slot_shift"]:
            out["verdict"] = "WARN"
            out["warnings"].append("slot-shift %+.1f pp" % lat["first_slot_delta_pp"])
        return out
    if policy["deterministic"]:
        warn_limit = max((policy.get("warn_rel") or 0.0) * abs(base_value),
                         policy.get("warn_abs") or 0.0)
        fail_limit = None
        if policy.get("fail_rel") is not None or policy.get("fail_abs") is not None:
            fail_limit = max((policy.get("fail_rel") or 0.0) * abs(base_value),
                             policy.get("fail_abs") or 0.0)
        if fail_limit is not None and worse_abs > fail_limit and not policy.get("diagnostic"):
            out["verdict"] = "REGRESSION"
            out["reasons"].append("deterministic delta %.6g exceeds fail budget %.6g"
                                  % (worse_abs, fail_limit))
        elif worse_abs > warn_limit:
            out["verdict"] = "WARN"
            out["warnings"].append("deterministic delta %.6g exceeds warn budget %.6g"
                                   % (worse_abs, warn_limit))
        out["thresholds"] = {"warn": warn_limit, "fail": fail_limit}
        return out
    min_samples = int(policy.get("min_samples") or 2)
    if len(values) < min_samples or len(base_values) < min_samples:
        out["verdict"] = "INCONCLUSIVE"
        out["reasons"].append("insufficient samples: n=%d/%d need %d"
                              % (len(base_values), len(values), min_samples))
        return out
    for side, st in (("baseline", base_summary), ("candidate", summary)):
        spread = st.get("spread")
        if spread is None:
            if (st.get("n") or 0) >= 2 and st.get("min") is not None \
                    and st.get("max") is not None and st["max"] > st["min"]:
                out["verdict"] = "INCONCLUSIVE"
                out["reasons"].append("%s spread undefined (zero median)" % side)
                return out
            continue
        abs_spread = (
            (st["p95"] - st["p5"])
            if st.get("p95") is not None and st.get("p5") is not None
            else None
        )
        spread_floor = float(policy.get("fail_abs") or 0.0)
        if spread > HARD_SPREAD and (abs_spread is None or spread_floor <= 0.0 or abs_spread > spread_floor):
            out["verdict"] = "INCONCLUSIVE"
            out["reasons"].append("%s spread %.1f%% > %.0f%% hard cap"
                                  % (side, 100.0 * spread, 100.0 * HARD_SPREAD))
            return out
    mw = benchlib.mann_whitney_u(base_values, values)
    boot = benchlib.bootstrap_diff_ci(base_values, values,
                                      resamples=benchlib.BOOTSTRAP_RESAMPLES,
                                      seed=benchlib.BOOTSTRAP_SEED)
    lo, hi = boot.get("ci95_low"), boot.get("ci95_high")
    if direction == "higher":
        directional_lo = -hi if hi is not None else None
        directional_hi = -lo if lo is not None else None
    else:
        directional_lo = lo
        directional_hi = hi
    statistically_distinct = bool(
        (mw.get("p") is not None and mw["p"] < 0.05)
        or (direction == "lower" and directional_lo is not None and directional_lo > 0)
        or (direction == "higher" and directional_lo is not None and directional_lo > 0)
    )
    out["mann_whitney"] = mw
    out["mann_whitney_p"] = mw.get("p")
    out["bootstrap_diff"] = boot
    out["ci95_diff"] = [lo, hi]
    out["statistically_distinct"] = statistically_distinct
    warn_limit = max((policy.get("warn_rel") or 0.0) * abs(base_value),
                     policy.get("warn_abs") or 0.0)
    fail_limit = None
    if policy.get("fail_rel") is not None or policy.get("fail_abs") is not None:
        fail_limit = max((policy.get("fail_rel") or 0.0) * abs(base_value),
                         policy.get("fail_abs") or 0.0)
    out["thresholds"] = {"warn": warn_limit, "fail": fail_limit}
    outlier_spread = False
    for spread_key in ("round_spread_pct", "spread_pct", "spread"):
        for source in (cand_block, base_block):
            if isinstance(source, dict) and source.get(spread_key) is not None:
                val = float(source[spread_key])
                if spread_key == "spread" and val <= 1.0:
                    val *= 100.0
                if val > 15.0:
                    outlier_spread = True
    if fail_limit is not None and worse_abs > fail_limit and not policy.get("diagnostic"):
        if outlier_spread and not statistically_distinct:
            out["verdict"] = "INCONCLUSIVE"
            out["reasons"].append("high spread and fail-sized delta without statistical support")
        elif statistically_distinct:
            out["verdict"] = "REGRESSION"
            out["reasons"].append("worse by %.3g (> fail budget %.3g), statistically distinct (p=%s, ci95=%s)"
                                  % (worse_abs, fail_limit, mw.get("p"), out["ci95_diff"]))
        else:
            out["verdict"] = "INCONCLUSIVE"
            out["reasons"].append("delta crosses fail budget but is not statistically distinct")
    elif worse_abs > warn_limit and statistically_distinct:
        out["verdict"] = "WARN"
        out["warnings"].append("worse by %.3g (> warn budget %.3g)" % (worse_abs, warn_limit))
    else:
        out["verdict"] = "PASS"
    if out["verdict"] == "PASS" and policy["category"] == "latency":
        base_p95 = base_summary.get("p95")
        cand_p95 = summary.get("p95")
        if base_p95 is not None and cand_p95 is not None:
            tail_limit = max(0.15 * abs(base_p95), 25.0)
            tail_delta = cand_p95 - base_p95 if direction == "lower" else base_p95 - cand_p95
            if tail_delta > tail_limit:
                out["verdict"] = "WARN"
                out["warnings"].append("p95 tail guardrail crossed: %+.3g > %.3g"
                                       % (tail_delta, tail_limit))
    return out


def doc_checks(base_doc, cand_doc):
    regressions = []
    inconclusive = []
    warnings = []
    for label, doc in (("baseline", base_doc), ("candidate", cand_doc)):
        if not isinstance(doc, dict):
            continue
        gate = doc.get("host_gate")
        if isinstance(gate, bool):
            if not gate:
                inconclusive.append("%s host_gate=false" % label)
        elif isinstance(gate, dict):
            if gate.get("ok") is False:
                reasons = gate.get("reasons") or []
                inconclusive.append("%s host_gate failed: %s"
                                    % (label, "; ".join(str(r) for r in reasons) or "ok=false"))
            if gate.get("noisy") is True:
                inconclusive.append("%s host_gate noisy=true" % label)
        for key in ("m11", "m11_tasks_per_gib_min"):
            block = doc.get(key)
            if not isinstance(block, dict):
                continue
            bar = block.get("verdict_vs_bar")
            if bar == "FAIL":
                regressions.append("%s %s verdict_vs_bar=FAIL" % (label, key))
            elif bar in ("SCOPE_MISMATCH", "INVALID_SCOPE"):
                inconclusive.append("%s %s verdict_vs_bar=%s" % (label, key, bar))
            if "gate_eligible" in block and not block.get("gate_eligible"):
                inconclusive.append("%s %s gate_eligible=false: %s"
                                    % (label, key, block.get("gate_eligible_reason") or ""))
        errors = doc.get("errors") or []
        if errors:
            inconclusive.append("%s report errors: %s"
                                % (label, "; ".join(str(e) for e in errors[:5])))
        noisy_phases = doc.get("noisy_phases") or []
        if noisy_phases:
            inconclusive.append("%s noisy phases: %d" % (label, len(noisy_phases)))
        provenance = doc.get("provenance")
        if isinstance(provenance, dict) and provenance.get("verdict_eligible") is False:
            inconclusive.append("%s provenance verdict_eligible=false" % label)
        correctness = doc.get("correctness")
        if isinstance(correctness, dict):
            if correctness.get("false_pass_count", 0) or correctness.get("false_pass", 0):
                regressions.append("%s correctness false_pass > 0" % label)
            if correctness.get("verified_rate") is not None and float(correctness.get("verified_rate")) < 1.0:
                regressions.append("%s correctness verified_rate < 1.0" % label)
            if correctness.get("ok") is False:
                regressions.append("%s correctness ok=false" % label)
        summary = doc.get("summary")
        if isinstance(summary, dict):
            if summary.get("false_pass_count", 0) or summary.get("false_pass", 0):
                regressions.append("%s summary false_pass > 0" % label)
        if doc.get("gate_eligible") is False:
            inconclusive.append("%s gate_eligible=false" % label)
        if doc.get("noisy") is True:
            inconclusive.append("%s noisy=true" % label)
    return regressions, inconclusive, warnings


def compare_reports(base_doc, cand_doc, **kwargs):
    base_metrics = normalize_metrics(base_doc)
    cand_metrics = normalize_metrics(cand_doc)
    keys = sorted(set(base_metrics) | set(cand_metrics))
    doc_regressions, doc_inconclusive, doc_warnings = doc_checks(base_doc, cand_doc)
    rows = {}
    for key in keys:
        rows[key] = evaluate_metric(key, base_metrics.get(key), cand_metrics.get(key))
    regressions = list(doc_regressions)
    inconclusive = list(doc_inconclusive)
    warnings = list(doc_warnings)
    for key, row in rows.items():
        if row["verdict"] == "REGRESSION":
            regressions.append("%s: %s" % (key, "; ".join(row.get("reasons") or [])))
        elif row["verdict"] == "INCONCLUSIVE":
            inconclusive.append("%s: %s" % (key, "; ".join(row.get("reasons") or [])))
        elif row["verdict"] == "WARN":
            warnings.append("%s: %s" % (key, "; ".join(row.get("warnings") or row.get("reasons") or [])))
    if regressions:
        overall = "REGRESSION"
        exit_code = 1
    elif inconclusive:
        overall = "INCONCLUSIVE"
        exit_code = 2
    elif warnings:
        overall = "WARN"
        exit_code = 0
    else:
        overall = "PASS"
        exit_code = 0
    return {
        "schema": "raydo-metrics-compare/1",
        "overall_verdict": overall,
        "verdict": overall,
        "exit_code": exit_code,
        "regressions": regressions,
        "inconclusive": inconclusive,
        "warnings": warnings,
        "counts": {
            "total": len(rows),
            "pass": sum(1 for r in rows.values() if r["verdict"] == "PASS"),
            "warn": sum(1 for r in rows.values() if r["verdict"] == "WARN"),
            "regression": sum(1 for r in rows.values() if r["verdict"] == "REGRESSION"),
            "inconclusive": sum(1 for r in rows.values() if r["verdict"] == "INCONCLUSIVE"),
        },
        "metrics": rows,
        "baseline": {
            "schema": (base_doc or {}).get("schema"),
            "raydo_version": (base_doc or {}).get("raydo_version"),
            "commit": (base_doc or {}).get("commit"),
            "tier": (base_doc or {}).get("tier"),
        },
        "candidate": {
            "schema": (cand_doc or {}).get("schema"),
            "raydo_version": (cand_doc or {}).get("raydo_version"),
            "commit": (cand_doc or {}).get("commit"),
            "tier": (cand_doc or {}).get("tier"),
        },
    }


def format_table(result):
    lines = []
    lines.append("| metric | baseline | candidate | delta | delta % | verdict | reason |")
    lines.append("|---|---:|---:|---:|---:|---|---|")
    for key in sorted(result["metrics"]):
        row = result["metrics"][key]
        base_val = (row.get("baseline") or {}).get("value")
        cand_val = (row.get("candidate") or {}).get("value")
        delta = row.get("delta")
        pct = row.get("delta_pct")
        fmt = lambda v: "-" if v is None else ("%.4g" % v if isinstance(v, float) else str(v))
        reason = "; ".join(row.get("reasons") or row.get("warnings") or [])
        verdict_text = row["verdict"]
        if row.get("missing_baseline") and base_val is None:
            verdict_text = "no baseline"
        lines.append("| %s | %s | %s | %s | %s | %s | %s |" % (
            key, fmt(base_val), fmt(cand_val),
            "-" if delta is None else "%+.4g" % delta,
            "-" if pct is None else "%+.2f%%" % pct,
            verdict_text, reason))
    lines.append("")
    lines.append("overall: %s (exit %d)" % (result["overall_verdict"], result["exit_code"]))
    return "\n".join(lines)


def main(argv=None):
    parser = argparse.ArgumentParser(description="Compare Raydo metrics reports")
    parser.add_argument("--baseline", "--base", dest="baseline", required=True)
    parser.add_argument("--candidate", "--cand", dest="candidate", required=True)
    parser.add_argument("--out", help="write the comparison JSON here")
    parser.add_argument("--json", action="store_true", help="print comparison JSON to stdout")
    parser.add_argument("--quiet", action="store_true")
    args = parser.parse_args(argv)
    try:
        base_doc = json.loads(Path(args.baseline).read_text())
        cand_doc = json.loads(Path(args.candidate).read_text())
    except (OSError, ValueError) as exc:
        print("metrics_compare: %s" % exc, file=sys.stderr)
        return 2
    result = compare_reports(base_doc, cand_doc)
    if args.out:
        Path(args.out).parent.mkdir(parents=True, exist_ok=True)
        Path(args.out).write_text(json.dumps(result, indent=2, sort_keys=True) + "\n")
    if args.json:
        print(json.dumps(result, indent=2, sort_keys=True))
    elif not args.quiet:
        print(format_table(result))
    return result["exit_code"]


if __name__ == "__main__":
    raise SystemExit(main())
