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


_UNSET = object()


def make_item(
    item_id,
    status,
    expected="pass",
    expect_error=None,
    false_pass=False,
    expectation_error=None,
    error_code=_UNSET,
):
    if error_code is _UNSET:
        error_code = expect_error if status == "FAIL(pinned)" else None
    return {
        "id": item_id,
        "kind": "scenario",
        "expected": expected,
        "expect_error": expect_error,
        "status": status,
        "outcome": "pass" if status == "PASS" else "fail",
        "error_code": error_code,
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
    quarantine_errors=None,
):
    false_pass_count = (
        sum(1 for item in items if item.get("false_pass"))
        if false_pass is None
        else false_pass
    )
    expectation_count = (
        sum(
            1
            for item in items
            if item.get("expectation_error")
            or (
                (item.get("expect_error") or None) is not None
                and item.get("error_code") != item.get("expect_error")
            )
        )
        if expectation_mismatch is None
        else expectation_mismatch
    )
    q_errors = list(quarantine_errors or [])
    return {
        "schema": "raydo.workability.v1",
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
            "pinned_failed": sum(
                1 for item in items if item["status"] == "FAIL(pinned)"
            ),
            "failed": sum(1 for item in items if item["status"] == "FAIL"),
            "skipped": sum(1 for item in items if item["status"] == "SKIP"),
            "unsupported": sum(1 for item in items if item["status"] == "UNSUPPORTED"),
            "quarantined": sum(
                1 for item in items if item["status"] == "QUARANTINED"
            ),
            "false_pass": false_pass_count,
            "expectation_mismatch": expectation_count,
            "expired_quarantine": expired_quarantine,
            "quarantine_errors": len(q_errors),
            "partial": partial,
            "interrupted": False,
            "strict": False,
            "gates": {},
            "ok": True,
        },
        "items": items,
        "quarantine": {
            "path": "tools/verify/quarantine.yaml",
            "entries": 0,
            "active": [],
            "expired": ["scenario:old"] * expired_quarantine,
            "errors": q_errors,
        },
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
                "schema: raydo.workability-quarantine.v1\n"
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


