#!/usr/bin/env python3
import importlib.util
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "run-app-set.py"
spec = importlib.util.spec_from_file_location("run_app_set", SCRIPT)
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)


class CompatClassificationTest(unittest.TestCase):
    def test_empty_tree_is_degraded_not_works(self):
        result = mod.final_outcome(0, False, 0)
        self.assertEqual(result[0], "degraded")
        self.assertEqual(result[1], "EMPTY_TREE")

    def test_placeholder_frame_is_degraded(self):
        env = {"result": {"frame": {"placeholder": True, "meaningful": False}}}
        self.assertTrue(mod.has_placeholder_frame(env["result"]))
        self.assertEqual(mod.final_outcome(4, True, 0)[0], "degraded")

    def test_first_frame_launch_placeholder_is_detected(self):
        env = {"result": {"first_frame": {"placeholder": True}}}
        self.assertTrue(mod.has_placeholder_frame(env["result"]))

    def test_meaningful_false_observe_frame_is_detected(self):
        env = {"result": {"frame": {"meaningful": False}}}
        self.assertTrue(mod.has_placeholder_frame(env["result"]))

    def test_nodes_without_tappable_target_is_launched(self):
        self.assertEqual(mod.final_outcome(3, False, 0),
                         ("launched", "-", "no tappable targets"))

    def test_nonempty_tree_with_tap_is_works(self):
        result = mod.final_outcome(6, False, 2)
        self.assertEqual(result[0], "works")
        self.assertIn("tree 6 nodes, 2 tap(s) OK", result[2])


if __name__ == "__main__":
    unittest.main()
