import contextlib
import importlib.util
import io
import json
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
EMU_GATE_PATH = REPO / "tools" / "art-runtime" / "emubench" / "emu_gate.py"


def load_emu_gate():
    spec = importlib.util.spec_from_file_location("emu_gate", EMU_GATE_PATH)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


emu_gate = load_emu_gate()
COMMIT = "a" * 40


def valid_acos_doc():
    return {"commit": COMMIT, "metrics": {
        row[4]: {"p50": 10} for row in emu_gate.METRICS if row[0] != "throughput"
    }}


def valid_emu_doc():
    rows = {row[5]: {"p50": 20} for row in emu_gate.METRICS}
    rows["warm_launch_ms"] = {"p50": 20}
    return {"rows": rows}


def valid_suite_doc():
    return {
        "schema": "acos-suite/2",
        "workload_sha256": "b" * 64,
        "n_concurrent": 10,
        "rounds": 3,
        "provenance": {"git_head": COMMIT},
        "m11": {
            "gate_eligible": True,
            "n_concurrent": 10,
            "rounds": 3,
            "round_m11": [58.0, 60.0, 62.0],
            "m11_tasks_per_gib_min": 60.0,
        },
    }


class EmuGateTests(unittest.TestCase):
    # Exercise the public CLI parser and check its machine-readable decision.
    def _run_gate(self, acos_doc, emu_doc, suite_doc):
        with tempfile.TemporaryDirectory() as tmp:
            t = Path(tmp)
            p_acos = t / "acos.json"
            p_emu = t / "emu.json"
            p_suite = t / "suite.json"
            p_out = t / "gate.json"
            p_acos.write_text(json.dumps(acos_doc))
            p_emu.write_text(json.dumps(emu_doc))
            p_suite.write_text(json.dumps(suite_doc))
            buf_out = io.StringIO()
            buf_err = io.StringIO()
            with contextlib.redirect_stdout(buf_out), contextlib.redirect_stderr(buf_err):
                rc = emu_gate.main([
                    "--acos", str(p_acos),
                    "--emu", str(p_emu),
                    "--suite", str(p_suite),
                    "--json", str(p_out),
                ])
            return rc, json.loads(p_out.read_text())

    def test_suite_flag_required(self):
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as ctx:
            emu_gate.main(["--acos", "a", "--emu", "b"])
        self.assertEqual(ctx.exception.code, 2)

    def test_eligible_suite_and_all_valid_rows_pass(self):
        rc, doc = self._run_gate(valid_acos_doc(), valid_emu_doc(), valid_suite_doc())
        self.assertEqual(rc, 0)
        self.assertTrue(doc["pass"])
        self.assertEqual(doc["worse"], [])
        self.assertEqual(doc["not_measured"], [])
        self.assertIsNone(doc["suite_error"])
        tp = [r for r in doc["metrics"] if r["id"] == "throughput"][0]
        self.assertEqual(tp["acos"], 60.0)
        self.assertEqual(tp["verdict"], "better")

    def test_suite_overrides_any_acos_throughput_value(self):
        acos = valid_acos_doc()
        acos["metrics"]["m11_tasks_per_gib_min_n10"] = {"p50": 99.0}
        suite = valid_suite_doc()
        suite["m11"]["gate_eligible"] = False
        rc, doc = self._run_gate(acos, valid_emu_doc(), suite)
        self.assertEqual(rc, 1)
        self.assertFalse(doc["pass"])
        self.assertIn("throughput", doc["not_measured"])
        self.assertIsNotNone(doc["suite_error"])

    def test_rejects_invalid_suite(self):
        for key, val in [
            ("schema", "acos-suite/1"), ("workload_sha256", None),
            ("provenance", {"git_head": "b" * 40}), ("n_concurrent", 1),
            ("rounds", 2), ("gate_eligible", "true"), ("round_m11", [60, 61]),
        ]:
            with self.subTest(key=key):
                suite = valid_suite_doc()
                target = suite if key in suite else suite["m11"]
                target[key] = val
                rc, doc = self._run_gate(valid_acos_doc(), valid_emu_doc(), suite)
                self.assertEqual(rc, 1)
                self.assertIn("throughput", doc["not_measured"])

    def test_suite_rejects_missing_or_invalid_m11_value(self):
        for bad in (None, 0.0, -5.0, "60.0", True, float("nan"), float("inf")):
            suite = valid_suite_doc()
            suite["m11"]["m11_tasks_per_gib_min"] = bad
            rc, doc = self._run_gate(valid_acos_doc(), valid_emu_doc(), suite)
            self.assertEqual(rc, 1)
            self.assertFalse(doc["pass"])

    def test_missing_or_invalid_required_rows_fail(self):
        acos = valid_acos_doc()
        del acos["metrics"]["m5_screenshot_ms"]
        rc, doc = self._run_gate(acos, valid_emu_doc(), valid_suite_doc())
        self.assertEqual(rc, 1)
        self.assertFalse(doc["pass"])
        self.assertIn("screenshot", doc["not_measured"])

        for bad in (None, "10", True, -1.0, float("nan"), float("inf")):
            emu = valid_emu_doc()
            emu["rows"]["reset_ms"] = {"p50": bad}
            rc, doc = self._run_gate(valid_acos_doc(), emu, valid_suite_doc())
            self.assertEqual(rc, 1)
            self.assertFalse(doc["pass"])
            self.assertIn("reset", doc["not_measured"])

    def test_reference_only_missing_or_invalid_exempt(self):
        emu = valid_emu_doc()
        del emu["rows"]["warm_launch_ms"]
        rc, doc = self._run_gate(valid_acos_doc(), emu, valid_suite_doc())
        self.assertEqual(rc, 0)
        self.assertTrue(doc["pass"])
        ref = [r for r in doc["metrics"] if r["id"] == "warm_launch_frame"][0]
        self.assertTrue(ref["reference_only"])
        self.assertEqual(ref["verdict"], "NOT_MEASURED")

        emu = valid_emu_doc()
        emu["rows"]["warm_launch_ms"] = {"p50": "invalid"}
        rc, doc = self._run_gate(valid_acos_doc(), emu, valid_suite_doc())
        self.assertEqual(rc, 0)
        self.assertTrue(doc["pass"])

    def test_worse_metric_still_fails(self):
        acos = valid_acos_doc()
        acos["metrics"]["m5_screenshot_ms"] = {"p50": 600.0}
        rc, doc = self._run_gate(acos, valid_emu_doc(), valid_suite_doc())
        self.assertEqual(rc, 1)
        self.assertFalse(doc["pass"])
        self.assertEqual(doc["worse"], ["screenshot"])


if __name__ == "__main__":
    unittest.main()