class WorkabilityInterpretationTests(unittest.TestCase):
    def pass_doc(self):
        return {
            "ok": True,
            "status": "pass",
            "fidelity": "art-reference",
            "error": None,
            "result": {
                "verdict": {
                    "verdict": "pass",
                    "fidelity": "art-reference",
                    "engine": "art",
                }
            },
        }

    def result_for(self, doc, rc=0):
        return {
            "rc": rc,
            "stdout": json.dumps(doc),
            "stderr": "",
            "timed_out": False,
            "spawn_error": None,
        }

    def test_infra_timeout_never_passes_or_pins(self):
        for expected in ("pass", "fail"):
            for pin in (None, "TIMEOUT", "ASSERTION_FAILED"):
                status, false_pass, error = workability.classify_scenario_expected(
                    expected, pin, "timeout", "INFRA_TIMEOUT"
                )
                self.assertEqual(status, "FAIL", (expected, pin))
                self.assertFalse(false_pass)
                self.assertIsNotNone(error)
        res = {
            "rc": 124,
            "stdout": "",
            "stderr": "",
            "timed_out": True,
            "spawn_error": None,
        }
        out = workability.interpret_scenario_result(
            {"expected": "fail", "expect_error": "TIMEOUT"}, res
        )
        self.assertEqual(out["outcome"], "timeout")
        self.assertEqual(out["error_code"], "INFRA_TIMEOUT")

    def test_valid_pass_envelope_passes(self):
        out = workability.interpret_scenario_result(
            {"expected": "pass", "expect_error": None},
            self.result_for(self.pass_doc()),
        )
        self.assertEqual(out["outcome"], "pass", out)
        self.assertIsNone(out["error_code"])

    def test_capped_pass_envelope_uses_verdict_path(self):
        with tempfile.TemporaryDirectory() as tmp:
            verdict_path = Path(tmp) / "verdict.json"
            verdict_path.write_text(
                json.dumps(
                    {
                        "verdict": "pass",
                        "status": "pass",
                        "fidelity": "art-reference",
                        "engine": "art",
                        "failure": None,
                    }
                )
            )
            doc = self.pass_doc()
            doc["result"] = {
                "reply_capped": True,
                "verdict_status": "pass",
                "verdict_path": str(verdict_path),
            }
            out = workability.interpret_scenario_result(
                {"expected": "pass", "expect_error": None},
                self.result_for(doc),
            )
            self.assertEqual(out["outcome"], "pass", out)
            verdict_path.write_text(
                json.dumps(
                    {
                        "verdict": "pass",
                        "status": "pass",
                        "fidelity": "art-reference",
                        "engine": "rust-vm",
                        "failure": None,
                    }
                )
            )
            out = workability.interpret_scenario_result(
                {"expected": "pass", "expect_error": None},
                self.result_for(doc),
            )
            self.assertEqual(out["outcome"], "error", out)
            self.assertEqual(out["error_code"], "INVALID_PASS_EVIDENCE", out)

    def test_invalid_pass_envelopes_rejected(self):
        cases = []
        cases.append(("rc", self.pass_doc(), 1, None))
        cases.append(("ok", self.pass_doc(), 0, ("ok", False)))
        cases.append(("top_fidelity", self.pass_doc(), 0, ("fidelity", "host-pixel")))
        cases.append(
            ("verdict_fidelity", self.pass_doc(), 0, ("verdict_fidelity", "host-pixel"))
        )
        cases.append(
            ("verdict_engine", self.pass_doc(), 0, ("verdict_engine", "rust-vm"))
        )
        cases.append(("error", self.pass_doc(), 0, ("error", {"code": "X"})))
        cases.append(("failure", self.pass_doc(), 0, ("failure", {"error": {"code": "X"}})))
        for name, doc, rc, patch in cases:
            if patch is not None:
                key, value = patch
                if key in ("ok", "fidelity", "error"):
                    doc[key] = value
                elif key == "verdict_fidelity":
                    doc["result"]["verdict"]["fidelity"] = value
                elif key == "verdict_engine":
                    doc["result"]["verdict"]["engine"] = value
                elif key == "failure":
                    doc["result"]["verdict"]["failure"] = value
            out = workability.interpret_scenario_result(
                {"expected": "pass", "expect_error": None},
                self.result_for(doc, rc=rc),
            )
            self.assertEqual(out["outcome"], "error", (name, out))
            self.assertEqual(out["error_code"], "INVALID_PASS_EVIDENCE", (name, out))
            status, false_pass, error = workability.classify_scenario_expected(
                "pass", None, out["outcome"], out["error_code"]
            )
            self.assertEqual(status, "FAIL", name)
            self.assertFalse(false_pass)
            self.assertIsNone(error, name)

    def test_non_pass_envelope_with_zero_rc_is_invalid(self):
        doc = {
            "ok": False,
            "status": "fail",
            "fidelity": "art-reference",
            "error": {"code": "ASSERTION_FAILED", "message": "boom"},
            "result": {
                "verdict": {
                    "verdict": "fail",
                    "fidelity": "art-reference",
                    "engine": "art",
                    "failure": {
                        "error": {
                            "code": "ASSERTION_FAILED",
                            "message": "boom",
                            "details": {"reason": "assert"},
                        }
                    },
                }
            },
        }
        out = workability.interpret_scenario_result(
            {"expected": "fail", "expect_error": "ASSERTION_FAILED"},
            self.result_for(doc, rc=0),
        )
        self.assertEqual(out["outcome"], "error")
        self.assertEqual(out["error_code"], "INVALID_FAILURE_ENVELOPE")
        status, false_pass, error = workability.classify_scenario_expected(
            "fail", "ASSERTION_FAILED", out["outcome"], out["error_code"]
        )
        self.assertEqual(status, "FAIL")
        self.assertFalse(false_pass)
        self.assertIn("ASSERTION_FAILED", error)

    def test_unsupported_and_pinned_codes_and_reasons(self):
        status, _, error = workability.classify_scenario_expected(
            "unsupported", None, "unsupported", None
        )
        self.assertEqual(status, "FAIL")
        self.assertIsNotNone(error)
        status, _, error = workability.classify_scenario_expected(
            "unsupported", "UNSUPPORTED_ANDROID_API", "unsupported", "OTHER"
        )
        self.assertEqual(status, "FAIL")
        self.assertIn("UNSUPPORTED_ANDROID_API", error)
        status, _, error = workability.classify_scenario_expected(
            "unsupported", "UNSUPPORTED_ANDROID_API", "unsupported", "UNSUPPORTED_ANDROID_API"
        )
        self.assertEqual(status, "UNSUPPORTED")
        self.assertIsNone(error)
        status, _, error = workability.classify_scenario_expected(
            "fail", "ASSERTION_FAILED", "fail", None
        )
        self.assertEqual(status, "FAIL")
        self.assertIn("got None", error)
        status, _, error = workability.classify_scenario_expected(
            "fail", "ASSERTION_FAILED", "fail", "APP_CRASH"
        )
        self.assertEqual(status, "FAIL")
        self.assertIn("APP_CRASH", error)
        status, _, error = workability.classify_scenario_expected(
            "fail", "ASSERTION_FAILED", "fail", "ASSERTION_FAILED"
        )
        self.assertEqual(status, "FAIL(pinned)")
        self.assertIsNone(error)
        status, _, error = workability.classify_scenario_expected(
            "fail",
            "ASSERTION_FAILED",
            "fail",
            "ASSERTION_FAILED",
            expect_error_reason="expected_text",
            error_reason="other",
        )
        self.assertEqual(status, "FAIL")
        self.assertIn("reason", error)
        status, _, error = workability.classify_scenario_expected(
            "fail",
            "ASSERTION_FAILED",
            "fail",
            "ASSERTION_FAILED",
            expect_error_reason="expected_text",
            error_reason="expected_text",
        )
        self.assertEqual(status, "FAIL(pinned)")
        self.assertIsNone(error)
        status, _, error = workability.classify_scenario_expected(
            "unsupported",
            "UNSUPPORTED_ANDROID_API",
            "unsupported",
            "UNSUPPORTED_ANDROID_API",
            expect_error_reason="missing",
            error_reason="present",
        )
        self.assertEqual(status, "FAIL")
        self.assertIn("reason", error)


