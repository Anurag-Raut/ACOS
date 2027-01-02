#!/usr/bin/env python3
import json
import os
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
sys.path.insert(0, str(REPO / "tools/bench"))

import agent_efficiency as ae
import render_metrics_md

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


def valid_observations():
    return {
        "help": {
            "mcp_help_skeleton_bytes": 2000,
            "mcp_help_max_topic_bytes": 9000,
            "max_topic_name": "workflow",
            "topics": {"overview": 500, "workflow": 9000},
        },
        "counter": {
            "mcp_counter_launch_bytes": 1000,
            "mcp_counter_launch_tokens": 250,
            "mcp_counter_launch_text": "x" * 1000,
            "mcp_counter_observe_bytes": 1200,
            "mcp_counter_tree_bytes": 2400,
            "mcp_counter_tap_bytes": 1400,
        },
        "covered": {"compact_nodes": 2, "occluded_hidden": 4},
        "tree_cap": {
            "serialized_bytes": 12000,
            "page_size": 40,
            "tree_path_nodes": 200,
            "tree_path_readable": True,
            "violations": [],
        },
        "overhead": {
            "samples": [2.0, 2.5, 3.0],
            "median": 2.5,
            "cli_median_ms": 10.0,
            "mcp_median_ms": 12.5,
            "iterations": 3,
        },
        "refapp": None,
    }


def test_evaluate_valid():
    metrics, failures = ae.evaluate_observations(valid_observations())
    check("valid observations no failures", failures == [], str(failures))
    check("all metrics present",
          set(metrics) == {
              "mcp_counter_launch_bytes", "mcp_counter_launch_tokens",
              "mcp_counter_observe_bytes", "mcp_counter_tree_bytes",
              "mcp_counter_tap_bytes", "mcp_sequence_total_bytes",
              "mcp_sequence_total_tokens", "mcp_help_skeleton_bytes",
              "mcp_help_max_topic_bytes", "covered_occlusion_ratio",
              "tree_cap_compliance", "mcp_overhead_ms",
          }, str(sorted(metrics)))
    check("launch metric value", metrics["mcp_counter_launch_bytes"]["value"] == 1000)
    check("launch hard ok", metrics["mcp_counter_launch_bytes"]["hard_ok"] is True)
    check("launch ceiling recorded",
          metrics["mcp_counter_launch_bytes"]["hard_ceiling"] == 4096)
    check("covered ratio", abs(metrics["covered_occlusion_ratio"]["value"] - 4.0 / 6.0) < 1e-9,
          str(metrics["covered_occlusion_ratio"]))
    check("tree cap compliance", metrics["tree_cap_compliance"]["value"] == 1.0)
    check("overhead median", metrics["mcp_overhead_ms"]["value"] == 2.5)
    check("overhead samples kept", metrics["mcp_overhead_ms"]["samples"] == [2.0, 2.5, 3.0])


def test_byte_budget_failures():
    for key, value, ceiling in (
        ("mcp_counter_launch_bytes", 4096, 4096),
        ("mcp_counter_observe_bytes", 5000, 4096),
        ("mcp_counter_tree_bytes", 8192, 8192),
        ("mcp_counter_tap_bytes", 7000, 6144),
    ):
        obs = valid_observations()
        obs["counter"][key] = value
        metrics, failures = ae.evaluate_observations(obs)
        check("%s ceiling failure" % key,
              any(key in f for f in failures) and metrics[key]["hard_ok"] is False,
              str(failures))
    obs = valid_observations()
    obs["counter"]["mcp_counter_launch_text"] = "x" * 4096
    obs["counter"]["mcp_counter_launch_tokens"] = None
    obs["counter"]["mcp_counter_launch_bytes"] = 1000
    metrics, failures = ae.evaluate_observations(obs)
    check("tokens derived from text",
          metrics["mcp_counter_launch_tokens"]["value"] == 1024
          and any("mcp_counter_launch_tokens" in f for f in failures),
          str(metrics["mcp_counter_launch_tokens"]) + " " + str(failures))


