#!/usr/bin/env python3
import argparse
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent

CATEGORY_TITLES = [
    ("latency", "Startup and interaction latency"),
    ("memory", "Memory footprint"),
    ("cpu", "Idle CPU and wakeups"),
    ("throughput", "Density and throughput"),
    ("agent_efficiency", "Agent efficiency"),
    ("binary", "Binary size"),
    ("count", "Correctness counts"),
    ("wakeups", "Wakeups"),
    ("correctness", "Correctness"),
    ("generic", "Other metrics"),
]


def fmt(value, digits=2):
    if value is None:
        return "-"
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, int):
        return str(value)
    if isinstance(value, float):
        if abs(value) >= 1000:
            return "%.1f" % value
        return ("%." + str(digits) + "f") % value
    return str(value)


def fmt_bytes(value):
    if value is None:
        return "-"
    value = float(value)
    if value >= 1024.0 * 1024.0:
        return "%.2f MiB (%d B)" % (value / (1024.0 * 1024.0), int(value))
    if value >= 1024.0:
        return "%.1f KiB (%d B)" % (value / 1024.0, int(value))
    return "%d B" % int(value)


def comparison_rows(report):
    comp = report.get("comparison")
    if isinstance(comp, dict) and isinstance(comp.get("metrics"), dict) and "overall_verdict" in comp:
        return comp["metrics"], comp
    if isinstance(comp, dict):
        return comp, report.get("comparison_summary") or {}
    return {}, report.get("comparison_summary") or {}


def metric_offset(report):
    comp, _summary = comparison_rows(report)
    return comp or {}


def render_metric_table(report, keys):
    lines = []
    metrics = report.get("metrics") or {}
    comp = metric_offset(report)
    lines.append("| Metric | Label | p50 | p95 | n | spread % | unit | state | delta | verdict |")
    lines.append("|---|---|---:|---:|---:|---:|---|---|---:|---|")
    for key in keys:
        block = metrics.get(key) or {}
        row = comp.get(key) or {}
        p50 = block.get("p50", block.get("value"))
        if block.get("category") == "binary" and p50 is not None:
            p50_text = fmt_bytes(p50)
        else:
            p50_text = fmt(p50)
        delta = row.get("delta")
        if delta is None:
            delta_text = "-"
        else:
            delta_text = "%+.3g" % float(delta)
        label = (block.get("label") or block.get("metric") or key).replace("|", "/")
        state = block.get("state") or block.get("metric_type") or "-"
        verdict_text = (row.get("verdict") or "-")
        if row.get("missing_baseline") and (row.get("baseline") or {}).get("value") is None:
            verdict_text = "no baseline"
        lines.append("| `%s` | %s | %s | %s | %s | %s | %s | %s | %s | %s |" % (
            key, label, p50_text, fmt(block.get("p95")), fmt(block.get("n")),
            fmt(block.get("spread_pct"), 1), block.get("unit") or "-",
            state, delta_text, verdict_text))
    lines.append("")
    return lines


