#!/usr/bin/env python3
import importlib.util
import unittest
from pathlib import Path
from types import SimpleNamespace

SCRIPT = Path(__file__).resolve().parent / "run-metrics.py"
spec = importlib.util.spec_from_file_location("run_metrics", SCRIPT)
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)


class PartialBaselineTest(unittest.TestCase):
    def report(self, phases):
        return {
            "errors": [],
            "overall_verdict": "PASS",
            "host_gate": {"ok": True},
            "comparison_summary": {"counts": {}},
            "tier": "release",
            "phases": phases,
            "noisy_phases": [],
        }

    def test_accept_baseline_refuses_partial_phases(self):
        args = SimpleNamespace(phases="cold,memory", allow_partial_baseline=False)
        reason = mod.publication_refusal(
            self.report(["cold", "memory"]), args, "accept-baseline")
        self.assertIsNotNone(reason)
        self.assertIn("--phases", reason)

    def test_accept_baseline_allows_partial_with_override(self):
        args = SimpleNamespace(phases="cold,memory", allow_partial_baseline=True)
        self.assertIsNone(mod.publication_refusal(
            self.report(["cold", "memory"]), args, "accept-baseline"))

    def test_accept_baseline_allows_full_release(self):
        args = SimpleNamespace(phases=None, allow_partial_baseline=False)
        self.assertIsNone(mod.publication_refusal(
            self.report(["latency", "cold", "memory", "install", "loop1", "loop5", "loop10"]),
            args, "accept-baseline"))

    def test_report_header_carries_selected_phases(self):
        args = SimpleNamespace(
            phases="cold,memory", reps=None, latency_reps=None, fast_reps=None,
            cold_reps=None, loops=None)
        self.assertEqual(mod.report_phases(args, "release"), ["cold", "memory"])
        args.phases = None
        self.assertEqual(mod.report_phases(args, "release"),
                         ["latency", "cold", "memory", "install", "loop1", "loop5", "loop10"])


if __name__ == "__main__":
    unittest.main()