def test_help_budgets():
    obs = valid_observations()
    obs["help"]["mcp_help_skeleton_bytes"] = 3072
    metrics, failures = ae.evaluate_observations(obs)
    check("help skeleton ceiling strict <",
          metrics["mcp_help_skeleton_bytes"]["hard_ok"] is False
          and any("mcp_help_skeleton_bytes" in f for f in failures), str(failures))
    obs = valid_observations()
    obs["help"]["mcp_help_max_topic_bytes"] = 12800
    metrics, failures = ae.evaluate_observations(obs)
    check("help topic ceiling allows equal",
          metrics["mcp_help_max_topic_bytes"]["hard_ok"] is True and failures == [],
          str(failures))
    obs["help"]["mcp_help_max_topic_bytes"] = 12801
    metrics, failures = ae.evaluate_observations(obs)
    check("help topic ceiling rejects above",
          metrics["mcp_help_max_topic_bytes"]["hard_ok"] is False, str(failures))


def test_covered_metrics():
    ok = ae.covered_metrics(2, 4)
    check("covered ratio math", abs(ok["value"] - 4.0 / 6.0) < 1e-9, str(ok))
    check("covered hard ok boundary", ok["hard_ok"] is True, str(ok))
    bad_count = ae.covered_metrics(3, 4)
    check("covered compact nodes must be 2",
          bad_count["hard_ok"] is False and bad_count["reasons"], str(bad_count))
    bad_hidden = ae.covered_metrics(2, 3)
    check("covered occluded must be at least 4",
          bad_hidden["hard_ok"] is False, str(bad_hidden))
    zero = ae.covered_metrics(0, 0)
    check("covered zero denominator", zero["value"] is None, str(zero))
    obs = valid_observations()
    obs["covered"] = {"compact_nodes": 3, "occluded_hidden": 4}
    metrics, failures = ae.evaluate_observations(obs)
    check("covered regression flagged",
          metrics["covered_occlusion_ratio"]["hard_ok"] is False
          and any("covered_occlusion_ratio" in f for f in failures), str(failures))


def test_tree_cap_metrics():
    ok = ae.tree_cap_metrics(20480, 40, 101, True)
    check("tree cap boundaries allowed",
          ok["hard_ok"] is True and ok["value"] == 1.0, str(ok))
    big = ae.tree_cap_metrics(20481, 40, 101, True)
    check("tree cap reply too big", big["hard_ok"] is False, str(big))
    page = ae.tree_cap_metrics(1000, 41, 101, True)
    check("tree cap page too big", page["hard_ok"] is False, str(page))
    nodes = ae.tree_cap_metrics(1000, 40, 100, True)
    check("tree cap needs >100 nodes", nodes["hard_ok"] is False, str(nodes))
    unreadable = ae.tree_cap_metrics(1000, 40, 200, False)
    check("tree cap unreadable path", unreadable["hard_ok"] is False, str(unreadable))
    custom = ae.tree_cap_metrics(1000, 40, 200, True, violations=["bad"])
    check("tree cap violations preserved", custom["hard_ok"] is False, str(custom))
    obs = valid_observations()
    obs["tree_cap"]["page_size"] = 99
    metrics, failures = ae.evaluate_observations(obs)
    check("tree cap regression flagged",
          metrics["tree_cap_compliance"]["value"] == 0.0
          and any("tree_cap_compliance" in f for f in failures), str(failures))


