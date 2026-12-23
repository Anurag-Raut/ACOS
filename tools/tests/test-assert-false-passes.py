#!/usr/bin/env python3
"""Fail-closed tests for skipped assertion passes in the benchmark drivers.

Run: python3 tools/tests/test-assert-false-passes.py

Pure: no phone, no guest, no daemon socket.
"""
import importlib.util
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, os.path.join(REPO, "tools", "bench"))
sys.path.insert(0, os.path.join(REPO, "tools", "art-runtime"))
sys.path.insert(0, os.path.join(REPO, "tools", "phone"))

import agent_loop  # noqa: E402
import replay_scenario as rs  # noqa: E402

PASSES = FAILURES = 0


def check(name, cond, detail=""):
    global PASSES, FAILURES
    if cond:
        PASSES += 1
        print("PASS %s" % name)
    else:
        FAILURES += 1
        print("FAIL %s%s" % (name, (" -- " + detail) if detail else ""))


def tree_with(text):
    return {"tree": {"nodes": [
        {"id": 1, "resource_id": "dev.acos.fixtures.counter:id/count",
         "text": text, "children": []},
    ]}}


def evaluate(cfg, value):
    return agent_loop.Runner.evaluate_assert(None, cfg, {"ok": True, "tree_bytes": 1}, value)


def test_agent_loop_modes():
    base = {"assert_id": "count", "assert_text": "1"}
    check("agent_loop exact passes a match",
          evaluate(dict(base, assert_mode="exact"), tree_with("1")) == "pass")
    check("agent_loop contains passes a match",
          evaluate(dict(base, assert_mode="contains"), tree_with("1")) == "pass")
    check("agent_loop regex passes a match",
          evaluate(dict(base, assert_mode="regex"), tree_with("1")) == "pass")
    check("agent_loop unknown mode fails instead of matching by contains",
          evaluate(dict(base, assert_mode="fuzzy"), tree_with("1")) == "fail")
    check("agent_loop missing node fails",
          evaluate(dict(base, assert_mode="exact"), {"tree": {"nodes": []}}) == "fail")
    check("agent_loop empty expected text fails",
          evaluate({"assert_id": "count", "assert_text": "", "assert_mode": "contains"},
                   tree_with("1")) == "fail")


def test_replay_matchers():
    check("replay exact does not match null text",
          rs.value_matches("exact", "", None) is False)
    check("replay contains does not match null text",
          rs.value_matches("contains", "", None) is False)
    check("replay regex does not match null text",
          rs.value_matches("regex", ".*", None) is False)
    check("replay unknown mode does not match",
          rs.value_matches("fuzzy", "1", "1") is False)
    check("replay exact matches real text",
          rs.value_matches("exact", "1", "1") is True)
    check("replay empty log patterns do not pass",
          rs.log_patterns_match([], ["any line"]) == (False, []))
    check("replay missing log pattern fails",
          rs.log_patterns_match(["missing"], ["any line"]) == (False, []))
    check("replay matching log pattern passes",
          rs.log_patterns_match(["any"], ["any line"]) == (True, ["any"]))


test_agent_loop_modes()
test_replay_matchers()

print()
print("test-assert-false-passes: %d passed, %d failed" % (PASSES, FAILURES))
sys.exit(0 if FAILURES == 0 else 1)