class WorkabilityHardeningTests(unittest.TestCase):
    def test_empty_duplicate_and_invalid_reports_rejected(self):
        base = make_report([make_item("scenario:counter", "PASS")])
        empty = make_report([])
        diff = workability.diff_reports(base, empty)
        self.assertFalse(diff["ok"])
        self.assertTrue(
            any("items is empty" in failure for failure in diff["hard_failures"]),
            diff["hard_failures"],
        )
        duplicate = make_report(
            [
                make_item("scenario:counter", "PASS"),
                make_item("scenario:counter", "PASS"),
            ]
        )
        diff = workability.diff_reports(base, duplicate)
        self.assertFalse(diff["ok"])
        self.assertTrue(
            any("duplicate item id" in failure for failure in diff["hard_failures"]),
            diff["hard_failures"],
        )
        bad = json.loads(json.dumps(base))
        bad["schema"] = "raydo.workability.v2"
        bad["provenance"].pop("host")
        bad["provenance"]["profile"] = "staging"
        bad["provenance"]["interrupted"] = "no"
        bad["summary"]["interrupted"] = "no"
        diff = workability.diff_reports(base, bad)
        self.assertFalse(diff["ok"])
        for needle in (
            "invalid schema",
            "provenance.host missing",
            "provenance.profile invalid",
            "provenance.interrupted must be a boolean",
            "summary.interrupted must be a boolean",
        ):
            self.assertTrue(
                any(needle in failure for failure in diff["hard_failures"]),
                (needle, diff["hard_failures"]),
            )

    def test_added_item_rejected(self):
        base = make_report([make_item("scenario:counter", "PASS")])
        cand = make_report(
            [
                make_item("scenario:counter", "PASS"),
                make_item("scenario:new", "PASS"),
            ]
        )
        diff = workability.diff_reports(base, cand)
        self.assertFalse(diff["ok"])
        self.assertEqual(diff["added"], ["scenario:new"])
        self.assertTrue(
            any("added item" in failure for failure in diff["hard_failures"]),
            diff["hard_failures"],
        )

    def test_pass_to_pinned_failure_rejected(self):
        base = make_report([make_item("scenario:x", "PASS")])
        cand = make_report(
            [
                make_item(
                    "scenario:x",
                    "FAIL(pinned)",
                    expected="fail",
                    expect_error="ASSERTION_FAILED",
                )
            ]
        )
        diff = workability.diff_reports(base, cand)
        self.assertFalse(diff["ok"])
        self.assertTrue(
            any("PASS -> FAIL(pinned)" in failure for failure in diff["hard_failures"]),
            diff["hard_failures"],
        )

    def test_pinned_to_plain_fail_rejected(self):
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
                )
            ]
        )
        diff = workability.diff_reports(base, cand)
        self.assertFalse(diff["ok"])
        self.assertTrue(
            any(
                "FAIL(pinned) -> FAIL" in failure or "failed item" in failure
                for failure in diff["hard_failures"]
            ),
            diff["hard_failures"],
        )

    def test_pinned_missing_or_wrong_error_code_rejected(self):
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
        for code in (None, "OTHER"):
            cand = make_report(
                [
                    make_item(
                        "scenario:negative/x",
                        "FAIL(pinned)",
                        expected="fail",
                        expect_error="ASSERTION_FAILED",
                        error_code=code,
                    )
                ]
            )
            diff = workability.diff_reports(base, cand)
            self.assertFalse(diff["ok"], code)
            self.assertTrue(
                any("expectation" in failure for failure in diff["hard_failures"]),
                diff["hard_failures"],
            )

    def test_summary_tamper_and_quarantine_errors_rejected(self):
        base = make_report([make_item("scenario:counter", "PASS")])
        cand = make_report([make_item("scenario:counter", "PASS")])
        cand["summary"]["passed"] = 2
        cand["summary"]["pinned_failed"] = 1
        diff = workability.diff_reports(base, cand)
        self.assertFalse(diff["ok"])
        self.assertTrue(
            any("summary passed mismatch" in failure for failure in diff["hard_failures"]),
            diff["hard_failures"],
        )
        self.assertTrue(
            any(
                "summary pinned_failed mismatch" in failure
                for failure in diff["hard_failures"]
            ),
            diff["hard_failures"],
        )
        bad_q = make_report(
            [make_item("scenario:counter", "PASS")],
            quarantine_errors=["bad quarantine entry"],
        )
        diff = workability.diff_reports(base, bad_q)
        self.assertFalse(diff["ok"])
        self.assertTrue(
            any("quarantine errors" in failure for failure in diff["hard_failures"]),
            diff["hard_failures"],
        )

    def test_strict_quarantine_parser_rejects_bad_entries(self):
        today = datetime.date(2026, 12, 15)
        header = "version: 1\nschema: raydo.workability-quarantine.v1\n"
        cases = {
            "flow": header
            + "entries: [{id: scenario:x, reason: r, owner: o, expires: 2027-01-01}]\n",
            "missing_fields": header
            + "entries:\n  - id: scenario:x\n    expires: 2027-01-01\n",
            "glob": header
            + "entries:\n  - id: scenario:*\n    reason: r\n    owner: o\n    expires: 2027-01-01\n",
            "check": header
            + "entries:\n  - id: check:layout\n    reason: r\n    owner: o\n    expires: 2027-01-01\n",
            "unknown_field": header
            + "entries:\n  - id: scenario:x\n    reason: r\n    owner: o\n    expires: 2027-01-01\n    ticket: T1\n",
        }
        with tempfile.TemporaryDirectory() as tmp:
            for name, text in cases.items():
                path = Path(tmp) / f"{name}.yaml"
                path.write_text(text)
                info = workability.load_quarantine(path, today=today)
                self.assertTrue(info["errors"], name)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "comments.yaml"
            path.write_text(
                header
                + "entries:\n"
                + "  - id: scenario:x # inline\n"
                + "    reason: known flake # trailing\n"
                + "    owner: test # owner\n"
                + "    expires: 2027-01-01 # date\n"
            )
            info = workability.load_quarantine(path, today=today)
            self.assertEqual(info["errors"], [])
            self.assertEqual(info["active"], ["scenario:x"])
            self.assertEqual(info["_parsed"][0]["reason"], "known flake")

    def test_strict_manifest_parser(self):
        valid = (
            "version: 1\n"
            "name: sample\n"
            "description: >-\n"
            "  long description\n"
            "  second line\n"
            "# comment\n"
            "scenarios:\n"
            "  - scenarios/a.yaml # first\n"
            "  - scenarios/neg/b.yaml\n"
            "pillars:\n"
            "  core:\n"
            "    - scenarios/a.yaml\n"
            "  services:\n"
            "    - scenarios/neg/b.yaml\n"
        )
        cases = {
            "flow": "version: 1\nscenarios: [scenarios/a.yaml]\n",
            "empty": "version: 1\nscenarios:\n",
            "duplicate": "version: 1\nscenarios:\n  - scenarios/a.yaml\n  - scenarios/a.yaml\n",
            "pillar_not_listed": valid.replace(
                "    - scenarios/neg/b.yaml\n", "    - scenarios/c.yaml\n"
            ),
            "unknown_key": valid + "extra: 1\n",
        }
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "valid.yaml"
            path.write_text(valid)
            scenarios, pillars = workability.parse_manifest(path)
            self.assertEqual(scenarios, ["scenarios/a.yaml", "scenarios/neg/b.yaml"])
            self.assertEqual(pillars["scenarios/a.yaml"], "core")
            self.assertEqual(pillars["scenarios/neg/b.yaml"], "services")
            json_path = Path(tmp) / "valid.json"
            json_path.write_text(
                json.dumps(
                    {
                        "version": 1,
                        "scenarios": ["scenarios/a.yaml"],
                        "pillars": {"core": ["scenarios/a.yaml"]},
                    }
                )
            )
            scenarios, pillars = workability.parse_manifest(json_path)
            self.assertEqual(scenarios, ["scenarios/a.yaml"])
            self.assertEqual(pillars["scenarios/a.yaml"], "core")
            for name, text in cases.items():
                bad = Path(tmp) / f"{name}.yaml"
                bad.write_text(text)
                with self.assertRaises(ValueError, msg=name):
                    workability.parse_manifest(bad)

    def test_run_matrix_manifest_errors_are_nonzero(self):
        with tempfile.TemporaryDirectory() as tmp:
            invalid = Path(tmp) / "invalid.json"
            invalid.write_text("{not json")
            proc = subprocess.run(
                [
                    "bash",
                    str(ROOT / "tools" / "verify" / "run-matrix.sh"),
                    "--suite-manifest",
                    str(invalid),
                    "--list",
                ],
                cwd=str(ROOT),
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertNotEqual(proc.returncode, 0, proc.stdout)
            empty = Path(tmp) / "empty.json"
            empty.write_text(json.dumps({"scenarios": []}))
            proc = subprocess.run(
                [
                    "bash",
                    str(ROOT / "tools" / "verify" / "run-matrix.sh"),
                    "--suite-manifest",
                    str(empty),
                    "--list",
                ],
                cwd=str(ROOT),
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertNotEqual(proc.returncode, 0, proc.stdout)
            self.assertNotIn("scenarios/v2-art-counter.yaml", proc.stdout)
            empty_yaml = Path(tmp) / "empty.yaml"
            empty_yaml.write_text(
                "version: 1\nscenarios:\n  # no entries\n"
            )
            proc = subprocess.run(
                [
                    "bash",
                    str(ROOT / "tools" / "verify" / "run-matrix.sh"),
                    "--suite-manifest",
                    str(empty_yaml),
                    "--list",
                ],
                cwd=str(ROOT),
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertNotEqual(proc.returncode, 0, proc.stdout)
            valid = Path(tmp) / "valid.json"
            valid.write_text(
                json.dumps({"scenarios": ["scenarios/v2-art-counter.yaml"]})
            )
            proc = subprocess.run(
                [
                    "bash",
                    str(ROOT / "tools" / "verify" / "run-matrix.sh"),
                    "--suite-manifest",
                    str(valid),
                    "--list",
                ],
                cwd=str(ROOT),
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(proc.stdout.strip(), "scenarios/v2-art-counter.yaml")

    def test_test_result_count_parser_and_skip_detection(self):
        text = (
            "test foo ... ok\n"
            "test result: ok. 3 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.1s\n"
            "test result: FAILED. 1 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.2s\n"
        )
        counts = workability.parse_test_result_counts(text)
        self.assertEqual(counts["result_lines"], 2)
        self.assertEqual(counts["passed"], 4)
        self.assertEqual(counts["failed"], 2)
        self.assertEqual(counts["ignored"], 1)
        self.assertTrue(workability.has_skip_summary("SKIP SUMMARY: x"))
        self.assertFalse(workability.has_skip_summary("test result: ok. 1 passed"))


if __name__ == "__main__":
    unittest.main()