def test_overhead_and_refapp():
    obs = valid_observations()
    obs["overhead"] = None
    metrics, failures = ae.evaluate_observations(obs)
    check("missing overhead fails", any("mcp_overhead_ms" in f for f in failures), str(failures))
    obs = valid_observations()
    obs["overhead"]["median"] = None
    obs["overhead"]["samples"] = [1.0, 2.0, 4.0]
    metrics, failures = ae.evaluate_observations(obs)
    check("overhead median recovered from samples",
          metrics["mcp_overhead_ms"]["value"] == 2.0, str(metrics["mcp_overhead_ms"]))
    obs = valid_observations()
    obs["refapp"] = {"inspect_bytes": 3000, "apk": "x"}
    metrics, failures = ae.evaluate_observations(obs)
    check("optional refapp within ceiling",
          metrics["mcp_refapp_inspect_bytes"]["hard_ok"] is True and failures == [],
          str(failures))
    obs["refapp"] = {"inspect_bytes": 5000, "apk": "x"}
    metrics, failures = ae.evaluate_observations(obs)
    check("optional refapp ceiling violation",
          metrics["mcp_refapp_inspect_bytes"]["hard_ok"] is False, str(failures))


def test_envelope_parsing():
    direct = {"content": [{"type": "text", "text": json.dumps({"ok": True, "result": {}})}]}
    wrapped = {"result": {"content": [{"type": "text", "text": json.dumps({"status": "pass", "result": {}})}]}}
    check("text_of direct content", json.loads(ae.text_of(direct))["ok"] is True)
    check("text_of wrapped result", json.loads(ae.text_of(wrapped))["status"] == "pass")
    check("text_bytes utf8", ae.text_bytes({"content": [{"type": "text", "text": "é"}]}) == 2)
    check("require_pass ok", ae.require_pass(direct, "x")["ok"] is True)
    check("require_pass status pass", ae.require_pass(wrapped, "x")["status"] == "pass")
    failed = {"content": [{"type": "text", "text": json.dumps({"ok": False, "status": "fail",
                                                             "error": {"code": "E", "message": "bad"}})}]}
    try:
        ae.require_pass(failed, "x")
        check("require_pass rejects failure", False)
    except ae.EfficiencyError as exc:
        check("require_pass rejects failure", "E" in str(exc), str(exc))
    try:
        ae.text_of({"content": []})
        check("text_of rejects empty", False)
    except ae.EfficiencyError:
        check("text_of rejects empty", True)
    try:
        ae.parse_envelope({"content": [{"type": "text", "text": "not json"}]})
        check("parse_envelope rejects bad json", False)
    except ae.EfficiencyError:
        check("parse_envelope rejects bad json", True)
    check("guide_text extracts guide",
          ae.guide_text({"result": {"guide": "hello"}}) == "hello")
    check("guide_bytes utf8", ae.guide_bytes({"result": {"guide": "é"}}) == 2)


def test_tree_helpers():
    tree = {"nodes": [{"class": "A", "text": "x", "children": [{"text": "y"}]},
                      {"class": "B"}]}
    check("count_tree_nodes nested", ae.count_tree_nodes(tree["nodes"]) == 3,
          str(ae.count_tree_nodes(tree["nodes"])))
    found = ae.find_key({"a": [{"b": {"occluded_hidden": 4}}]}, "occluded_hidden")
    check("find_key nested", found == 4, str(found))
    check("find_key missing", ae.find_key({"a": 1}, "nope") is None)
    check("max reply bytes", ae.MAX_REPLY_BYTES == 20 * 1024)
    check("default page size", ae.DEFAULT_PAGE_SIZE == 40)


def test_mcp_env():
    env = ae.mcp_env("/bin/raydo", "/tmp/artifacts", extra_roots=["/extra"])
    check("mcp env sets bin", env["RAYDO_BIN"] == "/bin/raydo")
    check("mcp env roots", "/tmp/artifacts" in env["RAYDO_ALLOWED_ROOTS"]
          and "/extra" in env["RAYDO_ALLOWED_ROOTS"], env["RAYDO_ALLOWED_ROOTS"])
    check("mcp env artifacts", env["RAYDO_ARTIFACTS_DIR"] == "/tmp/artifacts")
    for key in ("RAYDO_RUNTIME_DIR", "RAYDO_SESSION_SOCKET", "RAYDO_SESSION_DAEMON"):
        check("mcp env drops %s" % key, key not in env)


