#!/usr/bin/env python3
"""emu_gate.py -- the stock-emulator baseline gate (owner direction 2026-11-18).

ACOS must be better than the normal Android emulator on EVERY tracked metric.
This script pairs an ACOS benchmark document (the release gate's own
`v0.3.0-gate/timing/02-ab/v0.3.0.json`-style file, or a future gate run) with an
EMUBENCH emulator document and prints the side-by-side table plus a verdict.

Exit status: 0 when every comparable metric is better in ACOS and all required
rows plus the M11 suite are valid and eligible, 1 when at least one metric is
worse, missing/invalid, or the suite is ineligible, 2 on a usage error.  A
metric that only one side measured is reported as NOT_MEASURED -- never as a
pass.  A row listed in REFERENCE_ONLY is printed for the record and never
gated (today: the frame-change-only warm launch, whose boundary is not the one
ACOS publishes).

  emu_gate.py --acos results/release/v0.3.0-gate/timing/02-ab/v030.json \
              --emu results/bench/emubench-2026-11-18.json \
              --suite results/bench/suite-N10.json \
              [--noise 5] [--md FILE] [--json FILE]
"""
from __future__ import annotations

import argparse
import json
import math
import sys
from pathlib import Path

# (id, label, unit, direction, acos key, emulator key, comparability note)
METRICS = [
    ("cold_first_frame", "Cold boot -> first app frame", "ms", "lower",
     "m3_cold_start_ms", "cold_first_frame_ms",
     "ACOS: process start -> first correct frame. Emulator: process start -> "
     "sys.boot_completed -> first frame whose app region differs from the idle "
     "launcher (tree-confirmed count 0)."),
    ("warm_launch", "Warm launch -> readable settled UI tree", "ms", "lower",
     "m4_launch_strict_ms", "warm_launch_tree_ms",
     "The SAME observation boundary on both sides (MERGE040D(b), BENCHMARKS §13.3): "
     "`am start` -> a UI tree that can be read, reports the expected content and is "
     "identical to the previous read. ACOS: strict settle (its own content-stability "
     "rule + one tree read). Emulator: launcher-frame change, then `uiautomator dump` "
     "until two consecutive dumps agree with count 0. The old frame-change-only row "
     "(`warm_launch_ms`) is still in the baseline for the record but is NOT gated: it "
     "pays no tree read the ACOS number pays."),
    ("tap_counter", "Tap -> settled UI result (counter)", "ms", "lower",
     "m8_tap_counter_strict_ms", "tap_counter_ms",
     "ACOS strict settle vs `adb input tap` + `uiautomator dump` polling."),
    ("tap_form", "Tap -> settled UI result (form)", "ms", "lower",
     "m8_tap_form_strict_ms", "tap_form_ms",
     "Same route; the form row waits for the 'Name is required' error text."),
    ("ui_tree", "UI tree read with text", "ms", "lower",
     "m7_tree_strict_ms", "ui_tree_ms",
     "ACOS strict tree read vs one `uiautomator dump` (fresh app_process per call)."),
    ("screenshot", "Fresh PNG screenshot", "ms", "lower",
     "m5_screenshot_ms", "screenshot_ms",
     "ACOS PNG shot vs `adb exec-out screencap -p`."),
    ("install", "Install -> APK ready to launch", "ms", "lower",
     "m9_apk_ready_ms", "install_ms",
     "MERGE040D(c): ACOS's counterpart of `adb install`. ACOS: the launcher's own "
     "stage ladder, `launch-entry` -> `guest-exec` (ingest of the package facts / "
     "manifest / dex list, staging into `<data>/app`, native-lib extraction, and "
     "the DEX/classpath preparation), measured for a fresh session per rep. "
     "Emulator: `adb install -r -t` (decompress + write into /data/app + dexopt), "
     "its *first* install — the emulator's more expensive number, so the pairing "
     "is conservative for ACOS. Reinstall (warm) is in the baseline for the record."),
    ("reset", "Reset -> first correct screen", "ms", "lower",
     "m6_reset_strict_ms", "reset_ms",
     "ACOS app reset vs `am force-stop` + `pm clear` + launch to the launcher-frame change."),
    ("memory_pss", "Instance memory, PSS", "MiB", "lower",
     "m1_idle_pss_mib", "idle_pss_mib",
     "ACOS core PSS vs the qemu process PSS (the whole emulator; one instance)."),
    ("memory_anon_shmem", "Instance memory, anon+shmem", "MiB", "lower",
     "m1_idle_mem_mib", "idle_anon_shmem_mib",
     "ACOS core cgroup anon+shmem vs RssAnon+RssShmem of the qemu process."),
    ("cpu_idle", "Idle CPU", "% of one core", "lower",
     "cpu_idle_n1_pct", "cpu_idle_pct",
     "ACOS N=1 idle window vs the qemu process utime+stime over the same kind of window."),
    ("throughput", "Verified tasks / GiB-minute", "tasks/GiB-min", "higher",
     "m11_tasks_per_gib_min_n10", "n4_tasks_per_gib_min",
     "Measured ACOS suite at N=10 vs the emulator at "
     "N=4 (its maximum under the owner's limit; the per-GiB rate is flat in N, so "
     "N=1/2/4 are 2.5-2.6 - the N=2 and N=1-equivalent rows are in the baseline)."),
]