def render_markdown(report, version):
    metrics = report.get("metrics") or {}
    comp_rows, comp_summary = comparison_rows(report)
    overall = report.get("overall_verdict") or comp_summary.get("overall_verdict") or "INCONCLUSIVE"
    lines = []
    lines.append("# Raydo v%s — metrics snapshot" % version)
    lines.append("")
    lines.append("- **Release:** `v%s` (workspace version `%s`, commit `%s`, branch `%s`, tier `%s`)."
                 % (version, report.get("raydo_version") or "-", report.get("commit") or "-",
                    report.get("branch") or "-", report.get("tier") or "-"))
    lines.append("- **Generated:** %s by `tools/bench/render_metrics_md.py` from "
                 "`raydo-metrics-report/1` JSON; raw artifacts `%s` (local only, not tracked)."
                 % (report.get("utc") or "-", report.get("artifacts") or "-"))
    host_gate = report.get("host_gate") or {}
    isolation = host_gate.get("isolation") or report.get("isolation") or {}
    if isinstance(isolation, dict) and isolation.get("mode"):
        some = ((isolation.get("cpu_pressure") or {}).get("some") or {})
        lines.append(
            "- **Isolation:** **container-isolated** (mode `%s`, cgroup `%s`, "
            "CPU affinity `%s` of cpuset `%s`, memory limit %s GiB, CPU pressure "
            "some avg10 %s%%)."
            % (isolation.get("mode"), isolation.get("cgroup_root") or "-",
               isolation.get("cpu_affinity") or "-",
               isolation.get("cpuset_cpus_effective") or "-",
               fmt(isolation.get("memory_limit_gib")),
               fmt(some.get("avg10"), 2)))
        lines.append(
            "- **Host gate:** ok=%s, cgroup memory headroom=%s GiB, "
            "CPU pressure some avg10=%s%%, affinity=`%s`, limits=%s."
            % (fmt(host_gate.get("ok")),
               fmt(host_gate.get("memory_headroom_gib",
                                 isolation.get("memory_headroom_gib"))),
               fmt(host_gate.get("cpu_pressure_some_avg10", some.get("avg10")), 2),
               host_gate.get("cpu_affinity") or isolation.get("cpu_affinity") or "-",
               host_gate.get("limits") or "-"))
    else:
        lines.append("- **Host gate:** ok=%s, loadavg1=%s, MemAvailable=%s GiB, limits=%s."
                     % (fmt(host_gate.get("ok")), fmt(host_gate.get("loadavg1")),
                        fmt(host_gate.get("mem_available_gib")), host_gate.get("limits") or "-"))
    workload = report.get("workload_sha256")
    lines.append("- **Workload SHA-256:** `%s`." % (workload or "-"))
    lines.append("- **Verdict:** **%s**%s." % (
        overall,
        (", comparison exit %s" % comp_summary.get("exit_code"))
        if comp_summary.get("exit_code") is not None else ""))
    if comp_summary:
        counts = comp_summary.get("counts") or {}
        lines.append("  - counts: %s; regressions: %d; warnings: %d; inconclusive: %d."
                     % (", ".join("%s=%s" % (k, counts[k]) for k in sorted(counts)) or "-",
                        len(comp_summary.get("regressions") or []),
                        len(comp_summary.get("warnings") or []),
                        len(comp_summary.get("inconclusive") or [])))
        for reason in (comp_summary.get("regressions") or [])[:10]:
            lines.append("  - REGRESSION: %s" % reason)
        for reason in (comp_summary.get("inconclusive") or [])[:10]:
            lines.append("  - INCONCLUSIVE: %s" % reason)
    errors = report.get("errors") or []
    if errors:
        for error in errors[:10]:
            lines.append("  - ERROR: %s" % error)
    lines.append("")
    if comp_rows:
        lines.append("## Comparison")
        lines.append("")
        baseline = comp_summary.get("baseline") or {}
        candidate = comp_summary.get("candidate") or {}
        lines.append("Baseline `%s` (%s) vs candidate `%s` (%s)."
                     % (baseline.get("commit") or "-", baseline.get("raydo_version") or "-",
                        candidate.get("commit") or "-", candidate.get("raydo_version") or "-"))
        lines.append("")
        lines.append("| Metric | Baseline | Candidate | Delta | Delta % | Verdict | Reason |")
        lines.append("|---|---:|---:|---:|---:|---|---|")
        for key in sorted(comp_rows):
            row = comp_rows[key] or {}
            base_val = (row.get("baseline") or {}).get("value")
            cand_val = (row.get("candidate") or {}).get("value")
            delta = row.get("delta")
            pct = row.get("delta_pct")
            reason = "; ".join(row.get("reasons") or row.get("warnings") or [])
            reason = reason.replace("|", "/")
            verdict_text = (row.get("verdict") or "-")
            if row.get("missing_baseline") and base_val is None:
                verdict_text = "no baseline"
            lines.append("| `%s` | %s | %s | %s | %s | %s | %s |" % (
                key, fmt(base_val), fmt(cand_val),
                "-" if delta is None else "%+.4g" % delta,
                "-" if pct is None else "%+.2f%%" % pct,
                verdict_text, reason))
        lines.append("")
    groups = {}
    for key, block in metrics.items():
        category = (block or {}).get("category") or "generic"
        groups.setdefault(category, []).append(key)
    for category, title in CATEGORY_TITLES:
        keys = sorted(groups.get(category) or [])
        if not keys:
            continue
        lines.append("## %s" % title)
        lines.append("")
        lines.extend(render_metric_table(report, keys))
    other_categories = sorted(k for k in groups if k not in [c for c, _ in CATEGORY_TITLES])
    for category in other_categories:
        lines.append("## %s" % category)
        lines.append("")
        lines.extend(render_metric_table(report, sorted(groups[category])))
    if not metrics:
        lines.append("## Metrics")
        lines.append("")
        lines.append("No metrics were measured in this run.")
        lines.append("")
    prov = report.get("provenance") or {}
    binaries = prov.get("binaries") or []
    lines.append("## Provenance")
    lines.append("")
    lines.append("| Binary | Profile | Size | SHA-256 | Verdict eligible |")
    lines.append("|---|---|---:|---|---|")
    for binary in binaries:
        sha = binary.get("sha256") or "-"
        lines.append("| `%s` | %s | %s | `%s` | %s |" % (
            Path(str(binary.get("path") or "-")).name, binary.get("profile") or "-",
            fmt_bytes(binary.get("size_bytes")) if binary.get("exists") else "-",
            sha, fmt(binary.get("verdict_eligible"))))
    binaries_map = report.get("binary_sha256s") or {}
    for name in sorted(binaries_map):
        if binaries_map[name] and not any(Path(str(b.get("path") or "")).name == name for b in binaries):
            lines.append("| `%s` | - | - | `%s` | - |" % (name, binaries_map[name]))
    lines.append("")
    lines.append("- Provenance schema: `%s`; git head `%s`; dirty files `%s`; rustc `%s`; engine `%s`."
                 % (prov.get("schema") or "-", prov.get("git_head") or "-",
                    prov.get("git_dirty_files"), prov.get("rustc") or "-",
                    prov.get("engine") or "-"))
    lines.append("- Host: %s" % json.dumps(prov.get("host") or {}, sort_keys=True))
    lines.append("- Method: %s" % (prov.get("method") or "-"))
    suite = report.get("m11") or {}
    if suite:
        lines.append("- M11: value `%s` tasks/GiB-min, gate_eligible=`%s`, reason `%s`, "
                     "rounds `%s`, round_spread_pct `%s`."
                     % (fmt(suite.get("m11_tasks_per_gib_min")),
                        fmt(suite.get("gate_eligible")),
                        suite.get("gate_eligible_reason") or "-",
                        fmt(suite.get("rounds")), fmt(suite.get("round_spread_pct"))))
    agent = report.get("agent_efficiency") or {}
    if agent:
        lines.append("- Agent efficiency: ok=`%s`, hard_ok=`%s`, failures=`%s`."
                     % (fmt(agent.get("ok")), fmt(agent.get("hard_ok")),
                        "; ".join(agent.get("failures") or []) or "none"))
    lines.append("")
    notes = report.get("notes") or []
    if notes:
        lines.append("## Notes")
        lines.append("")
        for note in notes:
            lines.append("- %s" % note)
        lines.append("")
    return "\n".join(lines)


