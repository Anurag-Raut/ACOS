#!/usr/bin/env python3
"""Compare frozen ACOS task runs. Exit 0 for an M11 win, 1 for a loss, 2 otherwise."""
import argparse
import json
import math
from pathlib import Path


# Compare individual outcomes first. Only complete, eligible runs can earn a speed win.
def compare(base, candidate):
    result = {"decision": "inconclusive", "changes": []}
    if not base.get("workload_sha256") or any(
        base[key] != candidate[key]
        for key in ("workload_sha256", "rounds", "n_concurrent", "suite", "schema")
    ):
        return {**result, "reason": "different or unfrozen workloads"}

    if base["schema"] != "acos-suite/2":
        raise ValueError("expected acos-suite/2")
    before, after = [{t["id"]: t for t in run["tasks"] if t["status"] != "UNSUPPORTED"}
                     for run in (base, candidate)]
    if not before or before.keys() != after.keys():
        return {**result, "reason": "task selection changed or empty"}
    for task_id, task in after.items():
        for kind in ("good", "wrong"):
            a, b = before[task_id][kind], task[kind]
            for variant in (a, b):
                if [r["round"] for r in variant["runs"]] != list(range(1, base["rounds"] + 1)):
                    return {**result, "reason": "incomplete round evidence"}
            if a["task_ok"] != b["task_ok"] or not b["task_ok"]:
                result["changes"].append({
                    "task": task_id, "variant": kind, "before": a["task_ok"],
                    "after": b["task_ok"], "unexpected_rounds": b["unexpected_rounds"],
                    "scenario": b["scenario"], "error": b["error"],
                    "evidence": [r["artifacts"] for r in b["runs"]
                                 if r["round"] in b["unexpected_rounds"]],
                })
    if any(not change["after"] for change in result["changes"]):
        return {**result, "decision": "reject", "reason": "unexpected candidate outcomes"}
    for run in (base, candidate):
        if not run["m11"]["gate_eligible"]:
            return {**result, "reason": run["m11"]["gate_eligible_reason"]}
    a, b = base["m11"], candidate["m11"]
    old, new = a["m11_tasks_per_gib_min"], b["m11_tasks_per_gib_min"]
    spread = [a["round_spread_pct"], b["round_spread_pct"]]
    if not all(math.isfinite(n) and n > 0 for n in (old, new)) or any(
        n is None or not math.isfinite(n) or n < 0 or n > 15 for n in spread
    ):
        return {**result, "reason": "invalid throughput or noisy rounds"}
    delta = 100 * (new - old) / old
    noise = max(5, *spread)
    result.update(before_m11=old, after_m11=new, delta_pct=delta, noise_pct=noise)
    if abs(delta) <= noise:
        return {**result, "reason": "within noise"}
    return {**result, "decision": "keep" if delta > 0 else "reject",
            "reason": "throughput change exceeds noise"}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    args = parser.parse_args()
    try:
        report = compare(json.loads(args.baseline.read_text()), json.loads(args.candidate.read_text()))
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.error(str(error))
    print(json.dumps(report, indent=2))
    raise SystemExit({"keep": 0, "reject": 1, "inconclusive": 2}[report["decision"]])
