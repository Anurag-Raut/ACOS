#!/usr/bin/env python3
import importlib.util
import io
import json
import os
import signal
import struct
import subprocess
import sys
import tempfile
import unittest
import zlib
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock

SCRIPT = Path(__file__).resolve().parent / "run-app-set.py"
spec = importlib.util.spec_from_file_location("run_app_set", SCRIPT)
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)
mod.WEBVIEW_PAINT_WAIT_SECS = 0.0


def settled(result, width=200, height=300):
    result.setdefault("settle", {"mode": "strict", "settled": True, "bound": "strict-event"})
    result.setdefault("frame", {"frame_seq": 1, "md5": "test-frame"})
    result.setdefault("screenshot", {"frame_seq": 1, "width": width, "height": height,
                                     "bytes": 1, "md5": "test-frame"})
    return result


class CompatClassificationTest(unittest.TestCase):
    def test_last_observation_requires_a_settled_bound_frame(self):
        frame = {"frame_seq": 1, "md5": "h"}
        shot = {"frame_seq": 1, "width": 10, "height": 10, "bytes": 20, "md5": "h"}
        good = {"result": {"settle": {"settled": True, "bound": "strict-event"},
                           "frame": frame, "screenshot": shot}}
        self.assertIsNone(mod.last_observation_problem(good))
        self.assertIsNotNone(mod.last_observation_problem(
            {"result": {"frame": frame, "screenshot": shot}}))
        self.assertIsNotNone(mod.last_observation_problem(
            {"result": {"settle": {"settled": True}, "frame": frame}}))
        self.assertIsNotNone(mod.last_observation_problem(
            {"result": {"settle": {"settled": True}, "frame": None, "screenshot": shot}}))
        self.assertIsNotNone(mod.last_observation_problem(
            {"result": {"settle": {"settled": True}, "frame": frame, "screenshot": None}}))
        self.assertIsNotNone(mod.last_observation_problem(
            {"result": {"settle": {"settled": True}, "frame": frame,
                        "screenshot": dict(shot, width=0)}}))
        self.assertIsNotNone(mod.last_observation_problem(
            {"result": {"settle": {"settled": True},
                        "frame": dict(frame, md5=""), "screenshot": shot}}))
        self.assertIsNotNone(mod.last_observation_problem(
            {"result": {"settle": {"settled": True, "frame_bound": False},
                        "frame": frame, "screenshot": shot}}))
        self.assertIsNotNone(mod.last_observation_problem(
            {"result": {"settle": {"settled": False, "reason": "animating"},
                        "frame": frame, "screenshot": shot}}))
        animating = {"settled": False, "reason": "animating", "animating": True}
        self.assertIsNone(mod.last_observation_problem(
            {"result": {"settle": animating, "frame": frame, "screenshot": shot}}))
        self.assertIsNotNone(mod.last_observation_problem(
            {"result": {"settle": dict(animating, frame_bound=False),
                        "frame": frame, "screenshot": shot}}))
        self.assertIsNone(mod.last_observation_problem(
            {"result": {"settle": {"settled": False,
                                   "infinite_animators": ["ShimmerView"]},
                        "frame": frame, "screenshot": shot}}))
        self.assertIsNone(mod.last_observation_problem(
            {"result": {"settle": {"settled": False,
                                   "active_view_animations": ["Blink"]},
                        "frame": frame, "screenshot": shot}}))

    def test_uniform_screen_is_degraded_not_works(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "uniform.png"
            write_pixels_png(path, 20, 20, lambda x, y: (255, 255, 255, 255))
            self.assertEqual(mod.uniform_regions([], path)[0], "UNIFORM_SCREEN")
            striped = Path(tmp) / "striped.png"
            write_three_band_png(striped, 20, 20, (0, 0, 20, 20))
            self.assertIsNone(mod.uniform_regions([], striped))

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

    def test_unitto_shared_bounds_target_is_indexed(self):
        bounds = "[21,307][1059,575]"
        nodes = [
            {"class": "android.widget.EditText", "bounds": bounds,
             "visible": True, "clickable": True},
            {"class": "android.view.View", "bounds": bounds,
             "visible": True, "clickable": False},
        ]
        self.assertEqual(mod.clickable_targets(nodes),
                         [["--bounds", bounds, "--index", "0"]])

    def test_keepassdx_overlay_is_indexed_not_skipped(self):
        bounds = "[0,0][1080,2400]"
        env = {"result": {"tree": {"nodes": [{
            "class": "com.android.internal.policy.DecorView", "bounds": bounds,
            "visible": True, "clickable": False,
            "children": [
                {"class": "android.widget.Button", "bounds": "[0,100][500,200]",
                 "visible": True, "clickable": True, "text": "Create new vault"},
                {"class": "com.getkeepsafe.taptargetview.TapTargetView",
                 "bounds": bounds, "visible": True, "clickable": True},
            ],
        }]}}}
        self.assertEqual(mod.clickable_targets(mod.tree_nodes(env)),
                         [["--bounds", bounds, "--index", "1"],
                          ["--text", "Create new vault"]])

    def test_unique_bounds_target_has_no_index(self):
        bounds = "[0,0][10,10]"
        target = {"class": "android.view.View", "bounds": bounds,
                  "visible": True, "clickable": True}
        # Raydo never matches these two, so they must not shift or add an index.
        hidden = dict(target, visible=False, clickable=False)
        occluded = dict(target, occluded=True, clickable=False)
        self.assertEqual(mod.clickable_targets([hidden, occluded, target]),
                         [["--bounds", bounds]])

    def test_shared_text_desc_and_id_targets_are_indexed(self):
        def node(clickable, **fields):
            return dict({"class": "android.view.View", "bounds": "[0,0][10,10]",
                         "visible": True, "clickable": clickable}, **fields)

        cases = (
            ("--text", "Name", {"hint": "Name"}, {"text": "Name"}),
            ("--content-desc", "Menu", {"content_desc": "Menu"}, {"content_desc": "Menu"}),
            ("--id", "row", {"resource_id": "a.b:id/row"}, {"resource_id": "row"}),
        )
        for flag, value, other, chosen in cases:
            with self.subTest(flag=flag):
                self.assertEqual(
                    mod.clickable_targets([node(False, **other), node(True, **chosen)]),
                    [[flag, value, "--index", "1"]])

    def test_compact_reply_is_indexed_against_the_full_tree(self):
        def node(cls, bounds, clickable, text="", children=()):
            return {"class": cls, "bounds": bounds, "visible": True,
                    "clickable": clickable, "text": text, "children": list(children)}

        full = {"nodes": [node("DecorView", "[0,0][1080,2400]", False, children=[
            node("TapTargetView", "[0,0][1080,2400]", True),
            node("Row", "[0,0][900,100]", True, children=[
                node("TextView", "[0,0][90,50]", False, "Open")]),
            node("TextView", "[0,200][90,250]", False, "Open"),
        ])]}
        # The compact list: no DecorView, and the row carries its child's label.
        compact = [node("TapTargetView", "[0,0][1080,2400]", True),
                   node("Row", "[0,0][900,100]", True, "Open"),
                   node("TextView", "[0,200][90,250]", False, "Open")]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "1.json"
            path.write_text(json.dumps(full))
            env = {"result": {"tree": {"compact": True, "nodes": compact},
                              "tree_path": str(path)}}
            targets = mod.clickable_targets(mod.tree_nodes(env), mod.full_tree_nodes(env))
        self.assertEqual(targets, [["--bounds", "[0,0][1080,2400]", "--index", "1"],
                                   ["--bounds", "[0,0][900,100]"]])

    def test_unknown_full_tree_leaves_the_selector_unindexed(self):
        bounds = "[0,0][10,10]"
        # The complete tree can hold a third node with these bounds before them.
        compact = [{"class": "android.widget.Button", "bounds": bounds,
                    "visible": True, "clickable": True} for _ in range(2)]
        with tempfile.TemporaryDirectory() as tmp:
            invalid = Path(tmp) / "invalid.json"
            invalid.write_text("{")
            empty = Path(tmp) / "empty.json"
            empty.write_text("{}")
            for tree_path in (None, str(Path(tmp) / "missing.json"), str(invalid), str(empty)):
                with self.subTest(tree_path=tree_path):
                    env = {"result": {"tree": {"compact": True, "nodes": compact},
                                      "tree_path": tree_path}}
                    self.assertEqual(
                        mod.clickable_targets(mod.tree_nodes(env), mod.full_tree_nodes(env)),
                        [["--bounds", bounds]])

    def test_early_bad_outcome_destroys_kept_session(self):
        calls = []

        def fake_run_cli(raydo, args, env, timeout):
            calls.append(list(args))
            if args[0] == "inspect":
                return 0, {"ok": True, "status": "pass", "result": {}}, "", False
            if args[0] == "launch":
                return 0, {"ok": True, "status": "pass", "result": {}}, "", False
            if args[0] == "session" and args[1] == "observe":
                return 0, {"ok": True, "status": "pass", "result": settled({"tree": []})}, "", False
            return 0, {"ok": True, "status": "pass", "result": {}}, "", False

        entry = {"name": "x", "framework": "androidx"}
        with mock.patch.object(mod, "run_cli", side_effect=fake_run_cli):
            result, code, _ = mod.run_app("raydo", entry, Path("x.apk"), {}, 30, set())
        self.assertEqual((result, code), ("degraded", "EMPTY_TREE"))
        self.assertIn(["session", "destroy", "--session", "s_cli", "--json"], calls)


def write_pixels_png(path, width, height, pixel):
    rows = []
    for y in range(height):
        row = bytearray()
        for x in range(width):
            row.extend(pixel(x, y))
        rows.append(b"\x00" + bytes(row))

    def chunk(kind, body):
        return (struct.pack(">I", len(body)) + kind + body
                + struct.pack(">I", zlib.crc32(kind + body) & 0xFFFFFFFF))

    data = b"\x89PNG\r\n\x1a\n"
    data += chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
    data += chunk(b"IDAT", zlib.compress(b"".join(rows)))
    data += chunk(b"IEND", b"")
    Path(path).write_bytes(data)


def write_png(path, width, height, rect=None, color=(255, 255, 255, 255), fill=(0, 0, 255, 255)):
    def pixel(x, y):
        inside = rect is not None and rect[0] <= x < rect[2] and rect[1] <= y < rect[3] and (x + y) % 2 == 0
        return fill if inside else color
    write_pixels_png(path, width, height, pixel)


def write_three_band_png(path, width, height, rect):
    colors = [(220, 40, 40, 255), (40, 180, 40, 255), (40, 40, 220, 255)]
    x1, y1, x2, y2 = rect
    def pixel(x, y):
        if x1 <= x < x2 and y1 <= y < y2:
            return colors[(y - y1) * 3 // max(1, y2 - y1)]
        return (255, 255, 255, 255)
    write_pixels_png(path, width, height, pixel)


class EndlessAnimationProofTest(unittest.TestCase):
    NODE = {"class": "android.widget.ImageView", "bounds": "[50,100][130,180]",
            "visible": True}

    def _frame(self, tmp, name, marks):
        path = Path(tmp) / name
        marks = tuple(marks)

        def pixel(x, y):
            for x1, y1, x2, y2, color in marks:
                if x1 <= x < x2 and y1 <= y < y2:
                    return color
            return (255, 255, 255, 255)

        write_pixels_png(path, 200, 300, pixel)
        return path

    def _proof(self, nodes, frames):
        with tempfile.TemporaryDirectory() as tmp:
            samples = [
                ([dict(node) for node in nodes], self._frame(tmp, "f%d.png" % i, marks), {})
                for i, marks in enumerate(frames)
            ]
            return mod.prove_endless_animation(samples)

    def _moving_marks(self, color=(0, 0, 0, 255)):
        return (
            ((60, 120, 70, 140, color),),
            ((70, 120, 80, 140, color),),
            ((80, 120, 90, 140, color),),
        )

    def test_accepted_animation_returns_node_bounds_and_frames(self):
        result = self._proof([self.NODE], self._moving_marks())
        self.assertEqual(result, {
            "node": "android.widget.ImageView",
            "bounds": "[50,100][130,180]",
            "frames": 3,
        })

    def test_changed_pixels_in_text_are_rejected(self):
        text = {"class": "android.widget.TextView", "bounds": "[50,100][130,180]",
                "text": "Hello", "visible": True}
        self.assertIsNone(self._proof([text], self._moving_marks()))
        parent = dict(self.NODE)
        child = {"class": "android.widget.TextView", "bounds": "[60,120][90,150]",
                 "text": "Hello", "visible": True, "_parent": 0}
        self.assertIsNone(self._proof([parent, child], self._moving_marks()))

    def test_change_outside_the_node_is_rejected(self):
        frames = list(self._moving_marks())
        frames[1] = frames[1] + ((10, 10, 12, 12, (0, 0, 0, 255)),)
        self.assertIsNone(self._proof([self.NODE], frames))

    def test_equal_pictures_are_rejected(self):
        self.assertIsNone(self._proof([self.NODE], [self._moving_marks()[0]] * 3))

    def test_a_picture_that_changes_once_is_rejected(self):
        first, second, _third = self._moving_marks()
        for frames in ([first, second, second], [first, first, second]):
            self.assertIsNone(self._proof([self.NODE], frames))

    def test_changed_tree_is_rejected(self):
        later = dict(self.NODE, text="changed")
        with tempfile.TemporaryDirectory() as tmp:
            samples = []
            for i, marks in enumerate(self._moving_marks()):
                nodes = [self.NODE if i < 2 else later]
                samples.append(([dict(n) for n in nodes],
                                self._frame(tmp, "f%d.png" % i, marks), {}))
            self.assertIsNone(mod.prove_endless_animation(samples))

    def test_changed_bounds_of_animated_leaf_are_accepted(self):
        bounds = ("[50,100][130,180]", "[54,104][134,184]", "[40,90][120,170]")
        with tempfile.TemporaryDirectory() as tmp:
            samples = []
            for i, marks in enumerate(self._moving_marks()):
                node = dict(self.NODE, bounds=bounds[i])
                samples.append(([node], self._frame(tmp, "f%d.png" % i, marks), {}))
            result = mod.prove_endless_animation(samples)
            self.assertEqual(result, {
                "node": "android.widget.ImageView",
                "bounds": "[40,90][120,170]",
                "frames": 3,
            })

    def test_changed_bounds_of_labelled_node_are_rejected(self):
        bounds = ("[50,100][130,180]", "[54,104][134,184]", "[40,90][120,170]")
        with tempfile.TemporaryDirectory() as tmp:
            samples = []
            for i, marks in enumerate(self._moving_marks()):
                node = {"class": "android.widget.TextView", "text": "Title",
                        "bounds": bounds[i], "visible": True}
                samples.append(([node], self._frame(tmp, "f%d.png" % i, marks), {}))
            self.assertIsNone(mod.prove_endless_animation(samples))

    def test_blank_page_with_changed_leaf_bounds_is_rejected(self):
        bounds = ("[50,100][130,180]", "[54,104][134,184]", "[40,90][120,170]")
        with tempfile.TemporaryDirectory() as tmp:
            samples = []
            for i, value in enumerate(bounds):
                path = Path(tmp) / ("blank%d.png" % i)
                write_pixels_png(path, 200, 300, lambda _x, _y: (255, 255, 255, 255))
                samples.append(([dict(self.NODE, bounds=value)], path, {}))
            self.assertIsNone(mod.prove_endless_animation(samples))

    def test_sample_spacing_counts_from_the_first_observation(self):
        clock = [0.0]
        calls = []

        def monotonic():
            return clock[0]

        def sleep(seconds):
            clock[0] += seconds

        def cli(_raydo, args, _env, _timeout):
            calls.append(clock[0])
            if len(calls) == 1:
                clock[0] += 1.5
            env = {"ok": True, "status": "pass",
                   "result": settled({"tree": {"nodes": [self.NODE]}})}
            return 0, env, "", False

        with mock.patch.object(mod.time, "monotonic", monotonic), \
                mock.patch.object(mod.time, "sleep", sleep), \
                mock.patch.object(mod, "run_cli", side_effect=cli), \
                tempfile.TemporaryDirectory() as tmp:
            samples = mod.sample_endless_animation_frames(
                "raydo", {"RAYDO_RUNTIME_DIR": tmp}, {"name": "x"}, 30)
        self.assertEqual(len(samples), 3)
        self.assertEqual(calls, [0.0, 2.5, 3.5])
        self.assertGreaterEqual(calls[-1] - calls[0],
                                mod.ENDLESS_ANIMATION_MIN_SPAN_SECS)

    def test_moving_node_covering_half_the_screen_is_rejected(self):
        large = {"class": "android.widget.ImageView", "bounds": "[0,0][200,160]",
                 "visible": True}
        self.assertIsNone(self._proof([large], self._moving_marks()))

    def test_custom_surface_view_subclass_is_accepted(self):
        surface = {"class": "com.example.preview.MySurfaceView",
                   "bounds": "[50,100][130,180]", "visible": True}
        result = self._proof([surface], self._moving_marks())
        self.assertEqual(result, {
            "node": "com.example.preview.MySurfaceView",
            "bounds": "[50,100][130,180]",
            "frames": 3,
        })

    def test_large_surface_view_with_visible_content_is_accepted(self):
        surface = {"class": "com.example.preview.MySurfaceView",
                   "bounds": "[0,20][200,280]", "visible": True}
        button = {"class": "android.widget.Button", "bounds": "[20,290][180,298]",
                  "text": "Next", "clickable": True, "visible": True}
        frames = (
            ((60, 100, 70, 120, (0, 0, 0, 255)),),
            ((70, 100, 80, 120, (0, 0, 0, 255)),),
            ((80, 100, 90, 120, (0, 0, 0, 255)),),
        )
        result = self._proof([surface, button], frames)
        self.assertEqual(result, {
            "node": "com.example.preview.MySurfaceView",
            "bounds": "[0,20][200,280]",
            "frames": 3,
        })

    def test_large_surface_view_without_visible_content_is_rejected(self):
        surface = {"class": "com.example.preview.MySurfaceView",
                   "bounds": "[0,20][200,280]", "visible": True}
        frames = (
            ((60, 100, 70, 120, (0, 0, 0, 255)),),
            ((70, 100, 80, 120, (0, 0, 0, 255)),),
            ((80, 100, 90, 120, (0, 0, 0, 255)),),
        )
        self.assertIsNone(self._proof([surface], frames))

    def test_custom_leaf_view_subclass_is_accepted(self):
        custom = {"class": "app.matrixrain.MatrixRainView",
                  "bounds": "[50,100][130,180]", "visible": True}
        result = self._proof([custom], self._moving_marks())
        self.assertEqual(result, {
            "node": "app.matrixrain.MatrixRainView",
            "bounds": "[50,100][130,180]",
            "frames": 3,
        })

    def test_layout_view_is_not_an_animation_node(self):
        scroll = {"class": "android.widget.ScrollView",
                  "bounds": "[50,100][130,180]", "visible": True}
        self.assertIsNone(self._proof([scroll], self._moving_marks()))

    def test_react_surface_view_is_not_an_animation_node(self):
        surface = {"class": "com.facebook.react.runtime.ReactSurfaceView",
                   "bounds": "[50,100][130,180]", "visible": True}
        self.assertIsNone(self._proof([surface], self._moving_marks()))

    def test_full_screen_animated_background_with_content_is_accepted(self):
        background = {"class": "android.widget.ImageView", "bounds": "[0,0][200,300]",
                      "visible": True}
        title = {"class": "android.widget.TextView", "bounds": "[20,30][180,60]",
                 "text": "Oracle", "visible": True}
        frames = (
            ((0, 0, 200, 10, (0, 0, 0, 255)),),
            ((0, 0, 200, 20, (0, 0, 0, 255)),),
            ((0, 0, 200, 30, (0, 0, 0, 255)),),
        )
        result = self._proof([background, title], frames)
        self.assertEqual(result, {
            "node": "android.widget.ImageView",
            "bounds": "[0,0][200,300]",
            "frames": 3,
        })

    def test_full_screen_animated_background_without_content_is_rejected(self):
        background = {"class": "android.widget.ImageView", "bounds": "[0,0][200,300]",
                      "visible": True}
        frames = (
            ((0, 0, 200, 10, (0, 0, 0, 255)),),
            ((0, 0, 200, 20, (0, 0, 0, 255)),),
            ((0, 0, 200, 30, (0, 0, 0, 255)),),
        )
        self.assertIsNone(self._proof([background], frames))

    def _queue_proof(self, nodes, frames, reason="queue"):
        with tempfile.TemporaryDirectory() as tmp:
            samples = []
            for i, marks in enumerate(frames):
                env = {"result": {"settle": {"settled": False, "reason": reason,
                                             "bound": "timeout"}}}
                samples.append(([dict(node) for node in nodes],
                                self._frame(tmp, "f%d.png" % i, marks), env))
            return mod.prove_periodic_queue(samples)

    def test_identical_frames_with_periodic_app_queue_are_proven(self):
        button = {"class": "android.widget.Button", "bounds": "[50,100][130,180]",
                  "text": "Next", "clickable": True, "visible": True}
        static = (((60, 120, 70, 140, (0, 0, 0, 255)),),) * 3
        self.assertEqual(self._queue_proof([button], static),
                         {"frames": 3, "reason": "queue"})

    def test_static_frames_with_other_unsettled_reason_are_rejected(self):
        button = {"class": "android.widget.Button", "bounds": "[50,100][130,180]",
                  "text": "Next", "clickable": True, "visible": True}
        static = (((60, 120, 70, 140, (0, 0, 0, 255)),),) * 3
        for reason in ("newer-store", "deadline", "animating"):
            self.assertIsNone(self._queue_proof([button], static, reason))

    def test_changing_frames_do_not_prove_a_periodic_queue(self):
        button = {"class": "android.widget.Button", "bounds": "[50,100][130,180]",
                  "text": "Next", "clickable": True, "visible": True}
        self.assertIsNone(self._queue_proof([button], self._moving_marks()))

    def test_static_queue_without_visible_content_is_rejected(self):
        static = (((60, 120, 70, 140, (0, 0, 0, 255)),),) * 3
        self.assertIsNone(self._queue_proof([self.NODE], static))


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
        nodes = [{"class": "android.webkit.WebView", "webview": True, "bounds": "[0,10][20,30]",
                  "visible": True, "text": ""}]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "blank.png"
            write_png(path, 20, 40)
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual(result[0], "degraded")
        self.assertEqual(result[1], "BLANK_WEBVIEW")

    def test_painted_webview_rect_passes(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.webkit.WebView", "webview": True,
            "bounds": "[0,10][20,30]", "visible": True, "text": "",
            "children": [{"class": "android.widget.TextView",
                          "virtual": True, "bounds": "[2,12][18,28]",
                          "visible": True, "text": "Painted",
                          "children": []}]}]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "painted.png"
            write_three_band_png(path, 20, 40, rect=(0, 10, 20, 30))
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

    def test_thin_border_webview_is_degraded(self):
        nodes = [{"class": "android.webkit.WebView", "webview": True, "bounds": "[0,0][50,50]",
                  "visible": True, "text": ""}]
        def pixel(x, y):
            if x in (0, 49) or y in (0, 49):
                return (0, 0, 255, 255)
            return (255, 255, 255, 255)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "border.png"
            write_pixels_png(path, 50, 50, pixel)
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]), ("degraded", "BLANK_WEBVIEW"))

    def test_multi_shade_thin_border_webview_is_degraded(self):
        nodes = [{"class": "android.webkit.WebView", "webview": True, "bounds": "[0,0][300,400]",
                  "visible": True, "text": ""}]
        def pixel(x, y):
            if x == 0 or y == 0:
                return (90, 90, 90, 255)
            if x == 299 or y == 399:
                return (200, 200, 200, 255)
            return (255, 255, 255, 255)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "multi-border.png"
            write_pixels_png(path, 300, 400, pixel)
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]), ("degraded", "BLANK_WEBVIEW"))

    def test_rich_virtual_page_text_without_edges_passes(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.webkit.WebView", "webview": True,
            "bounds": "[0,0][100,100]", "visible": True, "text": "",
            "children": [{
                "class": "android.widget.TextView", "virtual": True,
                "bounds": "[10,10][90,90]", "visible": True,
                "text": "Rich text", "children": []}]}]}}}
        nodes = mod.tree_nodes(tree)
        for shades, expected in ((8, None), (7, ("degraded", "WEBVIEW_UNVERIFIED"))):
            with self.subTest(shades=shades), tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "rich.png"
                def pixel(x, y, shades=shades):
                    if 10 <= x < 90 and 10 <= y < 90:
                        level = ((x // 4) + (y // 4)) % shades
                        value = 240 - level * 4
                        return (value, value, value, 255)
                    return (255, 255, 255, 255)
                write_pixels_png(path, 100, 100, pixel)
                result = mod.blank_webview_outcome(nodes, path)
                if expected is None:
                    self.assertIsNone(result)
                else:
                    self.assertEqual((result[0], result[1]), expected)

    def _native_sibling_tree(self, buttons, clickable=(True, False, False), nested=False):
        nodes = [
            {"class": "android.webkit.WebView", "webview": True,
             "bounds": "[0,0][300,400]", "visible": True, "text": "", "children": []},
        ]
        for index, bounds in enumerate(buttons):
            node = {"class": "android.widget.Button", "bounds": bounds, "visible": True,
                    "text": "Action %d" % index, "clickable": clickable[index],
                    "children": []}
            if nested:
                nodes[0]["children"].append(node)
            else:
                nodes.append(node)
        return mod.tree_nodes({"result": {"tree": {"nodes": nodes}}})

    def _sibling_pixel(self, buttons):
        def pixel(x, y):
            for index, bounds in enumerate(buttons):
                rect = mod.parse_bounds(bounds)
                if rect[0] <= x < rect[2] and rect[1] <= y < rect[3]:
                    return (30, 60, 200, 255) if x % 8 < 4 else (200, 220, 255, 255)
            band = x * 4 // 300
            colors = ((220, 60, 60, 255), (60, 180, 60, 255),
                      (60, 60, 220, 255), (220, 180, 60, 255))
            return colors[band % len(colors)]
        return pixel

    BUTTONS = ("[10,10][110,60]", "[10,70][110,120]", "[10,130][110,180]")

    def test_painted_native_siblings_cover_textless_webview(self):
        nodes = self._native_sibling_tree(self.BUTTONS)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "siblings.png"
            write_pixels_png(path, 300, 400, self._sibling_pixel(self.BUTTONS))
            self.assertIsNone(mod.blank_webview_outcome(nodes, path))

    def test_native_siblings_need_clickable_and_three_controls(self):
        cases = (
            (self.BUTTONS, (False, False, False), False),
            (self.BUTTONS[:2], (True, False), False),
            (self.BUTTONS, (True, False, False), True),
        )
        for buttons, clickable, nested in cases:
            with self.subTest(buttons=buttons, clickable=clickable, nested=nested), \
                    tempfile.TemporaryDirectory() as tmp:
                nodes = self._native_sibling_tree(buttons, clickable, nested)
                path = Path(tmp) / "siblings.png"
                write_pixels_png(path, 300, 400, self._sibling_pixel(buttons))
                result = mod.blank_webview_outcome(nodes, path)
                self.assertEqual((result[0], result[1]), ("degraded", "WEBVIEW_UNVERIFIED"))

    def test_native_siblings_below_ten_percent_do_not_cover_webview(self):
        buttons = ("[10,10][30,40]", "[10,50][30,80]", "[10,90][30,120]")
        with tempfile.TemporaryDirectory() as tmp:
            nodes = self._native_sibling_tree(buttons)
            path = Path(tmp) / "small-siblings.png"
            write_pixels_png(path, 300, 400, self._sibling_pixel(buttons))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]), ("degraded", "WEBVIEW_UNVERIFIED"))

    def test_later_overlapping_webview_masks_earlier_blank_webview(self):
        tree = {"result": {"tree": {"nodes": [
            {"class": "android.webkit.WebView", "webview": True, "bounds": "[0,0][300,400]",
             "visible": True, "text": "", "children": []},
            {"class": "android.webkit.WebView", "webview": True, "bounds": "[100,100][180,180]",
             "visible": True, "text": "", "children": []},
        ]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "two-webviews.png"
            write_three_band_png(path, 300, 400, rect=(100, 100, 180, 180))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]), ("degraded", "BLANK_WEBVIEW"))

    def test_sparse_webview_with_page_text_below_one_percent_is_blank(self):
        for width in (300, 301):
            webview = {
                "class": "android.webkit.WebView", "webview": True,
                "bounds": "[0,0][%d,400]" % width,
                "visible": True,
                "text": "",
                "children": [{
                    "class": "android.widget.TextView",
                    "virtual": True,
                    "bounds": "[20,20][40,40]",
                    "visible": True,
                    "text": "Sparse note",
                    "children": [],
                }],
            }
            nodes = mod.tree_nodes({"result": {"tree": {"nodes": [webview]}}})
            with tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "sparse-child.png"
                write_three_band_png(path, width, 400, rect=(20, 20, 40, 40))
                result = mod.blank_webview_outcome(nodes, path)
            self.assertEqual((result[0], result[1]), ("degraded", "BLANK_WEBVIEW"),
                             "width %d: %r" % (width, result))

    def test_sparse_note_width_300_and_301_verdict_is_stable(self):
        for width in (300, 301):
            nodes = [{"class": "android.webkit.WebView", "webview": True,
                      "bounds": "[0,0][%d,400]" % width,
                      "visible": True, "text": ""}]
            with tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "sparse-stable.png"
                write_three_band_png(path, width, 400, rect=(20, 20, 50, 40))
                result = mod.blank_webview_outcome(nodes, path)
            self.assertIsNotNone(result, "width %d: %r" % (width, result))
            self.assertEqual((result[0], result[1]), ("degraded", "BLANK_WEBVIEW"),
                             "width %d: %r" % (width, result))

    def test_painted_text_only_page_with_page_text_children_passes(self):
        paragraphs = [(80, 100, 1000, 320), (80, 400, 1000, 620), (80, 700, 1000, 920)]
        children = [{
            "class": "org.chromium.ui.WebText",
            "virtual": True,
            "bounds": "[%d,%d][%d,%d]" % rect,
            "visible": True,
            "text": "Paragraph %d" % index,
            "children": [],
        } for index, rect in enumerate(paragraphs)]
        webview = {
            "class": "android.webkit.WebView", "webview": True,
            "bounds": "[0,0][1080,2400]",
            "visible": True,
            "text": "",
            "children": children,
        }
        nodes = mod.tree_nodes({"result": {"tree": {"nodes": [webview]}}})
        def pixel(x, y):
            for x1, y1, x2, y2 in paragraphs:
                if x1 <= x < x2 and y1 <= y < y2:
                    offset = (y - y1) % 6
                    if offset == 0:
                        return (20, 20, 20, 255)
                    if offset == 1:
                        return (140, 140, 140, 255)
            return (255, 255, 255, 255)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "text-page.png"
            write_pixels_png(path, 1080, 2400, pixel)
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNone(result)

    def test_two_colour_split_overlay_is_degraded(self):
        nodes = [{"class": "android.webkit.WebView", "webview": True, "bounds": "[0,0][20,20]",
                  "visible": True, "text": ""}]
        def pixel(x, y):
            return (0, 0, 255, 255) if x < 10 else (255, 255, 255, 255)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "split.png"
            write_pixels_png(path, 20, 20, pixel)
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]), ("degraded", "BLANK_WEBVIEW"))

    def test_sparse_three_colour_overlay_is_degraded(self):
        nodes = [{"class": "android.webkit.WebView", "webview": True, "bounds": "[0,0][200,200]",
                  "visible": True, "text": ""}]
        def pixel(x, y):
            if 10 <= x < 12 and 10 <= y < 12:
                return (255, 0, 0, 255)
            if 20 <= x < 22 and 20 <= y < 22:
                return (0, 255, 0, 255)
            return (255, 255, 255, 255)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "sparse.png"
            write_pixels_png(path, 200, 200, pixel)
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]), ("degraded", "BLANK_WEBVIEW"))

    def test_occluded_and_offscreen_nodes_are_skipped(self):
        nodes = [
            {"class": "android.webkit.WebView", "webview": True, "bounds": "[0,0][20,20]",
             "visible": True, "occluded": True, "text": ""},
            {"class": "android.widget.TextView", "bounds": "[-100,-100][-10,-10]",
             "visible": True, "text": "Below the fold"},
        ]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "blank.png"
            write_three_band_png(path, 20, 20, rect=(0, 0, 20, 20))
            self.assertIsNone(mod.blank_webview_outcome(nodes, path))

    def test_chromium_error_page_is_degraded(self):
        nodes = [{"class": "android.webkit.WebView", "webview": True, "bounds": "[0,0][20,20]",
                  "visible": True, "text": "This site can\u2019t be reached"}]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "painted.png"
            write_three_band_png(path, 20, 20, rect=(0, 0, 20, 20))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual(result[0], "degraded")
        self.assertEqual(result[1], "CHROMIUM_ERROR_PAGE")

    def test_chromium_error_code_in_webview_subtree_is_degraded(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.webkit.WebView", "webview": True, "bounds": "[0,0][200,200]",
            "visible": True, "text": "",
            "children": [{
                "class": "android.widget.TextView", "virtual": True,
                "bounds": "[10,10][190,40]",
                "visible": True, "text": "net::ERR_NAME_NOT_RESOLVED",
                "children": [],
            }],
        }]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "painted.png"
            write_three_band_png(path, 200, 200, rect=(0, 0, 200, 200))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]), ("degraded", "CHROMIUM_ERROR_PAGE"))

    def test_native_offline_text_is_not_chromium_error_page(self):
        nodes = [{"class": "android.widget.TextView", "bounds": "[0,0][200,40]",
                  "visible": True, "text": "No internet connection"}]
        self.assertIsNone(mod.chromium_error_page(nodes))
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "painted.png"
            write_png(path, 200, 40, rect=(10, 10, 30, 30))
            self.assertIsNone(mod.blank_webview_outcome(nodes, path))

    def test_native_note_mentioning_err_code_is_not_error_page(self):
        nodes = [{"class": "android.widget.TextView", "bounds": "[0,0][200,40]",
                  "visible": True, "text": "ERR_TIMEOUT while syncing notes"}]
        self.assertIsNone(mod.chromium_error_page(nodes))
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "painted.png"
            write_png(path, 200, 40, rect=(10, 10, 30, 30))
            self.assertIsNone(mod.blank_webview_outcome(nodes, path))

    def test_wide_textview_with_short_label_passes(self):
        nodes = [{"class": "android.widget.TextView", "bounds": "[0,0][600,100]",
                  "visible": True, "text": "OK"}]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "wide.png"
            write_png(path, 600, 100, rect=(20, 20, 40, 40))
            self.assertIsNone(mod.blank_webview_outcome(nodes, path))

    def test_textview_with_tiny_ink_is_degraded(self):
        nodes = [{"class": "android.widget.TextView", "bounds": "[0,0][600,100]",
                  "visible": True, "text": "OK"}]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "tiny.png"
            write_png(path, 600, 100, rect=(20, 20, 24, 22))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]), ("degraded", "BLANK_WEBVIEW"))

    def test_sparse_fullscreen_webview_with_short_note_is_blank(self):
        nodes = [{"class": "android.webkit.WebView", "webview": True, "bounds": "[0,0][300,400]",
                  "visible": True, "text": ""}]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "sparse-note.png"
            write_three_band_png(path, 300, 400, rect=(20, 20, 50, 40))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]), ("degraded", "BLANK_WEBVIEW"))

    def test_webview_present_with_no_checked_region_is_degraded(self):
        nodes = [{"class": "android.webkit.WebView", "webview": True, "bounds": "[-100,-100][-10,-10]",
                  "visible": True, "text": ""}]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "offscreen.png"
            write_png(path, 20, 20)
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]), ("degraded", "WEBVIEW_UNVERIFIED"))
        self.assertIn("no unoccluded", result[2])

    def test_spinner_over_blank_webview_is_degraded(self):
        nodes = [
            {"class": "android.webkit.WebView", "webview": True, "bounds": "[0,0][1080,2400]",
             "visible": True, "text": ""},
            {"class": "android.widget.ProgressBar", "bounds": "[492,1152][588,1248]",
             "visible": True, "clickable": False},
        ]
        def pixel(x, y):
            dx = x - 540
            dy = y - 1200
            d2 = dx * dx + dy * dy
            if 1600 <= d2 < 2304:
                if d2 < 1800:
                    return (40, 120, 220, 255)
                if d2 < 2050:
                    return (80, 160, 240, 255)
                return (200, 220, 255, 255)
            return (255, 255, 255, 255)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "spinner.png"
            write_pixels_png(path, 1080, 2400, pixel)
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]), ("degraded", "BLANK_WEBVIEW"))

    def test_painted_webview_with_native_overlay_passes(self):
        tree = {"result": {"tree": {"nodes": [
            {"class": "android.webkit.WebView", "webview": True,
             "bounds": "[0,0][300,400]", "visible": True, "text": "",
             "children": [{"class": "android.widget.TextView",
                           "virtual": True, "bounds": "[10,10][100,100]",
                           "visible": True, "text": "Painted",
                           "children": []}]},
            {"class": "android.widget.ProgressBar", "bounds": "[220,20][280,80]",
             "visible": True, "clickable": False},
        ]}}}
        nodes = mod.tree_nodes(tree)
        def pixel(x, y):
            if 220 <= x < 280 and 20 <= y < 80:
                return (40, 120, 220, 255)
            if 20 <= x < 80:
                return (220, 40, 40, 255)
            if 80 <= x < 140:
                return (40, 180, 40, 255)
            if 140 <= x < 200:
                return (40, 40, 220, 255)
            return (255, 255, 255, 255)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "overlay-painted.png"
            write_pixels_png(path, 300, 400, pixel)
            self.assertIsNone(mod.blank_webview_outcome(nodes, path))

    def test_fully_masked_webview_is_degraded(self):
        nodes = [
            {"class": "android.webkit.WebView", "webview": True, "bounds": "[0,0][300,400]",
             "visible": True, "text": ""},
            {"class": "android.widget.FrameLayout", "bounds": "[0,0][300,400]",
             "visible": True, "clickable": False},
        ]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "covered.png"
            write_three_band_png(path, 300, 400, rect=(0, 0, 300, 400))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]), ("degraded", "WEBVIEW_UNVERIFIED"))
        self.assertIn("exposed", result[2])

    def test_native_overlay_does_not_make_blank_webview_painted(self):
        nodes = [
            {"class": "android.webkit.WebView", "webview": True, "bounds": "[0,0][300,400]",
             "visible": True, "text": ""},
            {"class": "android.widget.ProgressBar", "bounds": "[100,100][180,180]",
             "visible": True, "clickable": False},
        ]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "overlay-blank.png"
            write_three_band_png(path, 300, 400, rect=(100, 100, 180, 180))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]), ("degraded", "BLANK_WEBVIEW"))

    def test_wrapper_does_not_suppress_inner_webview_check(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "com.reactnativecommunity.webview.RNCWebViewWrapper",
            "bounds": "[0,0][300,400]",
            "visible": True,
            "text": "",
            "children": [
                {"class": "android.webkit.WebView", "webview": True, "bounds": "[0,0][300,400]",
                 "visible": True, "text": "", "children": []},
                {"class": "android.widget.ProgressBar", "bounds": "[100,100][180,180]",
                 "visible": True, "clickable": False},
            ],
        }]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "wrapper.png"
            write_three_band_png(path, 300, 400, rect=(100, 100, 180, 180))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNotNone(result)
        self.assertEqual(result[0], "degraded")
        self.assertIn(result[1], ("BLANK_WEBVIEW", "WEBVIEW_UNVERIFIED"))

    def test_spinner_child_inside_webview_is_masked(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.webkit.WebView", "webview": True,
            "bounds": "[0,0][300,400]",
            "visible": True,
            "text": "",
            "children": [{
                "class": "android.widget.ProgressBar",
                "bounds": "[100,100][180,180]",
                "visible": True,
                "clickable": False,
                "children": [],
            }],
        }]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "spinner-child.png"
            write_three_band_png(path, 300, 400, rect=(100, 100, 180, 180))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNotNone(result)
        self.assertEqual(result[0], "degraded")
        self.assertIn(result[1], ("BLANK_WEBVIEW", "WEBVIEW_UNVERIFIED"))

    def test_overlay_listed_first_still_masks_blank_webview(self):
        nodes = [
            {"class": "android.widget.ProgressBar", "bounds": "[100,100][180,180]",
             "visible": True, "clickable": False},
            {"class": "android.webkit.WebView", "webview": True, "bounds": "[0,0][300,400]",
             "visible": True, "text": ""},
        ]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "overlay-first.png"
            write_three_band_png(path, 300, 400, rect=(100, 100, 180, 180))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNotNone(result)
        self.assertEqual(result[0], "degraded")
        self.assertIn(result[1], ("BLANK_WEBVIEW", "WEBVIEW_UNVERIFIED"))

    def test_earlier_sibling_leaf_does_not_mask_webview(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.widget.FrameLayout", "bounds": "[0,0][300,400]",
            "visible": True, "text": "", "children": [
                {"class": "ky5", "bounds": "[0,0][300,400]", "visible": True,
                 "text": "", "clickable": False, "children": []},
                {"class": "android.widget.FrameLayout", "bounds": "[0,0][300,400]",
                 "visible": True, "text": "", "children": [{
                     "class": "android.webkit.WebView", "webview": True,
                     "bounds": "[0,0][300,400]", "visible": True, "text": "",
                     "children": [{
                         "class": "android.widget.TextView", "virtual": True,
                         "bounds": "[20,20][140,140]", "visible": True,
                         "text": "Sparse note", "children": [],
                     }],
                 }]},
            ],
        }]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "earlier-sibling.png"
            write_three_band_png(path, 300, 400, rect=(20, 20, 140, 140))
            self.assertIsNone(mod.blank_webview_outcome(nodes, path))

    def test_earlier_sibling_button_does_not_mask_webview(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.widget.FrameLayout", "bounds": "[0,0][300,400]",
            "visible": True, "text": "", "children": [
                {"class": "android.widget.Button", "bounds": "[100,100][180,180]",
                 "visible": True, "text": "", "clickable": True, "children": []},
                {"class": "android.webkit.WebView", "webview": True,
                 "bounds": "[0,0][300,400]", "visible": True, "text": "",
                 "children": [{
                     "class": "android.widget.TextView", "virtual": True,
                     "bounds": "[100,100][180,180]", "visible": True,
                     "text": "Sparse note", "children": [],
                 }]},
            ],
        }]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "earlier-sibling-button.png"
            write_three_band_png(path, 300, 400, rect=(100, 100, 180, 180))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNone(result)

    def test_covered_webview_needs_an_earlier_painted_screenshot(self):
        def node(cls, bounds, **fields):
            return dict({"class": cls, "bounds": bounds, "visible": True, "text": "",
                         "window_id": "w1", "children": []}, **fields)
        nodes = mod.tree_nodes({"result": {"tree": {"nodes": [node(
            "android.widget.FrameLayout", "[0,0][300,400]", children=[
                node("android.webkit.WebView", "[0,0][300,400]", webview=True),
                node("android.view.View", "[0,0][300,400]", clickable=True),
                node("android.widget.TextView", "[20,20][140,140]", text="Menu"),
            ])]}}})
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "drawer.png"
            write_three_band_png(path, 300, 400, rect=(20, 20, 140, 140))
            for seen in ((), {("w1", "[0,0][300,399]")}, {("w2", "[0,0][300,400]")}):
                self.assertEqual(mod.blank_webview_outcome(nodes, path, seen_webviews=seen)[1],
                                 "WEBVIEW_UNVERIFIED")
            self.assertIsNone(mod.blank_webview_outcome(
                nodes, path, seen_webviews={("w1", "[0,0][300,400]")}))
            write_png(path, 300, 400, rect=(0, 0, 1, 1))
            self.assertIsNotNone(mod.blank_webview_outcome(
                nodes, path, seen_webviews={("w1", "[0,0][300,400]")}))

    def test_later_sibling_leaf_masks_webview(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.widget.FrameLayout", "bounds": "[0,0][300,400]",
            "visible": True, "text": "", "children": [
                {"class": "android.widget.FrameLayout", "bounds": "[0,0][300,400]",
                 "visible": True, "text": "", "children": [{
                     "class": "android.webkit.WebView", "webview": True,
                     "bounds": "[0,0][300,400]", "visible": True, "text": "",
                     "children": [{
                         "class": "android.widget.TextView", "virtual": True,
                         "bounds": "[20,20][140,140]", "visible": True,
                         "text": "Sparse note", "children": [],
                     }],
                 }]},
                {"class": "android.widget.ProgressBar", "bounds": "[10,10][150,150]",
                 "visible": True, "text": "", "clickable": False, "children": []},
            ],
        }]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "later-sibling.png"
            write_three_band_png(path, 300, 400, rect=(20, 20, 140, 140))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNotNone(result)
        self.assertEqual(result[0], "degraded")
        self.assertIn(result[1], ("BLANK_WEBVIEW", "WEBVIEW_UNVERIFIED"))

    def test_shaded_perimeter_with_masked_page_text_is_blank(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.webkit.WebView", "webview": True,
            "bounds": "[0,0][300,400]",
            "visible": True,
            "text": "",
            "children": [{
                "class": "android.widget.TextView",
                "virtual": True,
                "bounds": "[0,0][300,30]",
                "visible": True,
                "text": "Page title",
                "children": [],
            }],
        }]}}}
        nodes = mod.tree_nodes(tree)
        def pixel(x, y):
            if x == 0 or y == 0:
                return (90, 90, 90, 255)
            if x == 299 or y == 399:
                return (200, 200, 200, 255)
            return (255, 255, 255, 255)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "shaded-text.png"
            write_pixels_png(path, 300, 400, pixel)
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNotNone(result)
        self.assertEqual(result[0], "degraded")
        self.assertIn(result[1], ("BLANK_WEBVIEW", "WEBVIEW_UNVERIFIED"))

    def test_page_text_under_spinner_does_not_make_blank_webview_pass(self):
        tree = {"result": {"tree": {"nodes": [
            {"class": "android.webkit.WebView", "webview": True, "bounds": "[0,0][1080,2400]",
             "visible": True, "text": "", "children": [{
                 "class": "android.widget.TextView",
                 "virtual": True,
                 "bounds": "[500,1170][580,1230]",
                 "visible": True, "text": "Loading", "children": [],
             }]},
            {"class": "android.widget.ProgressBar", "bounds": "[492,1152][588,1248]",
             "visible": True, "clickable": False},
        ]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "spinner-text.png"
            write_three_band_png(path, 1080, 2400, rect=(492, 1152, 588, 1248))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNotNone(result)
        self.assertEqual(result[0], "degraded")
        self.assertIn(result[1], ("BLANK_WEBVIEW", "WEBVIEW_UNVERIFIED"))

    def test_page_text_under_fab_does_not_make_blank_webview_pass(self):
        tree = {"result": {"tree": {"nodes": [
            {"class": "android.webkit.WebView", "webview": True, "bounds": "[0,0][1080,2400]",
             "visible": True, "text": "", "children": [{
                 "class": "android.widget.TextView",
                 "virtual": True,
                 "bounds": "[900,2200][1060,2300]",
                 "visible": True, "text": "Footer link", "children": [],
             }]},
            {"class": "android.widget.Button", "bounds": "[940,2140][1060,2260]",
             "visible": True, "clickable": True},
        ]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "fab-text.png"
            write_three_band_png(path, 1080, 2400, rect=(940, 2140, 1060, 2260))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNotNone(result)
        self.assertEqual(result[0], "degraded")
        self.assertIn(result[1], ("BLANK_WEBVIEW", "WEBVIEW_UNVERIFIED"))

    def test_page_text_under_spinner_with_blank_title_elsewhere_is_blank(self):
        tree = {"result": {"tree": {"nodes": [
            {"class": "android.webkit.WebView", "webview": True, "bounds": "[0,0][1080,2400]",
             "visible": True, "text": "", "children": [
                 {"class": "android.widget.TextView",
                  "virtual": True,
                  "bounds": "[500,1170][580,1230]",
                  "visible": True, "text": "Loading", "children": []},
                 {"class": "android.widget.TextView",
                  "virtual": True,
                  "bounds": "[100,100][300,140]",
                  "visible": True, "text": "Title", "children": []},
             ]},
            {"class": "android.widget.ProgressBar", "bounds": "[492,1152][588,1248]",
             "visible": True, "clickable": False},
        ]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "spinner-title.png"
            write_three_band_png(path, 1080, 2400, rect=(492, 1152, 588, 1248))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNotNone(result)
        self.assertEqual(result[0], "degraded")
        self.assertIn(result[1], ("BLANK_WEBVIEW", "WEBVIEW_UNVERIFIED"))

    def test_masked_page_text_on_painted_page_gives_neither_evidence_nor_failure(self):
        tree = {"result": {"tree": {"nodes": [
            {"class": "android.webkit.WebView", "webview": True, "bounds": "[0,0][300,400]",
             "visible": True, "text": "", "children": [{
                 "class": "android.widget.TextView",
                 "virtual": True,
                 "bounds": "[100,200][200,280]",
                 "visible": True, "text": "Hidden", "children": [],
             }]},
            {"class": "android.widget.ProgressBar", "bounds": "[90,190][210,290]",
             "visible": True, "clickable": False},
        ]}}}
        nodes = mod.tree_nodes(tree)
        def pixel(x, y):
            if x < 100:
                return (220, 40, 40, 255)
            if x < 200:
                return (40, 180, 40, 255)
            return (40, 40, 220, 255)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "masked-text-painted.png"
            write_pixels_png(path, 300, 400, pixel)
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]), ("degraded", "WEBVIEW_UNVERIFIED"))

    def test_mostly_masked_page_text_on_painted_page_is_ignored(self):
        tree = {"result": {"tree": {"nodes": [
            {"class": "android.webkit.WebView", "webview": True, "bounds": "[0,0][300,400]",
             "visible": True, "text": "", "children": [{
                 "class": "android.widget.TextView",
                 "virtual": True,
                 "bounds": "[100,200][200,280]",
                 "visible": True, "text": "Hidden", "children": [],
             }]},
            {"class": "android.widget.ProgressBar", "bounds": "[100,200][200,256]",
             "visible": True, "clickable": False},
        ]}}}
        nodes = mod.tree_nodes(tree)
        def pixel(x, y):
            if x < 100:
                return (220, 40, 40, 255)
            if x < 200:
                return (40, 180, 40, 255)
            return (40, 40, 220, 255)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "mostly-masked-text.png"
            write_pixels_png(path, 300, 400, pixel)
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]), ("degraded", "WEBVIEW_UNVERIFIED"))

    def test_exposed_interior_under_quarter_is_unverified(self):
        nodes = [
            {"class": "android.webkit.WebView", "webview": True, "bounds": "[0,0][300,400]",
             "visible": True, "text": ""},
            {"class": "android.widget.FrameLayout", "bounds": "[0,0][300,330]",
             "visible": True, "clickable": False},
        ]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "mostly-covered.png"
            write_three_band_png(path, 300, 400, rect=(0, 0, 300, 330))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]), ("degraded", "WEBVIEW_UNVERIFIED"))

    def test_wrapper_with_painted_text_in_inner_webview_passes(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "com.reactnativecommunity.webview.RNCWebViewWrapper",
            "bounds": "[0,0][300,400]",
            "visible": True,
            "text": "",
            "children": [{
                "class": "android.webkit.WebView", "webview": True,
                "bounds": "[0,0][300,400]",
                "visible": True,
                "text": "",
                "children": [{
                    "class": "android.widget.TextView",
                    "virtual": True,
                    "bounds": "[20,20][140,140]",
                    "visible": True,
                    "text": "Sparse note",
                    "children": [],
                }],
            }],
        }]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "wrapper-painted.png"
            write_three_band_png(path, 300, 400, rect=(20, 20, 140, 140))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNone(result)

    def test_webview_candidate_requires_webview_marker(self):
        for name in ("android.webkit.WebView",
                     "com.reactnativecommunity.webview.RNCWebView",
                     "dev.raydo.RaydoWebView",
                     "com.foo.Outer$SettingsWebView",
                     "com.app.WebViewImpl",
                     "com.app.CustomWebview",
                     "com.example.WebViewActivity$1"):
            self.assertTrue(mod.is_webview_node({"class": name, "webview": True}), name)
            self.assertFalse(mod.is_webview_node({"class": name}), name)
        self.assertFalse(mod.is_webview_node({"class": "android.webkit.WebView",
                                              "webview": False}))
        self.assertFalse(mod.is_webview_node({
            "class": "com.example.webview.LoadingIndicator"}))

    def _overlay_case(self, webview_children, overlay_children, overlay_bounds, overlay_class):
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.webkit.WebView", "webview": True,
            "bounds": "[0,0][300,400]",
            "visible": True,
            "text": "",
            "children": webview_children,
        }, {
            "class": overlay_class,
            "bounds": overlay_bounds,
            "visible": True,
            "text": "",
            "children": overlay_children,
        }]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "overlay.png"
            write_three_band_png(path, 300, 400, rect=(100, 100, 180, 180))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNotNone(result)
        self.assertEqual(result[0], "degraded")
        self.assertIn(result[1], ("BLANK_WEBVIEW", "WEBVIEW_UNVERIFIED"))

    def test_framelayout_with_image_child_over_blank_webview_is_degraded(self):
        self._overlay_case(
            [],
            [{"class": "android.widget.ImageView", "bounds": "[110,110][130,130]",
              "visible": True, "text": "", "children": []}],
            "[100,100][180,180]", "android.widget.FrameLayout")

    def test_framelayout_with_invisible_child_over_blank_webview_is_degraded(self):
        self._overlay_case(
            [],
            [{"class": "android.widget.ImageView", "bounds": "[110,110][130,130]",
              "visible": False, "text": "", "children": []}],
            "[100,100][180,180]", "android.widget.FrameLayout")

    def test_second_webview_with_painted_text_does_not_pass_blank_webview(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.webkit.WebView", "webview": True,
            "bounds": "[0,0][300,400]",
            "visible": True,
            "text": "",
            "children": [{
                "class": "android.widget.ImageView",
                "bounds": "[20,20][30,30]",
                "visible": True,
                "text": "",
                "children": [],
            }],
        }, {
            "class": "android.webkit.WebView", "webview": True,
            "bounds": "[100,100][180,180]",
            "visible": True,
            "text": "",
            "children": [{
                "class": "android.widget.TextView",
                "bounds": "[110,110][155,166]",
                "visible": True,
                "text": "Painted",
                "children": [],
            }],
        }]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "second-webview.png"
            write_three_band_png(path, 300, 400, rect=(100, 100, 180, 180))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNotNone(result)
        self.assertEqual(result[0], "degraded")
        self.assertIn(result[1], ("BLANK_WEBVIEW", "WEBVIEW_UNVERIFIED"))

    def test_native_child_with_webview_substring_is_not_candidate(self):
        for cls in ("com.example.webview.LoadingIndicator",
                    "com.app.WebViewProgressBar"):
            tree = {"result": {"tree": {"nodes": [{
                "class": "android.webkit.WebView", "webview": True,
                "bounds": "[0,0][300,400]",
                "visible": True,
                "text": "",
                "children": [{
                    "class": cls,
                    "bounds": "[100,100][120,120]",
                    "visible": True,
                    "text": "",
                    "children": [],
                }],
            }]}}}
            nodes = mod.tree_nodes(tree)
            with tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "substring-child.png"
                write_three_band_png(path, 300, 400, rect=(100, 100, 120, 120))
                result = mod.blank_webview_outcome(nodes, path)
            self.assertIsNotNone(result, cls)
            self.assertEqual(result[0], "degraded", cls)
            self.assertIn(result[1], ("BLANK_WEBVIEW", "WEBVIEW_UNVERIFIED"), cls)

    def test_rnc_wrapper_with_native_loading_child_is_degraded(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "com.reactnativecommunity.webview.RNCWebViewWrapper",
            "bounds": "[0,0][300,400]",
            "visible": True,
            "text": "",
            "children": [{
                "class": "android.webkit.WebView", "webview": True,
                "bounds": "[0,0][300,400]",
                "visible": True,
                "text": "",
                "children": [{
                    "class": "com.example.webview.LoadingIndicator",
                    "bounds": "[100,100][120,120]",
                    "visible": True,
                    "text": "",
                    "children": [],
                }],
            }],
        }]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "rnc-wrapper.png"
            write_three_band_png(path, 300, 400, rect=(100, 100, 120, 120))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNotNone(result)
        self.assertEqual(result[0], "degraded")
        self.assertIn(result[1], ("BLANK_WEBVIEW", "WEBVIEW_UNVERIFIED"))

    def _fullscreen_overlay(self, overlay_class, overlay_bounds, children, child_bounds):
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.webkit.WebView", "webview": True,
            "bounds": "[0,0][1080,2400]",
            "visible": True,
            "text": "",
            "children": [],
        }, {
            "class": overlay_class,
            "bounds": overlay_bounds,
            "visible": True,
            "text": "",
            "children": children,
        }]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "fullscreen-overlay.png"
            write_three_band_png(path, 1080, 2400, rect=child_bounds)
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNotNone(result)
        self.assertEqual(result[0], "degraded")
        self.assertIn(result[1], ("BLANK_WEBVIEW", "WEBVIEW_UNVERIFIED"))

    def test_snackbar_container_over_blank_webview_is_degraded(self):
        self._fullscreen_overlay(
            "com.google.android.material.snackbar.SnackbarLayout",
            "[24,2180][1056,2340]",
            [{"class": "android.widget.TextView", "bounds": "[80,2220][700,2300]",
              "visible": True, "text": "No connection", "children": []},
             {"class": "android.widget.Button", "bounds": "[800,2220][1020,2300]",
              "visible": True, "text": "Retry", "children": []}],
            (24, 2180, 1056, 2340))

    def test_card_container_over_blank_webview_is_degraded(self):
        self._fullscreen_overlay(
            "androidx.cardview.widget.CardView",
            "[80,200][1000,900]",
            [{"class": "android.widget.TextView", "bounds": "[120,200][960,900]",
              "visible": True, "text": "Card title", "children": []}],
            (80, 200, 1000, 900))

    def test_app_bar_container_over_blank_webview_is_degraded(self):
        self._fullscreen_overlay(
            "com.google.android.material.appbar.AppBarLayout",
            "[0,0][1080,300]",
            [{"class": "androidx.appcompat.widget.Toolbar",
              "bounds": "[0,0][1080,300]", "visible": True, "text": "",
              "children": [{"class": "android.widget.TextView",
                            "bounds": "[100,50][600,120]", "visible": True,
                            "text": "Title", "children": []}]}],
            (0, 0, 1080, 300))

    def test_page_text_beside_fab_shadow_halo_is_blank(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.webkit.WebView", "webview": True,
            "bounds": "[0,0][1080,2400]",
            "visible": True,
            "text": "",
            "children": [{
                "class": "android.widget.TextView",
                "virtual": True,
                "bounds": "[880,2200][1000,2300]",
                "visible": True,
                "text": "Link",
                "children": [],
            }],
        }, {
            "class": "android.widget.Button",
            "bounds": "[940,2140][1060,2260]",
            "visible": True,
            "clickable": True,
            "text": "",
        }]}}}
        nodes = mod.tree_nodes(tree)
        def pixel(x, y):
            in_fab = 940 <= x < 1060 and 2140 <= y < 2260
            in_halo = 928 <= x < 1072 and 2128 <= y < 2272
            if in_fab:
                return (40, 120, 220, 255)
            if in_halo:
                d = min(abs(x - 940), abs(x - 1059), abs(y - 2140), abs(y - 2259))
                if d < 4:
                    return (40, 60, 120, 255)
                if d < 8:
                    return (110, 130, 170, 255)
                return (210, 220, 240, 255)
            return (255, 255, 255, 255)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "fab-halo.png"
            write_pixels_png(path, 1080, 2400, pixel)
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNotNone(result)
        self.assertEqual(result[0], "degraded")
        self.assertIn(result[1], ("BLANK_WEBVIEW", "WEBVIEW_UNVERIFIED"))

    def test_page_text_mask_dilation_suppresses_shadow_halo(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.webkit.WebView", "webview": True,
            "bounds": "[0,0][1080,2400]",
            "visible": True,
            "text": "",
            "children": [{
                "class": "android.widget.TextView",
                "virtual": True,
                "bounds": "[880,2200][1000,2300]",
                "visible": True,
                "text": "Link",
                "children": [],
            }],
        }, {
            "class": "android.widget.ProgressBar",
            "bounds": "[950,2250][1000,2300]",
            "visible": True,
            "clickable": False,
        }]}}}
        nodes = mod.tree_nodes(tree)
        def pixel(x, y):
            in_mask = 950 <= x < 1000 and 2250 <= y < 2300
            in_halo = 938 <= x < 1012 and 2238 <= y < 2312
            if in_mask:
                return (40, 120, 220, 255)
            if in_halo:
                d = min(abs(x - 950), abs(x - 999), abs(y - 2250), abs(y - 2299))
                if d < 4:
                    return (40, 60, 120, 255)
                if d < 8:
                    return (110, 130, 170, 255)
                return (210, 220, 240, 255)
            return (255, 255, 255, 255)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "mask-dilation.png"
            write_pixels_png(path, 1080, 2400, pixel)
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNotNone(result)
        self.assertEqual(result[0], "degraded")
        self.assertIn(result[1], ("BLANK_WEBVIEW", "WEBVIEW_UNVERIFIED"))

    def test_virtual_page_text_below_one_percent_on_blank_background_is_blank(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.webkit.WebView", "webview": True,
            "bounds": "[0,0][300,400]",
            "visible": True,
            "text": "",
            "children": [{
                "class": "android.widget.TextView",
                "virtual": True,
                "bounds": "[20,20][60,40]",
                "visible": True,
                "text": "Sparse note",
                "children": [],
            }],
        }]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "virtual-blank.png"
            write_three_band_png(path, 300, 400, rect=(20, 20, 60, 40))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]), ("degraded", "BLANK_WEBVIEW"))

    def test_virtual_page_image_without_text_is_unverified(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.webkit.WebView", "webview": True,
            "bounds": "[0,0][300,400]",
            "visible": True,
            "text": "",
            "children": [{
                "class": "android.view.View",
                "virtual": True,
                "bounds": "[0,0][300,400]",
                "visible": True,
                "text": "",
                "children": [],
            }],
        }]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "virtual-image.png"
            write_three_band_png(path, 300, 400, rect=(0, 0, 300, 400))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]), ("degraded", "WEBVIEW_UNVERIFIED"))

    def test_virtual_page_image_on_blank_page_is_still_blank(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.webkit.WebView", "webview": True,
            "bounds": "[0,0][300,400]",
            "visible": True,
            "text": "",
            "children": [{
                "class": "android.view.View",
                "virtual": True,
                "bounds": "[0,0][300,400]",
                "visible": True,
                "text": "",
                "children": [],
            }],
        }]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "virtual-image-blank.png"
            write_pixels_png(path, 300, 400, lambda x, y: (255, 255, 255, 255))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNotNone(result)
        self.assertEqual(result[0], "degraded")
        self.assertEqual(result[1], "BLANK_WEBVIEW")

    def test_native_custom_textview_child_of_blank_webview_is_not_page_text(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.webkit.WebView", "webview": True,
            "bounds": "[0,0][300,400]",
            "visible": True,
            "text": "",
            "children": [{
                "class": "com.example.MyTextView",
                "bounds": "[100,100][200,140]",
                "visible": True,
                "text": "Loading",
                "children": [],
            }],
        }]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "native-custom-child.png"
            write_three_band_png(path, 300, 400, rect=(100, 100, 200, 140))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNotNone(result)
        self.assertEqual(result[0], "degraded")
        self.assertIn(result[1], ("BLANK_WEBVIEW", "WEBVIEW_UNVERIFIED"))

    def test_virtual_page_text_covered_by_native_overlay_is_masked(self):
        tree = {"result": {"tree": {"nodes": [
            {"class": "android.webkit.WebView", "webview": True,
             "bounds": "[0,0][300,400]",
             "visible": True,
             "text": "",
             "children": [{
                 "class": "android.widget.TextView",
                 "virtual": True,
                 "bounds": "[100,100][200,140]",
                 "visible": True,
                 "text": "Loading",
                 "children": [],
             }]},
            {"class": "android.widget.ProgressBar",
             "bounds": "[90,90][210,150]",
             "visible": True,
             "clickable": False},
        ]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "virtual-covered.png"
            write_three_band_png(path, 300, 400, rect=(90, 90, 210, 150))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNotNone(result)
        self.assertEqual(result[0], "degraded")
        self.assertIn(result[1], ("BLANK_WEBVIEW", "WEBVIEW_UNVERIFIED"))

    def test_old_tree_android_page_text_is_unverified(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.webkit.WebView",
            "bounds": "[0,0][300,400]",
            "visible": True,
            "text": "",
            "children": [{
                "class": "android.widget.TextView",
                "bounds": "[20,20][60,40]",
                "visible": True,
                "text": "Sparse note",
                "children": [],
            }],
        }]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "old-android-page-text.png"
            write_three_band_png(path, 300, 400, rect=(20, 20, 60, 40))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]), ("degraded", "WEBVIEW_UNVERIFIED"))

    def test_native_textview_child_of_webview_is_not_page_text(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.webkit.WebView", "webview": True,
            "bounds": "[0,0][300,400]",
            "visible": True,
            "text": "",
            "children": [{
                "class": "android.widget.TextView",
                "bounds": "[100,100][200,140]",
                "visible": True,
                "text": "Loading",
                "children": [],
            }],
        }]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "native-text-child.png"
            write_three_band_png(path, 300, 400, rect=(100, 100, 200, 140))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNotNone(result)
        self.assertEqual(result[0], "degraded")
        self.assertIn(result[1], ("BLANK_WEBVIEW", "WEBVIEW_UNVERIFIED"))

    def test_unclassified_text_child_of_webview_is_masked(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.webkit.WebView", "webview": True,
            "bounds": "[0,0][300,400]",
            "visible": True,
            "text": "",
            "children": [{
                "class": "",
                "bounds": "[100,100][200,140]",
                "visible": True,
                "text": "Loading",
                "children": [],
            }],
        }]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "ambiguous-text-child.png"
            write_three_band_png(path, 300, 400, rect=(100, 100, 200, 140))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]), ("degraded", "BLANK_WEBVIEW"))

    def test_webview_subclasses_with_marker_and_old_tree(self):
        for cls in ("com.app.WebViewImpl", "com.app.CustomWebview",
                    "com.example.WebViewActivity$1"):
            for marker in (True, False):
                for error_text in ("", "net::ERR_FAILED"):
                    host = {
                        "class": cls,
                        "bounds": "[0,0][200,200]",
                        "visible": True,
                        "text": "",
                        "children": [],
                    }
                    if marker:
                        host["webview"] = True
                    if error_text:
                        host["children"].append({
                            "class": "android.widget.TextView",
                            "virtual": True,
                            "bounds": "[10,10][190,60]",
                            "visible": True,
                            "text": error_text,
                            "children": [],
                        })
                    nodes = mod.tree_nodes(
                        {"result": {"tree": {"nodes": [host]}}})
                    with tempfile.TemporaryDirectory() as tmp:
                        path = Path(tmp) / "subclass.png"
                        if error_text:
                            write_three_band_png(path, 200, 200,
                                                 rect=(10, 10, 190, 60))
                        else:
                            write_pixels_png(path, 200, 200,
                                             lambda x, y: (255, 255, 255, 255))
                        result = mod.blank_webview_outcome(nodes, path)
                    self.assertIsNotNone(result, (cls, marker, error_text))
                    self.assertEqual(result[0], "degraded", (cls, marker, error_text))
                    if not marker:
                        expected = "WEBVIEW_UNVERIFIED"
                    elif error_text:
                        expected = "CHROMIUM_ERROR_PAGE"
                    else:
                        expected = "BLANK_WEBVIEW"
                    self.assertEqual(result[1], expected,
                                     (cls, marker, error_text))

    def test_shadow_ring_masked_by_whole_page_dilation(self):
        tree = {"result": {"tree": {"nodes": [
            {"class": "android.webkit.WebView", "webview": True,
             "bounds": "[0,0][300,400]", "visible": True, "text": "",
             "children": [{
                 "class": "android.widget.ImageView", "virtual": True,
                 "bounds": "[0,0][300,400]", "visible": True, "text": "",
                 "children": [],
             }]},
            {"class": "android.widget.Button", "bounds": "[100,100][180,180]",
             "visible": True, "clickable": True, "text": ""},
        ]}}}
        nodes = mod.tree_nodes(tree)
        def pixel(x, y):
            if 100 <= x < 180 and 100 <= y < 180:
                return (40, 120, 220, 255)
            dx = 100 - x if x < 100 else (x - 179 if x >= 180 else 0)
            dy = 100 - y if y < 100 else (y - 179 if y >= 180 else 0)
            d = max(dx, dy)
            if 1 <= d <= 6:
                c = 170 + 12 * d
                return (c, c, c, 255)
            return (255, 255, 255, 255)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "shadow-ring.png"
            write_pixels_png(path, 300, 400, pixel)
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]), ("degraded", "BLANK_WEBVIEW"))

    def test_shifted_fab_box_with_virtual_image_does_not_pass(self):
        tree = {"result": {"tree": {"nodes": [
            {"class": "android.webkit.WebView", "webview": True,
             "bounds": "[0,0][1080,2400]", "visible": True, "text": "",
             "children": [
                 {"class": "android.widget.ImageView", "virtual": True,
                  "bounds": "[0,0][1080,2400]", "visible": True, "text": "",
                  "children": []},
                 {"class": "android.widget.TextView", "virtual": True,
                  "bounds": "[830,2160][940,2210]", "visible": True,
                  "text": "Link", "children": []},
             ]},
            {"class": "android.widget.Button", "bounds": "[940,2140][1060,2260]",
             "visible": True, "clickable": True, "text": ""},
        ]}}}
        nodes = mod.tree_nodes(tree)
        def pixel(x, y):
            if 940 <= x < 1060 and 2140 <= y < 2260:
                return (40, 120, 220, 255)
            dx = 940 - x if x < 940 else (x - 1059 if x >= 1060 else 0)
            dy = 2140 - y if y < 2140 else (y - 2259 if y >= 2260 else 0)
            d = max(dx, dy)
            if 1 <= d <= 12:
                c = 148 + 8 * d
                return (c, c, c, 255)
            return (255, 255, 255, 255)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "shifted-fab.png"
            write_pixels_png(path, 1080, 2400, pixel)
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]), ("degraded", "BLANK_WEBVIEW"))

    def test_painted_page_with_virtual_text_is_works(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.webkit.WebView", "webview": True,
            "bounds": "[0,0][300,400]", "visible": True, "text": "",
            "children": [{
                "class": "android.widget.TextView", "virtual": True,
                "bounds": "[20,20][200,200]", "visible": True,
                "text": "Page text", "children": [],
            }],
        }]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "painted-page.png"
            write_three_band_png(path, 300, 400, rect=(20, 20, 200, 200))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNone(result)

    def _ramp_png(self, path, width=300, height=400):
        def pixel(x, y):
            if 100 <= x < 180 and 100 <= y < 180:
                return (40, 120, 220, 255)
            dx = 100 - x if x < 100 else (x - 179 if x >= 180 else 0)
            dy = 100 - y if y < 100 else (y - 179 if y >= 180 else 0)
            d = max(dx, dy)
            if 1 <= d <= 12:
                c = 148 + 8 * d
                return (c, c, c, 255)
            return (255, 255, 255, 255)
        write_pixels_png(path, width, height, pixel)

    def test_a8_1_sibling_button_ramp_with_unpainted_link_is_not_works(self):
        for full_image in (False, True):
            children = [{
                "class": "android.widget.TextView", "virtual": True,
                "bounds": "[20,20][90,48]", "visible": True,
                "text": "Link", "children": [],
            }]
            if full_image:
                children.append({
                    "class": "android.widget.ImageView", "virtual": True,
                    "bounds": "[0,0][300,400]", "visible": True,
                    "text": "", "children": [],
                })
            tree = {"result": {"tree": {"nodes": [
                {
                    "class": "android.webkit.WebView", "webview": True,
                    "bounds": "[0,0][300,400]", "visible": True,
                    "text": "", "children": children,
                },
                {
                    "class": "android.widget.Button", "bounds": "[100,100][180,180]",
                    "visible": True, "clickable": True, "text": "",
                },
            ]}}}
            nodes = mod.tree_nodes(tree)
            with tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "a8-1-sibling.png"
                self._ramp_png(path)
                result = mod.blank_webview_outcome(nodes, path)
            self.assertEqual((result[0], result[1]),
                             ("degraded", "BLANK_WEBVIEW"), full_image)

    def test_a8_1_ancestor_foreground_with_unpainted_link_is_not_works(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.widget.FrameLayout",
            "bounds": "[0,0][300,400]", "visible": True, "text": "",
            "children": [{
                "class": "android.webkit.WebView", "webview": True,
                "bounds": "[0,0][300,400]", "visible": True,
                "text": "",
                "children": [{
                    "class": "android.widget.TextView", "virtual": True,
                    "bounds": "[20,20][90,48]", "visible": True,
                    "text": "Link", "children": [],
                }],
            }],
        }]}}}
        nodes = mod.tree_nodes(tree)
        def pixel(x, y):
            if 100 <= x < 180 and 100 <= y < 180:
                return [(220, 40, 40, 255), (40, 180, 40, 255),
                        (40, 40, 220, 255)][(y - 100) * 3 // 80]
            return (255, 255, 255, 255)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "a8-1-ancestor.png"
            write_pixels_png(path, 300, 400, pixel)
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual((result[0], result[1]),
                         ("degraded", "WEBVIEW_UNVERIFIED"))

    def test_a8_2_nested_subclass_host_does_not_suppress_blank_outer(self):
        for cls in ("com.app.Browser", "com.app.CustomWebview"):
            tree = {"result": {"tree": {"nodes": [{
                "class": "android.webkit.WebView", "webview": True,
                "bounds": "[0,0][300,400]", "visible": True,
                "text": "", "children": [{
                    "class": cls, "webview": True,
                    "bounds": "[100,100][180,180]", "visible": True,
                    "text": "",
                    "children": [{
                        "class": "android.widget.TextView", "virtual": True,
                        "bounds": "[110,110][155,166]", "visible": True,
                        "text": "Link", "children": [],
                    }],
                }],
            }]}}}
            nodes = mod.tree_nodes(tree)
            with tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "a8-2-nested.png"
                write_three_band_png(path, 300, 400, rect=(100, 100, 180, 180))
                result = mod.blank_webview_outcome(nodes, path)
            self.assertEqual((result[0], result[1]),
                             ("degraded", "BLANK_WEBVIEW"), cls)

    def test_two_genuinely_painted_nested_webviews_is_works(self):
        def painted_pixel(x, y):
            for bx1, by1, bx2, by2 in ((20, 20, 100, 80), (160, 160, 220, 210)):
                if bx1 <= x < bx2 and by1 <= y < by2:
                    return [(220, 40, 40, 255), (40, 180, 40, 255),
                            (40, 40, 220, 255)][(y - by1) * 3 // (by2 - by1)]
            return (255, 255, 255, 255)
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.webkit.WebView", "webview": True,
            "bounds": "[0,0][300,400]", "visible": True, "text": "",
            "children": [{
                "class": "android.widget.TextView", "virtual": True,
                "bounds": "[20,20][100,80]", "visible": True,
                "text": "Outer page text", "children": [],
            }, {
                "class": "android.webkit.WebView", "webview": True,
                "bounds": "[150,150][230,230]", "visible": True, "text": "",
                "children": [{
                    "class": "android.widget.TextView", "virtual": True,
                    "bounds": "[160,160][220,210]", "visible": True,
                    "text": "Inner page text", "children": [],
                }],
            }],
        }]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "two-painted-nested.png"
            write_pixels_png(path, 300, 400, painted_pixel)
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNone(result)

    def test_a8_3_clipped_chromium_error_page_is_detected(self):
        for clip_top in (10, 0):
            tree = {"result": {"tree": {"nodes": [{
                "class": "android.widget.FrameLayout",
                "bounds": "[0,%d][300,400]" % clip_top,
                "visible": True, "text": "", "children": [{
                    "class": "android.webkit.WebView", "webview": True,
                    "bounds": "[0,0][300,400]",
                    "visible_bounds": "[0,%d][300,400]" % clip_top,
                    "visible": True, "text": "", "children": [{
                        "class": "android.widget.TextView", "virtual": True,
                        "bounds": "[0,0][300,60]",
                        "visible_bounds": "[0,0][300,60]",
                        "visible": True, "text": "net::ERR_FAILED", "children": [],
                    }, {
                        "class": "android.widget.TextView", "virtual": True,
                        "bounds": "[30,100][180,150]",
                        "visible_bounds": "[30,100][180,150]",
                        "visible": True, "text": "www.example.com", "children": [],
                    }],
                }],
            }]}}}
            nodes = mod.tree_nodes(tree)
            with tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "a8-3-clipped-error.png"
                write_three_band_png(path, 300, 400,
                                     rect=(0, clip_top, 300, 60))
                result = mod.blank_webview_outcome(nodes, path)
            self.assertEqual((result[0], result[1]),
                             ("degraded", "CHROMIUM_ERROR_PAGE"), clip_top)

    def test_a9_1_moved_link_crossing_12px_ramp_is_not_works(self):
        for end_x in (90, 85):
            tree = {"result": {"tree": {"nodes": [
                {
                    "class": "android.webkit.WebView", "webview": True,
                    "bounds": "[0,0][300,400]", "visible": True, "text": "",
                    "children": [{
                        "class": "android.widget.TextView", "virtual": True,
                        "bounds": "[20,110][%d,138]" % end_x,
                        "visible": True, "text": "Link", "children": [],
                    }],
                },
                {
                    "class": "android.widget.Button",
                    "bounds": "[100,100][180,180]",
                    "visible": True, "clickable": True, "text": "",
                },
            ]}}}
            nodes = mod.tree_nodes(tree)
            with tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "a9-1-moved-link.png"
                self._ramp_png(path)
                result = mod.blank_webview_outcome(nodes, path)
            self.assertIsNotNone(result, end_x)
            self.assertEqual((result[0], result[1]), ("degraded", "BLANK_WEBVIEW"), end_x)

    def test_a9_1_app_bar_gradient_touching_webview_is_not_works(self):
        for rows in (20, 12, 0):
            tree = {"result": {"tree": {"nodes": [
                {
                    "class": "com.google.android.material.appbar.AppBarLayout",
                    "bounds": "[0,0][1080,144]", "visible": True, "text": "",
                    "children": [],
                },
                {
                    "class": "android.webkit.WebView", "webview": True,
                    "bounds": "[0,144][1080,744]", "visible": True, "text": "",
                    "children": [{
                        "class": "android.widget.TextView", "virtual": True,
                        "bounds": "[48,150][500,210]", "visible": True,
                        "text": "Welcome", "children": [],
                    }],
                },
            ]}}}
            nodes = mod.tree_nodes(tree)
            def pixel(x, y, rows=rows):
                if 144 <= y < 144 + rows:
                    value = 195 + 3 * (y - 143)
                    return (value, value, value, 255)
                return (255, 255, 255, 255)
            with tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "a9-1-appbar-gradient.png"
                write_pixels_png(path, 1080, 744, pixel)
                result = mod.blank_webview_outcome(nodes, path)
            self.assertIsNotNone(result, rows)
            self.assertEqual(result[0], "degraded", rows)
            self.assertIn(result[1], ("BLANK_WEBVIEW", "WEBVIEW_UNVERIFIED"), rows)
            if rows in (12, 0):
                self.assertEqual(result[1], "BLANK_WEBVIEW", rows)

    def test_painted_glyph_text_on_light_and_dark_backgrounds_is_works(self):
        themes = (
            ((250, 250, 246, 255), (24, 24, 28, 255), (150, 150, 150, 255)),
            ((24, 24, 32, 255), (238, 238, 232, 255), (128, 128, 128, 255)),
        )
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.webkit.WebView", "webview": True,
            "bounds": "[0,0][300,400]", "visible": True, "text": "",
            "children": [{
                "class": "android.widget.TextView", "virtual": True,
                "bounds": "[20,20][220,100]", "visible": True,
                "text": "Painted page text", "children": [],
            }],
        }]}}}
        nodes = mod.tree_nodes(tree)
        for bg, fg, mid in themes:
            def pixel(x, y, bg=bg, fg=fg, mid=mid):
                if 20 <= x < 220 and 20 <= y < 100:
                    gx = (x - 20) % 16
                    gy = (y - 20) % 16
                    if gy in (3, 4, 8, 9) and 3 <= gx <= 12:
                        return fg
                    if gx in (3, 4) and 3 <= gy <= 12:
                        return fg
                    if gx in (2, 5) and gy in (2, 10):
                        return mid
                return bg
            with tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "glyph-text.png"
                write_pixels_png(path, 300, 400, pixel)
                result = mod.blank_webview_outcome(nodes, path)
            self.assertIsNone(result, (bg, fg, mid))

    def test_n9_2_x1_link_beside_fab_shadow_is_not_works(self):
        tree = {"result": {"tree": {"nodes": [
            {
                "class": "android.webkit.WebView", "webview": True,
                "bounds": "[0,0][300,400]", "visible": True, "text": "",
                "children": [{
                    "class": "android.widget.TextView", "virtual": True,
                    "bounds": "[25,110][95,138]", "visible": True,
                    "text": "Link", "children": [],
                }],
            },
            {
                "class": "android.widget.Button", "bounds": "[100,100][180,180]",
                "visible": True, "clickable": True, "text": "",
            },
        ]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "x1-link-beside-fab.png"
            self._ramp_png(path)
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNotNone(result)
        self.assertEqual(result[0], "degraded")
        self.assertIn(result[1], ("BLANK_WEBVIEW", "WEBVIEW_UNVERIFIED"))

    def test_n9_2_x1b_text_line_under_fab_shadow_is_not_works(self):
        tree = {"result": {"tree": {"nodes": [
            {
                "class": "android.webkit.WebView", "webview": True,
                "bounds": "[0,0][300,400]", "visible": True, "text": "",
                "children": [{
                    "class": "android.widget.TextView", "virtual": True,
                    "bounds": "[40,120][140,148]", "visible": True,
                    "text": "Link", "children": [],
                }],
            },
            {
                "class": "android.widget.Button", "bounds": "[100,100][180,180]",
                "visible": True, "clickable": True, "text": "",
            },
        ]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "x1b-text-under-fab.png"
            self._ramp_png(path)
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNotNone(result)
        self.assertEqual(result[0], "degraded")
        self.assertIn(result[1], ("BLANK_WEBVIEW", "WEBVIEW_UNVERIFIED"))

    def test_n9_2_x11_toolbar_and_fab_tails_on_blank_page_are_not_works(self):
        paragraphs = [
            (0, 147, 1080, 550),
            (0, 550, 1080, 1000),
            (0, 1000, 1080, 1450),
            (0, 1450, 1080, 1900),
            (0, 1900, 1080, 2400),
        ]
        children = [{
            "class": "android.widget.TextView", "virtual": True,
            "bounds": "[%d,%d][%d,%d]" % rect,
            "visible": True, "text": "Paragraph %d" % index, "children": [],
        } for index, rect in enumerate(paragraphs)]
        tree = {"result": {"tree": {"nodes": [
            {
                "class": "android.webkit.WebView", "webview": True,
                "bounds": "[0,147][1080,2400]", "visible": True, "text": "",
                "children": children,
            },
            {
                "class": "com.google.android.material.appbar.AppBarLayout",
                "bounds": "[0,0][1080,147]", "visible": True, "text": "",
                "children": [],
            },
            {
                "class": "android.widget.Button", "bounds": "[900,2150][1020,2270]",
                "visible": True, "clickable": True, "text": "",
            },
        ]}}}
        nodes = mod.tree_nodes(tree)
        for bar_tail, fab_tail in ((20, 24), (24, 24), (20, 32), (14, 16)):
            def pixel(x, y, bar_tail=bar_tail, fab_tail=fab_tail):
                if 900 <= x < 1020 and 2150 <= y < 2270:
                    return (40, 120, 220, 255)
                if 147 <= y < 147 + bar_tail:
                    v = max(180, 255 - 3 * (y - 146))
                    return (v, v, v, 255)
                dx = 900 - x if x < 900 else (x - 1019 if x >= 1020 else 0)
                dy = 2150 - y if y < 2150 else (y - 2269 if y >= 2270 else 0)
                d = max(dx, dy)
                if 1 <= d <= fab_tail:
                    v = max(180, 255 - 3 * d)
                    return (v, v, v, 255)
                return (255, 255, 255, 255)
            with tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "x11-toolbar-fab.png"
                write_pixels_png(path, 1080, 2400, pixel)
                result = mod.blank_webview_outcome(nodes, path)
            self.assertIsNotNone(result, (bar_tail, fab_tail))
            self.assertEqual(result[0], "degraded", (bar_tail, fab_tail))
            self.assertIn(result[1], ("BLANK_WEBVIEW", "WEBVIEW_UNVERIFIED"),
                          (bar_tail, fab_tail))

    def test_n9_4_x8_empty_bounds_virtual_text_is_skipped(self):
        for empty_bounds in ({"bounds": "[10,10][10,10]"}, {}):
            empty_node = {
                "class": "android.widget.TextView", "virtual": True,
                "visible": True, "text": "Empty bounds", "children": [],
            }
            empty_node.update(empty_bounds)
            tree = {"result": {"tree": {"nodes": [{
                "class": "android.webkit.WebView", "webview": True,
                "bounds": "[0,0][300,400]", "visible": True, "text": "",
                "children": [
                    {
                        "class": "android.widget.TextView", "virtual": True,
                        "bounds": "[20,20][200,200]", "visible": True,
                        "text": "Painted text", "children": [],
                    },
                    empty_node,
                ],
            }]}}}
            nodes = mod.tree_nodes(tree)
            with tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "x8-empty-bounds.png"
                write_three_band_png(path, 300, 400, rect=(20, 20, 200, 200))
                result = mod.blank_webview_outcome(nodes, path)
            self.assertIsNone(result, empty_bounds)

    def test_n9_4_x9_text_box_under_fab_is_skipped(self):
        tree = {"result": {"tree": {"nodes": [
            {
                "class": "android.webkit.WebView", "webview": True,
                "bounds": "[0,0][300,400]", "visible": True, "text": "",
                "children": [
                    {
                        "class": "android.widget.TextView", "virtual": True,
                        "bounds": "[20,20][200,200]", "visible": True,
                        "text": "Painted text", "children": [],
                    },
                    {
                        "class": "android.widget.TextView", "virtual": True,
                        "bounds": "[100,200][200,260]", "visible": True,
                        "text": "Covered text", "children": [],
                    },
                ],
            },
            {
                "class": "android.widget.ProgressBar", "bounds": "[90,190][210,270]",
                "visible": True, "clickable": False,
            },
        ]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "x9-covered-text.png"
            write_three_band_png(path, 300, 400, rect=(20, 20, 200, 200))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNone(result)

    def test_n9_4_x10_text_above_clipped_host_is_skipped(self):
        tree = {"result": {"tree": {"nodes": [{
            "class": "android.webkit.WebView", "webview": True,
            "bounds": "[0,0][300,400]", "visible_bounds": "[0,100][300,400]",
            "visible": True, "text": "",
            "children": [
                {
                    "class": "android.widget.TextView", "virtual": True,
                    "bounds": "[20,20][200,80]", "visible": True,
                    "text": "Above fold", "children": [],
                },
                {
                    "class": "android.widget.TextView", "virtual": True,
                    "bounds": "[20,150][200,250]", "visible": True,
                    "text": "Visible text", "children": [],
                },
            ],
        }]}}}
        nodes = mod.tree_nodes(tree)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "x10-above-fold.png"
            write_three_band_png(path, 300, 400, rect=(20, 150, 200, 250))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNone(result)

    def test_n9_5_x4_invisible_or_occluded_error_node_is_chromium_error(self):
        for flags in ({"visible": False}, {"visible": True, "occluded": True}):
            error_node = {
                "class": "android.widget.TextView", "virtual": True,
                "bounds": "[20,20][280,80]", "text": "net::ERR_FAILED",
                "children": [],
            }
            error_node.update(flags)
            tree = {"result": {"tree": {"nodes": [{
                "class": "android.webkit.WebView", "webview": True,
                "bounds": "[0,0][300,400]", "visible": True, "text": "",
                "children": [
                    error_node,
                    {
                        "class": "android.widget.TextView", "virtual": True,
                        "bounds": "[20,120][200,220]", "visible": True,
                        "text": "Body text", "children": [],
                    },
                ],
            }]}}}
            nodes = mod.tree_nodes(tree)
            with tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "x4-hidden-error.png"
                write_three_band_png(path, 300, 400, rect=(20, 120, 200, 220))
                result = mod.blank_webview_outcome(nodes, path)
            self.assertEqual((result[0], result[1]),
                             ("degraded", "CHROMIUM_ERROR_PAGE"), flags)

    def test_a10_1_clipped_error_page_with_only_reload_visible_is_chromium_error(self):
        def pixel(x, y):
            if 24 <= x < 336 and 425 <= y < 471:
                if 140 <= x < 220 and 440 <= y < 456 and (x // 3) % 2 == 0:
                    return (255, 255, 255, 255)
                return (26, 115, 232, 255)
            return (255, 255, 255, 255)
        for k, code in ((360, "DNS_PROBE_FINISHED_NXDOMAIN"), (420, "DNS_PROBE_FINISHED_NXDOMAIN"),
                        (360, "net::ERR_NAME_NOT_RESOLVED")):
            def virtual(bounds, text):
                return {"class": "android.widget.TextView", "virtual": True, "bounds": bounds,
                        "visible_bounds": bounds, "visible": True, "text": text, "children": []}
            tree = {"result": {"tree": {"nodes": [{
                "class": "android.widget.FrameLayout", "bounds": "[0,0][360,640]",
                "visible": True, "text": "",
                "children": [{
                    "class": "android.webkit.WebView", "webview": True,
                    "bounds": "[0,0][360,640]", "visible_bounds": "[0,%d][360,640]" % k,
                    "visible": True, "text": "",
                    "children": [
                        virtual("[24,140][336,185]", "This site can\u2019t be reached"),
                        virtual("[24,200][336,257]", "Check if there is a typo in example.test."),
                        virtual("[24,290][336,320]", code),
                        virtual("[24,425][336,471]", "Reload"),
                    ],
                }],
            }]}}}
            nodes = mod.tree_nodes(tree)
            with tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "a10-1-clipped-error.png"
                write_pixels_png(path, 360, 640, pixel)
                result = mod.blank_webview_outcome(nodes, path)
            self.assertEqual((result[0], result[1]), ("degraded", "CHROMIUM_ERROR_PAGE"), (k, code))

    def _two_tap_flow(self, final_result):
        calls = []
        node = {"class": "android.widget.Button", "text": "Start",
                "bounds": "[0,0][10,10]", "visible": True, "clickable": True}

        def fake_run_cli(raydo, args, env, timeout):
            calls.append(list(args))
            if args[0] == "inspect":
                return 0, {"ok": True, "status": "pass", "result": {}}, "", False
            if args[0] == "launch":
                return 0, {"ok": True, "status": "pass", "result": {}}, "", False
            if args[:2] == ["session", "observe"]:
                if "--screenshot" in args:
                    return 0, {"ok": True, "status": "pass",
                               "result": settled(dict(final_result))}, "", False
                return 0, {"ok": True, "status": "pass",
                           "result": settled({"tree": {"nodes": [node]}})}, "", False
            if args[:2] == ["session", "tap"]:
                return 0, {"ok": True, "status": "pass", "result": {}}, "", False
            return 0, {"ok": True, "status": "pass", "result": {}}, "", False

        entry = {"name": "x", "framework": "androidx"}
        with tempfile.TemporaryDirectory() as tmp:
            env = {"RAYDO_RUNTIME_DIR": tmp}
            with mock.patch.object(mod, "run_cli", side_effect=fake_run_cli):
                result = mod.run_app("raydo", entry, Path("x.apk"), env, 30, set())
        return result, calls

    def test_final_post_tap_placeholder_is_degraded(self):
        node = {"class": "android.widget.Button", "text": "Start",
                "bounds": "[0,0][10,10]", "visible": True, "clickable": True}
        result, calls = self._two_tap_flow({
            "placeholder": True,
            "tree": {"nodes": [node]},
        })
        self.assertEqual(result[:2], ("degraded", "PLACEHOLDER_CONTENT"))
        self.assertTrue(any("--screenshot" in call for call in calls))

    def test_final_empty_tree_does_not_fall_back_to_pre_tap_nodes(self):
        result, _calls = self._two_tap_flow({"tree": {"nodes": []}})
        self.assertEqual(result[:2], ("degraded", "EMPTY_TREE"))

    def test_screenshot_path_is_unique_per_app_and_run(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = {"RAYDO_RUNTIME_DIR": tmp}
            with mock.patch.object(mod.time, "time_ns", side_effect=[100, 200, 300]):
                first = mod.screenshot_path(env, "Breezy Weather 6.2.2")
                second = mod.screenshot_path(env, "Breezy Weather 6.2.2")
                other_app = mod.screenshot_path(env, "Joplin")
        self.assertNotEqual(first, second)
        self.assertNotEqual(first, other_app)
        self.assertEqual(first.parent, Path(tmp))

    def test_stale_screenshot_is_unlinked_before_capture(self):
        node = {"class": "android.widget.Button", "text": "Start",
                "bounds": "[0,0][20,20]", "visible": True, "clickable": True}
        calls = []
        stale_seen = []
        with tempfile.TemporaryDirectory() as tmp:
            env = {"RAYDO_RUNTIME_DIR": tmp}
            with mock.patch.object(mod.time, "time_ns", return_value=1234):
                stale = mod.screenshot_path(env, "x")
                stale.write_bytes(b"stale")

                def fake_run_cli(raydo, args, env, timeout):
                    calls.append(list(args))
                    if args[0] == "inspect":
                        return 0, {"ok": True, "status": "pass", "result": {}}, "", False
                    if args[0] == "launch":
                        return 0, {"ok": True, "status": "pass", "result": {}}, "", False
                    if args[:2] == ["session", "observe"]:
                        if "--screenshot" in args:
                            path = Path(args[args.index("--screenshot") + 1])
                            stale_seen.append(path.exists())
                            write_three_band_png(path, 20, 20, rect=(0, 0, 20, 20))
                            return 0, {"ok": True, "status": "pass", "result": settled({
                                "tree": {"nodes": [node]}}, 20, 20)}, "", False
                        return 0, {"ok": True, "status": "pass",
                                   "result": settled({"tree": {"nodes": [node]}}, 20, 20)}, "", False
                    if args[:2] == ["session", "tap"]:
                        return 0, {"ok": True, "status": "pass", "result": {}}, "", False
                    return 0, {"ok": True, "status": "pass", "result": {}}, "", False

                entry = {"name": "x", "framework": "androidx"}
                with mock.patch.object(mod, "run_cli", side_effect=fake_run_cli):
                    result = mod.run_app("raydo", entry, Path("x.apk"), env, 30, set())
        self.assertEqual(result[0], "works")
        self.assertEqual(stale_seen, [False])
        self.assertTrue(any("--screenshot" in call for call in calls))
        shot_calls = [c for c in calls if "--screenshot" in c]
        self.assertTrue(shot_calls)
        self.assertEqual(Path(shot_calls[0][shot_calls[0].index("--screenshot") + 1]), stale)


class CoveredTextStripTest(unittest.TestCase):
    """The Unitto case: an 11 px strip of "No history" is left behind a card."""

    STRIP = "[120,50][180,61]"

    def _tree(self, text_bounds=STRIP, later=None):
        def node(cls, bounds, **fields):
            return dict({"class": cls, "bounds": bounds, "visible": True,
                         "window_id": "w1"}, **fields)

        if later is None:
            later = [node("android.view.View", "[0,50][300,150]"),
                     node("android.widget.EditText", "[6,61][294,120]", clickable=True)]
        return [node("DecorView", "[0,0][300,400]", children=[
            node("android.widget.TextView", text_bounds, text="No history"),
            *later,
            node("android.view.View", "[20,200][80,260]", content_desc="Pi"),
        ])]

    def _judge(self, tree, painted=True, compact=None):
        nodes = []
        mod.collect_nodes(tree, nodes)
        unchecked = []
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "shot.png"
            write_png(path, 300, 400, rect=(30, 210, 60, 240) if painted else None)
            if compact is None:
                result = mod.blank_webview_outcome(nodes, path, None, unchecked)
            else:
                result = mod.blank_webview_outcome(compact, path, nodes, unchecked)
        return result, unchecked

    def _assert_blank(self, tree, painted=True):
        result, unchecked = self._judge(tree, painted)
        self.assertIsNotNone(result)
        self.assertEqual(result[:2], ("degraded", "BLANK_WEBVIEW"))
        self.assertEqual(unchecked, [])

    def _assert_unverified(self, result):
        self.assertIsNotNone(result)
        self.assertEqual(result[:2], ("degraded", "TEXT_UNVERIFIED"))

    def test_unitto_covered_strip_is_unverified_not_blank(self):
        result, unchecked = self._judge(self._tree())
        self._assert_unverified(result)
        self.assertEqual(unchecked, ["text 'No history' rect " + self.STRIP])

    def test_unitto_covered_strip_under_painted_later_view_is_ignored(self):
        def cli(raydo, args, env, timeout):
            if "--screenshot" in args:
                path = Path(args[args.index("--screenshot") + 1])
                write_pixels_png(path, 300, 400, lambda x, y: (
                    (20, 40, 60, 255) if 10 <= x < 60 and 70 <= y < 90
                    else (30, 30, 30, 255) if 30 <= x < 60 and 210 <= y < 240
                    else (255, 255, 255, 255)))
            result = (settled({"tree": {"nodes": self._tree()}}, 300, 400)
                      if "observe" in args else {})
            return 0, {"ok": True, "status": "pass", "result": result}, "", False

        evidence = {}
        with tempfile.TemporaryDirectory() as tmp, \
                mock.patch.object(mod, "run_cli", side_effect=cli):
            outcome = mod.run_app("raydo", {"name": "x"}, Path("x.apk"),
                                  {"RAYDO_RUNTIME_DIR": tmp}, 30, set(), evidence)
        self.assertEqual(outcome[0], "works")
        self.assertNotIn("native_text_unchecked", evidence)

    def test_strip_cut_from_above_is_unchecked(self):
        later = [{"class": "View", "bounds": "[0,0][300,61]", "visible": True, "window_id": "w1"},
                 {"class": "View", "bounds": "[0,10][300,50]", "visible": True, "window_id": "w1"}]
        self._assert_unverified(self._judge(self._tree(later=later))[0])

    def test_compact_reply_uses_the_cover_from_the_full_tree(self):
        # The compact list drops the unlabelled card.
        compact = [{"class": "android.widget.TextView", "bounds": self.STRIP,
                    "visible": True, "text": "No history"}]
        self._assert_unverified(self._judge(self._tree(), compact=compact)[0])

    def test_blank_screen_with_one_strip_is_degraded(self):
        self._assert_blank(self._tree(), painted=False)

    def test_strip_is_not_proof_for_another_strip(self):
        tree = self._tree()
        tree[0]["children"][-1] = dict(
            tree[0]["children"][0], text="Other", bounds="[30,210][60,221]")
        self._assert_blank(tree)

    def test_text_clipped_by_scroll_viewport_with_painted_content_is_ignored(self):
        def node(cls, bounds, **fields):
            return dict({"class": cls, "bounds": bounds, "visible": True,
                         "window_id": "w1"}, **fields)
        tree = [node("DecorView", "[0,0][300,400]", children=[
            node("android.widget.ScrollView", "[0,20][300,61]"),
            node("android.widget.TextView", "[20,20][100,50]", text="Title"),
            node("android.widget.TextView", "[120,53][180,61]", text="Days"),
            node("android.view.View", "[200,200][260,260]", content_desc="Pi"),
        ])]
        nodes = []
        mod.collect_nodes(tree, nodes)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "clipped.png"
            write_png(path, 300, 400, rect=(20, 25, 100, 45))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertIsNone(result)

    def test_text_clipped_by_scroll_viewport_without_painted_content_is_blank(self):
        def node(cls, bounds, **fields):
            return dict({"class": cls, "bounds": bounds, "visible": True,
                         "window_id": "w1"}, **fields)
        tree = [node("DecorView", "[0,0][300,400]", children=[
            node("android.widget.ScrollView", "[0,20][300,61]"),
            node("android.widget.TextView", "[120,53][180,61]", text="Days"),
            node("android.view.View", "[200,200][260,260]", content_desc="Pi"),
        ])]
        nodes = []
        mod.collect_nodes(tree, nodes)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "clipped-blank.png"
            write_png(path, 300, 400, rect=(30, 210, 60, 240))
            result = mod.blank_webview_outcome(nodes, path)
        self.assertEqual(result[:2], ("degraded", "BLANK_WEBVIEW"))

    def test_full_height_blank_text_is_degraded(self):
        self._assert_blank(self._tree(text_bounds="[120,30][180,61]"))

    def test_text_at_the_glyph_line_limit_is_degraded(self):
        # 21 px high with the same cut and cover: tall enough for a line.
        self._assert_blank(self._tree(text_bounds="[120,40][180,61]", later=[
            {"class": "View", "bounds": "[0,40][300,150]", "visible": True, "window_id": "w1"},
            {"class": "View", "bounds": "[6,61][294,120]", "visible": True, "window_id": "w1"}]))

    def test_blank_text_under_transparent_fullscreen_overlay_is_degraded(self):
        overlay = [{"class": "View", "bounds": "[0,0][300,400]", "visible": True,
                    "window_id": "w1"}]
        for bounds in ("[120,30][180,80]", self.STRIP):
            with self.subTest(bounds=bounds):
                self._assert_blank(self._tree(text_bounds=bounds, later=overlay))

    def test_short_blank_text_above_a_sibling_is_degraded(self):
        # A column layout: the next row touches the text, but nothing covers it.
        self._assert_blank(self._tree(later=[
            {"class": "View", "bounds": "[0,61][300,120]", "visible": True,
             "window_id": "w1"}]))

    def test_hidden_or_other_window_cover_is_degraded(self):
        for fields in ({"visible": False}, {"occluded": True}, {"window_id": "w2"}):
            with self.subTest(fields=fields):
                tree = self._tree()
                tree[0]["children"][1].update(fields)
                self._assert_blank(tree)

    def test_earlier_drawn_cover_is_degraded(self):
        tree = self._tree()
        children = tree[0]["children"]
        children.insert(2, children.pop(0))
        self._assert_blank(tree)

    def _view(self, bounds, **fields):
        return dict({"class": "View", "bounds": bounds, "visible": True,
                     "window_id": "w1"}, **fields)

    def _run_app(self, tree):
        def cli(raydo, args, env, timeout):
            if "--screenshot" in args:
                write_png(Path(args[args.index("--screenshot") + 1]), 300, 400,
                          rect=(30, 210, 60, 240))
            result = (settled({"tree": {"nodes": tree}}, 300, 400)
                      if "observe" in args else {})
            return 0, {"ok": True, "status": "pass", "result": result}, "", False

        evidence = {}
        with tempfile.TemporaryDirectory() as tmp, \
                mock.patch.object(mod, "run_cli", side_effect=cli):
            outcome = mod.run_app("raydo", {"name": "x"}, Path("x.apk"),
                                  {"RAYDO_RUNTIME_DIR": tmp}, 30, set(), evidence)
        return outcome, evidence

    def test_blank_text_under_row_and_transparent_overlay_never_works(self):
        outcome, evidence = self._run_app(self._tree(later=[
            self._view("[0,61][300,120]", clickable=True), self._view("[0,0][300,400]")]))
        self.assertEqual(outcome[:2], ("degraded", "TEXT_UNVERIFIED"))
        self.assertEqual(len(evidence["native_text_unchecked"]), 1)

    def test_eight_blank_captions_under_rows_and_overlay_never_work(self):
        tree = self._tree(later=[])
        pi = tree[0]["children"].pop()
        tree[0]["children"] = [
            *(self._view("[10,%d][290,%d]" % (20 * i, 20 * i + 20), text="caption %d" % i)
              for i in range(8)),
            self._view("[0,160][300,199]", clickable=True),
            *(self._view("[0,%d][300,%d]" % (20 * i + 20, 20 * i + 60)) for i in range(8)),
            self._view("[0,0][300,400]"), pi]
        outcome, evidence = self._run_app(tree)
        self.assertEqual(outcome[:2], ("degraded", "TEXT_UNVERIFIED"))
        self.assertEqual(len(evidence["native_text_unchecked"]), 8)

    def test_painted_screen_without_covered_text_still_works(self):
        tree = self._tree(later=[self._view("[0,61][300,120]", clickable=True)])
        del tree[0]["children"][0]
        outcome, evidence = self._run_app(tree)
        self.assertEqual(outcome[0], "works")
        self.assertNotIn("native_text_unchecked", evidence)

    def test_covered_strip_does_not_hide_a_blank_webview(self):
        tree = self._tree()
        tree[0]["children"].append({
            "class": "android.webkit.WebView", "webview": True, "visible": True,
            "bounds": "[0,270][300,400]", "window_id": "w1"})
        result, unchecked = self._judge(tree)
        self.assertEqual(result[:2], ("degraded", "BLANK_WEBVIEW"))
        self.assertIn("WebView rect", result[2])
        self.assertEqual(len(unchecked), 1)


class FakeClock:
    def __init__(self):
        self.now = 0.0
        self.sleeps = []

    def monotonic(self):
        return self.now

    def sleep(self, secs):
        self.sleeps.append(secs)
        self.now += secs


class TargetPollTest(unittest.TestCase):
    PASS = {"ok": True, "status": "pass", "result": {}}

    # Run one app. `observe(n)` returns the envelope of the n-th tree observe.
    def _run(self, observe):
        clock = FakeClock()
        calls = []

        def fake_run_cli(raydo, args, env, timeout):
            calls.append(list(args))
            if args[:2] == ["session", "observe"]:
                if "--screenshot" in args:
                    write_three_band_png(
                        Path(args[args.index("--screenshot") + 1]), 40, 40, rect=(0, 0, 40, 40))
                n = sum(c[:2] == ["session", "observe"] for c in calls)
                return 0, observe(n), "", False
            return 0, self.PASS, "", False

        evidence = {}
        with tempfile.TemporaryDirectory() as tmp, \
                mock.patch.object(mod, "run_cli", side_effect=fake_run_cli), \
                mock.patch.object(mod.time, "monotonic", clock.monotonic), \
                mock.patch.object(mod.time, "sleep", clock.sleep):
            outcome = mod.run_app("raydo", {"name": "x"}, Path("x.apk"),
                                  {"RAYDO_RUNTIME_DIR": tmp}, 30, set(), evidence)
        taps = [c for c in calls if c[:2] == ["session", "tap"]]
        return outcome, evidence, clock, taps

    def _tree(self, visible):
        return {"ok": True, "status": "pass", "result": settled({"tree": {"nodes": [
            {"class": "android.widget.FrameLayout", "bounds": "[0,0][40,40]",
             "visible": visible, "clickable": True}]}}, 40, 40)}

    def test_visible_target_adds_no_wait(self):
        outcome, evidence, clock, taps = self._run(lambda n: self._tree(True))
        self.assertEqual(outcome[0], "works")
        self.assertEqual(clock.sleeps, [])
        self.assertNotIn("target_polls", evidence)
        self.assertEqual(len(taps), 2)

    def test_twire_delayed_target_is_found(self):
        # The target is visible from the 15th observe: 14 polls, 3.5 s.
        outcome, evidence, _clock, taps = self._run(lambda n: self._tree(n >= 15))
        self.assertEqual(outcome[0], "works")
        self.assertEqual((evidence["target_polls"], evidence["target_wait_ms"]), (14, 3500))
        self.assertEqual(len(taps), 2)

    def test_permanent_zero_targets_expires_as_launched(self):
        outcome, evidence, clock, taps = self._run(lambda n: self._tree(False))
        self.assertEqual(outcome, ("launched", "-", "no tappable targets"))
        self.assertEqual(sum(clock.sleeps), mod.TARGET_WAIT_SECS)
        self.assertEqual(evidence["target_wait_ms"], 6000)
        self.assertEqual(taps, [])

    def test_crash_during_poll_is_reported(self):
        crash = {"ok": False, "status": "error",
                 "error": {"code": "APP_CRASHED", "message": "guest died"}}
        outcome, evidence, _clock, _taps = self._run(
            lambda n: self._tree(False) if n < 3 else crash)
        self.assertEqual(outcome[:2], ("crash", "APP_CRASHED"))
        self.assertEqual(evidence["target_polls"], 2)


class SweepTest(unittest.TestCase):
    # Run main() over fake apps. `outcomes` maps an app name to its attempt results.
    def _sweep(self, tmp, outcomes, *flags, environ=None, run_cli=None):
        tmp = Path(tmp)
        rows = ["name\tframework\turl\tsha256\tlicense"]
        for name in outcomes:
            apk = tmp / (name + ".apk")
            apk.write_bytes(name.encode())
            rows.append("%s\tClassic\t%s\t%s\tMIT" % (name, apk, mod.sha256_file(apk)))
        (tmp / "apps.tsv").write_text("\n".join(rows) + "\n")
        (tmp / "raydo").write_text("")
        pending = {name: list(results) for name, results in outcomes.items()}
        envs = []

        def fake_run_app(raydo, entry, apk, env, timeout, pids, evidence):
            envs.append(dict(env))
            result = pending[entry["name"]].pop(0)
            evidence["artifacts_dir"] = "%s-%d" % (entry["name"], len(envs))
            return result, "-" if result == "works" else "NO_FRESH_FRAME", "cause"

        cli = run_cli or (lambda *a: (0, {"ok": True, "status": "pass", "result": {}}, "", False))
        stdout = io.StringIO()
        with mock.patch.object(mod, "REPO", tmp), \
                mock.patch.object(mod, "run_app", side_effect=fake_run_app), \
                mock.patch.object(mod, "run_cli", side_effect=cli), \
                mock.patch.dict(mod.os.environ, environ or {}), redirect_stdout(stdout):
            for key in ("RAYDO_BOOT_IMAGE_CACHE", "RAYDO_ART_BOOT_IMAGE", "RAYDO_SHARED_BOOT_IMAGE"):
                if key not in (environ or {}):
                    mod.os.environ.pop(key, None)
            rc = mod.main(["--raydo", str(tmp / "raydo"), "--manifest", str(tmp / "apps.tsv"),
                           "--json-out", str(tmp / "out.json"), *flags])
        self.assertEqual(rc, 0)
        return json.loads((tmp / "out.json").read_text()), envs, stdout.getvalue()

    # A fake `raydo` that validates or builds the boot image, as `raydo-art` does.
    def _image_cli(self, launches):
        def run_cli(raydo, args, env, timeout):
            result = {}
            if args[0] == "launch":
                image = Path(env["RAYDO_BOOT_IMAGE_CACHE"]) / "fixed-1/x86_64/boot.art"
                state = "hit" if image.is_file() and image.read_bytes() == b"art" else "built"
                launches.append((Path(args[1]).stem, state))
                image.parent.mkdir(parents=True, exist_ok=True)
                image.write_bytes(b"art")
                frames = Path(env["RAYDO_SERVE_ARTIFACTS"]) / str(len(launches)) / "art-frames"
                frames.mkdir(parents=True)
                (frames / "session-exit.json").write_text("{}")
                (frames / "live-session.json").write_text(json.dumps(
                    {"steps": [{"cmd": "ready", "boot_image": {"cache": state}}]}))
                result = {"artifacts_dir": str(frames.parent)}
            return 0, {"ok": True, "status": "pass", "result": result}, "", False
        return run_cli

    def test_sweeps_share_one_warm_boot_image_and_keep_scratch_private(self):
        launches = []
        with tempfile.TemporaryDirectory() as tmp:
            cli = self._image_cli(launches)
            first, envs, _ = self._sweep(
                tmp, {"A": ["works"], "B": ["works"]}, run_cli=cli)
            with mock.patch.object(mod.os, "getpid", return_value=424242):
                second, more, _ = self._sweep(tmp, {"C": ["works"]}, run_cli=cli)
            expected = str(Path(tmp) / ".cache/compat-boot-image")
            self.assertTrue((Path(expected) / "fixed-1/x86_64/boot.art").is_file())
        # One warm-up per sweep. The scratch removal keeps the image for the second.
        self.assertEqual(launches, [("A", "built"), ("C", "hit")])
        self.assertEqual([w["boot_image_cache"] for w in first["boot_image_warmups"]], ["built"])
        self.assertEqual([w["boot_image_cache"] for w in second["boot_image_warmups"]], ["hit"])
        envs += more
        self.assertEqual({e["RAYDO_BOOT_IMAGE_CACHE"] for e in envs}, {expected})
        for key in ("RAYDO_RUNTIME_DIR", "RAYDO_CACHE_DIR", "RAYDO_SERVE_ARTIFACTS"):
            self.assertNotEqual(envs[0][key], envs[-1][key])
            self.assertFalse(envs[0][key].startswith(expected))

    def test_explicit_boot_image_cache_is_kept(self):
        with tempfile.TemporaryDirectory() as tmp:
            explicit = str(Path(tmp) / "mine")
            _doc, envs, _ = self._sweep(
                tmp, {"A": ["works"]}, environ={"RAYDO_BOOT_IMAGE_CACHE": explicit})
        self.assertEqual(envs[0]["RAYDO_BOOT_IMAGE_CACHE"], explicit)

    def test_failed_warmup_is_recorded_and_the_sweep_continues(self):
        def run_cli(raydo, args, env, timeout):
            if args[0] == "launch":
                return 1, {"ok": False, "status": "error",
                           "error": {"code": "APP_CRASHED", "message": "boom"}}, "", False
            return 0, {"ok": True, "status": "pass", "result": {}}, "", False

        with tempfile.TemporaryDirectory() as tmp:
            doc, _envs, _ = self._sweep(tmp, {"A": ["works"]}, run_cli=run_cli)
        warmup, = doc["boot_image_warmups"]
        self.assertEqual((warmup["ok"], warmup["code"]), (False, "APP_CRASHED"))
        self.assertEqual(doc["apps"][0]["result"], "works")

    def test_corrupt_image_is_rebuilt_by_the_warmup(self):
        launches = []
        with tempfile.TemporaryDirectory() as tmp:
            cache = Path(tmp) / ".cache/compat-boot-image"
            image = cache / "fixed-1/x86_64/boot.art"
            image.parent.mkdir(parents=True)
            image.write_bytes(b"")
            (cache / "current.json").write_text(json.dumps({"dir": str(cache / "fixed-1")}))
            self._sweep(tmp, {"A": ["works"], "B": ["works"]}, run_cli=self._image_cli(launches))
        self.assertEqual(launches, [("A", "built")])

    def test_failed_warmup_is_repeated_with_the_next_app(self):
        launches = []
        image_cli = self._image_cli(launches)

        def run_cli(raydo, args, env, timeout):
            if args[0] == "launch" and Path(args[1]).stem == "A":
                return 1, {"ok": False, "status": "error",
                           "error": {"code": "UNSUPPORTED_ABI"}}, "", False
            return image_cli(raydo, args, env, timeout)

        with tempfile.TemporaryDirectory() as tmp:
            doc, _envs, _ = self._sweep(
                tmp, {"A": ["unsupported"], "B": ["works"], "C": ["works"]}, run_cli=run_cli)
        self.assertEqual([(w["apk"], w["code"], w["boot_image_cache"])
                          for w in doc["boot_image_warmups"]],
                         [("A.apk", "UNSUPPORTED_ABI", None), ("B.apk", None, "built")])

    def test_only_the_shared_fixed_image_is_warmed(self):
        for environ, warmups in (
                ({"RAYDO_ART_BOOT_IMAGE": "lz4"}, 0),
                ({"RAYDO_ART_BOOT_IMAGE": "shared-aslr"}, 0),
                ({"RAYDO_SHARED_BOOT_IMAGE": "/image"}, 0),
                ({"RAYDO_ART_BOOT_IMAGE": "shared-fixed"}, 1)):
            launches = []
            with self.subTest(environ=environ), tempfile.TemporaryDirectory() as tmp:
                self._sweep(tmp, {"A": ["works"]}, environ=environ,
                            run_cli=self._image_cli(launches))
                self.assertEqual(len(launches), warmups)

    def test_skipped_and_mismatched_apps_are_reported(self):
        resolve = mod.resolve_apk

        def fake_resolve(entry, apk_dir, fetch):
            problem = {"Missing": "missing locally",
                       "BadFetch": mod.FETCH_SHA_MISMATCH}.get(entry["name"])
            return (None, problem) if problem else resolve(entry, apk_dir, fetch)

        with tempfile.TemporaryDirectory() as tmp, \
                mock.patch.object(mod, "resolve_apk", side_effect=fake_resolve), \
                redirect_stderr(io.StringIO()):
            doc, _envs, out = self._sweep(tmp, {"A": ["works"], "Missing": [], "BadFetch": []})
        self.assertEqual([(a["name"], a["result"], a["code"]) for a in doc["apps"]],
                         [("A", "works", "-"), ("BadFetch", "unsupported", "SHA256_MISMATCH")])
        self.assertEqual(doc["summary"]["skipped"], ["Missing"])
        self.assertEqual(doc["summary"]["final_pass_rate"], 0.5)
        self.assertIn("1/2 works. App hangs: 0.", out)
        self.assertIn("TEXT_UNVERIFIED: 0. Skipped (not in the totals): 1.", out)
        self.assertIn("| BadFetch | Classic | unsupported | SHA256_MISMATCH |", out)

    def test_fetch_with_a_wrong_checksum_is_a_mismatch(self):
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(
                mod.urllib.request, "urlopen", return_value=io.BytesIO(b"wrong")):
            got = mod.resolve_apk({"url": "https://example.test/a.apk", "sha256": "0" * 64},
                                  tmp, True)
        self.assertEqual(got, (None, mod.FETCH_SHA_MISMATCH))

    def test_text_unverified_is_counted_separately(self):
        summary = mod.sweep_summary([
            {"name": "A", "result": "degraded", "code": "TEXT_UNVERIFIED",
             "first_attempt_result": "degraded"},
            {"name": "B", "result": "works", "code": None, "first_attempt_result": "works"}], 0)
        self.assertEqual((summary["text_unverified"], summary["final_works"]), (1, 1))

    def test_boot_image_cache_state_is_recorded_per_row(self):
        with tempfile.TemporaryDirectory() as tmp:
            frames = Path(tmp) / "art-frames"
            frames.mkdir()
            (frames / "session-exit.json").write_text("{}")
            (frames / "live-session.json").write_text(json.dumps(
                {"steps": [{"cmd": "ready", "boot_image": {"cache": "hit"}}]}))
            evidence = {}
            mod.collect_exit_evidence(evidence, {}, tmp)
            self.assertEqual(evidence["boot_image_cache"], "hit")
            (frames / "live-session.json").write_text("{")
            evidence = {}
            mod.collect_exit_evidence(evidence, {}, tmp)
            self.assertNotIn("boot_image_cache", evidence)

    def test_retries_report_first_attempt_and_keep_failures(self):
        with tempfile.TemporaryDirectory() as tmp:
            doc, _envs, out = self._sweep(tmp, {
                "Good": ["works"],
                "Flaky": ["degraded", "crash", "works"],
                "Bad": ["crash", "degraded", "hang"],
                "Once": ["works"],
            }, "--retries", "2")
        self.assertEqual(doc["summary"], {
            "apps": 4, "retries": 2,
            "first_attempt_works": 2, "first_attempt_pass_rate": 0.5,
            "final_works": 3, "final_pass_rate": 0.75, "app_hangs": 0,
            "boot_image_unready": 1, "text_unverified": 0,
            "works_only_after_retry": ["Flaky"], "skipped": [],
        })
        good, flaky, bad, _once = doc["apps"]
        self.assertEqual((good["attempt_count"], good["first_attempt_result"]), (1, "works"))
        self.assertNotIn("failed_attempts", good)
        self.assertEqual((flaky["result"], flaky["first_attempt_result"]), ("works", "degraded"))
        self.assertEqual([a["result"] for a in flaky["failed_attempts"]], ["degraded", "crash"])
        self.assertEqual(len({a["artifacts_dir"] for a in flaky["failed_attempts"]}), 2)
        self.assertEqual((bad["result"], bad["attempt_count"]), ("hang", 3))
        self.assertIn("(attempt 3; first: degraded)", out)
        self.assertIn("First attempt: 2/4 works. After up to 2 retries: 3/4 works.", out)

    def test_default_has_no_retry(self):
        with tempfile.TemporaryDirectory() as tmp:
            doc, envs, _ = self._sweep(tmp, {"Flaky": ["degraded", "works"]})
        self.assertEqual(len(envs), 1)
        self.assertEqual(doc["apps"][0]["result"], "degraded")
        self.assertEqual(doc["summary"]["first_attempt_pass_rate"], 0.0)


class FakeDaemon:
    """Follow engine/serve.rs: a launch outlives its client and registers later."""

    NODE = {"class": "B", "text": "Go", "bounds": "[0,0][40,40]", "visible": True,
            "clickable": True}

    def __init__(self, timeouts, destroy_fails=0):
        self.timeouts = timeouts
        self.destroy_fails = destroy_fails
        self.live = self.pending = None
        self.log = []

    def stop(self, pids, runtime):
        self.live = self.pending = None
        self.log.append("stop")

    def cli(self, raydo, args, env, timeout):
        def reply(**result):
            return 0, {"ok": True, "status": "pass", "result": result}, "", False

        if args[0] == "launch":
            if self.live == args[1]:
                self.log.append("reused")
                return reply(reused_live_session=True)
            if self.timeouts:
                self.timeouts -= 1
                self.pending = args[1]
                self.log.append("timeout")
                return None, None, "", True
            self.live = args[1]
            self.log.append("launch")
            return reply(reused_live_session=False)
        if args[:2] == ["session", "destroy"]:
            if self.destroy_fails:
                self.destroy_fails -= 1
                return None, None, "", True
            self.log.append("destroy" if self.live else "already_absent")
            self.live, self.pending = self.pending, None
            return reply()
        if "--screenshot" in args:
            write_three_band_png(Path(args[args.index("--screenshot") + 1]), 40, 40,
                                 rect=(0, 0, 40, 40))
        if "observe" in args:
            return reply(**settled({"tree": {"nodes": [self.NODE]}}, 40, 40))
        return reply()


class PendingLaunchTest(unittest.TestCase):
    def _sweep(self, daemon, *flags, stop=None, environ=None):
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            (tmp / "A.apk").write_bytes(b"A")
            (tmp / "raydo").write_text("")
            (tmp / "apps.tsv").write_text("h\nA\tC\t%s\t\t\n" % (tmp / "A.apk"))
            with mock.patch.object(mod, "REPO", tmp), \
                    mock.patch.object(mod, "run_cli", daemon.cli), \
                    mock.patch.object(mod, "stop_daemon", stop or daemon.stop), \
                    mock.patch.dict(mod.os.environ, environ or {}), \
                    redirect_stdout(io.StringIO()):
                if not environ:
                    mod.os.environ.pop("RAYDO_ART_BOOT_IMAGE", None)
                mod.os.environ.pop("RAYDO_SHARED_BOOT_IMAGE", None)
                mod.os.environ.pop("RAYDO_BOOT_IMAGE_CACHE", None)
                mod.main(["--raydo", str(tmp / "raydo"), "--manifest", str(tmp / "apps.tsv"),
                          "--json-out", str(tmp / "out.json"), *flags])
            return json.loads((tmp / "out.json").read_text())

    def test_warmup_timeout_does_not_leak_into_the_first_attempt(self):
        daemon = FakeDaemon(timeouts=1)
        doc = self._sweep(daemon)
        self.assertEqual(daemon.log[:3], ["timeout", "stop", "launch"])
        self.assertNotIn("reused", daemon.log)
        self.assertEqual(doc["boot_image_warmups"][0]["code"], "TIMEOUT")

    def test_retry_after_timeout_gets_a_fresh_launch(self):
        daemon = FakeDaemon(timeouts=1)
        doc = self._sweep(daemon, "--retries", "1", environ={"RAYDO_ART_BOOT_IMAGE": "lz4"})
        self.assertEqual(daemon.log[:3], ["timeout", "stop", "launch"])
        self.assertEqual((doc["apps"][0]["first_attempt_result"], doc["apps"][0]["result"]),
                         ("hang", "works"))

    def test_reused_session_fails_the_attempt_and_is_destroyed(self):
        # The restart is disabled here, so only the reuse guard protects the verdict.
        daemon = FakeDaemon(timeouts=1)

        def broken_stop(pids, runtime):
            daemon.live, daemon.pending = daemon.pending, None

        doc = self._sweep(daemon, "--retries", "1", stop=broken_stop,
                          environ={"RAYDO_ART_BOOT_IMAGE": "lz4"})
        app = doc["apps"][0]
        self.assertEqual((app["result"], app["code"]), ("degraded", "SESSION_REUSED"))
        self.assertEqual(daemon.log, ["timeout", "reused", "destroy"])
        self.assertIsNone(app["first_frame_ms"])

    def test_failed_destroy_restarts_the_daemon(self):
        daemon = FakeDaemon(timeouts=0, destroy_fails=1)
        doc = self._sweep(daemon, environ={"RAYDO_ART_BOOT_IMAGE": "lz4"})
        self.assertEqual(daemon.log, ["launch", "stop", "stop"])  # restart, then sweep end
        self.assertEqual(doc["apps"][0]["result"], "works")

    def test_clean_launch_failure_does_not_restart(self):
        self.assertFalse(mod.launch_may_be_pending("APP_CRASHED", False))
        for code, timed_out in (("TIMEOUT", True), ("LAUNCH_TIMEOUT", False),
                                ("NO_JSON", False), ("INTERNAL", False)):
            self.assertTrue(mod.launch_may_be_pending(code, timed_out))

    def test_stop_daemon_finds_only_its_own_unreported_daemon(self):
        def spawn(runtime, *args, program="raydo"):
            return subprocess.Popen(
                [program, "-c", "import time; time.sleep(60)", *args],
                executable=sys.executable,
                env=dict(os.environ, RAYDO_RUNTIME_DIR=str(runtime)))

        with tempfile.TemporaryDirectory() as tmp:
            mine, other = Path(tmp) / "mine", Path(tmp) / "other"
            procs = [spawn(mine, "serve"), spawn(other, "serve"), spawn(mine),
                     spawn(mine, "serve", program="raydo-netd")]
            try:
                self.assertEqual(mod.serve_pids(mine), {procs[0].pid})
                mod.stop_daemon(set(), mine)
                self.assertEqual(procs[0].wait(timeout=5), -signal.SIGTERM)
                self.assertIsNone(procs[1].poll())
                self.assertIsNone(procs[2].poll())
                self.assertIsNone(procs[3].poll())
            finally:
                for proc in procs:
                    proc.kill()
                    proc.wait()


class MainFlowTest(unittest.TestCase):
    """Run main() with a fake `raydo` command. run_app is the real one."""

    BUTTON = {"class": "Button", "text": "Go", "bounds": "[0,0][40,40]", "visible": True,
              "clickable": True, "window_id": "w0"}

    # `reply` is the observe result. `inked` lists the striped rectangles of the screen.
    # `png` replaces that screen with the bytes of a file.
    # `launch(n)` returns the n-th launch reply: a result dict, or "timeout". `error` in the
    # dict makes the launch fail with that code.
    def _main(self, reply=None, inked=(), launch=None, names=("A",), environ=None, flags=(),
              png=None, calls=None, shot_pngs=None, shot_replies=None, settle_retries=0):
        envs, launches = [], []
        shot_calls = [0]
        reply_calls = [0]

        def pixel(x, y):
            for x1, y1, x2, y2 in ((0, 0, 40, 40), *inked):
                if x1 <= x < x2 and y1 <= y < y2 and x % 6 < 3:
                    return (0, 0, 0, 255) if x % 6 else (120, 0, 0, 255)
            return (255, 255, 255, 255)

        def cli(raydo, args, env, timeout):
            if calls is not None:
                calls.append(list(args))
            envs.append(dict(env))
            result = {}
            if args[0] == "launch":
                launches.append(Path(args[1]).stem)
                result = launch(len(launches)) if launch else {}
                if result == "timeout":
                    return None, None, "", True
                state = result.pop("image", None)
                if state:
                    frames = Path(env["RAYDO_SERVE_ARTIFACTS"]) / str(len(launches)) / "art-frames"
                    frames.mkdir(parents=True)
                    (frames / "session-exit.json").write_text("{}")
                    (frames / "live-session.json").write_text(json.dumps(
                        {"steps": [{"boot_image": {"cache": state}}]}))
                    result["artifacts_dir"] = str(frames.parent)
                if "error" in result:
                    return 1, {"ok": False, "status": "error", "error": {
                        "code": result["error"], "details": {
                            "session_exit_path": str(frames / "session-exit.json")}}}, "", False
            elif "observe" in args:
                base = dict(reply or {"tree": {"nodes": [self.BUTTON]}})
                if "--screenshot" in args and shot_replies is not None:
                    index = min(reply_calls[0], len(shot_replies) - 1)
                    base = dict(shot_replies[index])
                    reply_calls[0] += 1
                result = settled(base)
                if "--screenshot" in args:
                    shot = Path(args[args.index("--screenshot") + 1])
                    if shot_pngs is not None:
                        index = min(shot_calls[0], len(shot_pngs) - 1)
                        shot.write_bytes(shot_pngs[index])
                        shot_calls[0] += 1
                    elif png is None:
                        write_pixels_png(shot, 200, 300, pixel)
                    else:
                        shot.write_bytes(png)
            return 0, {"ok": True, "status": "pass", "result": result}, "", False

        out = io.StringIO()
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            (tmp / "raydo").write_text("")
            rows = ["h"]
            for name in names:
                (tmp / (name + ".apk")).write_text(name)
                rows.append("%s\tC\t%s\t\t" % (name, tmp / (name + ".apk")))
            (tmp / "apps.tsv").write_text("\n".join(rows))
            with mock.patch.object(mod, "REPO", tmp), mock.patch.object(mod, "run_cli", cli), \
                    mock.patch.object(mod, "OBSERVATION_SETTLE_RETRIES", settle_retries), \
                    mock.patch.object(mod, "OBSERVATION_SETTLE_POLL_SECS", 0.0), \
                    mock.patch.dict(mod.os.environ, environ or {"RAYDO_ART_BOOT_IMAGE": "lz4"}), \
                    redirect_stdout(out):
                mod.main(["--raydo", str(tmp / "raydo"), "--manifest", str(tmp / "apps.tsv"),
                          "--json-out", str(tmp / "out.json"), *flags])
            doc = json.loads((tmp / "out.json").read_text())
        return doc, launches, envs, out.getvalue()

    # Judge a screen whose reply is one compact page. The page holds only the button.
    def _judge(self, nodes, inked=(), windows=None, truncated=False, tree_path=None, png=None):
        with tempfile.TemporaryDirectory() as tmp:
            full = Path(tmp) / "1.json"
            full.write_text(json.dumps({"nodes": [self.BUTTON, *nodes], "truncated": truncated,
                                        "windows": windows or []}))
            doc, *_ = self._main({
                "tree": {"compact": True, "nodes": [self.BUTTON], "next_cursor": 1},
                "tree_path": tree_path or str(full)}, inked, png=png)
        app = doc["apps"][0]
        return (app["result"], app["code"]), app

    def _node(self, cls, bounds, **fields):
        return dict({"class": cls, "bounds": bounds, "visible": True, "clickable": False,
                     "window_id": "w0"}, **fields)

    def test_content_past_the_compact_page_is_checked(self):
        text = self._node("TextView", "[0,60][100,120]", text="Headline")
        self.assertEqual(self._judge([text])[0], ("degraded", "BLANK_WEBVIEW"))
        self.assertEqual(self._judge([text], [(10, 70, 90, 110)])[0], ("works", "-"))
        web = self._node("android.webkit.WebView", "[0,60][100,200]", webview=True, text="")
        self.assertEqual(self._judge([web])[0], ("degraded", "BLANK_WEBVIEW"))

    def test_minority_uniform_label_on_painted_screen_does_not_false_alarm(self):
        painted_nodes = [
            self._node("TextView", "[10,%d][180,%d]" % (50 + i * 30, 75 + i * 30), text="Row %d" % i)
            for i in range(6)
        ]
        painted_rects = [(15, 55 + i * 30, 175, 70 + i * 30) for i in range(6)]
        hidden_label = self._node("TextView", "[10,250][180,280]", text="Hidden label")
        verdict, app = self._judge([*painted_nodes, hidden_label], painted_rects)
        self.assertEqual(verdict, ("works", "-"))
        self.assertEqual(app["native_uniform_ignored"],
                         ["text 'Hidden label' rect [10,250][180,280]"])
        blank_web = self._node("android.webkit.WebView", "[0,240][200,300]", webview=True, text="")
        self.assertEqual(
            self._judge([*painted_nodes, blank_web], painted_rects)[0],
            ("degraded", "BLANK_WEBVIEW"),
        )
        many_uniform = [
            self._node("TextView", "[10,%d][180,%d]" % (235 + i * 20, 250 + i * 20), text="Blank %d" % i)
            for i in range(3)
        ]
        self.assertEqual(
            self._judge([*painted_nodes, *many_uniform], painted_rects)[0],
            ("degraded", "BLANK_WEBVIEW"),
        )

    def test_incomplete_tree_is_unverified(self):
        self.assertEqual(self._judge([], tree_path="/missing.json")[0],
                         ("degraded", "TEXT_UNVERIFIED"))
        self.assertEqual(self._judge([], truncated=True)[0], ("degraded", "TEXT_UNVERIFIED"))
        self.assertEqual(self._judge([])[0], ("works", "-"))

    def test_uniform_screenshot_is_degraded_not_works(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "uniform.png"
            write_pixels_png(path, 40, 40, lambda x, y: (255, 255, 255, 255))
            node = {"class": "Button", "content_desc": "Go", "bounds": "[0,0][40,40]",
                    "visible": True, "clickable": True, "window_id": "w0"}
            doc, *_ = self._main({"tree": {"nodes": [node]}},
                                 png=path.read_bytes())
        app = doc["apps"][0]
        self.assertEqual((app["result"], app["code"]), ("degraded", "UNIFORM_SCREEN"))

    def test_placeholder_launch_is_reobserved_and_can_work(self):
        calls = []
        doc, *_ = self._main(launch=lambda n: {"placeholder_suspect": True},
                             calls=calls)
        app = doc["apps"][0]
        self.assertEqual((app["result"], app["code"]), ("works", "-"))
        self.assertIs(app.get("second_observation_needed"), True)
        observes = [call for call in calls if call[:2] == ["session", "observe"]]
        self.assertIn("--settle-timeout-ms", observes[0])
        self.assertEqual(observes[0][-2:],
                         ["--settle-timeout-ms", str(mod.PLACEHOLDER_SETTLE_TIMEOUT_MS)])

    def test_placeholder_launch_that_stays_placeholder_is_degraded(self):
        doc, *_ = self._main(
            reply={"placeholder": True, "tree": {"nodes": [self.BUTTON]}},
            launch=lambda n: {"placeholder": True})
        app = doc["apps"][0]
        self.assertEqual((app["result"], app["code"]), ("degraded", "PLACEHOLDER_CONTENT"))
        self.assertIs(app.get("second_observation_needed"), True)

    def test_placeholder_launch_with_blank_or_unsettled_second_observation_is_degraded(self):
        for reply in (
                {"tree": {"nodes": []}},
                {"tree": {"nodes": [self.BUTTON]},
                 "settle": {"settled": False, "reason": "timeout"}}):
            with self.subTest(reply=reply):
                doc, *_ = self._main(reply=reply,
                                     launch=lambda n: {"placeholder_suspect": True})
                app = doc["apps"][0]
                self.assertEqual((app["result"], app["code"]),
                                 ("degraded", "PLACEHOLDER_CONTENT"))
                self.assertIs(app.get("second_observation_needed"), True)

    def test_unsettled_last_observation_is_degraded(self):
        doc, *_ = self._main({"tree": {"nodes": [self.BUTTON]},
                              "settle": {"settled": False, "reason": "animating",
                                         "bound": "timeout"}})
        app = doc["apps"][0]
        self.assertEqual((app["result"], app["code"]),
                         ("degraded", "OBSERVATION_UNSETTLED"))

    def test_unsettled_queue_that_settles_on_reobserve_works(self):
        queue = {"tree": {"nodes": [self.BUTTON]},
                 "settle": {"settled": False, "reason": "queue",
                            "animating": False, "bound": "timeout"}}
        settled_reply = {"tree": {"nodes": [self.BUTTON]}}
        doc, *_ = self._main(shot_replies=[queue, settled_reply], settle_retries=2)
        app = doc["apps"][0]
        self.assertEqual((app["result"], app["code"]), ("works", "-"))
        self.assertNotIn("periodic_queue", app)

    def test_endless_animation_with_bound_frame_still_works(self):
        doc, *_ = self._main({"tree": {"nodes": [self.BUTTON]},
                              "settle": {"settled": False, "reason": "animating",
                                         "animating": True, "bound": "timeout"}})
        app = doc["apps"][0]
        self.assertEqual((app["result"], app["code"]), ("works", "-"))

    def _animated_page(self, *nodes):
        image = self._node("android.widget.ImageView", "[100,100][160,160]")
        reply = {"tree": {"nodes": [*nodes, image]},
                 "settle": {"settled": False, "reason": "queue",
                            "animating": False, "bound": "timeout"}}
        shots = []
        for shift in range(4):
            shot = io.BytesIO()
            with tempfile.NamedTemporaryFile(suffix=".png") as tmp:
                def pixel(x, y, shift=shift):
                    if x < 40 and y < 40 and x % 6 < 3:
                        return (0, 0, 0, 255) if x % 6 else (120, 0, 0, 255)
                    if 110 + shift * 8 <= x < 120 + shift * 8 and 120 <= y < 140:
                        return (0, 0, 0, 255)
                    return (255, 255, 255, 255)
                write_pixels_png(tmp.name, 200, 300, pixel)
                shots.append(Path(tmp.name).read_bytes())
        with mock.patch.object(mod, "ENDLESS_ANIMATION_MIN_SPAN_SECS", 0.0):
            doc, _launches, _envs, out = self._main(reply, shot_pngs=shots)
        return doc["apps"][0], out

    def test_endless_animation_without_a_tap_is_only_launched(self):
        app, _out = self._animated_page()
        self.assertEqual((app["result"], app["code"]), ("launched", "-"))
        self.assertEqual(app["endless_animation"]["frames"], 3)

    def test_unsettled_page_with_only_an_animated_picture_works(self):
        app, out = self._animated_page(self.BUTTON)
        self.assertEqual((app["result"], app["code"]), ("works", "-"))
        self.assertEqual(app["endless_animation"], {
            "node": "android.widget.ImageView",
            "bounds": "[100,100][160,160]",
            "frames": 3,
        })
        self.assertIn("endless animation: android.widget.ImageView [100,100][160,160] (3 frames)",
                      app["cause"])
        self.assertIn("endless animation: android.widget.ImageView", out)

    def test_static_page_with_periodic_app_queue_works(self):
        shottmp = tempfile.NamedTemporaryFile(suffix=".png")
        self.addCleanup(shottmp.close)
        def pixel(x, y):
            if x < 40 and y < 40 and x % 6 < 3:
                return (0, 0, 0, 255) if x % 6 else (120, 0, 0, 255)
            return (255, 255, 255, 255)
        write_pixels_png(shottmp.name, 200, 300, pixel)
        shot = Path(shottmp.name).read_bytes()
        reply = {"tree": {"nodes": [self.BUTTON]},
                 "settle": {"settled": False, "reason": "queue",
                            "animating": False, "bound": "timeout"}}
        with mock.patch.object(mod, "ENDLESS_ANIMATION_MIN_SPAN_SECS", 0.0):
            doc, _launches, _envs, out = self._main(reply, shot_pngs=[shot] * 4)
        app = doc["apps"][0]
        self.assertEqual((app["result"], app["code"]), ("works", "-"))
        self.assertEqual(app["periodic_queue"], {"frames": 3, "reason": "queue"})
        self.assertIn("static UI with periodic app queue (3 frames)", app["cause"])
        self.assertIn("static UI with periodic app queue", out)

    LOW = "[100,200][160,230]"

    def _windows(self, high_nodes, inked, high_z=1, low=()):
        nodes = [self._node("TextView", self.LOW, text="Cancel"), *low,
                 self._node("DecorView", "[20,50][180,290]", window_id="w1", children=[
                     dict(n, window_id="w1") for n in high_nodes])]
        windows = [{"id": "w0", "z": 0, "bounds": [0, 0, 200, 300]},
                   {"id": "w1", "z": high_z, "bounds": [20, 50, 180, 290]}]
        return self._judge(nodes, inked, windows)

    def test_text_under_a_painted_higher_window_is_not_checked(self):
        title = self._node("TextView", "[30,60][120,90]", text="Forecast")
        button = self._node("Button", "[110,250][170,280]", text="Close")
        ink = [(30, 60, 120, 90), (110, 250, 170, 280)]
        # A layout such as ReactSurfaceView is not an image, so it does not own that ink.
        surface = self._node("com.facebook.react.runtime.ReactSurfaceView", "[0,0][200,300]")
        for low in ((), [surface]):
            verdict, app = self._windows([title, button], ink, low=low)
            self.assertEqual(verdict, ("works", "-"))
            self.assertEqual(app["native_text_in_covered_window"],
                             ["text 'Cancel' rect " + self.LOW])

    def test_text_beside_a_card_in_a_transparent_window_is_blank(self):
        def judge(*labels):
            return self._judge(
                [self._node("TextView", "[20,60][160,90]", text="Balance"),
                 self._node("DecorView", "[0,0][200,300]", window_id="w1", children=[
                     dict(label, window_id="w1") for label in labels])],
                [(20, 250, 160, 280)],
                [{"id": "w0", "z": 0, "bounds": [0, 0, 200, 300]},
                 {"id": "w1", "z": 1, "bounds": [0, 0, 200, 300]}])[0]

        sheet = self._node("TextView", "[20,250][160,280]", text="Sheet title")
        pane = self._node("FrameLayout", "[0,0][200,300]", content_desc="Bottom sheet")
        self.assertEqual(judge(sheet), ("degraded", "BLANK_WEBVIEW"))
        self.assertEqual(judge(pane, sheet), ("degraded", "BLANK_WEBVIEW"))

    def test_low_label_under_opaque_card_padding_is_not_blank(self):
        low = self._node("TextView", "[30,55][100,75]", text="Socials")
        high = [self._node("TextView", "[30,80][120,110]", window_id="w1", text="Dialog")]
        nodes = [low, self._node("DecorView", "[20,50][180,290]", window_id="w1",
                                 children=high)]
        windows = [{"id": "w0", "z": 0, "bounds": [0, 0, 200, 300]},
                   {"id": "w1", "z": 1, "bounds": [20, 50, 180, 290]}]

        def card_png(card_color):
            def pixel(x, y):
                if x < 40 and y < 40 and x % 6 < 3:
                    return (0, 0, 0, 255)
                if 20 <= x < 180 and 50 <= y < 290:
                    if 30 <= x < 120 and 80 <= y < 110 and x % 6 < 3:
                        return (0, 0, 0, 255)
                    return card_color
                return (255, 255, 255, 255)
            with tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "card.png"
                write_pixels_png(path, 200, 300, pixel)
                return path.read_bytes()

        verdict, app = self._judge(nodes, windows=windows, png=card_png((128, 128, 128, 255)))
        self.assertEqual(verdict, ("works", "-"))
        self.assertEqual(app["native_text_in_covered_window"],
                         ["text 'Socials' rect [30,55][100,75]"])
        transparent, _app = self._judge(nodes, windows=windows,
                                        png=card_png((255, 255, 255, 255)))
        self.assertEqual(transparent, ("degraded", "BLANK_WEBVIEW"))

    def test_higher_window_without_own_ink_does_not_hide_blank_text(self):
        title = self._node("TextView", "[30,60][120,90]", text="Forecast")
        button = self._node("Button", "[110,250][170,280]", text="Close")
        lower = self._node("TextView", "[30,60][120,90]", text="Lower title")
        ink = [(30, 60, 120, 90)]
        blank = ("degraded", "BLANK_WEBVIEW")
        self.assertEqual(self._windows([], [])[0], blank)
        self.assertEqual(self._windows([self._node("View", "[30,60][120,90]",
                                                   content_desc="Logo")], [])[0], blank)
        # Transparent: the ink under the title belongs to the lower window.
        self.assertEqual(self._windows([title, button], ink, low=[lower])[0], blank)
        image = self._node("android.widget.ImageView", "[0,40][200,300]")
        self.assertEqual(self._windows([title, button], ink, low=[image])[0], blank)
        # The window is not higher. Its own texts are painted.
        ink.append((110, 250, 170, 280))
        self.assertEqual(self._windows([title, button], ink, high_z=-1)[0], blank)

    def _webview(self, over, inked):
        page = self._node("android.view.View", "[40,120][100,150]", text="Page", virtual=True)
        web = self._node("RNCWebView", "[0,60][200,300]", webview=True, text="", children=[page])
        layer = self._node("ReactViewGroup", "[0,0][200,300]")
        return self._judge([dict(layer), web, dict(layer), *over], inked)[0]

    PAGE = (0, 90, 200, 200)

    def test_transparent_layout_containers_do_not_mask_a_painted_page(self):
        self.assertEqual(self._webview([], [self.PAGE]), ("works", "-"))

    def test_hidden_node_does_not_mask_a_painted_page(self):
        for hidden in ({"visible": False}, {"occluded": True}):
            image = self._node("android.widget.ImageView", "[0,0][200,300]", **hidden)
            self.assertEqual(self._webview([image], [self.PAGE]), ("works", "-"))
            self.assertEqual(self._webview([image], []), ("degraded", "BLANK_WEBVIEW"))

    def test_damaged_screenshot_is_a_screenshot_failure(self):
        def chunk(kind, body):
            return (struct.pack(">I", len(body)) + kind + body
                    + struct.pack(">I", zlib.crc32(kind + body) & 0xFFFFFFFF))

        def png(width, height, raw):
            return (b"\x89PNG\r\n\x1a\n"
                    + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
                    + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))

        whole = png(40, 40, b"".join(b"\0" + bytes([x % 2 * 255 for x in range(160)])
                                     for _ in range(40)))
        for name, data in (("cut header", whole[:20]), ("cut data", whole[:-30]),
                           ("missing rows", png(40, 40, (b"\0" + bytes(160)) * 10)),
                           ("no pixels", png(0, 0, b"")), ("empty", b"")):
            with self.subTest(name=name):
                doc, *_ = self._main(png=data)
                self.assertEqual((doc["apps"][0]["result"], doc["apps"][0]["code"]),
                                 ("degraded", "SCREENSHOT_FAILED"))

    def test_blank_page_under_layout_containers_is_degraded(self):
        self.assertEqual(self._webview([], []), ("degraded", "BLANK_WEBVIEW"))

    def test_overlay_paint_is_not_page_text(self):
        card = self._node("CardLayout", "[10,90][190,200]")
        self.assertEqual(self._webview([card], [self.PAGE]), ("degraded", "WEBVIEW_UNVERIFIED"))
        dialog = self._node("FrameLayout", "[0,0][200,300]", window_id="w1")
        self.assertEqual(self._webview([dialog], [self.PAGE]), ("degraded", "WEBVIEW_UNVERIFIED"))
        image = self._node("android.widget.ImageView", "[0,0][200,300]")
        self.assertEqual(self._webview([image], [self.PAGE]), ("degraded", "WEBVIEW_UNVERIFIED"))

    def test_empty_host_and_higher_dialog_content_do_not_hide_visible_page(self):
        page = self._node("android.view.View", "[40,120][100,150]", text="Page", virtual=True)
        web = self._node("RNCWebView", "[0,60][200,300]", webview=True, text="", children=[page])
        host = self._node("com.example.ModalHostView", "[0,0][200,300]")
        label = self._node("TextView", "[120,220][160,250]", window_id="w1", text="Save")
        dialog = self._node("DecorView", "[0,0][200,300]", window_id="w1", children=[label])
        ink = [self.PAGE, (120, 220, 160, 250)]
        self.assertEqual(self._judge([web, host, dialog], ink)[0], ("works", "-"))

    SHARED = {"RAYDO_ART_BOOT_IMAGE": "shared-fixed"}

    def test_attempt_that_builds_the_image_is_a_warmup_and_runs_again(self):
        states = {1: "timeout", 2: {"image": "built"}}
        doc, launches, _envs, _out = self._main(
            launch=lambda n: states.get(n, {"image": "hit"}), names=("A", "B"),
            environ=self.SHARED)
        self.assertEqual(launches, ["A", "A", "A", "B"])
        self.assertEqual([(w["apk"], w["boot_image_cache"], w.get("measured_attempt"))
                          for w in doc["boot_image_warmups"]],
                         [("A.apk", None, None), ("A.apk", "built", True)])
        self.assertEqual([(a["boot_image_cache"], a["attempt_count"]) for a in doc["apps"]],
                         [("hit", 1), ("hit", 1)])

    def test_crash_while_the_image_is_built_stays_the_first_result(self):
        states = {1: "timeout", 2: {"image": "built", "error": "APP_CRASHED"}}
        doc, launches, _envs, _out = self._main(
            launch=lambda n: states.get(n, {"image": "hit"}), environ=self.SHARED)
        app = doc["apps"][0]
        self.assertEqual(launches, ["A", "A", "A"])
        self.assertEqual((app["first_attempt_result"], app["result"], app["attempt_count"]),
                         ("crash", "works", 2))
        self.assertEqual([a["code"] for a in app["failed_attempts"]], ["APP_CRASHED"])
        self.assertEqual((doc["summary"]["first_attempt_works"], doc["summary"]["final_works"],
                          doc["summary"]["works_only_after_retry"]), (0, 1, ["A"]))

    def test_hang_with_a_fallback_image_is_an_app_hang(self):
        doc, *_ = self._main(launch=lambda n: "timeout" if n > 1 else {"image": "fallback"},
                             environ=self.SHARED)
        self.assertNotIn("boot_image_unready", doc["apps"][0])
        self.assertEqual((doc["summary"]["app_hangs"], doc["summary"]["boot_image_unready"]),
                         (1, 0))

    def test_rebuild_runs_again_at_most_once_per_app(self):
        doc, launches, _envs, _out = self._main(
            launch=lambda n: {"image": "built"}, environ=self.SHARED)
        self.assertEqual(launches, ["A", "A", "A"])
        self.assertEqual(doc["apps"][0]["boot_image_cache"], "built")

    def test_timeout_before_the_image_is_ready_is_not_an_app_hang(self):
        doc, _launches, _envs, out = self._main(launch=lambda n: "timeout", environ=self.SHARED)
        self.assertEqual((doc["apps"][0]["result"], doc["apps"][0]["boot_image_unready"]),
                         ("hang", True))
        self.assertEqual((doc["summary"]["app_hangs"], doc["summary"]["boot_image_unready"]),
                         (0, 1))
        self.assertIn("App hangs: 0. Timed out before the boot image was ready: 1.", out)
        doc, *_ = self._main(launch=lambda n: "timeout" if n > 1 else {"image": "hit"},
                             environ=self.SHARED)
        self.assertNotIn("boot_image_unready", doc["apps"][0])
        self.assertEqual((doc["summary"]["app_hangs"], doc["summary"]["boot_image_unready"]),
                         (1, 0))

    def test_inherited_daemon_and_session_variables_are_removed(self):
        inherited = {"RAYDO_SESSION_SOCKET": "/owner.sock", "RAYDO_NO_DAEMON": "1",
                     "RAYDO_ZYGOTE_SESSION": "/owner", "RAYDO_ZYGOTE_SESSION_DATA_DIR": "/owner"}
        doc, _launches, envs, _out = self._main(
            environ=dict(inherited, RAYDO_ART_BOOT_IMAGE="lz4", RAYDO_FONT_DIR="/fonts"))
        self.assertEqual(doc["apps"][0]["result"], "works")
        for env in envs:
            self.assertFalse(set(inherited) & set(env))
            self.assertEqual(env["RAYDO_FONT_DIR"], "/fonts")

    def test_launch_that_keeps_earlier_app_data_is_rejected(self):
        keys = ("reused_live_session", "relaunch", "restarted_finished_task")
        for key in keys:
            with self.subTest(key=key):
                doc, *_ = self._main(launch=lambda n, key=key: {key: True})
                self.assertEqual((doc["apps"][0]["result"], doc["apps"][0]["code"]),
                                 ("degraded", "SESSION_REUSED"))
        doc, *_ = self._main(launch=lambda n: dict.fromkeys(keys, False))
        self.assertEqual(doc["apps"][0]["result"], "works")


class CrashAttributionTest(unittest.TestCase):
    def test_vinyl_warning_before_fatal_prefers_guest_crash_detail(self):
        doc = {
            "guest_exit": 1,
            "outcome": "crash",
            "logd_tail": [
                "W/Resources: failed drawable\njava.lang.RuntimeException: warning only\n"
                "\tat android.content.res.Resources.getDrawable(Resources.java:910)",
                "E/AndroidRuntime: FATAL EXCEPTION: main\nProcess: com.poupa.vinylmusicplayer, PID: 2\n"
                "java.lang.RuntimeException: Unable to create service",
            ],
            "guest_crash_detail": {
                "outcome": "crash",
                "code": "LOOPER_THREW",
                "exception": "java.lang.RuntimeException",
                "message": "java.lang.RuntimeException: Unable to create service",
                "stack": ["android.app.ActivityThread.handleCreateService(ActivityThread.java:4600)"],
                "causes": [{
                    "class": "java.lang.IllegalArgumentException",
                    "message": "bad request for android.media.IAudioService::trackPlayer: no parcelable codec",
                    "stack": ["android.os.Parcel.createExceptionOrNull(Parcel.java:3061)"],
                }],
            },
        }
        ev = {}
        mod.apply_exit_attribution(ev, doc, result="crash")
        self.assertEqual(ev["attribution_source"], "guest_crash_detail")
        self.assertEqual(ev["failure_class"], "java.lang.IllegalArgumentException")
        self.assertEqual(ev["outer_failure_class"], "java.lang.RuntimeException")
        self.assertEqual(ev["top_frame"], "android.os.Parcel.createExceptionOrNull(Parcel.java:3061)")
        self.assertIn("no parcelable codec", ev["failure_message"])
        self.assertEqual(ev["warning_count"], 1)
        self.assertEqual(ev["warnings"][0]["class"], "java.lang.RuntimeException")
        self.assertEqual(ev["warnings"][0]["top_frame"], "android.content.res.Resources.getDrawable(Resources.java:910)")

    def test_jitsi_native_signal_6_and_symbol(self):
        doc = {
            "guest_exit": None,
            "guest_signal": 6,
            "outcome": "crash",
            "native_crash": {
                "signal": 6,
                "signal_name": "SIGABRT",
                "summary": 'SIGABRT (6) in thread 36 "pool-1-thread-1": /apex/com.android.runtime/lib64/bionic/libc.so',
                "frames": [{
                    "index": 0,
                    "map": "/apex/com.android.runtime/lib64/bionic/libc.so",
                    "pc": "00061610",
                    "symbol": "BuildId: fa337969c798946280caa45e2d71a2e7",
                }],
            },
            "logd_tail": [
                "E/logdw: #00 pc 0000000000061610  /apex/com.android.runtime/lib64/bionic/libc.so "
                "(abort+192) (BuildId: fa337969c798946280caa45e2d71a2e7)"
            ],
        }
        ev = {}
        mod.apply_exit_attribution(ev, doc, result="crash")
        self.assertEqual(ev["attribution_source"], "native_crash")
        self.assertEqual(ev["failure_class"], "SIGABRT")
        self.assertEqual(ev["native_signal"], 6)
        self.assertEqual(ev["native_signal_name"], "SIGABRT")
        self.assertEqual(ev["native_symbol"], "abort+192")
        self.assertEqual(ev["top_frame"], "/apex/com.android.runtime/lib64/bionic/libc.so (abort+192)")

    def test_fdroid_acra_getmysessions_followed_by_exit_10(self):
        doc = {
            "guest_exit": 10,
            "guest_signal": None,
            "outcome": "crash",
            "code": "GUEST_EXIT_AFTER_RESUME",
            "guest_crash": None,
            "guest_crash_detail": None,
            "native_crash": None,
            "logd_tail": [
                "E/ACRA: ACRA caught a UnsupportedOperationException for org.fdroid.fdroid\n"
                "java.lang.UnsupportedOperationException: unsupported Android API: android.content.pm.IPackageInstaller code 8 (code 8)\n"
                "\tat android.os.Parcel.createExceptionOrNull(Parcel.java:3069)\n"
                "\tat android.content.pm.IPackageInstaller$Stub$Proxy.getMySessions(IPackageInstaller.java:644)",
                "E/o.f.r.RepoUpdateWorker: Error while running setForeground: java.lang.NullPointerException: null\n"
                "\tat android.os.PowerExemptionManager.<init>(PowerExemptionManager.java:514)",
                "I/: System.exit called, status: 10",
            ],
        }
        ev = {}
        mod.apply_exit_attribution(ev, doc, result="crash")
        self.assertEqual(ev["attribution_source"], "fatal_log")
        self.assertEqual(ev["failure_class"], "java.lang.UnsupportedOperationException")
        self.assertIn("IPackageInstaller code 8", ev["failure_message"])
        self.assertEqual(ev["top_frame"], "android.os.Parcel.createExceptionOrNull(Parcel.java:3069)")
        self.assertEqual(ev["warning_count"], 1)
        self.assertEqual(ev["warnings"][0]["class"], "java.lang.NullPointerException")

    def test_nextcloud_warning_only_has_no_crash_attribution(self):
        doc = {
            "guest_exit": 0,
            "guest_signal": None,
            "outcome": "ok",
            "error_logs": [
                "E/WM-SystemJobScheduler: Unable to schedule {WorkSpec: 123}\n"
                "java.lang.UnsupportedOperationException: no parcelable codec for android.app.job.JobInfo\n"
                "\tat android.os.Parcel.createExceptionOrNull(Parcel.java:3069)",
            ],
        }
        ev = {}
        mod.apply_exit_attribution(ev, doc, result="degraded")
        self.assertNotIn("attribution_source", ev)
        self.assertNotIn("failure_class", ev)
        self.assertNotIn("top_frame", ev)
        self.assertEqual(ev["warning_count"], 1)
        self.assertEqual(ev["warnings"][0]["class"], "java.lang.UnsupportedOperationException")

    def test_unknown_abnormal_exit_is_preserved_without_guessing(self):
        doc = {
            "guest_exit": 42,
            "outcome": "crash",
            "logd_tail": [
                "W/Something: caught\njava.lang.IllegalStateException: nonfatal\n"
                "\tat pkg.Foo.bar(Foo.java:10)",
            ],
        }
        ev = {}
        mod.apply_exit_attribution(ev, doc, result="crash")
        self.assertEqual(ev["attribution_source"], "unknown_exit")
        self.assertNotIn("failure_class", ev)
        self.assertNotIn("top_frame", ev)
        self.assertEqual(ev["failure_message"], "guest exited with status 42")
        self.assertEqual(ev["warning_count"], 1)

    def test_record_envelope_does_not_guess_from_raw_logs(self):
        ev = {}
        envelope = {
            "error": {
                "code": "APP_CRASHED",
                "class": "app_crash",
                "message": "guest crashed",
                "details": {
                    "logd_tail": "W/Noise: java.lang.NullPointerException: ignored\n\tat pkg.Noise.x(Noise.java:1)",
                },
            }
        }
        mod.record_envelope(ev, envelope, "APP_CRASHED", "guest crashed")
        self.assertEqual(ev["error_code"], "APP_CRASHED")
        self.assertNotIn("failure_class", ev)
        self.assertNotIn("top_frame", ev)

        payload = json.dumps({
            "outcome": "crash",
            "code": "LOOPER_THREW",
            "exception": "java.lang.IllegalStateException",
            "message": "boom",
            "stack": ["pkg.App.main(App.java:7)"],
            "causes": [],
        })
        ev2 = {}
        mod.record_envelope(ev2, {
            "error": {"code": "APP_CRASHED", "details": {"reason": "RAYDOLAUNCH " + payload}}
        }, "APP_CRASHED", "guest crashed")
        self.assertEqual(ev2["attribution_source"], "acoslaunch")
        self.assertEqual(ev2["failure_class"], "java.lang.IllegalStateException")
        self.assertEqual(ev2["top_frame"], "pkg.App.main(App.java:7)")

    def test_reclassify_resolves_suffix_preserves_fields_and_matches_live(self):
        exit_doc = {
            "guest_exit": 1,
            "outcome": "crash",
            "cgroup": "peak=256MiB",
            "guest_crash_detail": {
                "exception": "java.lang.RuntimeException",
                "message": "wrap",
                "stack": ["pkg.Wrap.run(Wrap.java:1)"],
                "causes": [{
                    "class": "java.lang.IllegalArgumentException",
                    "message": "root cause",
                    "stack": ["pkg.Root.fail(Root.java:9)"],
                }],
            },
            "logd_tail": [
                "W/Noise: java.io.IOException: warn\n\tat pkg.Warn.x(Warn.java:2)",
            ],
        }
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "evidence"
            exit_file = root / "compat-run/132572/sessions/s_cli-abc/art-frames/session-exit.json"
            exit_file.parent.mkdir(parents=True)
            exit_file.write_text(json.dumps(exit_doc))

            # Online classification via run_app
            live_ev = {}
            def fake_run_cli(raydo, args, env, timeout):
                if args[0] == "inspect":
                    return 0, {"ok": True, "status": "pass", "result": {}}, "", False
                if args[0] == "launch":
                    return 1, {
                        "ok": False,
                        "status": "fail",
                        "error": {
                            "code": "APP_CRASHED",
                            "class": "app_crash",
                            "message": "crashed",
                            "details": {"session_exit_path": str(exit_file)},
                        },
                    }, "", False
                return 0, {"ok": True, "status": "pass", "result": {}}, "", False

            with mock.patch.object(mod, "run_cli", side_effect=fake_run_cli):
                result, code, _ = mod.run_app("raydo", {"name": "demo"}, Path("x.apk"), {}, 30, set(), live_ev)
            self.assertEqual((result, code), ("crash", "APP_CRASHED"))

            # Offline --reclassify using an old hardcoded absolute prefix + stale wrong attribution
            sweep_in = Path(tmp) / "sweep.json"
            out_json = Path(tmp) / "out.json"
            sweep_in.write_text(json.dumps({
                "apps": [{
                    "name": "demo",
                    "sha256": "a" * 64,
                    "result": "crash",
                    "code": "APP_CRASHED",
                    "cause": "original cause",
                    "visual_finding": "kept-verbatim",
                    "first_frame_ms": 1234,
                    "launch_wall_ms": 5678,
                    "peak_rss_mib": 256,
                    "failure_class": "java.io.IOException",
                    "top_frame": "pkg.Warn.x(Warn.java:2)",
                    "session_exit_path": "/old/worktree/.cache/compat-run/132572/sessions/s_cli-abc/art-frames/session-exit.json",
                }]
            }))
            rc = mod.main([
                "--reclassify", str(sweep_in),
                "--evidence-root", str(root),
                "--json-out", str(out_json),
            ])
            self.assertEqual(rc, 0)
            rec = json.loads(out_json.read_text())["apps"][0]
            self.assertEqual(rec["result"], "crash")
            self.assertEqual(rec["sha256"], "a" * 64)
            self.assertEqual(rec["cause"], "original cause")
            self.assertEqual(rec["visual_finding"], "kept-verbatim")
            self.assertEqual(rec["first_frame_ms"], 1234)
            self.assertEqual(rec["launch_wall_ms"], 5678)
            for key in mod.ATTRIBUTION_KEYS:
                self.assertEqual(rec.get(key), live_ev.get(key), "mismatch for %s" % key)

    def test_reclassify_rejects_missing_files_and_duplicate_hashes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "ev"
            root.mkdir()
            sweep = Path(tmp) / "sweep.json"
            out = Path(tmp) / "out.json"
            sweep.write_text(json.dumps({
                "apps": [{
                    "name": "missing",
                    "sha256": "b" * 64,
                    "result": "crash",
                    "session_exit_path": "/old/compat-run/132572/sessions/s_cli-nope/art-frames/session-exit.json",
                }]
            }))
            err = io.StringIO()
            with redirect_stderr(err):
                rc = mod.main(["--reclassify", str(sweep), "--evidence-root", str(root), "--json-out", str(out)])
            self.assertNotEqual(rc, 0)
            self.assertIn("missing exit JSON", err.getvalue())

            sweep.write_text(json.dumps({
                "apps": [
                    {"name": "one", "sha256": "c" * 64, "result": "works",
                     "session_exit_path": "/old/compat-run/132572/sessions/s_1/art-frames/session-exit.json"},
                    {"name": "two", "sha256": "c" * 64, "result": "works",
                     "session_exit_path": "/old/compat-run/132572/sessions/s_2/art-frames/session-exit.json"},
                ]
            }))
            err = io.StringIO()
            with redirect_stderr(err):
                rc = mod.main(["--reclassify", str(sweep), "--evidence-root", str(root), "--json-out", str(out)])
            self.assertNotEqual(rc, 0)
            self.assertIn("duplicate sha256", err.getvalue())

    def test_missing_artifacts_and_sha_mismatch(self):
        ev = {}
        mod.collect_exit_evidence(ev, {"error": {"details": {}}}, "/nonexistent/artifacts", result="crash")
        self.assertNotIn("failure_class", ev)
        self.assertNotIn("attribution_source", ev)

        with tempfile.TemporaryDirectory() as tmp:
            apk = Path(tmp) / "fake.apk"
            apk.write_bytes(b"not the expected apk")
            manifest = Path(tmp) / "apps.tsv"
            manifest.write_text(
                "name\tframework\turl\tsha256\tlicense\n"
                "FakeApp\tClassic\t%s\t%s\tMIT\n" % (apk, "0" * 64)
            )
            out_json = Path(tmp) / "out.json"
            with redirect_stdout(io.StringIO()):
                rc = mod.main([
                    "--raydo", str(Path(tmp) / "no-raydo"),
                    "--manifest", str(manifest),
                    "--json-out", str(out_json),
                ])
            self.assertEqual(rc, 0)
            rec = json.loads(out_json.read_text())["apps"][0]
            self.assertEqual(rec["result"], "unsupported")
            self.assertEqual(rec["code"], "SHA256_MISMATCH")

    def test_manifest_has_50_unique_hashes_and_10_controls(self):
        entries = mod.read_manifest(Path(__file__).resolve().parent / "apps.tsv")
        self.assertEqual(len(entries), 50)
        hashes = [e["sha256"] for e in entries]
        self.assertEqual(len(set(hashes)), 50)
        controls = [e for e in entries if e["sha256"] in mod.ORIGINAL_CONTROL_SHA256S]
        self.assertEqual(len(controls), 10)
        private_rows = [e for e in entries if e.get("license") == "private"]
        self.assertEqual(len(private_rows), 1)
        self.assertEqual(private_rows[0]["sha256"],
                         "649bbc2a10ef9bf5fc94aa14e059f0f1ff067ec35a72bc37ee48e34e20b71d4b")

    def test_help_documents_flags(self):
        buf = io.StringIO()
        with redirect_stdout(buf):
            with self.assertRaises(SystemExit) as ctx:
                mod.main(["--help"])
        self.assertEqual(ctx.exception.code, 0)
        text = buf.getvalue()
        for flag in ("--reclassify", "--evidence-root", "--json-out", "--controls"):
            self.assertIn(flag, text)


if __name__ == "__main__":
    unittest.main()