def metric_pair(report, key):
    block = (report.get("metrics") or {}).get(key) or {}
    if block.get("p50") is not None:
        return fmt(block.get("p50"))
    if block.get("value") is not None:
        return fmt(block.get("value"))
    return "not measured"


def metric_lattice_or_p50(report, key):
    block = (report.get("metrics") or {}).get(key) or {}
    lattice = block.get("lattice") or {}
    if isinstance(lattice, dict) and lattice.get("trimmed_mean") is not None:
        return fmt(lattice.get("trimmed_mean"))
    return metric_pair(report, key)


def trend_cells(report):
    m = report.get("metrics") or {}
    def get(key, field="p50"):
        block = m.get(key) or {}
        return block.get(field)
    def pair(a, b, fmt_fn=fmt):
        return "%s / %s" % (fmt_fn(get(a)), fmt_fn(get(b)))
    def cpu_triple():
        values = [fmt(get("cpu_idle_n%d_pct" % n)) for n in (1, 5, 10)]
        return " / ".join(values) if any(v != "-" for v in values) else "not measured"
    def triple():
        values = [fmt(get("m11_tasks_per_gib_min")), fmt(get("m2_per_session_pss_n10")),
                  fmt(get("cpu_idle_n1_pct"))]
        return values
    cells = {
        "Cold start first host": metric_pair(report, "m3_cold_start_ms"),
        "Cold start cached boot": metric_pair(report, "m3_cold_start_cached_boot_ms"),
        "Warm launch": "%s / %s" % (metric_pair(report, "m4_launch_strict_ms"),
                                   metric_lattice_or_p50(report, "m4_launch_fast_ms")),
        "Install": metric_pair(report, "m9_apk_ready_ms"),
        "Tap counter": "%s / %s" % (metric_pair(report, "m8_tap_counter_strict_ms"),
                                   metric_lattice_or_p50(report, "m8_tap_counter_fast_ms")),
        "Tap form": "%s / %s" % (metric_pair(report, "m8_tap_form_strict_ms"),
                                 metric_lattice_or_p50(report, "m8_tap_form_fast_ms")),
        "UI tree": "%s / %s" % (metric_pair(report, "m7_tree_strict_ms"),
                                metric_pair(report, "m7_tree_fast_ms")),
        "Screenshot": metric_pair(report, "m5_screenshot_ms"),
        "Reset": "%s / %s" % (metric_pair(report, "m6_reset_strict_ms"),
                              metric_lattice_or_p50(report, "m6_reset_fast_ms")),
        "Idle PSS": "%s / %s" % (metric_pair(report, "m1_idle_pss_mib"),
                                 metric_pair(report, "m1_idle_mem_mib")),
        "Per-session PSS": metric_pair(report, "m2_per_session_pss_n10"),
        "Idle CPU": cpu_triple(),
        "Verified tasks": metric_pair(report, "m11_tasks_per_gib_min"),
        "Service modules": "not measured",
        "Scenario YAML": "not measured",
        "Release matrix": "not measured",
        "Emulator gate": "not measured",
        "Release gate": (report.get("overall_verdict") or "not measured"),
    }
    return cells


