#!/usr/bin/env python3
import importlib.util
import struct
import tempfile
import unittest
import zlib
from pathlib import Path
from unittest import mock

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

    def test_early_bad_outcome_destroys_kept_session(self):
        calls = []

        def fake_run_cli(acos, args, env, timeout):
            calls.append(list(args))
            if args[0] == "inspect":
                return 0, {"ok": True, "status": "pass", "result": {}}, "", False
            if args[0] == "launch":
                return 0, {"ok": True, "status": "pass", "result": {}}, "", False
            if args[0] == "session" and args[1] == "observe":
                return 0, {"ok": True, "status": "pass", "result": {"tree": []}}, "", False
            return 0, {"ok": True, "status": "pass", "result": {}}, "", False

        entry = {"name": "x", "framework": "androidx"}
        with mock.patch.object(mod, "run_cli", side_effect=fake_run_cli):
            result, code, _ = mod.run_app("acos", entry, Path("x.apk"), {}, 30, set())
        self.assertEqual((result, code), ("degraded", "EMPTY_TREE"))
        self.assertIn(["session", "destroy", "--session", "s_cli", "--json"], calls)


def write_png(path, width, height, rect=None, color=(255, 255, 255, 255), fill=(0, 0, 255, 255)):
    rows = []
    for y in range(height):
        row = bytearray()
        for x in range(width):
            inside = rect is not None and rect[0] <= x < rect[2] and rect[1] <= y < rect[3] and (x + y) % 2 == 0
            row.extend(fill if inside else color)
        rows.append(b"\x00" + bytes(row))

    def chunk(kind, body):
        return (struct.pack(">I", len(body)) + kind + body
                + struct.pack(">I", zlib.crc32(kind + body) & 0xFFFFFFFF))

    data = b"\x89PNG\r\n\x1a\n"
    data += chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
    data += chunk(b"IDAT", zlib.compress(b"".join(rows)))
    data += chunk(b"IEND", b"")
    Path(path).write_bytes(data)


class WebViewPixelHonestyTest(unittest.TestCase):
    def test_parse_bounds(self):
        self.assertEqual(mod.parse_bounds("[1,2][30,40]"), (1, 2, 30, 40))
        self.assertIsNone(mod.parse_bounds("[1,2][1,40]"))
        self.assertIsNone(mod.parse_bounds(None))

    def test_region_distinct_colors(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "a.png"
            write_png(path, 20, 20, rect=(5, 5, 15, 15))
            self.assertEqual(mod.region_distinct_colors(path, (0, 0, 4, 4)), 1)
            self.assertEqual(mod.region_distinct_colors(path, (5, 5, 15, 15)), 2)

    def test_blank_webview_rect_is_degraded(self):
        nodes = [{"class": "android.webkit.WebView", "bounds": "[0,10][20,30]",
                  "visible": True, "text": ""}]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "blank.png"
            write_png(path, 20, 40)
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual(result[0], "degraded")
        self.assertEqual(result[1], "BLANK_WEBVIEW")

    def test_painted_webview_rect_passes(self):
        nodes = [{"class": "android.webkit.WebView", "bounds": "[0,10][20,30]",
                  "visible": True, "text": ""}]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "painted.png"
            write_png(path, 20, 40, rect=(0, 10, 20, 30))
            self.assertIsNone(mod.blank_webview_outcome(nodes, path))

    def test_unpainted_webview_text_is_degraded(self):
        nodes = [{"class": "android.widget.TextView", "bounds": "[2,12][18,28]",
                  "visible": True, "text": "Joplin is a free, open source note"}]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "blank.png"
            write_png(path, 20, 40)
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]), ("degraded", "BLANK_WEBVIEW"))
        self.assertIn("uniform", result[2])


if __name__ == "__main__":
    unittest.main()