# Rows that are recorded but deliberately not gated, with the reason the gate
# prints next to them (a number is never silently dropped: it becomes a row).
REFERENCE_ONLY = {
    "warm_launch_frame": (
        "Warm launch -> launcher-frame change (frame only, not gated)", "ms",
        "m4_launch_strict_ms", "warm_launch_ms",
        "The frame-change-only row. ACOS has no frame-change-only number to pair it "
        "with (its publishable number is the strict settle), so pairing it would "
        "compare two different boundaries — the defect MERGE040D(b) removed. "
        "Reported for the record, never a pass/fail."),
}

def _finite_num(v):
    if isinstance(v, bool) or not isinstance(v, (int, float)):
        return None
    val = float(v)
    if not math.isfinite(val) or val < 0:
        return None
    return val


def load_acos(path):
    d = json.loads(Path(path).read_text())
    if not isinstance(d, dict):
        raise ValueError("acos JSON root must be an object")
    m = d.get("metrics")
    if not isinstance(m, dict):
        m = {}
    out = {}
    for k, v in m.items():
        if isinstance(v, dict):
            val = _finite_num(v.get("p50"))
            if val is not None:
                out[k] = val
    out.pop("m11_tasks_per_gib_min_n10", None)
    commit = d.get("commit")
    if commit is None and isinstance(d.get("provenance"), dict):
        commit = d["provenance"].get("git_head")
    out["_commit"] = commit if isinstance(commit, str) else None
    out["_branch"] = d.get("branch")
    out["_utc"] = d.get("utc")
    return out


def load_emu(path):
    d = json.loads(Path(path).read_text())
    if not isinstance(d, dict):
        raise ValueError("emulator JSON root must be an object")
    rows = d.get("rows")
    if not isinstance(rows, dict):
        rows = {}
    out = {}
    for k, v in rows.items():
        if isinstance(v, dict):
            val = _finite_num(v.get("p50"))
            if val is not None:
                out[k] = val
    out["_generated"] = d.get("generated_utc")
    phases = d.get("phases")
    out["_phases"] = sorted(phases.keys()) if isinstance(phases, dict) else []
    return out


# Accept throughput only from a complete run of the timed build.
def load_suite(path, bench_commit):
    d = json.loads(Path(path).read_text())
    if not isinstance(d, dict):
        return None, "suite JSON root must be an object", {}
    if d.get("schema") != "acos-suite/2":
        return None, "suite schema %r != 'acos-suite/2'" % (d.get("schema"),), {}
    m11 = d.get("m11")
    if not isinstance(m11, dict):
        return None, "suite missing m11 object", {}
    if m11.get("gate_eligible") is not True:
        return None, "suite m11.gate_eligible is not true (%r)" % (m11.get("gate_eligible"),), {}
    prov = d.get("provenance")
    if not isinstance(prov, dict):
        return None, "suite missing provenance object", {}
    suite_head = prov.get("git_head")
    if not isinstance(suite_head, str) or not suite_head.strip():
        return None, "suite missing provenance.git_head", {}
    if not isinstance(bench_commit, str) or not bench_commit.strip():
        return None, "benchmark commit is missing", {}
    if suite_head.strip() != bench_commit.strip():
        return (None,
                "suite provenance.git_head %s != benchmark commit %s"
                % (suite_head.strip(), bench_commit.strip()),
                {})
    rounds = d.get("rounds")
    if d.get("n_concurrent") != 10 or m11.get("n_concurrent") != 10:
        return None, "suite requires N=10", {}
    if type(rounds) is not int or rounds < 3 or m11.get("rounds") != rounds:
        return None, "suite requires at least three rounds", {}
    values = m11.get("round_m11")
    if (not isinstance(values, list) or len(values) != rounds
            or not all(_finite_num(x) for x in values)):
        return None, "missing or invalid per-round throughput", {}
    val = _finite_num(m11.get("m11_tasks_per_gib_min"))
    if not val or not d.get("workload_sha256"):
        return None, "missing throughput or frozen workload", {}
    return val, None, {"git_head": suite_head, "rounds": rounds, "n_concurrent": 10}


def fmt(v, unit):
    if v is None:
        return "--"
    if unit == "ms" and v >= 1000:
        return "%.0f" % v
    if unit in ("MiB",):
        return "%.1f" % v
    if unit == "tasks/GiB-min":
        return "%.2f" % v
    return "%.1f" % v