def cell_for_row(label, cells):
    for prefix in sorted(cells, key=len, reverse=True):
        if label.startswith(prefix):
            return cells[prefix]
    return "not measured"


def split_row(line):
    raw = line.strip()
    if raw.startswith("|"):
        raw = raw[1:]
    if raw.endswith("|"):
        raw = raw[:-1]
    return [cell.strip() for cell in raw.split("|")]


def join_row(cells):
    return "| " + " | ".join(cells) + " |"


def update_readme_text(text, version, report):
    link = "[v%s](v%s.md)" % (version, version)
    snapshot_link = "[`v%s`](v%s.md)" % (version, version)

    def norm(value):
        return value.replace("`", "").strip()

    lines = text.splitlines()
    for i, line in enumerate(lines):
        if line.startswith("Per-release snapshots:"):
            j = i
            block = []
            while j < len(lines) and lines[j].strip():
                block.append(lines[j])
                j += 1
            joined = " ".join(block)
            if norm(link) not in norm(joined):
                joined = joined.rstrip() + " · " + snapshot_link
                lines[i:j] = [joined]
            break
    start = None
    for i, line in enumerate(lines):
        if line.strip() == "## Release-over-release trend":
            start = i
            break
    if start is None:
        return "\n".join(lines) + "\n"
    header_idx = None
    for i in range(start, len(lines)):
        if lines[i].startswith("| Metric |"):
            header_idx = i
            break
    if header_idx is None:
        return "\n".join(lines) + "\n"
    header = split_row(lines[header_idx])
    col = None
    for idx, cell in enumerate(header):
        if (norm(cell) == link or norm(cell).startswith(link)
                or ("(v%s.md)" % version) in norm(cell)):
            col = idx
            break
    if col is None:
        header.append(link)
        col = len(header) - 1
        lines[header_idx] = join_row(header)
    else:
        lines[header_idx] = join_row(header)
    sep = split_row(lines[header_idx + 1])
    while len(sep) < len(header):
        sep.append("---:")
    lines[header_idx + 1] = join_row(sep)
    cells = trend_cells(report)
    i = header_idx + 2
    while i < len(lines):
        line = lines[i]
        if not line.startswith("|"):
            break
        if set(line.replace("|", "").replace("-", "").replace(":", "").strip()) == set():
            i += 1
            continue
        row = split_row(line)
        while len(row) < len(header):
            row.append("-")
        label = row[0]
        value = cell_for_row(label, cells)
        existing = row[col] if col < len(row) else None
        protected = label.startswith(("Release gate", "Release matrix", "Emulator gate"))
        if protected and report.get("tier") != "release":
            if col >= len(row):
                row.append("-")
        elif value == "not measured" and existing is not None \
                and existing.strip() not in ("", "-", "not measured"):
            pass
        elif col < len(row):
            row[col] = value
        else:
            row.append(value)
        lines[i] = join_row(row)
        i += 1
    return "\n".join(lines) + "\n"


