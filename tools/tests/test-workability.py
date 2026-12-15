#!/usr/bin/env python3
import datetime
import importlib.util
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location(
    "workability", ROOT / "tools" / "verify" / "workability.py"
)
workability = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(workability)


def make_item(
    item_id,
    status,
    expected="pass",
    expect_error=None,
    false_pass=False,
    expectation_error=None,
):
    return {
        "id": item_id,
        "kind": "scenario",
        "expected": expected,
        "expect_error": expect_error,
        "status": status,
        "outcome": "pass" if status == "PASS" else "fail",
        "error_code": None,
        "false_pass": false_pass,
        "expectation_error": expectation_error,
        "wall_ms": 1,
    }


def make_report(
    items,
    partial=False,
    false_pass=None,
    expectation_mismatch=None,
    expired_quarantine=0,
):
    false_pass_count = (
        sum(1 for item in items if item.get("false_pass"))
        if false_pass is None
        else false_pass
    )
    expectation_count = (
        sum(1 for item in items if item.get("expectation_error"))
        if expectation_mismatch is None
        else expectation_mismatch
    )
    return {
        "schema": "acos.workability.v1",
        "provenance": {
            "utc": "2026-12-15T00:00:00+00:00",
            "git_head": "0" * 40,
            "git_dirty": False,
            "profile": "debug",
            "tier": 1,
            "strict": False,
            "partial": partial,
            "host": {"loadavg1": 0.1, "mem_available_mib": 1000},
        },
        "summary": {
            "total": len(items),
            "passed": sum(1 for item in items if item["status"] == "PASS"),
            "failed": sum(1 for item in items if item["status"] == "FAIL"),
            "skipped": sum(1 for item in items if item["status"] == "SKIP"),
            "unsupported": sum(1 for item in items if item["status"] == "UNSUPPORTED"),
            "quarantined": sum(
                1 for item in items if item["status"] == "QUARANTINED"
            ),
            "false_pass": false_pass_count,
            "expectation_mismatch": expectation_count,
            "expired_quarantine": expired_quarantine,
            "partial": partial,
            "strict": False,
            "gates": {},
            "ok": True,
        },
        "items": items,
    }