def main(argv=None):
    ap = argparse.ArgumentParser()
    ap.add_argument("--acos", required=True)
    ap.add_argument("--emu", required=True)
    ap.add_argument("--suite", required=True)
    ap.add_argument("--noise", type=float, default=5.0,
                    help="noise floor %% for the 'worse beyond noise' verdict (default 5)")
    ap.add_argument("--md", default=None)
    ap.add_argument("--json", default=None)
    a = ap.parse_args(argv)
    try:
        acos, emu = load_acos(a.acos), load_emu(a.emu)
        suite_m11, suite_err, suite_meta = load_suite(a.suite, acos.get("_commit"))
    except (OSError, json.JSONDecodeError, ValueError) as exc:
        print("emu_gate: error: %s" % exc, file=sys.stderr)
        return 2
    acos["m11_tasks_per_gib_min_n10"] = suite_m11
    lines = ["| Metric | ACOS | Emulator | Unit | Better | Delta | Verdict |",
             "|---|---:|---:|---|---|---:|---|"]
    rows, worse, worse_noise, not_measured = [], [], [], []
    for mid, label, unit, direction, akey, ekey, note in METRICS:
        av, ev = acos.get(akey), emu.get(ekey)
        rec = {"id": mid, "label": label, "unit": unit, "direction": direction,
               "acos_key": akey, "emu_key": ekey, "acos": av, "emulator": ev,
               "note": note}
        if av is None or ev is None:
            rec["verdict"] = "NOT_MEASURED"
            not_measured.append(mid)
            lines.append("| %s | %s | %s | %s | -- | -- | **NOT_MEASURED** |"
                         % (label, fmt(av, unit), fmt(ev, unit), unit))
            rows.append(rec)
            continue
        if direction == "lower":
            better = av < ev
            delta_pct = (av - ev) / ev * 100.0 if ev else 0.0
        else:
            better = av > ev
            delta_pct = (ev - av) / av * 100.0 if av else 0.0
        rec["delta_pct"] = delta_pct
        rec["better"] = "ACOS" if better else "emulator"
        rec["worse_beyond_noise"] = (not better) and abs(delta_pct) > a.noise
        verdict = "better" if better else ("WORSE" if abs(delta_pct) > a.noise else "worse")
        rec["verdict"] = verdict
        if not better:
            worse.append(mid)
            if rec["worse_beyond_noise"]:
                worse_noise.append(mid)
        lines.append("| %s | %s | %s | %s | %s | %+.1f %% | %s |"
                     % (label, fmt(av, unit), fmt(ev, unit), unit,
                        rec["better"], delta_pct, verdict.upper() if verdict == "WORSE" else verdict))
        rows.append(rec)
    for rid, (label, unit, akey, ekey, note) in REFERENCE_ONLY.items():
        av, ev = acos.get(akey), emu.get(ekey)
        rec = {"id": rid, "label": label, "unit": unit,
               "acos_key": akey, "emu_key": ekey, "acos": av, "emulator": ev,
               "note": note, "reference_only": True,
               "verdict": "REFERENCE" if (av is not None and ev is not None) else "NOT_MEASURED"}
        if rec["verdict"] == "REFERENCE":
            rec["delta_pct"] = (av - ev) / ev * 100.0 if ev else 0.0
        rows.append(rec)
        lines.append("| %s | %s | %s | %s | -- | -- | %s (not gated) |"
                     % (label, fmt(av, unit), fmt(ev, unit), unit, rec["verdict"]))
    lines.append("")
    suite_desc = ("error: " + suite_err) if suite_err else (
        "N=%d, rounds=%d, head %s"
        % (suite_meta["n_concurrent"], suite_meta["rounds"], suite_meta["git_head"][:8]))
    lines.append("ACOS side: `%s` (%s, commit %s, %s). Suite side: `%s` (%s). Emulator side: `%s` (%s, phases %s)."
                 % (a.acos, acos.get("_branch"), (acos.get("_commit") or "?")[:8],
                    acos.get("_utc"), a.suite, suite_desc, a.emu, emu.get("_generated"),
                    ", ".join(emu.get("_phases") or [])))
    md = "\n".join(lines)
    print(md)
    print()
    passed = (not worse) and (not not_measured) and (suite_err is None)
    print("gate: %d metric(s) compared, %d worse for ACOS, %d worse beyond the %.0f %% noise floor"
          % (len(METRICS) - len(not_measured), len(worse), len(worse_noise), a.noise))
    if suite_err:
        print("suite error: %s" % suite_err)
    if worse:
        print("worse: %s" % ", ".join(worse))
    if not_measured:
        print("not measured: %s" % ", ".join(not_measured))
    doc = {"schema": "emubench-gate/1", "acos": a.acos, "emulator": a.emu,
           "suite": a.suite, "noise_floor_pct": a.noise, "metrics": rows,
           "worse": worse, "worse_beyond_noise": worse_noise,
           "not_measured": not_measured, "suite_error": suite_err,
           "pass": passed}
    if a.md:
        Path(a.md).write_text(md + "\n")
        print("markdown -> %s" % a.md)
    if a.json:
        Path(a.json).write_text(json.dumps(doc, indent=1) + "\n")
        print("json -> %s" % a.json)
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