def main(argv=None):
    parser = argparse.ArgumentParser(description="Render metrics markdown from raydo-metrics-report/1")
    parser.add_argument("--report", required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--out")
    parser.add_argument("--readme", default=str(REPO / "results/metrics/README.md"))
    parser.add_argument("--update-readme", action="store_true")
    parser.add_argument("--print-diff", action="store_true")
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args(argv)
    try:
        report = json.loads(Path(args.report).read_text())
    except (OSError, ValueError) as exc:
        print("render_metrics_md: cannot read report: %s" % exc, file=sys.stderr)
        return 2
    version = args.version[1:] if args.version.startswith("v") else args.version
    md = render_markdown(report, version)
    out = Path(args.out) if args.out else (REPO / "results/metrics" / ("v%s.md" % version))
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(md)
    if args.update_readme:
        readme = Path(args.readme)
        try:
            original = readme.read_text()
        except OSError as exc:
            print("render_metrics_md: cannot read README: %s" % exc, file=sys.stderr)
            return 2
        readme.write_text(update_readme_text(original, version, report))
    if args.json:
        print(json.dumps({"out": str(out), "version": version,
                          "overall_verdict": report.get("overall_verdict")},
                         indent=2, sort_keys=True))
    else:
        print("render_metrics_md: wrote %s" % out)
        if args.update_readme:
            print("render_metrics_md: updated %s" % args.readme)
    if args.print_diff:
        comp_rows, summary = comparison_rows(report)
        if comp_rows:
            print("| metric | baseline | candidate | delta | delta % | verdict |")
            print("|---|---:|---:|---:|---:|---|")
            for key in sorted(comp_rows):
                row = comp_rows[key] or {}
                print("| %s | %s | %s | %s | %s | %s |" % (
                    key, fmt((row.get("baseline") or {}).get("value")),
                    fmt((row.get("candidate") or {}).get("value")),
                    "-" if row.get("delta") is None else "%+.4g" % row["delta"],
                    "-" if row.get("delta_pct") is None else "%+.2f%%" % row["delta_pct"],
                    row.get("verdict") or "-"))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