def test_main_missing_prereqs():
    rc = ae.main(["--mcp-bin", "/nonexistent/raydo-mcp",
                  "--raydo", "/nonexistent/raydo",
                  "--counter-apk", "/nonexistent/counter.apk",
                  "--covered-apk", "/nonexistent/covered.apk",
                  "--tree-cap-apk", "/nonexistent/tree.apk"])
    check("main missing prerequisites returns 2", rc == 2, str(rc))


def test_overhead_method_and_skip():
    summary = ae.overhead_summary([10.0, 11.0, 12.0], [13.0, 15.0, 20.0])
    check("overhead is difference of medians",
          summary["cli_median_ms"] == 11.0
          and summary["mcp_median_ms"] == 15.0
          and summary["median"] == 4.0, str(summary))
    check("overhead differs from paired median",
          summary["median"] != 3.0, str(summary))
    obs = valid_observations()
    obs["overhead"] = None
    obs["skip_overhead"] = True
    metrics, failures = ae.evaluate_observations(obs)
    check("skip-overhead omits metric and failure",
          "mcp_overhead_ms" not in metrics and failures == [],
          str(sorted(metrics)) + " " + str(failures))


def test_readme_history_and_link_preservation():
    readme = (
        "# Metrics\n\n"
        "Per-release snapshots: [`v0.1.0`](v0.1.0.md) ·\n"
        "[`v0.9.9`](v0.9.9.md)\n\n"
        "## Release-over-release trend\n\n"
        "| Metric | `[v0.1.0](v0.1.0.md)` | [`v0.9.9`](v0.9.9.md) |\n"
        "|---|---:|---:|\n"
        "| Cold start `m3` (ms) | 1148.25 | 4132.80 |\n"
        "| Release gate | RELGATE6 PASS | METRICS-REFRESH A/B PASS |\n"
        "| Emulator gate | 12/12 better | 12/11 better |\n"
    )
    report = {"schema": "raydo-metrics-report/1", "tier": "pr",
              "overall_verdict": "PASS", "metrics": {}}
    updated = render_metrics_md.update_readme_text(readme, "0.9.9", report)
    check("readme snapshot link not duplicated",
          updated.count("v0.9.9.md") == 2, updated)
    cold_row = [l for l in updated.splitlines() if l.startswith("| Cold start")][0]
    check("readme preserves non-placeholder cell",
          "4132.80" in cold_row and "not measured" not in cold_row, cold_row)
    gate_row = [l for l in updated.splitlines() if l.startswith("| Release gate")][0]
    check("readme preserves release gate on non-release tier",
          "METRICS-REFRESH A/B PASS" in gate_row, gate_row)
    emu_row = [l for l in updated.splitlines() if l.startswith("| Emulator gate")][0]
    check("readme preserves emulator gate on non-release tier",
          "12/11 better" in emu_row, emu_row)
    fresh = (
        "Per-release snapshots: [`v0.1.0`](v0.1.0.md) ·\n"
        "\n## Release-over-release trend\n\n"
        "| Metric | [v0.1.0](v0.1.0.md) |\n|---|---:|\n"
        "| Cold start `m3` (ms) | 1148.25 |\n"
    )
    added = render_metrics_md.update_readme_text(fresh, "1.0.0", report)
    again = render_metrics_md.update_readme_text(added, "1.0.0", report)
    check("readme adds one backticked snapshot link",
          added.count("v1.0.0.md") == 2
          and "[`v1.0.0`](v1.0.0.md)" in added, added)
    check("readme second update no duplicate",
          again.count("v1.0.0.md") == 2, again)


def main():
    for name, fn in sorted(globals().items()):
        if name.startswith("test_") and callable(fn):
            fn()
    print("\n%d passed, %d failed" % (PASSES, FAILURES))
    return 1 if FAILURES else 0


if __name__ == "__main__":
    raise SystemExit(main())
