#!/usr/bin/env python3
import contextlib
import copy
import hashlib
import importlib.util
import io
import json
import os
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

SCRIPT = Path(__file__).resolve().parent / "run-metrics.py"
spec = importlib.util.spec_from_file_location("run_metrics", SCRIPT)
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)


def hex_sha(text):
    return hashlib.sha256(text.encode()).hexdigest()


def write_fixture_manifest(root):
    root = Path(root)
    (root / "bins/reference").mkdir(parents=True)
    (root / "bins/candidate").mkdir(parents=True)
    (root / "workloads").mkdir(parents=True)
    (root / "bins/reference/acos").write_text("reference-binary")
    (root / "bins/candidate/acos").write_text("candidate-binary")
    (root / "workloads/matrix.json").write_text("fixture-workload")
    workload_sha = hex_sha("fixture-workload")
    manifest = {
        "schema": mod.MODULE_INPUTS_SCHEMA,
        "workload_sha256": workload_sha,
        "workload": {
            "path": "workloads/matrix.json",
            "sha256": workload_sha,
        },
        "inputs": {
            "reference-acos": {
                "path": "bins/reference/acos",
                "sha256": hex_sha("reference-binary"),
            },
            "candidate-acos": {
                "path": "bins/candidate/acos",
                "sha256": hex_sha("candidate-binary"),
            },
        },
        "arms": {
            "matrix": list(mod.MODULE_MATRIX_ARMS),
            "media": list(mod.MODULE_FIRST_USE_ARMS),
            "keystore": list(mod.MODULE_FIRST_USE_ARMS),
        },
    }
    manifest_path = root / "manifest.json"
    manifest_path.write_text(json.dumps(manifest))
    inputs = {
        "reference-acos": {
            "path": str(root / "bins/reference/acos"),
            "sha256": hex_sha("reference-binary"),
        },
        "candidate-acos": {
            "path": str(root / "bins/candidate/acos"),
            "sha256": hex_sha("candidate-binary"),
        },
        "workload": {
            "path": str(root / "workloads/matrix.json"),
            "sha256": workload_sha,
        },
    }
    return manifest, manifest_path, inputs, workload_sha


def fixture_identity(workload_sha):
    return {
        "runner_commit": "a" * 40,
        "runner_sha256": "b" * 64,
        "manifest_sha256": "c" * 64,
        "workload_sha256": workload_sha,
        "binary_sha256s": {"reference-acos": "d" * 64},
        "image": "acos-iso-base",
    }


def container_gate(ok=True, mode="container"):
    return {
        "ok": ok,
        "reasons": [] if ok else ["fixture gate failure"],
        "isolation": {"mode": mode},
    }


def module_args(arm="matrix", batch="1", concurrency=1, reps=1):
    return SimpleNamespace(
        arm=arm, batch=batch, concurrency=concurrency, reps=reps,
        compare=None, baseline_acos=None, phases=None,
        accept_baseline=None, emit_release=None, json=False,
        artifacts="/tmp/acos-mi-fixture-artifacts")


def make_sample(arm, workload_sha, concurrency=1, rep=1):
    return {
        "arm": arm,
        "batch_id": "1",
        "concurrency": concurrency,
        "rep": rep,
        "verdict": "PASS",
        "label": "label-%s" % arm,
        "workload_sha256": workload_sha,
        "timings": {
            "inject_monotonic_ns": 1000,
            "app_monotonic_ns": 1500,
        },
        "pids": [
            {"pid": 100 + i, "start_time": 10 + i, "session": i}
            for i in range(concurrency)
        ],
        "pid_set_complete": True,
        "sessions": [
            {"session": i, "metrics": {"pss_mib": 20.0 + i, "private_mib": 10.0}}
            for i in range(concurrency)
        ],
        "host_costs": {"cpu_ticks": 5, "rss_mib": 3.0},
        "off_work": 0,
        "egress_attempts": 0,
        "failures": [],
    }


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