class WorkabilityDiffTests(unittest.TestCase):
    def test_identical_reports_ok(self):
        base = make_report(
            [
                make_item("scenario:counter", "PASS"),
                make_item(
                    "scenario:negative/counter-wrong",
                    "FAIL(pinned)",
                    expected="fail",
                    expect_error="ASSERTION_FAILED",
                ),
            ]
        )
        cand = json.loads(json.dumps(base))
        diff = workability.diff_reports(base, cand)
        self.assertTrue(diff["ok"], diff["hard_failures"])

    def test_pass_to_skip_rejected(self):
        base = make_report([make_item("scenario:counter", "PASS")])
        cand = make_report([make_item("scenario:counter", "SKIP")])
        diff = workability.diff_reports(base, cand)
        self.assertFalse(diff["ok"])
        self.assertTrue(
            any("PASS -> SKIP" in failure for failure in diff["hard_failures"]),
            diff["hard_failures"],
        )

    def test_pass_to_fail_unsupported_quarantined_rejected(self):
        for status in ("FAIL", "UNSUPPORTED", "QUARANTINED"):
            base = make_report([make_item("scenario:counter", "PASS")])
            cand = make_report(
                [make_item("scenario:counter", status, expectation_error="x" if status == "FAIL" else None)]
            )
            diff = workability.diff_reports(base, cand)
            self.assertFalse(diff["ok"])
            self.assertTrue(
                any(f"PASS -> {status}" in failure for failure in diff["hard_failures"]),
                (status, diff["hard_failures"]),
            )

    def test_fail_pinned_to_pass_rejected(self):
        base = make_report(
            [
                make_item(
                    "scenario:negative/x",
                    "FAIL(pinned)",
                    expected="fail",
                    expect_error="ASSERTION_FAILED",
                )
            ]
        )
        cand = make_report(
            [
                make_item(
                    "scenario:negative/x",
                    "PASS",
                    expected="fail",
                    expect_error="ASSERTION_FAILED",
                )
            ]
        )
        diff = workability.diff_reports(base, cand)
        self.assertFalse(diff["ok"])
        self.assertTrue(
            any("FAIL(pinned) -> PASS" in failure for failure in diff["hard_failures"]),
            diff["hard_failures"],
        )

    def test_false_pass_rejected(self):
        base = make_report([make_item("scenario:negative/x", "FAIL(pinned)", expected="fail", expect_error="ASSERTION_FAILED")])
        cand = make_report(
            [
                make_item(
                    "scenario:negative/x",
                    "FAIL(pinned)",
                    expected="fail",
                    expect_error="ASSERTION_FAILED",
                    false_pass=True,
                )
            ]
        )
        diff = workability.diff_reports(base, cand)
        self.assertFalse(diff["ok"])
        self.assertTrue(
            any("false_pass" in failure for failure in diff["hard_failures"]),
            diff["hard_failures"],
        )
        cand_summary = make_report(
            [make_item("scenario:x", "PASS")], false_pass=1
        )
        diff2 = workability.diff_reports(
            make_report([make_item("scenario:x", "PASS")]), cand_summary
        )
        self.assertFalse(diff2["ok"])
        self.assertTrue(
            any("false_pass" in failure for failure in diff2["hard_failures"]),
            diff2["hard_failures"],
        )

    def test_expectation_error_code_mismatch_rejected(self):
        base = make_report(
            [
                make_item(
                    "scenario:negative/x",
                    "FAIL(pinned)",
                    expected="fail",
                    expect_error="ASSERTION_FAILED",
                )
            ]
        )
        cand = make_report(
            [
                make_item(
                    "scenario:negative/x",
                    "FAIL",
                    expected="fail",
                    expect_error="ASSERTION_FAILED",
                    expectation_error="expected error code ASSERTION_FAILED, got INPUT_NOT_HANDLED",
                )
            ]
        )
        diff = workability.diff_reports(base, cand)
        self.assertFalse(diff["ok"])
        self.assertTrue(
            any("expectation" in failure for failure in diff["hard_failures"]),
            diff["hard_failures"],
        )
        cand2 = make_report(
            [
                make_item(
                    "scenario:negative/x",
                    "FAIL(pinned)",
                    expected="fail",
                    expect_error="INPUT_NOT_HANDLED",
                )
            ]
        )
        diff2 = workability.diff_reports(base, cand2)
        self.assertFalse(diff2["ok"])
        self.assertTrue(
            any("expectation error-code mismatch" in failure for failure in diff2["hard_failures"]),
            diff2["hard_failures"],
        )

    def test_partial_strict_rejected(self):
        base = make_report([make_item("scenario:counter", "PASS")])
        cand = make_report([make_item("scenario:counter", "PASS")], partial=True)
        self.assertFalse(workability.diff_reports(base, cand, strict=True)["ok"])
        self.assertTrue(workability.diff_reports(base, cand, strict=False)["ok"])

    def test_missing_item_rejected(self):
        base = make_report(
            [
                make_item("scenario:counter", "PASS"),
                make_item("scenario:text", "PASS"),
            ]
        )
        cand = make_report([make_item("scenario:counter", "PASS")])
        diff = workability.diff_reports(base, cand)
        self.assertFalse(diff["ok"])
        self.assertEqual(diff["missing"], ["scenario:text"])
        self.assertTrue(
            any("missing item" in failure for failure in diff["hard_failures"]),
            diff["hard_failures"],
        )

    def test_quarantine_expiry_and_active_suppression(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "quarantine.yaml"
            path.write_text(
                "version: 1\n"
                "schema: acos.workability-quarantine.v1\n"
                "entries:\n"
                "  - id: scenario:old\n"
                "    reason: old waiver\n"
                "    owner: test\n"
                "    expires: 2026-01-01\n"
                "  - id: scenario:new\n"
                "    reason: active waiver\n"
                "    owner: test\n"
                "    expires: 2027-01-01\n"
            )
            today = datetime.date(2026, 12, 15)
            qinfo = workability.load_quarantine(path, today=today)
            self.assertEqual(qinfo["expired"], ["scenario:old"])
            self.assertEqual(qinfo["active"], ["scenario:new"])
            self.assertEqual(qinfo["errors"], [])
            items = [
                make_item("scenario:old", "FAIL"),
                make_item("scenario:new", "FAIL"),
            ]
            workability.apply_quarantine(items, qinfo)
            self.assertEqual(items[0]["status"], "FAIL")
            self.assertEqual(items[1]["status"], "QUARANTINED")
            summary = workability.build_summary(items, False, False, qinfo)
            self.assertEqual(summary["expired_quarantine"], 1)
            self.assertFalse(summary["gates"]["expired_quarantine_zero"])
            self.assertFalse(summary["ok"])

    def test_cli_diff_only_exit_codes(self):
        with tempfile.TemporaryDirectory() as tmp:
            base_path = Path(tmp) / "base.json"
            cand_path = Path(tmp) / "cand.json"
            base = make_report([make_item("scenario:counter", "PASS")])
            cand = make_report([make_item("scenario:counter", "SKIP")])
            base_path.write_text(json.dumps(base))
            cand_path.write_text(json.dumps(cand))
            proc = subprocess.run(
                [
                    sys.executable,
                    str(ROOT / "tools" / "verify" / "workability.py"),
                    "--diff-only",
                    str(base_path),
                    str(cand_path),
                ],
                cwd=str(ROOT),
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertEqual(proc.returncode, 1, proc.stderr)
            payload = json.loads(proc.stdout)
            self.assertFalse(payload["ok"])


if __name__ == "__main__":
    unittest.main()