class ModuleTierParserTest(unittest.TestCase):
    def test_parser_accepts_modules_arguments(self):
        args = mod.build_parser().parse_args([
            "--tier", "modules", "--arm", "matrix", "--batch", "3",
            "--concurrency", "5", "--reps", "4", "--out", "/tmp/x.json"])
        self.assertEqual(args.tier, "modules")
        self.assertEqual(args.arm, "matrix")
        self.assertEqual(args.batch, "3")
        self.assertEqual(args.concurrency, 5)
        self.assertEqual(args.reps, 4)
        self.assertEqual(args.out, "/tmp/x.json")

    def test_parser_rejects_invalid_arm_with_invalid_choice(self):
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            with self.assertRaises(SystemExit) as ctx:
                mod.build_parser().parse_args([
                    "--tier", "modules", "--arm", "invalid"])
        self.assertEqual(ctx.exception.code, 2)
        self.assertIn("invalid choice", stderr.getvalue())

    def test_validate_module_args_accepts_named_arms_and_ranges(self):
        for arm in ("matrix", "media", "keystore"):
            for batch in ("1", "2", "3", "4", "5", "6"):
                if arm != "matrix" and batch not in ("1", "6"):
                    continue
                for concurrency in (1, 5):
                    for reps in (1, 2, 3, 4, 5):
                        self.assertEqual(
                            mod.validate_module_args(module_args(
                                arm=arm, batch=batch,
                                concurrency=concurrency, reps=reps)), [])
        self.assertEqual(mod.validate_module_args(
            module_args(arm="media", batch="batch-a")), [])

    def test_validate_module_args_rejects_bad_values(self):
        cases = [
            (module_args(batch=""), "--batch"),
            (module_args(batch="7"), "--batch"),
            (module_args(concurrency=2), "--concurrency"),
            (module_args(reps=0), "--reps"),
            (module_args(reps=6), "--reps"),
            (module_args(arm="unknown"), "--arm"),
        ]
        for args, needle in cases:
            errors = mod.validate_module_args(args)
            self.assertTrue(errors, msg=str(args))
            self.assertIn(needle, " ".join(errors))
        args = module_args()
        args.compare = "baseline.json"
        self.assertIn("--compare", " ".join(mod.validate_module_args(args)))
        args = module_args()
        args.baseline_acos = "/tmp/acos"
        self.assertIn("--baseline-acos", " ".join(mod.validate_module_args(args)))
        args = module_args()
        args.phases = "cold"
        self.assertIn("--phases", " ".join(mod.validate_module_args(args)))

    def test_host_mode_is_rejected(self):
        for mode in (None, "host", "none"):
            errors = mod.validate_module_isolation(mode=mode)
            self.assertTrue(any("Host mode is rejected" in e for e in errors), errors)
        errors = mod.validate_module_isolation(host_gate=container_gate(mode="host"))
        self.assertTrue(any("Host mode is rejected" in e for e in errors), errors)
        self.assertEqual(
            mod.validate_module_isolation(mode="container",
                                          host_gate=container_gate()), [])
        failed = mod.validate_module_isolation(
            mode="container", host_gate=container_gate(ok=False))
        self.assertTrue(any("host gate failed" in e for e in failed), failed)

    def test_modules_publication_is_refused_even_when_complete(self):
        report = {
            "tier": "modules",
            "errors": [],
            "overall_verdict": "PASS",
            "host_gate": {"ok": True},
            "comparison_summary": {"counts": {}},
            "phases": ["modules"],
            "noisy_phases": [],
            "m11": {"gate_eligible": True},
        }
        args = SimpleNamespace(phases=None, allow_partial_baseline=True)
        for kind in ("accept-baseline", "emit-release"):
            reason = mod.publication_refusal(report, args, kind)
            self.assertIsNotNone(reason)
            self.assertIn("tier modules", reason)

    def test_release_publication_behavior_is_unchanged(self):
        report = {
            "tier": "release",
            "errors": [],
            "overall_verdict": "PASS",
            "host_gate": {"ok": True},
            "comparison_summary": {"counts": {"warn": 0, "regression": 0,
                                              "inconclusive": 0}},
            "phases": ["latency", "cold", "memory", "install",
                       "loop1", "loop5", "loop10"],
            "noisy_phases": [],
            "m11": {"gate_eligible": True},
        }
        args = SimpleNamespace(phases=None, allow_partial_baseline=False)
        self.assertIsNone(mod.publication_refusal(report, args, "accept-baseline"))
        self.assertIsNone(mod.publication_refusal(report, args, "emit-release"))

    def test_main_rejects_modules_in_host_mode(self):
        with tempfile.TemporaryDirectory() as tmp:
            with mock.patch.dict(os.environ, {"ACOS_METRICS_ISOLATION": ""}):
                stderr = io.StringIO()
                with contextlib.redirect_stderr(stderr):
                    rc = mod.main([
                        "--tier", "modules", "--arm", "matrix", "--batch", "1",
                        "--concurrency", "1", "--reps", "1",
                        "--artifacts", tmp, "--out", str(Path(tmp) / "report.json")])
            self.assertEqual(rc, 2)
            self.assertIn("container isolation", stderr.getvalue())


class ModuleManifestTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.manifest, self.manifest_path, self.inputs, self.workload_sha = (
            write_fixture_manifest(self.root))

    def tearDown(self):
        self.tmp.cleanup()

    def test_valid_manifest_and_relative_inputs(self):
        errors, inputs = mod.validate_module_manifest(
            self.manifest, root=self.root, arm="matrix", require_files=True)
        self.assertEqual(errors, [])
        self.assertEqual(inputs["reference-acos"]["sha256"],
                         hex_sha("reference-binary"))
        self.assertTrue(Path(inputs["reference-acos"]["path"]).is_file())

    def test_rejects_absolute_and_traversal_paths(self):
        for bad in ("/etc/passwd", "../outside", "a/../../outside"):
            manifest = copy.deepcopy(self.manifest)
            manifest["inputs"]["reference-acos"]["path"] = bad
            errors, _ = mod.validate_module_manifest(manifest, root=self.root)
            self.assertTrue(errors, bad)
            self.assertTrue(any("relative" in e or ".." in e for e in errors), errors)

    def test_rejects_symlink_escape(self):
        outside = self.root.parent / ("outside-%d" % os.getpid())
        outside.write_text("outside")
        try:
            link = self.root / "escape"
            if link.exists() or link.is_symlink():
                link.unlink()
            link.symlink_to(outside)
            manifest = copy.deepcopy(self.manifest)
            manifest["inputs"]["reference-acos"]["path"] = "escape"
            errors, _ = mod.validate_module_manifest(manifest, root=self.root)
            self.assertTrue(any("escapes" in e for e in errors), errors)
        finally:
            if outside.exists():
                outside.unlink()

    def test_rejects_bad_hashes_and_missing_files(self):
        manifest = copy.deepcopy(self.manifest)
        manifest["workload_sha256"] = "xyz"
        errors, _ = mod.validate_module_manifest(manifest, root=self.root)
        self.assertTrue(any("workload_sha256" in e for e in errors), errors)

        manifest = copy.deepcopy(self.manifest)
        manifest["inputs"]["reference-acos"]["sha256"] = "0" * 64
        errors, _ = mod.validate_module_manifest(manifest, root=self.root)
        self.assertTrue(any("sha256 mismatch" in e for e in errors), errors)

        manifest = copy.deepcopy(self.manifest)
        manifest["inputs"]["reference-acos"]["sha256"] = "not-hex"
        errors, _ = mod.validate_module_manifest(manifest, root=self.root)
        self.assertTrue(any("64 lowercase hex" in e for e in errors), errors)

        manifest = copy.deepcopy(self.manifest)
        manifest["inputs"]["reference-acos"]["path"] = "bins/missing"
        errors, _ = mod.validate_module_manifest(
            manifest, root=self.root, require_files=True)
        self.assertTrue(any("missing file" in e for e in errors), errors)

    def test_rejects_unknown_arm_and_wrong_inventory(self):
        manifest = copy.deepcopy(self.manifest)
        manifest["arms"]["other"] = ["x"]
        errors, _ = mod.validate_module_manifest(manifest, root=self.root)
        self.assertTrue(any("unknown module arm" in e for e in errors), errors)

        manifest = copy.deepcopy(self.manifest)
        manifest["arms"]["matrix"] = list(mod.MODULE_MATRIX_ARMS)[:-1]
        errors, _ = mod.validate_module_manifest(manifest, root=self.root)
        self.assertTrue(any("inventory mismatch" in e for e in errors), errors)

        manifest = copy.deepcopy(self.manifest)
        del manifest["arms"]["media"]
        errors, _ = mod.validate_module_manifest(
            manifest, root=self.root, arm="media")
        self.assertTrue(any("does not define arm" in e for e in errors), errors)

    def test_missing_manifest_is_rejected(self):
        with tempfile.TemporaryDirectory() as empty:
            manifest, path, errors = mod.load_module_manifest(empty, arm="matrix")
        self.assertIsNone(manifest)
        self.assertIn("missing module inputs manifest", " ".join(errors))


class ModuleAggregationTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.manifest, self.manifest_path, self.inputs, self.workload_sha = (
            write_fixture_manifest(self.root))

    def tearDown(self):
        self.tmp.cleanup()

    def build(self, arm="matrix", samples=None, concurrency=1, reps=1,
              batch="1", gate=None, identity=None, errors=None):
        if samples is None:
            samples = [
                make_sample(control, self.workload_sha,
                            concurrency=concurrency, rep=rep)
                for control in mod.MODULE_RUN_ARMS[arm]
                for rep in range(1, reps + 1)
            ]
        return mod.build_module_report(
            module_args(arm=arm, batch=batch, concurrency=concurrency, reps=reps),
            self.manifest,
            gate if gate is not None else container_gate(),
            identity if identity is not None else fixture_identity(self.workload_sha),
            samples, collection_errors=errors)

    def assert_incomplete_with(self, report, needle):
        self.assertFalse(report["complete"])
        self.assertEqual(report["overall_verdict"], "INCONCLUSIVE")
        self.assertEqual(report["exit_code"], 2)
        self.assertTrue(any(needle in e for e in report["errors"]),
                        msg="%r not in %r" % (needle, report["errors"]))

    def test_matrix_complete_with_required_samples(self):
        report = self.build(reps=2, concurrency=5)
        self.assertTrue(report["complete"], report["errors"])
        self.assertEqual(report["schema"], mod.MODULE_SCHEMA)
        self.assertEqual(report["isolation"], "container")
        self.assertEqual(report["batch_id"], "1")
        self.assertEqual(report["errors"], [])
        self.assertEqual(report["off_work"], 0)
        self.assertEqual(report["egress_attempts"], 0)
        self.assertEqual(report["identity"]["workload_sha256"], self.workload_sha)
        self.assertEqual(set(report["arms"]), set(mod.MODULE_MATRIX_ARMS))
        for control in mod.MODULE_MATRIX_ARMS:
            entry = report["arms"][control]
            self.assertTrue(entry["complete"])
            self.assertEqual(entry["valid_samples"], 2)
            self.assertEqual(len(entry["samples"]), 2)
            self.assertTrue(all(s["valid"] for s in entry["samples"]))

    def test_media_and_keystore_first_use_controls_are_separate(self):
        for arm in ("media", "keystore"):
            report = self.build(arm=arm, reps=1, concurrency=1)
            self.assertTrue(report["complete"], report["errors"])
            self.assertEqual(report["arm"], arm)
            self.assertEqual(set(report["arms"]), set(mod.MODULE_FIRST_USE_ARMS))
            self.assertIn("explicit-off", report["arms"])
            self.assertIn("omitted-first-use", report["arms"])
            self.assertIn("explicit-attached", report["arms"])
        matrix = self.build(arm="matrix", reps=1, concurrency=1)
        self.assertNotIn("omitted-first-use", matrix["arms"])

    def test_rejects_host_mode(self):
        report = self.build(gate=container_gate(mode="host"))
        self.assert_incomplete_with(report, "Host mode is rejected")
        self.assertEqual(report["isolation"], "host")

    def test_rejects_incomplete_pid_sets(self):
        base = make_sample("reference", self.workload_sha)
        variants = []
        sample = copy.deepcopy(base)
        sample["pids"] = []
        variants.append(sample)
        sample = copy.deepcopy(base)
        sample["pids"][0].pop("start_time")
        variants.append(sample)
        sample = copy.deepcopy(base)
        sample["pid_set_complete"] = False
        variants.append(sample)
        sample = copy.deepcopy(base)
        sample["pids"].append(dict(sample["pids"][0]))
        variants.append(sample)
        for sample in variants:
            report = self.build(arm="media", samples=[sample])
            self.assert_incomplete_with(report, "incomplete PID set")

    def test_rejects_missing_and_negative_timing(self):
        sample = make_sample("reference", self.workload_sha)
        sample.pop("timings")
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "missing timing")

        sample = make_sample("reference", self.workload_sha)
        sample["timings"] = {
            "inject_monotonic_ns": 2000,
            "app_monotonic_ns": 1000,
        }
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "negative timing")

        sample = make_sample("reference", self.workload_sha)
        sample["timings"].pop("app_monotonic_ns")
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "missing or invalid app_monotonic_ns")

    def test_rejects_bad_workload_hashes(self):
        sample = make_sample("reference", "0" * 64)
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "workload hash mismatch")

        sample = make_sample("reference", "not-a-hash")
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "bad workload hash")

        bad_manifest = copy.deepcopy(self.manifest)
        bad_manifest["workload_sha256"] = "bad"
        report = mod.build_module_report(
            module_args(arm="media"), bad_manifest, container_gate(),
            fixture_identity("bad"),
            [make_sample("pre-auto-unused", "bad")])
        self.assert_incomplete_with(report, "bad workload hash in manifest")

    def test_rejects_failed_verdicts_and_absent_labels(self):
        sample = make_sample("reference", self.workload_sha)
        sample["verdict"] = "FAIL"
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "failed verdict")

        sample = make_sample("reference", self.workload_sha)
        sample["label"] = "  "
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "missing label")

    def test_rejects_mixed_concurrency(self):
        sample = make_sample("reference", self.workload_sha, concurrency=5)
        report = self.build(arm="media", samples=[sample], concurrency=1)
        self.assert_incomplete_with(report, "mixed concurrency")

    def test_rejects_missing_host_costs_and_mixed_host_metrics(self):
        sample = make_sample("reference", self.workload_sha)
        sample.pop("host_costs")
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "missing separate Host costs")

        sample = make_sample("reference", self.workload_sha)
        sample["sessions"][0]["metrics"]["host_costs"] = {"cpu": 1}
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "Host costs must be separate")

    def test_failed_sample_is_not_pooled_into_pass(self):
        samples = [
            make_sample(control, self.workload_sha)
            for control in mod.MODULE_FIRST_USE_ARMS
        ]
        samples[0]["verdict"] = "FAIL"
        report = self.build(arm="media", samples=samples)
        self.assert_incomplete_with(report, "failed verdict")
        self.assertEqual(report["arms"][mod.MODULE_FIRST_USE_ARMS[0]]["valid_samples"], 0)
        self.assertEqual(report["arms"][mod.MODULE_FIRST_USE_ARMS[1]]["valid_samples"], 1)

    def test_missing_required_samples_is_incomplete(self):
        samples = [make_sample(control, self.workload_sha, rep=1)
                   for control in mod.MODULE_MATRIX_ARMS]
        report = self.build(arm="matrix", samples=samples, reps=2)
        self.assertFalse(report["complete"])
        self.assertTrue(any("verified samples" in e for e in report["errors"]),
                        report["errors"])

        report = self.build(arm="media", samples=[])
        self.assert_incomplete_with(report, "no module samples")

    def test_off_work_and_egress_are_summed_and_rejected(self):
        samples = [
            make_sample(control, self.workload_sha)
            for control in mod.MODULE_FIRST_USE_ARMS
        ]
        samples[0]["off_work"] = 2
        samples[1]["egress_attempts"] = 3
        report = self.build(arm="media", samples=samples)
        self.assertEqual(report["off_work"], 2)
        self.assertEqual(report["egress_attempts"], 3)
        self.assert_incomplete_with(report, "off_work is 2")
        self.assert_incomplete_with(report, "egress_attempts is 3")

    def test_validate_module_report_requires_batch_and_identity(self):
        report = self.build(arm="media")
        self.assertEqual(mod.validate_module_report(report), [])
        report["batch_id"] = ""
        report["identity"] = {}
        errors = mod.validate_module_report(report)
        self.assertTrue(any("batch_id" in e for e in errors), errors)
        self.assertTrue(any("identity" in e for e in errors), errors)
        report = self.build(arm="media")
        report["identity"].pop("runner_commit")
        errors = mod.validate_module_report(report)
        self.assertTrue(any("runner_commit" in e for e in errors), errors)

    def test_collection_errors_keep_report_incomplete(self):
        report = self.build(
            arm="media", errors=["module workload sampling is not implemented"])
        self.assert_incomplete_with(report, "module workload sampling")

    def test_empty_identity_is_rejected(self):
        report = self.build(arm="media", identity={})
        self.assert_incomplete_with(report, "missing module identity tuple")


if __name__ == "__main__":
    unittest.main()
