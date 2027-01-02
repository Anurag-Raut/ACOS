#!/usr/bin/env python3
import contextlib
import copy
import hashlib
import importlib.util
import io
import json
import os
import shutil
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

SCRIPT = Path(__file__).resolve().parent / "run-metrics.py"
spec = importlib.util.spec_from_file_location("run_metrics", SCRIPT)
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)

sys.path.insert(0, str(SCRIPT.parent))
import raydo_bench  # noqa: E402

PAD_SCRIPT = SCRIPT.parents[1] / "build/make-large-apk.py"
pad_spec = importlib.util.spec_from_file_location("make_large_apk", PAD_SCRIPT)
pad = importlib.util.module_from_spec(pad_spec)
pad_spec.loader.exec_module(pad)


def hex_sha(text):
    return hashlib.sha256(text.encode()).hexdigest()


def write_fixture_manifest(root):
    root = Path(root)
    (root / "bins/reference").mkdir(parents=True)
    (root / "bins/candidate").mkdir(parents=True)
    (root / "workloads").mkdir(parents=True)
    (root / "bins/reference/raydo").write_text("reference-binary")
    (root / "bins/candidate/raydo").write_text("candidate-binary")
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
            "reference-raydo": {
                "path": "bins/reference/raydo",
                "sha256": hex_sha("reference-binary"),
            },
            "candidate-raydo": {
                "path": "bins/candidate/raydo",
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
        "reference-raydo": {
            "path": str(root / "bins/reference/raydo"),
            "sha256": hex_sha("reference-binary"),
        },
        "candidate-raydo": {
            "path": str(root / "bins/candidate/raydo"),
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
        "binary_sha256s": {"reference-raydo": "d" * 64},
        "image": "raydo-iso-base",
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
        compare=None, baseline_raydo=None, phases=None,
        accept_baseline=None, emit_release=None, json=False,
        wait_host=0,
        artifacts="/tmp/raydo-mi-fixture-artifacts")


def make_sample(arm, workload_sha, concurrency=1, rep=1, mode=None):
    if mode is None:
        mode = "matrix" if arm in mod.MODULE_MATRIX_ARMS else "media"
    expectation = mod._arm_expectation(mode, arm)
    target = mod.MODULE_TARGET_MODULES[mode]
    label = ("gms:microg+spoofed-signature"
             if expectation["fidelity_label"] else "%s:%s" % (target, expectation["profile"]))
    module_entry = {
        "id": target,
        "attached": expectation["attached"],
        "profile": expectation["profile"],
        "label": label,
    }
    if expectation["fidelity_label"]:
        module_entry["fidelity_label"] = expectation["fidelity_label"]
    if expectation["auto"]:
        module_entry["auto"] = expectation["auto"]
    if "installed_packages" in expectation:
        module_entry["installed_packages"] = list(expectation["installed_packages"])
    modules = {target: module_entry}
    timings = {
        "inject_monotonic_ns": 1000,
        "app_monotonic_ns": 1500,
        "phases": {
            "cold": {"start_monotonic_ns": 1000, "end_monotonic_ns": 1200},
            "warm": {"start_monotonic_ns": 1300, "end_monotonic_ns": 1500},
        },
    }
    memory = {
        "pss_mib": 20.0,
        "anonymous_mib": 12.0,
        "shared_mib": 4.0,
        "private_mib": 10.0,
        "pss_anon_mib": 12.0,
        "pss_file_mib": 8.0,
        "pss_shmem_mib": 0.0,
        "rss_mib": 24.0,
    }
    phases = {
        phase: {
            "start_monotonic_ns": timings["phases"][phase]["start_monotonic_ns"],
            "end_monotonic_ns": timings["phases"][phase]["end_monotonic_ns"],
            "samples": 1,
            **memory,
            "cpu_ticks": 5,
            "voluntary_ctxt_switches": 2,
            "wakeups": None,
            "wakeups_unavailable_reason": mod.WAKEUPS_UNAVAILABLE_REASON,
        }
        for phase in mod.MODULE_PHASES
    }
    events = []
    if not expectation["silence"]:
        events = [
            {"kind": "dispatch", "id": "d-%d" % rep, "monotonic_ns": 1100},
            {"kind": "callback", "id": "d-%d" % rep, "monotonic_ns": 1400},
        ]
    pid_metrics = dict(memory)
    pid_metrics.update({
        "cpu_ticks": 5,
        "voluntary_ctxt_switches": 2,
        "nonvoluntary_ctxt_switches": 0,
        "wakeups": None,
        "wakeups_unavailable_reason": mod.WAKEUPS_UNAVAILABLE_REASON,
    })
    return {
        "sample_schema": mod.MODULE_SAMPLE_SCHEMA,
        "mode": mode,
        "arm": arm,
        "batch_id": "1",
        "concurrency": concurrency,
        "rep": rep,
        "requested": {
            "mode": mode,
            "arm": arm,
            "batch_id": "1",
            "concurrency": concurrency,
            "rep": rep,
        },
        "verdict": "PASS",
        "label": "label-%s" % arm,
        "workload_sha256": workload_sha,
        "timings": timings,
        "events": events,
        "phases": phases,
        "modules": modules,
        "network": "off",
        "retries": 0,
        "pids": [
            {
                "pid": 100 + i,
                "start_time": 10 + i,
                "session": i,
                "samples": 2,
                "metrics": dict(pid_metrics, pss_mib=20.0 + i),
            }
            for i in range(concurrency)
        ],
        "pid_set_complete": True,
        "sessions": [
            {
                "session": i,
                "metrics": dict(memory, pss_mib=20.0 + i),
                "lifecycle": {
                    "pss_peak_mib": 20.0 + i,
                    "anonymous_peak_mib": 12.0,
                    "shared_peak_mib": 4.0,
                    "private_peak_mib": 10.0,
                    "cpu_ticks_total": 5,
                    "voluntary_ctxt_switches_total": 2,
                    "wakeups_total": None,
                    "wakeups_unavailable_reason": mod.WAKEUPS_UNAVAILABLE_REASON,
                    "max_processes": 1,
                    "first_seen_ns": 1000,
                    "last_seen_ns": 1500,
                },
            }
            for i in range(concurrency)
        ],
        "host_costs": {
            "cpu_ticks": 5,
            "rss_mib": 3.0,
            "pss_mib": 2.0,
            "voluntary_ctxt_switches": 1,
            "wakeups": None,
            "wakeups_unavailable_reason": mod.WAKEUPS_UNAVAILABLE_REASON,
        },
        "off_work": 0,
        "egress_attempts": 0,
        "failures": [],
    }


def write_fake_proc(proc_root, pid, cgroup_rel, start_time=10, ppid=1,
                    utime=3, stime=2, pss_kib=5120, anon_kib=3072,
                    shared_clean_kib=512, shared_dirty_kib=256,
                    private_clean_kib=1024, private_dirty_kib=2048,
                    rss_kib=6144, voluntary=4, nonvoluntary=0, comm=None):
    p = Path(proc_root) / str(pid)
    p.mkdir(parents=True, exist_ok=True)
    fields = ["S", str(ppid)] + ["0"] * 9
    fields += [str(utime), str(stime), "0", "0", "0", "0", "0", "0",
               str(start_time), "0"]
    (p / "stat").write_text("%d (%s) %s\n"
                            % (pid, comm or ("proc%d" % pid), " ".join(fields)))
    (p / "cgroup").write_text("0::/%s\n" % cgroup_rel.lstrip("/"))
    (p / "smaps_rollup").write_text(
        "Rss: %d kB\nPss: %d kB\nPss_Anon: %d kB\nPss_File: %d kB\n"
        "Pss_Shmem: 0 kB\nShared_Clean: %d kB\nShared_Dirty: %d kB\n"
        "Private_Clean: %d kB\nPrivate_Dirty: %d kB\nAnonymous: %d kB\n"
        % (rss_kib, pss_kib, anon_kib, max(0, pss_kib - anon_kib),
           shared_clean_kib, shared_dirty_kib, private_clean_kib,
           private_dirty_kib, anon_kib))
    (p / "status").write_text(
        "Name:\t%s\nRssAnon:\t%d kB\nvoluntary_ctxt_switches:\t%d\n"
        "nonvoluntary_ctxt_switches:\t%d\n" % (comm or ("proc%d" % pid),
                                                anon_kib, voluntary,
                                                nonvoluntary))


def write_fake_cgroup(cgroup_root, rel, pids, memory_peak=None, pids_peak=None):
    cg = Path(cgroup_root) / rel.lstrip("/")
    cg.mkdir(parents=True, exist_ok=True)
    (cg / "cgroup.procs").write_text("".join("%d\n" % pid for pid in pids))
    if memory_peak is not None:
        (cg / "memory.peak").write_text("%d\n" % memory_peak)
    if pids_peak is not None:
        (cg / "pids.peak").write_text("%d\n" % pids_peak)
    return cg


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
        args.baseline_raydo = "/tmp/raydo"
        self.assertIn("--baseline-raydo", " ".join(mod.validate_module_args(args)))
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
            with mock.patch.dict(os.environ, {"RAYDO_METRICS_ISOLATION": ""}):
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
        self.assertEqual(inputs["reference-raydo"]["sha256"],
                         hex_sha("reference-binary"))
        self.assertTrue(Path(inputs["reference-raydo"]["path"]).is_file())

    def test_rejects_absolute_and_traversal_paths(self):
        for bad in ("/etc/passwd", "../outside", "a/../../outside"):
            manifest = copy.deepcopy(self.manifest)
            manifest["inputs"]["reference-raydo"]["path"] = bad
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
            manifest["inputs"]["reference-raydo"]["path"] = "escape"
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
        manifest["inputs"]["reference-raydo"]["sha256"] = "0" * 64
        errors, _ = mod.validate_module_manifest(manifest, root=self.root)
        self.assertTrue(any("sha256 mismatch" in e for e in errors), errors)

        manifest = copy.deepcopy(self.manifest)
        manifest["inputs"]["reference-raydo"]["sha256"] = "not-hex"
        errors, _ = mod.validate_module_manifest(manifest, root=self.root)
        self.assertTrue(any("64 lowercase hex" in e for e in errors), errors)

        manifest = copy.deepcopy(self.manifest)
        manifest["inputs"]["reference-raydo"]["path"] = "bins/missing"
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
            manifest, path, inputs, errors = mod.load_module_manifest(
                empty, arm="matrix")
        self.assertIsNone(manifest)
        self.assertEqual(inputs, {})
        self.assertIn("missing module inputs manifest", " ".join(errors))

    def test_rejects_manifest_command_hook(self):
        manifest = copy.deepcopy(self.manifest)
        manifest["command"] = "echo passthrough"
        errors, _ = mod.validate_module_manifest(manifest, root=self.root)
        self.assertTrue(any("command hook" in e for e in errors), errors)
        manifest = copy.deepcopy(self.manifest)
        manifest["workload"]["shell"] = True
        errors, _ = mod.validate_module_manifest(manifest, root=self.root)
        self.assertTrue(any("command hook" in e for e in errors), errors)
        manifest = copy.deepcopy(self.manifest)
        manifest["inputs"]["reference-raydo"]["command"] = "sh -c true"
        errors, _ = mod.validate_module_manifest(manifest, root=self.root)
        self.assertTrue(any("command hook" in e for e in errors), errors)

    def test_modules_run_rejects_missing_manifest(self):
        with tempfile.TemporaryDirectory() as empty:
            with mock.patch.object(mod, "MODULE_INPUTS_ROOT", Path(empty)), \
                    mock.patch.dict(os.environ, {"RAYDO_METRICS_ISOLATION": "container"}):
                stderr = io.StringIO()
                with contextlib.redirect_stderr(stderr):
                    rc = mod.main([
                        "--tier", "modules", "--arm", "matrix", "--batch", "1",
                        "--concurrency", "1", "--reps", "1",
                        "--artifacts", empty,
                        "--out", str(Path(empty) / "report.json")])
            self.assertEqual(rc, 2)
            self.assertIn("missing module inputs manifest", stderr.getvalue())

    def test_real_loader_passing_gate_reaches_collection_and_succeeds(self):
        out = self.root / "report-pass.json"
        artifacts = self.root / "artifacts-pass"
        samples = [make_sample(control, self.workload_sha, mode="media")
                   for control in mod.MODULE_FIRST_USE_ARMS]
        with mock.patch.object(mod, "MODULE_INPUTS_ROOT", self.root), \
                mock.patch.object(mod.benchlib, "isolation_mode",
                                  return_value="container"), \
                mock.patch.object(mod, "wait_host",
                                  return_value=container_gate(ok=True)) as gate, \
                mock.patch.object(mod.benchlib, "provenance",
                                  return_value={}), \
                mock.patch.object(mod, "collect_module_samples",
                                  return_value=(samples, [])) as collect, \
                mock.patch.object(mod, "run_module_workload",
                                  side_effect=AssertionError("workload started")) as run_wl:
            with contextlib.redirect_stdout(io.StringIO()), \
                    contextlib.redirect_stderr(io.StringIO()):
                rc = mod.main([
                    "--tier", "modules", "--arm", "media", "--batch", "1",
                    "--concurrency", "1", "--reps", "1",
                    "--artifacts", str(artifacts), "--out", str(out)])
        self.assertEqual(rc, 0)
        self.assertEqual(gate.call_count, 1)
        self.assertEqual(collect.call_count, 1)
        self.assertEqual(run_wl.call_count, 0)
        report = json.loads(out.read_text())
        self.assertTrue(report["complete"], report["errors"])
        self.assertEqual(report["identity"]["workload_sha256"], self.workload_sha)
        self.assertEqual(
            report["identity"]["binary_sha256s"]["reference-raydo"],
            hex_sha("reference-binary"))

    def test_real_loader_failed_gate_stops_before_collection(self):
        out = self.root / "report-fail-gate.json"
        artifacts = self.root / "artifacts-fail-gate"
        with mock.patch.object(mod, "MODULE_INPUTS_ROOT", self.root), \
                mock.patch.object(mod.benchlib, "isolation_mode",
                                  return_value="container"), \
                mock.patch.object(mod, "wait_host",
                                  return_value=container_gate(ok=False)) as gate, \
                mock.patch.object(mod.benchlib, "provenance",
                                  return_value={}), \
                mock.patch.object(mod, "collect_module_samples",
                                  side_effect=AssertionError("collect called")) as collect, \
                mock.patch.object(mod, "run_module_workload",
                                  side_effect=AssertionError("workload started")) as run_wl:
            with contextlib.redirect_stdout(io.StringIO()), \
                    contextlib.redirect_stderr(io.StringIO()):
                rc = mod.main([
                    "--tier", "modules", "--arm", "media", "--batch", "1",
                    "--concurrency", "1", "--reps", "1",
                    "--artifacts", str(artifacts), "--out", str(out)])
        self.assertEqual(rc, 2)
        self.assertEqual(gate.call_count, 1)
        self.assertEqual(collect.call_count, 0)
        self.assertEqual(run_wl.call_count, 0)
        report = json.loads(out.read_text())
        self.assertFalse(report["complete"])
        self.assertEqual(report["overall_verdict"], "INCONCLUSIVE")
        self.assertTrue(any("host gate failed" in e for e in report["errors"]),
                        report["errors"])
        self.assertEqual(report["identity"]["workload_sha256"], self.workload_sha)

    def test_real_loader_invalid_manifest_stops_before_host_gate(self):
        manifest_path = self.root / "manifest.json"
        manifest = json.loads(manifest_path.read_text())
        manifest["workload_sha256"] = "bad"
        manifest_path.write_text(json.dumps(manifest))
        out = self.root / "report-bad-manifest.json"
        artifacts = self.root / "artifacts-bad-manifest"
        stderr = io.StringIO()
        with mock.patch.object(mod, "MODULE_INPUTS_ROOT", self.root), \
                mock.patch.object(mod.benchlib, "isolation_mode",
                                  return_value="container"), \
                mock.patch.object(mod, "wait_host",
                                  side_effect=AssertionError("wait_host called")) as gate, \
                mock.patch.object(mod, "collect_module_samples",
                                  side_effect=AssertionError("collect called")) as collect, \
                mock.patch.object(mod, "run_module_workload",
                                  side_effect=AssertionError("workload started")) as run_wl:
            with contextlib.redirect_stdout(io.StringIO()), \
                    contextlib.redirect_stderr(stderr):
                rc = mod.main([
                    "--tier", "modules", "--arm", "media", "--batch", "1",
                    "--concurrency", "1", "--reps", "1",
                    "--artifacts", str(artifacts), "--out", str(out)])
        self.assertEqual(rc, 2)
        self.assertIn("workload_sha256", stderr.getvalue())
        self.assertEqual(gate.call_count, 0)
        self.assertEqual(collect.call_count, 0)
        self.assertEqual(run_wl.call_count, 0)
        self.assertFalse(out.exists())

    def test_collect_rejects_non_executable_workload(self):
        args = module_args(arm="matrix", batch="1", concurrency=1, reps=1)
        args.artifacts = str(self.root / "artifacts")
        samples, errors = mod.collect_module_samples(
            args, self.manifest, inputs_root=self.root,
            manifest_path=self.manifest_path)
        self.assertEqual(samples, [])
        self.assertTrue(any("not executable" in e for e in errors), errors)

    def test_workload_argv_accepts_only_mi_modes(self):
        argv = mod.module_workload_argv(
            "/workload", mode="media", arm="omitted-first-use", concurrency=5,
            rep=2, batch_id="b1", manifest_path="/manifest.json",
            progress_path="/progress.json", result_path="/result.json")
        self.assertEqual(argv[0], "/workload")
        self.assertEqual(argv[argv.index("--mode") + 1], "media")
        self.assertEqual(argv[argv.index("--arm") + 1], "omitted-first-use")
        self.assertNotIn("shell", argv)
        self.assertNotIn("-c", argv)
        for bad_mode in ("shell", "sh -c", "exec", ""):
            with self.assertRaises(ValueError):
                mod.module_workload_argv(
                    "/workload", mode=bad_mode, arm="matrix", concurrency=1,
                    rep=1, batch_id="b1", manifest_path="/m",
                    progress_path="/p", result_path="/r")
        with self.assertRaises(ValueError):
            mod.module_workload_argv(
                "/workload", mode="matrix", arm="explicit-off", concurrency=1,
                rep=1, batch_id="b1", manifest_path="/m",
                progress_path="/p", result_path="/r")
        with self.assertRaises(ValueError):
            mod.module_workload_argv(
                "/workload", mode="matrix", arm="reference", concurrency=2,
                rep=1, batch_id="b1", manifest_path="/m",
                progress_path="/p", result_path="/r")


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
                make_sample(control, self.workload_sha, mode=arm,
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
        base = make_sample("pre-auto-unused", self.workload_sha)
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
        sample = make_sample("pre-auto-unused", self.workload_sha)
        sample.pop("timings")
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "missing timing")

        sample = make_sample("pre-auto-unused", self.workload_sha)
        sample["timings"] = {
            "inject_monotonic_ns": 2000,
            "app_monotonic_ns": 1000,
        }
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "negative timing")

        sample = make_sample("pre-auto-unused", self.workload_sha)
        sample["timings"].pop("app_monotonic_ns")
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "missing or invalid app_monotonic_ns")

    def test_rejects_bad_workload_hashes(self):
        sample = make_sample("pre-auto-unused", "0" * 64)
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "workload hash mismatch")

        sample = make_sample("pre-auto-unused", "not-a-hash")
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
        sample = make_sample("pre-auto-unused", self.workload_sha)
        sample["verdict"] = "FAIL"
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "failed verdict")

        sample = make_sample("pre-auto-unused", self.workload_sha)
        sample["label"] = "  "
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "missing label")

    def test_rejects_mixed_concurrency(self):
        sample = make_sample("pre-auto-unused", self.workload_sha, concurrency=5)
        report = self.build(arm="media", samples=[sample], concurrency=1)
        self.assert_incomplete_with(report, "mixed concurrency")

    def test_rejects_missing_host_costs_and_mixed_host_metrics(self):
        sample = make_sample("pre-auto-unused", self.workload_sha)
        sample.pop("host_costs")
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "missing separate Host costs")

        sample = make_sample("pre-auto-unused", self.workload_sha)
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

    def test_rejects_retries_and_all_empty_samples(self):
        samples = [
            make_sample(control, self.workload_sha)
            for control in mod.MODULE_FIRST_USE_ARMS
        ]
        samples[0]["retries"] = 2
        report = self.build(arm="media", samples=samples)
        self.assertEqual(report["retries"], 2)
        self.assert_incomplete_with(report, "retries is 2")
        empty = make_sample("pre-auto-unused", self.workload_sha)
        empty["retries"] = -1
        report = self.build(arm="media", samples=[empty])
        self.assert_incomplete_with(report, "missing or invalid retries")

        all_bad = [make_sample(control, self.workload_sha)
                   for control in mod.MODULE_FIRST_USE_ARMS]
        for sample in all_bad:
            sample["pids"] = []
        report = self.build(arm="media", samples=all_bad)
        self.assertFalse(report["complete"])
        for control in mod.MODULE_FIRST_USE_ARMS:
            self.assertEqual(report["arms"][control]["valid_samples"], 0)
        self.assert_incomplete_with(report, "incomplete PID set")

    def test_rejects_recycled_pid_and_duplicate_pid(self):
        sample = make_sample("pre-auto-unused", self.workload_sha)
        recycle = copy.deepcopy(sample["pids"][0])
        recycle["start_time"] += 1
        sample["pids"].append(recycle)
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "recycled PID")

        sample = make_sample("pre-auto-unused", self.workload_sha)
        sample["pids"].append(dict(sample["pids"][0]))
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "duplicate pid/start_time")

    def test_rejects_unpaired_dispatch_callback_and_bad_event_timing(self):
        sample = make_sample("omitted-first-use", self.workload_sha)
        sample["events"] = [{"kind": "dispatch", "id": "d1",
                             "monotonic_ns": 1100}]
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "unpaired dispatch ID")

        sample = make_sample("omitted-first-use", self.workload_sha)
        sample["events"] = [
            {"kind": "callback", "id": "d1", "monotonic_ns": 1100},
            {"kind": "dispatch", "id": "d1", "monotonic_ns": 1200},
        ]
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "unpaired callback ID")

        sample = make_sample("omitted-first-use", self.workload_sha)
        sample["events"] = [
            {"kind": "dispatch", "id": "d1", "monotonic_ns": 1200},
            {"kind": "callback", "id": "d1", "monotonic_ns": 1100},
        ]
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "negative event timing")

        sample = make_sample("pre-auto-unused", self.workload_sha)
        sample["timings"]["phases"]["cold"]["end_monotonic_ns"] = 900
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "negative phase timing")

    def test_rejects_absent_module_wrong_label_and_mode_mismatch(self):
        sample = make_sample("pre-auto-unused", self.workload_sha)
        sample["modules"].pop("media.session")
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "absent module")

        sample = make_sample("pre-auto-unused", self.workload_sha)
        sample["modules"]["media.session"]["label"] = "  "
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "missing module label")

        sample = make_sample("omitted-first-use", self.workload_sha)
        sample["modules"]["media.session"]["label"] = "off"
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "wrong label")

        sample = make_sample("omitted-first-use", self.workload_sha)
        sample["modules"]["media.session"]["profile"] = "off"
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "wrong label")

        sample = make_sample("pre-auto-unused", self.workload_sha)
        sample["mode"] = "matrix"
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "mode mismatch")

        cross = make_sample("candidate-off", self.workload_sha)
        report = self.build(arm="media", samples=[cross])
        self.assert_incomplete_with(report, "unknown or missing arm")

    def test_rejects_empty_phase_metrics_and_shell_field(self):
        sample = make_sample("pre-auto-unused", self.workload_sha)
        sample["phases"]["warm"]["samples"] = 0
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "empty warm phase sample set")

        sample = make_sample("pre-auto-unused", self.workload_sha)
        sample["phases"].pop("warm")
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "missing warm phase metrics")

        sample = make_sample("pre-auto-unused", self.workload_sha)
        sample["command"] = ["sh", "-c", "echo hi"]
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "shell command field")

    def test_empty_identity_is_rejected(self):
        report = self.build(arm="media", identity={})
        self.assert_incomplete_with(report, "missing module identity tuple")

    def test_rejects_all_scripted_matrix_and_swapped_results(self):
        samples = []
        for control in mod.MODULE_MATRIX_ARMS:
            sample = make_sample("reference", self.workload_sha)
            sample["arm"] = control
            sample["requested"]["arm"] = control
            sample["label"] = "label-%s" % control
            samples.append(sample)
        report = self.build(arm="matrix", samples=samples)
        self.assertFalse(report["complete"])
        self.assert_incomplete_with(
            report, "arm candidate-off: module gms attached=True expected False")
        self.assert_incomplete_with(
            report, "arm microg-active: module gms profile='scripted' expected 'microg'")
        self.assertEqual(report["arms"]["candidate-off"]["valid_samples"], 0)
        self.assertEqual(report["arms"]["microg-active"]["valid_samples"], 0)

        sample = make_sample("reference", self.workload_sha)
        sample["arm"] = "scripted-fcm"
        report = self.build(arm="matrix", samples=[sample])
        self.assert_incomplete_with(report, "swapped result")

    def test_rejects_per_arm_state_mismatches(self):
        sample = make_sample("candidate-off", self.workload_sha)
        entry = sample["modules"]["gms"]
        entry["attached"] = True
        entry["profile"] = "scripted"
        entry["label"] = "gms:scripted"
        report = self.build(arm="matrix", samples=[sample])
        self.assert_incomplete_with(
            report, "arm candidate-off: module gms attached=True expected False")

        sample = make_sample("microg-active", self.workload_sha)
        entry = sample["modules"]["gms"]
        entry["profile"] = "scripted"
        entry.pop("fidelity_label", None)
        entry["label"] = "gms:scripted"
        sample["network"] = "on"
        report = self.build(arm="matrix", samples=[sample])
        self.assert_incomplete_with(
            report, "arm microg-active: module gms profile='scripted' expected 'microg'")
        self.assert_incomplete_with(
            report, "arm microg-active: module gms fidelity_label=None expected")
        self.assert_incomplete_with(
            report, "arm microg-active: network state 'on' expected 'off'")

        sample = make_sample("microg-installed-unused", self.workload_sha)
        sample["modules"]["gms"].pop("installed_packages")
        report = self.build(arm="matrix", samples=[sample])
        self.assert_incomplete_with(
            report, "arm microg-installed-unused: module gms installed_packages=None expected")

        sample = make_sample("omitted-first-use", self.workload_sha)
        sample["modules"]["media.session"]["auto"] = "manual"
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(
            report, "arm omitted-first-use: module media.session auto='manual' expected")

        sample = make_sample("explicit-attached", self.workload_sha)
        sample["modules"]["media.session"]["auto"] = mod.MODULE_MEDIA_AUTO
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "unexpected auto reason")

        sample = make_sample("pre-auto-unused", self.workload_sha)
        sample.pop("requested")
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "missing requested invocation")

        sample = make_sample("pre-auto-unused", self.workload_sha)
        sample["requested"].pop("batch_id")
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "missing requested invocation field: batch_id")

    def test_rejects_missing_evidence_and_event_inventory(self):
        sample = make_sample("omitted-first-use", self.workload_sha)
        sample.pop("workload_sha256")
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "bad workload hash")

        sample = make_sample("omitted-first-use", self.workload_sha)
        sample["failures"] = "boom"
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "failures must be a list")

        sample = make_sample("omitted-first-use", self.workload_sha)
        sample.pop("events")
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(report, "missing events array")

        sample = make_sample("omitted-first-use", self.workload_sha)
        sample["events"] = []
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(
            report, "empty events for active arm omitted-first-use")

        sample = make_sample("pre-auto-unused", self.workload_sha)
        sample["events"] = [
            {"kind": "dispatch", "id": "d1", "monotonic_ns": 1100},
            {"kind": "callback", "id": "d1", "monotonic_ns": 1200},
        ]
        report = self.build(arm="media", samples=[sample])
        self.assert_incomplete_with(
            report, "unexpected events for silence arm pre-auto-unused")

    def test_rejects_array_arm_without_type_error(self):
        self.assertIsNone(mod._arm_expectation("media", ["bad"]))
        self.assertIsNone(mod._arm_expectation("media", {"x": 1}))
        sample = make_sample("omitted-first-use", self.workload_sha)
        sample["arm"] = ["not", "a", "string"]
        sample["requested"]["arm"] = ["not", "a", "string"]
        report = self.build(arm="media", samples=[sample])
        self.assertFalse(report["complete"])
        self.assertEqual(report["overall_verdict"], "INCONCLUSIVE")
        self.assertEqual(report["exit_code"], 2)
        self.assertTrue(any("unknown or missing arm" in e
                            for e in report["errors"]), report["errors"])
        self.assertTrue(any("no module expectation for arm" in e
                            for e in report["errors"]), report["errors"])

    def test_host_gate_failure_returns_before_collection(self):
        out = self.root / "report.json"
        artifacts = self.root / "artifacts"
        args = module_args(arm="media", batch="1", concurrency=1, reps=1)
        with mock.patch.object(mod.benchlib, "isolation_mode", return_value="container"), \
                mock.patch.object(mod, "load_module_manifest",
                                  return_value=(self.manifest, self.manifest_path,
                                                self.inputs, [])), \
                mock.patch.object(mod, "wait_host",
                                  return_value=container_gate(ok=False)), \
                mock.patch.object(mod, "module_identity",
                                  return_value=fixture_identity(self.workload_sha)), \
                mock.patch.object(mod.benchlib, "provenance", return_value={}), \
                mock.patch.object(mod, "collect_module_samples",
                                  side_effect=AssertionError("collect called")) as collect, \
                mock.patch.object(mod, "run_module_workload",
                                  side_effect=AssertionError("workload started")) as run_wl:
            with contextlib.redirect_stdout(io.StringIO()):
                rc = mod.run_modules_tier(args, out, artifacts)
        self.assertEqual(rc, 2)
        self.assertEqual(collect.call_count, 0)
        self.assertEqual(run_wl.call_count, 0)
        report = json.loads(out.read_text())
        self.assertFalse(report["complete"])
        self.assertTrue(any("host gate failed" in e for e in report["errors"]),
                        report["errors"])


class ModuleSamplerTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.proc_root = self.root / "proc"
        self.cgroup_root = self.root / "cgroup"
        self.proc_root.mkdir()
        self.cgroup_root.mkdir()
        self.workload_sha = "a" * 64

    def tearDown(self):
        self.tmp.cleanup()

    def sampler(self, cgroups=("bench/s0",), concurrency=1):
        sampler = mod.ModuleSampler(
            cgroup_root=self.cgroup_root, proc_root=self.proc_root,
            interval=0.01)
        sampler.register_sessions(
            [{"session": index, "cgroup": rel}
             for index, rel in enumerate(cgroups)],
            concurrency=concurrency)
        self.assertEqual(sampler.errors, [])
        return sampler

    def result_doc(self, *, mode="media", arm="omitted-first-use",
                   label="label-omitted-first-use", batch_id="b1",
                   concurrency=1, rep=1):
        expectation = mod._arm_expectation(mode, arm)
        target = mod.MODULE_TARGET_MODULES[mode]
        module_entry = {
            "id": target,
            "attached": expectation["attached"],
            "profile": expectation["profile"],
            "label": ("gms:microg+spoofed-signature"
                      if expectation["fidelity_label"]
                      else "%s:%s" % (target, expectation["profile"])),
        }
        if expectation["fidelity_label"]:
            module_entry["fidelity_label"] = expectation["fidelity_label"]
        if expectation["auto"]:
            module_entry["auto"] = expectation["auto"]
        if "installed_packages" in expectation:
            module_entry["installed_packages"] = list(
                expectation["installed_packages"])
        events = []
        if not expectation["silence"]:
            events = [
                {"kind": "dispatch", "id": "d1", "monotonic_ns": 1100},
                {"kind": "callback", "id": "d1", "monotonic_ns": 2400},
            ]
        return {
            "schema": mod.MODULE_RESULT_SCHEMA,
            "mode": mode,
            "arm": arm,
            "batch_id": batch_id,
            "concurrency": concurrency,
            "rep": rep,
            "verdict": "PASS",
            "label": label,
            "workload_sha256": self.workload_sha,
            "timings": {
                "inject_monotonic_ns": 800,
                "app_monotonic_ns": 2600,
                "phases": {
                    "cold": {"start_monotonic_ns": 900,
                             "end_monotonic_ns": 1500},
                    "warm": {"start_monotonic_ns": 1600,
                             "end_monotonic_ns": 2500},
                },
            },
            "events": events,
            "modules": {target: module_entry},
            "network": "off",
            "retries": 0,
            "off_work": 0,
            "egress_attempts": 0,
            "failures": [],
        }

    def build(self, sampler, result, *, mode="media", arm="omitted-first-use",
              batch_id="b1", concurrency=1, rep=1):
        return sampler.build_sample(
            result, mode=mode, arm=arm, batch_id=batch_id, concurrency=concurrency,
            rep=rep, workload_sha256=self.workload_sha)

    def validate(self, sample, *, concurrency=1, mode="media"):
        return mod.validate_module_sample(
            sample, arm=mode, concurrency=concurrency, reps=1,
            workload_sha256=self.workload_sha, batch_id="b1",
            expected_arms=mod.MODULE_RUN_ARMS[mode])

    def test_samples_cgroup_process_metrics_phases_and_host_costs(self):
        write_fake_cgroup(
            self.cgroup_root, "bench/s0", [100],
            memory_peak=16 * 1024 * 1024, pids_peak=3)
        write_fake_proc(
            self.proc_root, 100, "bench/s0", start_time=77, ppid=1,
            utime=3, stime=2, pss_kib=5120, anon_kib=3072,
            shared_clean_kib=512, shared_dirty_kib=256,
            private_clean_kib=1024, private_dirty_kib=2048, voluntary=4,
            nonvoluntary=0)
        write_fake_proc(
            self.proc_root, 300, "host/root", start_time=5, ppid=1,
            utime=10, stime=1, pss_kib=2048, anon_kib=1024, rss_kib=2048,
            shared_clean_kib=0, shared_dirty_kib=0,
            private_clean_kib=512, private_dirty_kib=512, voluntary=6)
        write_fake_proc(
            self.proc_root, 301, "host/child", start_time=6, ppid=300,
            utime=2, stime=1, pss_kib=1024, anon_kib=512, rss_kib=1024,
            shared_clean_kib=0, shared_dirty_kib=0,
            private_clean_kib=256, private_dirty_kib=256, voluntary=2)
        sampler = self.sampler()
        sampler.host_pid = 300

        sampler.sample_once(now_ns=950)
        write_fake_proc(
            self.proc_root, 100, "bench/s0", start_time=77, ppid=1,
            utime=5, stime=2, pss_kib=6144, anon_kib=4096,
            shared_clean_kib=512, shared_dirty_kib=256,
            private_clean_kib=1024, private_dirty_kib=3072, voluntary=5)
        sampler.sample_once(now_ns=1200)
        sampler.sample_once(now_ns=1650)
        write_fake_proc(
            self.proc_root, 100, "bench/s0", start_time=77, ppid=1,
            utime=7, stime=2, pss_kib=8192, anon_kib=4096,
            shared_clean_kib=512, shared_dirty_kib=256,
            private_clean_kib=1024, private_dirty_kib=3072, voluntary=7)
        sampler.sample_once(now_ns=2000)
        self.assertEqual(sampler.errors, [])

        sample = self.build(sampler, self.result_doc())
        self.assertEqual(sample["sample_schema"], mod.MODULE_SAMPLE_SCHEMA)
        self.assertEqual(sample["pids"], [{
            "pid": 100,
            "start_time": 77,
            "session": 0,
            "comm": "proc100",
            "cgroup": "bench/s0",
            "samples": 4,
            "first_seen_ns": 950,
            "last_seen_ns": 2000,
            "metrics": {
                "pss_mib": 8.0,
                "anonymous_mib": 4.0,
                "shared_mib": 0.75,
                "private_mib": 4.0,
                "pss_anon_mib": 4.0,
                "pss_file_mib": 4.0,
                "pss_shmem_mib": 0.0,
                "rss_mib": 6.0,
                "cpu_ticks": 9,
                "voluntary_ctxt_switches": 7,
                "nonvoluntary_ctxt_switches": 0,
                "wakeups": None,
                "wakeups_unavailable_reason": mod.WAKEUPS_UNAVAILABLE_REASON,
            },
        }])
        self.assertTrue(sample["pid_set_complete"])
        session = sample["sessions"][0]
        self.assertEqual(session["metrics"]["pss_mib"], 8.0)
        self.assertEqual(session["metrics"]["anonymous_mib"], 4.0)
        self.assertEqual(session["metrics"]["shared_mib"], 0.75)
        self.assertEqual(session["metrics"]["private_mib"], 4.0)
        self.assertNotIn("cpu_ticks", session["metrics"])
        self.assertNotIn("wakeups", session["metrics"])
        lifecycle = session["lifecycle"]
        self.assertEqual(lifecycle["memory_peak_mib"], 16.0)
        self.assertEqual(lifecycle["pids_peak"], 3)
        self.assertEqual(lifecycle["pss_peak_mib"], 8.0)
        self.assertEqual(lifecycle["max_processes"], 1)
        self.assertEqual(lifecycle["cpu_ticks_total"], 9)
        self.assertEqual(lifecycle["voluntary_ctxt_switches_total"], 7)
        self.assertIsNone(lifecycle["wakeups_total"])
        self.assertEqual(lifecycle["wakeups_unavailable_reason"],
                         mod.WAKEUPS_UNAVAILABLE_REASON)
        self.assertEqual(lifecycle["first_seen_ns"], 950)
        self.assertEqual(lifecycle["last_seen_ns"], 2000)

        cold = sample["phases"]["cold"]
        self.assertEqual(cold["samples"], 2)
        self.assertEqual(cold["pss_mib"], 6.0)
        self.assertEqual(cold["anonymous_mib"], 4.0)
        self.assertEqual(cold["shared_mib"], 0.75)
        self.assertEqual(cold["private_mib"], 4.0)
        self.assertEqual(cold["cpu_ticks"], 2)
        self.assertEqual(cold["voluntary_ctxt_switches"], 1)
        self.assertIsNone(cold["wakeups"])
        self.assertEqual(cold["wakeups_unavailable_reason"],
                         mod.WAKEUPS_UNAVAILABLE_REASON)
        warm = sample["phases"]["warm"]
        self.assertEqual(warm["samples"], 2)
        self.assertEqual(warm["pss_mib"], 8.0)
        self.assertEqual(warm["anonymous_mib"], 4.0)
        self.assertEqual(warm["private_mib"], 4.0)
        self.assertEqual(warm["cpu_ticks"], 2)
        self.assertEqual(warm["voluntary_ctxt_switches"], 2)
        self.assertIsNone(warm["wakeups"])

        host = sample["host_costs"]
        self.assertEqual(host["pids"], 2)
        self.assertEqual(host["pss_mib"], 3.0)
        self.assertEqual(host["rss_mib"], 3.0)
        self.assertEqual(host["cpu_ticks"], 14)
        self.assertEqual(host["voluntary_ctxt_switches"], 8)
        self.assertIsNone(host["wakeups"])
        self.assertEqual(self.validate(sample), [])

    def test_missing_pid_is_rejected(self):
        write_fake_cgroup(self.cgroup_root, "bench/s0", [4242])
        sampler = self.sampler()
        sampler.sample_once(now_ns=1200)
        self.assertTrue(any("missing PID 4242" in e for e in sampler.errors),
                        sampler.errors)
        sample = self.build(sampler, self.result_doc())
        self.assertFalse(sample["pid_set_complete"])
        self.assertEqual(sample["pids"], [])
        errors = self.validate(sample)
        self.assertTrue(any("missing or empty pids" in e for e in errors), errors)

    def test_empty_cgroup_has_incomplete_pid_set(self):
        write_fake_cgroup(self.cgroup_root, "bench/s0", [])
        sampler = self.sampler()
        sampler.sample_once(now_ns=1200)
        sample = self.build(sampler, self.result_doc())
        self.assertFalse(sample["pid_set_complete"])
        errors = self.validate(sample)
        self.assertTrue(any("missing or empty pids" in e for e in errors), errors)

    def test_recycled_pid_is_rejected(self):
        write_fake_cgroup(self.cgroup_root, "bench/s0", [100])
        write_fake_proc(self.proc_root, 100, "bench/s0", start_time=10)
        sampler = self.sampler()
        sampler.sample_once(now_ns=1200)
        write_fake_proc(self.proc_root, 100, "bench/s0", start_time=11)
        sampler.sample_once(now_ns=1600)
        self.assertTrue(any("recycled PID 100" in e for e in sampler.errors),
                        sampler.errors)
        sample = self.build(sampler, self.result_doc())
        self.assertFalse(sample["pid_set_complete"])
        self.assertEqual(sample["pids"][0]["start_time"], 10)
        self.assertEqual(sample["pids"][0]["samples"], 1)

    def test_duplicate_pid_is_rejected(self):
        write_fake_cgroup(self.cgroup_root, "bench/s0", [100, 100])
        write_fake_proc(self.proc_root, 100, "bench/s0", start_time=10)
        sampler = self.sampler()
        sampler.sample_once(now_ns=1200)
        self.assertTrue(any("duplicate PID 100 in Session 0" in e
                            for e in sampler.errors), sampler.errors)
        self.assertFalse(self.build(sampler, self.result_doc())["pid_set_complete"])

    def test_duplicate_pid_across_sessions_is_rejected(self):
        write_fake_cgroup(self.cgroup_root, "bench/s0", [100])
        write_fake_cgroup(self.cgroup_root, "bench/s1", [100])
        write_fake_proc(self.proc_root, 100, "bench/s0", start_time=10)
        sampler = self.sampler(cgroups=("bench/s0", "bench/s1"), concurrency=2)
        sampler.sample_once(now_ns=1200)
        self.assertTrue(any("duplicate PID 100 across Session cgroups" in e
                            for e in sampler.errors), sampler.errors)

    def test_wrong_cgroup_membership_is_rejected(self):
        write_fake_cgroup(self.cgroup_root, "bench/s0", [100])
        write_fake_proc(self.proc_root, 100, "bench/other", start_time=10)
        sampler = self.sampler()
        sampler.sample_once(now_ns=1200)
        self.assertTrue(any("is not in Session 0 cgroup" in e
                            for e in sampler.errors), sampler.errors)
        self.assertEqual(self.build(sampler, self.result_doc())["pids"], [])

    def test_register_rejects_escaping_cgroup_path(self):
        sampler = mod.ModuleSampler(
            cgroup_root=self.cgroup_root, proc_root=self.proc_root)
        sampler.register_sessions(
            [{"session": 0, "cgroup": "../outside"}], concurrency=1)
        self.assertTrue(any("escapes" in e for e in sampler.errors), sampler.errors)

    def test_poll_progress_registers_session_cgroups(self):
        write_fake_cgroup(self.cgroup_root, "bench/s0", [100])
        write_fake_proc(self.proc_root, 100, "bench/s0", start_time=10)
        progress = self.root / "progress.json"
        progress.write_text(json.dumps({
            "sessions": [{"session": 0,
                          "cgroup": str(self.cgroup_root / "bench/s0")}]
        }))
        sampler = mod.ModuleSampler(
            cgroup_root=self.cgroup_root, proc_root=self.proc_root)
        self.assertTrue(sampler.poll_progress(progress, concurrency=1))
        for now in (950, 1200, 1650, 2000):
            sampler.sample_once(now_ns=now)
        self.assertEqual(sampler.errors, [])
        sample = self.build(sampler, self.result_doc())
        self.assertTrue(sample["pid_set_complete"])
        self.assertEqual(self.validate(sample), [])

    def valid_sampler(self, *, utime=3, stime=2, voluntary=4,
                      nonvoluntary=0, start_time=10, pid=100):
        write_fake_cgroup(self.cgroup_root, "bench/s0", [pid])
        write_fake_proc(self.proc_root, pid, "bench/s0",
                        start_time=start_time, utime=utime, stime=stime,
                        voluntary=voluntary, nonvoluntary=nonvoluntary)
        sampler = self.sampler()
        for now in (950, 1200, 1650, 2000):
            sampler.sample_once(now_ns=now)
        self.assertEqual(sampler.errors, [])
        return sampler

    def test_raw_result_validation_and_no_hash_backfill(self):
        sampler = self.valid_sampler()
        result = self.result_doc()
        result.pop("workload_sha256")
        result["failures"] = "boom"
        result["events"] = []
        sample = self.build(sampler, result)
        self.assertIsNone(sample["workload_sha256"])
        self.assertTrue(any("missing workload_sha256" in f
                            for f in sample["failures"]), sample["failures"])
        self.assertTrue(any("failures must be a list" in f
                            for f in sample["failures"]), sample["failures"])
        errors = self.validate(sample)
        self.assertTrue(any("empty events for active arm" in e
                            for e in errors), errors)

        result = self.result_doc()
        result.pop("arm")
        result.pop("network")
        errors = mod.validate_raw_module_result(
            result, mode="media", arm="omitted-first-use", batch_id="b1",
            concurrency=1, rep=1, workload_sha256=self.workload_sha)
        self.assertTrue(any("missing invocation field: arm" in e
                            for e in errors), errors)
        self.assertTrue(any("missing network state" in e
                            for e in errors), errors)

        sampler = self.valid_sampler()
        sample = sampler.build_sample(
            self.result_doc(), mode="media", arm="omitted-first-use",
            batch_id="b1", concurrency=1, rep=1,
            workload_sha256=self.workload_sha,
            expected_hashes={"apk_sha256": "a" * 64})
        self.assertNotIn("apk_sha256", sample)
        self.assertTrue(any("missing apk_sha256" in f
                            for f in sample["failures"]), sample["failures"])

    def test_wakeups_unavailable_and_involuntary_separate(self):
        write_fake_cgroup(self.cgroup_root, "bench/s0", [100])
        write_fake_proc(self.proc_root, 100, "bench/s0", start_time=10,
                        utime=3, stime=2, voluntary=3, nonvoluntary=99)
        sampler = self.sampler()
        sampler.sample_once(now_ns=950)
        write_fake_proc(self.proc_root, 100, "bench/s0", start_time=10,
                        utime=5, stime=3, voluntary=7, nonvoluntary=150)
        sampler.sample_once(now_ns=1200)
        write_fake_proc(self.proc_root, 100, "bench/s0", start_time=10,
                        utime=6, stime=4, voluntary=9, nonvoluntary=200)
        sampler.sample_once(now_ns=1650)
        write_fake_proc(self.proc_root, 100, "bench/s0", start_time=10,
                        utime=7, stime=5, voluntary=11, nonvoluntary=260)
        sampler.sample_once(now_ns=2000)
        self.assertEqual(sampler.errors, [])
        sample = self.build(sampler, self.result_doc())
        metrics = sample["pids"][0]["metrics"]
        self.assertEqual(metrics["cpu_ticks"], 12)
        self.assertEqual(metrics["voluntary_ctxt_switches"], 11)
        self.assertEqual(metrics["nonvoluntary_ctxt_switches"], 260)
        self.assertIsNone(metrics["wakeups"])
        self.assertEqual(metrics["wakeups_unavailable_reason"],
                         mod.WAKEUPS_UNAVAILABLE_REASON)
        self.assertEqual(sample["phases"]["cold"]["voluntary_ctxt_switches"], 4)
        self.assertEqual(sample["phases"]["warm"]["voluntary_ctxt_switches"], 2)
        self.assertEqual(sample["phases"]["warm"]["cpu_ticks"], 2)
        self.assertIsNone(sample["phases"]["warm"]["wakeups"])
        lifecycle = sample["sessions"][0]["lifecycle"]
        self.assertEqual(lifecycle["voluntary_ctxt_switches_total"], 11)
        self.assertIsNone(lifecycle["wakeups_total"])
        self.assertIsNone(sample["host_costs"]["wakeups"])
        self.assertEqual(self.validate(sample), [])

        bad = copy.deepcopy(sample)
        bad["pids"][0]["metrics"]["wakeups"] = 260
        self.assertTrue(any("wakeups must be null/unavailable at entry 0" in e
                            for e in self.validate(bad)))
        bad = copy.deepcopy(sample)
        bad["phases"]["warm"]["wakeups"] = 2
        self.assertTrue(any("invalid warm phase wakeups: 2" in e
                            for e in self.validate(bad)))
        bad = copy.deepcopy(sample)
        bad["sessions"][0]["lifecycle"]["wakeups_total"] = 260
        self.assertTrue(any("per-Session wakeups_total must be null/unavailable" in e
                            for e in self.validate(bad)))
        bad = copy.deepcopy(sample)
        bad["host_costs"]["wakeups"] = 1
        self.assertTrue(any("Host wakeups must be null/unavailable" in e
                            for e in self.validate(bad)))

    def test_phase_delta_excludes_pre_phase_cpu(self):
        write_fake_cgroup(self.cgroup_root, "bench/s0", [100])
        write_fake_proc(self.proc_root, 100, "bench/s0", start_time=10,
                        utime=0, stime=0, voluntary=0)
        sampler = self.sampler()
        sampler.sample_once(now_ns=950)
        write_fake_proc(self.proc_root, 100, "bench/s0", start_time=10,
                        utime=60, stime=40, voluntary=10)
        sampler.sample_once(now_ns=1200)
        sampler.sample_once(now_ns=1650)
        sampler.sample_once(now_ns=2000)
        self.assertEqual(sampler.errors, [])
        sample = self.build(sampler, self.result_doc())
        self.assertEqual(sample["phases"]["cold"]["cpu_ticks"], 100)
        self.assertEqual(sample["phases"]["warm"]["cpu_ticks"], 0)
        self.assertEqual(sample["phases"]["warm"]["voluntary_ctxt_switches"], 0)
        self.assertEqual(sample["sessions"][0]["lifecycle"]["cpu_ticks_total"], 100)
        self.assertEqual(self.validate(sample), [])

    def test_lifecycle_sums_exited_process_totals(self):
        write_fake_cgroup(self.cgroup_root, "bench/s0", [100])
        write_fake_proc(self.proc_root, 100, "bench/s0", start_time=10,
                        utime=30, stime=20, voluntary=5)
        sampler = self.sampler()
        sampler.sample_once(now_ns=950)
        sampler.sample_once(now_ns=1200)
        write_fake_cgroup(self.cgroup_root, "bench/s0", [200])
        write_fake_proc(self.proc_root, 200, "bench/s0", start_time=20,
                        utime=20, stime=30, pss_kib=8192, anon_kib=4096,
                        voluntary=7)
        sampler.sample_once(now_ns=1650)
        sampler.sample_once(now_ns=2000)
        self.assertEqual(sampler.errors, [])
        sample = self.build(sampler, self.result_doc())
        self.assertEqual(len(sample["pids"]), 2)
        lifecycle = sample["sessions"][0]["lifecycle"]
        self.assertEqual(lifecycle["cpu_ticks_total"], 100)
        self.assertEqual(lifecycle["voluntary_ctxt_switches_total"], 12)
        self.assertEqual(lifecycle["pss_peak_mib"], 8.0)
        self.assertEqual(lifecycle["max_processes"], 1)
        self.assertEqual(self.validate(sample), [])

    def test_phase_coverage_requires_concurrent_complete_ticks(self):
        write_fake_cgroup(self.cgroup_root, "bench/s0", [100])
        write_fake_proc(self.proc_root, 100, "bench/s0", start_time=10)
        sampler = mod.ModuleSampler(
            cgroup_root=self.cgroup_root, proc_root=self.proc_root,
            interval=0.01)
        sampler.sample_once(now_ns=1000)
        self.assertEqual(sampler.ticks, [])
        self.assertFalse(sampler.errors)
        sampler.register_sessions(
            [{"session": 0, "cgroup": "bench/s0"}], concurrency=1)
        for now in (950, 1200, 1650, 2000):
            sampler.sample_once(now_ns=now)
        self.assertEqual(sampler.errors, [])
        self.assertEqual(len(sampler.ticks), 4)
        sample = self.build(sampler, self.result_doc())
        self.assertEqual(sample["phases"]["cold"]["samples"], 2)
        self.assertEqual(sample["phases"]["warm"]["samples"], 2)

        write_fake_cgroup(self.cgroup_root, "bench/s0", [])
        write_fake_proc(self.proc_root, 100, "bench/s0", start_time=10)
        sampler = self.sampler()
        sampler.sample_once(now_ns=950)
        sampler.sample_once(now_ns=1200)
        write_fake_cgroup(self.cgroup_root, "bench/s0", [100])
        sampler.sample_once(now_ns=1650)
        sampler.sample_once(now_ns=2000)
        self.assertEqual(sampler.errors, [])
        sample = self.build(sampler, self.result_doc())
        self.assertEqual(sample["phases"]["cold"]["samples"], 0)
        self.assertEqual(sample["phases"]["warm"]["samples"], 2)
        errors = self.validate(sample)
        self.assertTrue(any("empty cold phase sample set" in e
                            for e in errors), errors)

        write_fake_cgroup(self.cgroup_root, "bench/s0", [100])
        write_fake_cgroup(self.cgroup_root, "bench/s1", [])
        write_fake_proc(self.proc_root, 100, "bench/s0", start_time=10)
        sampler = self.sampler(cgroups=("bench/s0", "bench/s1"),
                               concurrency=2)
        sampler.sample_once(now_ns=950)
        sampler.sample_once(now_ns=1200)
        write_fake_cgroup(self.cgroup_root, "bench/s1", [200])
        write_fake_proc(self.proc_root, 200, "bench/s1", start_time=20)
        sampler.sample_once(now_ns=1650)
        sampler.sample_once(now_ns=2000)
        self.assertEqual(sampler.errors, [])
        sample = self.build(sampler, self.result_doc(concurrency=2),
                            concurrency=2)
        self.assertEqual(sample["phases"]["cold"]["samples"], 0)
        self.assertEqual(sample["phases"]["warm"]["samples"], 2)
        errors = self.validate(sample, concurrency=2)
        self.assertTrue(any("empty cold phase sample set" in e
                            for e in errors), errors)

    def test_single_complete_tick_phase_counters_are_incomplete(self):
        write_fake_cgroup(self.cgroup_root, "bench/s0", [100])
        write_fake_proc(self.proc_root, 100, "bench/s0", start_time=10,
                        utime=4, stime=3, voluntary=6)
        sampler = self.sampler()
        sampler.sample_once(now_ns=1200)
        sampler.sample_once(now_ns=1650)
        sampler.sample_once(now_ns=2000)
        self.assertEqual(sampler.errors, [])
        sample = self.build(sampler, self.result_doc())
        cold = sample["phases"]["cold"]
        self.assertEqual(cold["samples"], 1)
        self.assertFalse(cold["counters_complete"])
        self.assertIsNone(cold["cpu_ticks"])
        self.assertIsNone(cold["voluntary_ctxt_switches"])
        warm = sample["phases"]["warm"]
        self.assertTrue(warm["counters_complete"])
        self.assertEqual(warm["cpu_ticks"], 0)
        self.assertEqual(warm["voluntary_ctxt_switches"], 0)
        errors = self.validate(sample)
        self.assertTrue(any("incomplete cold phase counter coverage" in e
                            for e in errors), errors)
        self.assertTrue(any("invalid cold phase cpu_ticks" in e
                            for e in errors), errors)

    def test_process_turnover_phase_counters_are_incomplete(self):
        write_fake_cgroup(self.cgroup_root, "bench/s0", [100])
        write_fake_proc(self.proc_root, 100, "bench/s0", start_time=10,
                        utime=1, stime=1, voluntary=1)
        sampler = self.sampler()
        sampler.sample_once(now_ns=950)
        write_fake_cgroup(self.cgroup_root, "bench/s0", [200])
        write_fake_proc(self.proc_root, 200, "bench/s0", start_time=20,
                        utime=5, stime=5, voluntary=5)
        sampler.sample_once(now_ns=1200)
        sampler.sample_once(now_ns=1650)
        sampler.sample_once(now_ns=2000)
        self.assertEqual(sampler.errors, [])
        sample = self.build(sampler, self.result_doc())
        cold = sample["phases"]["cold"]
        self.assertEqual(cold["samples"], 2)
        self.assertFalse(cold["counters_complete"])
        self.assertIsNone(cold["cpu_ticks"])
        self.assertIsNone(cold["voluntary_ctxt_switches"])
        warm = sample["phases"]["warm"]
        self.assertTrue(warm["counters_complete"])
        self.assertEqual(warm["cpu_ticks"], 0)
        errors = self.validate(sample)
        self.assertTrue(any("incomplete cold phase counter coverage" in e
                            for e in errors), errors)

    def test_mixed_incomplete_tick_is_excluded_from_phase_deltas(self):
        for index in range(4):
            rel = "bench/s%d" % index
            pid = 100 + index
            write_fake_cgroup(self.cgroup_root, rel, [pid])
            write_fake_proc(self.proc_root, pid, rel, start_time=10 + index,
                            utime=0, stime=0, voluntary=0)
        write_fake_cgroup(self.cgroup_root, "bench/s4", [])
        sampler = self.sampler(
            cgroups=("bench/s0", "bench/s1", "bench/s2", "bench/s3",
                     "bench/s4"),
            concurrency=5)
        sampler.sample_once(now_ns=950)
        write_fake_cgroup(self.cgroup_root, "bench/s4", [104])
        write_fake_proc(self.proc_root, 104, "bench/s4", start_time=14,
                        utime=4, stime=6, voluntary=1)
        for index in range(4):
            rel = "bench/s%d" % index
            pid = 100 + index
            write_fake_proc(self.proc_root, pid, rel, start_time=10 + index,
                            utime=30, stime=20, voluntary=5)
        sampler.sample_once(now_ns=1200)
        write_fake_proc(self.proc_root, 104, "bench/s4", start_time=14,
                        utime=8, stime=7, voluntary=3)
        for index in range(4):
            rel = "bench/s%d" % index
            pid = 100 + index
            write_fake_proc(self.proc_root, pid, rel, start_time=10 + index,
                            utime=40, stime=20, voluntary=7)
        sampler.sample_once(now_ns=1450)
        sampler.sample_once(now_ns=1650)
        sampler.sample_once(now_ns=2000)
        self.assertEqual(sampler.errors, [])
        sample = self.build(sampler, self.result_doc(concurrency=5),
                            concurrency=5)
        cold = sample["phases"]["cold"]
        self.assertEqual(cold["samples"], 2)
        self.assertTrue(cold["counters_complete"])
        self.assertEqual(cold["cpu_ticks"], 45)
        self.assertEqual(cold["voluntary_ctxt_switches"], 10)
        self.assertEqual(self.validate(sample, concurrency=5), [])

    def test_measured_zero_phase_delta_is_accepted(self):
        write_fake_cgroup(self.cgroup_root, "bench/s0", [100])
        write_fake_proc(self.proc_root, 100, "bench/s0", start_time=10,
                        utime=4, stime=3, voluntary=6)
        sampler = self.sampler()
        for now in (950, 1200, 1650, 2000):
            sampler.sample_once(now_ns=now)
        self.assertEqual(sampler.errors, [])
        sample = self.build(sampler, self.result_doc())
        for phase in ("cold", "warm"):
            entry = sample["phases"][phase]
            self.assertTrue(entry["counters_complete"])
            self.assertEqual(entry["cpu_ticks"], 0)
            self.assertEqual(entry["voluntary_ctxt_switches"], 0)
        self.assertEqual(self.validate(sample), [])

    def test_read_process_snapshot_checks_start_time(self):
        write_fake_proc(self.proc_root, 100, "bench/s0", start_time=10)
        stat_path = self.proc_root / "100" / "stat"
        base_stat = mod.parse_proc_stat_text(stat_path.read_text())
        changed = dict(base_stat, start_time=11)
        with mock.patch.object(
                mod, "read_proc_stat",
                side_effect=[(base_stat, None), (changed, None)]):
            snap, err = mod.read_process_snapshot(100, self.proc_root)
        self.assertIsNone(snap)
        self.assertIn("start_time changed during snapshot", err)
        with mock.patch.object(
                mod, "read_proc_stat",
                side_effect=[(base_stat, None), (base_stat, None)]):
            snap, err = mod.read_process_snapshot(
                100, self.proc_root, expected_start_time=9)
        self.assertIsNone(snap)
        self.assertIn("registered Session start_time", err)

    def test_clean_exit_during_collection_handles_missing_proc(self):
        write_fake_cgroup(self.cgroup_root, "bench/s0", [100])
        write_fake_proc(self.proc_root, 100, "bench/s0", start_time=10)
        sampler = self.sampler()
        for now in (950, 1200, 1650, 2000):
            sampler.sample_once(now_ns=now)
        self.assertEqual(sampler.errors, [])
        sampler.clean_exit_check = lambda: True
        shutil.rmtree(self.proc_root / "100")
        sampler.sample_once(now_ns=2100)
        self.assertEqual(sampler.errors, [])
        sample = self.build(sampler, self.result_doc())
        self.assertEqual(self.validate(sample), [])

        write_fake_cgroup(self.cgroup_root, "bench/s0", [100])
        write_fake_proc(self.proc_root, 100, "bench/s0", start_time=10)
        sampler = self.sampler()
        sampler.sample_once(now_ns=950)
        sampler.sample_once(now_ns=1200)
        sampler.clean_exit_check = lambda: True
        shutil.rmtree(self.proc_root / "100")
        sampler.sample_once(now_ns=1650)
        sampler.sample_once(now_ns=2000)
        self.assertEqual(sampler.errors, [])
        sample = self.build(sampler, self.result_doc())
        errors = self.validate(sample)
        self.assertTrue(any("empty warm phase sample set" in e
                            for e in errors), errors)

    def test_workload_polls_exit_before_new_tick(self):
        class FakeProc:
            def __init__(self, polls):
                self.pid = 4242
                self.polls = list(polls)
                self.returncode = None

            def poll(self):
                if self.polls:
                    value = self.polls.pop(0)
                    if value is not None:
                        self.returncode = value
                    return value
                return self.returncode

            def communicate(self, timeout=None):
                return "", ""

        class FakeSampler:
            def __init__(self):
                self.host_pid = None
                self.clean_exit_check = None
                self.interval = 0.01
                self.sample_calls = 0
                self.progress_calls = 0

            def poll_progress(self, path):
                self.progress_calls += 1
                return False

            def sample_once(self):
                self.sample_calls += 1

        fake_proc = FakeProc([None, None, 0])
        sampler = FakeSampler()
        with mock.patch.object(
                mod.subprocess, "Popen", return_value=fake_proc) as popen, \
                mock.patch.object(mod.time, "sleep"):
            rc, timed_out, stdout, stderr = mod.run_module_workload(
                ["/bin/true"], sampler, self.root / "progress.json",
                self.root / "result.json", self.root / "artifacts",
                "poll-before-tick", timeout=10)
        self.assertEqual(popen.call_count, 1)
        self.assertEqual(rc, 0)
        self.assertFalse(timed_out)
        self.assertEqual(sampler.sample_calls, 1)
        self.assertEqual(stdout, "")
        self.assertEqual(stderr, "")


class LargeApkTest(unittest.TestCase):
    """Synthetic 1 MiB APKs only; no SDK, ART or binary is used."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.apps = self.root / "apps"
        self.apps.mkdir()
        self.control = self.apps / "counter.apk"
        with zipfile.ZipFile(self.control, "w", zipfile.ZIP_DEFLATED) as archive:
            archive.writestr("AndroidManifest.xml", b"manifest" * 40)
            archive.writestr("classes.dex", b"dex" * 200)
            archive.writestr("resources.arsc", b"arsc" * 30, zipfile.ZIP_STORED)
            archive.writestr("META-INF/MANIFEST.MF", b"old")
            archive.writestr("META-INF/CERT.SF", b"old")
        self.large = self.apps / "counter-large.apk"
        self.bins = {}
        for name in ("raydo", "raydo-art"):
            self.bins[name] = self.root / name
            self.bins[name].write_text(name)

    def pad_large(self):
        return pad.write_padded(self.control, self.large, pad.MIB)

    def test_padding_is_exact_deterministic_and_stored(self):
        for target in (pad.MIB, pad.MIB + 1, pad.CHUNK + pad.ENTRY_OVERHEAD + 777):
            out = self.root / "a.apk"
            again = self.root / "b.apk"
            padding = pad.write_padded(self.control, out, target)
            pad.write_padded(self.control, again, target)
            self.assertEqual(out.stat().st_size, target)
            self.assertEqual(out.read_bytes(), again.read_bytes())
            with zipfile.ZipFile(out) as archive:
                self.assertIsNone(archive.testzip())
                pads = [i for i in archive.infolist()
                        if i.filename.startswith(mod.LARGE_APK_PAD_PREFIX)]
                self.assertEqual(archive.read("classes.dex"), b"dex" * 200)
                self.assertNotIn("META-INF/CERT.SF", archive.namelist())
            self.assertEqual(sum(i.file_size for i in pads), padding)
            self.assertEqual({i.compress_type for i in pads}, {zipfile.ZIP_STORED})

    def test_target_without_room_is_refused(self):
        with self.assertRaisesRegex(ValueError, "no room"):
            pad.write_padded(self.control, self.large, 200)

    def build_with_fake_sdk(self, verify_rc=0):
        """Run the real build command; the fake SDK tools only copy files."""
        tools = self.root / "sdk/build-tools/35.0.0"
        tools.mkdir(parents=True, exist_ok=True)
        (tools / "zipalign").write_text('#!/bin/sh\ncp "$3" "$4"\n')
        (tools / "apksigner").write_text(
            '#!/bin/sh\n[ "$1" = verify ] && exit %d\n'
            'while [ "$1" != --out ]; do shift; done\ncp "$3" "$2"\n' % verify_rc)
        for tool in tools.iterdir():
            tool.chmod(0o755)
        key = self.apps / "debug.p12"
        key.write_text("key")
        env = {"ANDROID_HOME": str(self.root / "sdk"), "BUILD_TOOLS_VERSION": "35.0.0"}
        with mock.patch.dict(os.environ, env), \
                contextlib.redirect_stdout(io.StringIO()), \
                contextlib.redirect_stderr(io.StringIO()):
            return pad.main(["--base", str(self.control), "--out", str(self.large),
                             "--size-mib", "1", "--keystore", str(key)])

    def test_build_publishes_only_a_verified_apk(self):
        self.assertEqual(self.build_with_fake_sdk(verify_rc=1), 1)
        self.assertFalse(self.large.exists())
        self.assertEqual(self.build_with_fake_sdk(), 0)
        self.assertEqual(self.large.stat().st_size, pad.MIB)
        self.assertEqual(sorted(p.name for p in self.apps.iterdir()),
                         ["counter-large.apk", "counter.apk", "debug.p12"])

    def test_fixture_must_be_a_padded_copy_of_the_control(self):
        padding = self.pad_large()
        fixture = mod.large_apk_fixture(self.large, self.control)
        self.assertEqual(fixture["padding_bytes"], padding)
        self.assertEqual(fixture["large_bytes"], pad.MIB)
        with self.assertRaisesRegex(ValueError, "no STORED padding"):
            mod.large_apk_fixture(self.control, self.control)
        with zipfile.ZipFile(self.control, "a") as archive:
            archive.writestr("assets/new.txt", b"changed after padding")
        with self.assertRaisesRegex(ValueError, "not a padded copy"):
            mod.large_apk_fixture(self.large, self.control)

    def run_arm(self, *extra, large_ms=300.0, drop_row=False, gate_ok=True):
        """Run main() with a fake phase; returns (exit code, report, phase calls)."""
        out = self.root / "report.json"
        out.unlink(missing_ok=True)
        calls = []

        def phase(name, raydo, artifacts, run_dir, rep, reps, *_args, **kwargs):
            calls.append((name, rep, kwargs))
            rows = [{"arm": role, "rep": i,
                     "launch_strict_ms": (large_ms if role == "large" else 200.0) + i,
                     "apk_ready_ms": 60 if role == "large" else 20,
                     "controller_peak_rss_mib": 250.0 if role == "large" else 50.0}
                    for i in range(reps) for role in mod.LARGE_APK_ROLES]
            return 0, {"ok": True, "rows": rows[1:] if drop_row else rows}

        argv = ["--arm", "large-apk", "--large-apk", str(self.large),
                "--raydo", str(self.bins["raydo"]), "--raydo-art", str(self.bins["raydo-art"]),
                "--reps", "2", "--latency-reps", "4", "--artifacts", str(self.root / "art"),
                "--out", str(out), *extra]
        with mock.patch.object(mod, "APPS", self.apps), \
                mock.patch.object(mod, "bench_phase", side_effect=phase), \
                mock.patch.object(mod, "wait_host",
                                  return_value={"ok": gate_ok, "reasons": ["busy"]}), \
                mock.patch.object(mod.benchlib, "provenance", return_value={}), \
                mock.patch.dict(os.environ), \
                contextlib.redirect_stdout(io.StringIO()), \
                contextlib.redirect_stderr(io.StringIO()) as err:
            rc = mod.main(argv)
        self.stderr = err.getvalue()
        return rc, json.loads(out.read_text()) if out.exists() else None, calls

    def test_arm_writes_a_valid_separate_report(self):
        self.pad_large()
        rc, report, calls = self.run_arm()
        self.assertEqual((rc, report["overall_verdict"], report["errors"]), (0, "PASS", []))
        self.assertEqual([c[:2] for c in calls], [("large-apk", 1), ("large-apk", 2)])
        self.assertEqual(calls[0][2]["extra_args"], ("--large-apk", str(self.large)))
        self.assertEqual(report["schema"], mod.LARGE_APK_SCHEMA)
        self.assertEqual(report["tier"], "large-apk")
        self.assertEqual(mod.validate_large_apk_report(report, 8), [])
        self.assertEqual(report["size_cost"]["launch_strict_ms"], 100.0)
        self.assertEqual(report["size_cost"]["controller_peak_rss_mib"], 200.0)
        report["metrics"].pop("large_apk_large_apk_ready_ms")
        report["fixture"]["large_sha256"] = "x"
        self.assertEqual(len(mod.validate_large_apk_report(report, 8)), 2)

    def test_arm_never_passes_on_missing_rows_or_a_failed_gate(self):
        self.pad_large()
        rc, report, _ = self.run_arm(drop_row=True)
        self.assertEqual((rc, report["overall_verdict"]), (2, "INCONCLUSIVE"))
        self.assertTrue(any("has 6 samples, expected 8" in e for e in report["errors"]))
        rc, report, calls = self.run_arm(gate_ok=False)
        self.assertEqual((rc, report["overall_verdict"], calls), (2, "INCONCLUSIVE", []))

    def test_arm_compare_detects_a_size_regression(self):
        self.pad_large()
        baseline = self.root / "baseline.json"
        baseline.write_text(json.dumps(self.run_arm()[1]))
        rc, report, _ = self.run_arm("--compare", str(baseline))
        self.assertEqual((rc, report["overall_verdict"]), (0, "PASS"))
        rc, report, _ = self.run_arm("--compare", str(baseline), large_ms=400.0)
        self.assertEqual((rc, report["overall_verdict"]), (1, "REGRESSION"))
        self.assertEqual([k for k, v in report["comparison"].items()
                          if v["verdict"] == "REGRESSION"],
                         ["large_apk_large_launch_strict_ms"])

    def test_arm_compare_requires_the_same_animation_mode(self):
        self.pad_large()
        report = self.run_arm("--animations", "off")[1]
        self.assertEqual(report["animations"], "off")
        baseline = self.root / "baseline.json"
        for recorded in ("off", None):
            report["animations"] = recorded
            baseline.write_text(json.dumps(report))
            rc, out, calls = self.run_arm("--compare", str(baseline), "--animations", "on")
            self.assertEqual((rc, out, calls), (2, None, []))
            self.assertIn("used animations=%s" % recorded, self.stderr)

    def test_arm_refuses_release_use_and_foreign_baselines(self):
        release = SCRIPT.parent / "baselines/v0.9.1.json"
        self.assertEqual(self.run_arm()[0], 2)
        self.assertIn("make-large-apk.py", self.stderr)
        self.pad_large()
        for extra, message in (
                (("--compare", str(release)), "--compare needs"),
                (("--accept-baseline", str(self.root / "b.json")), "--accept-baseline"),
                (("--emit-release", "v9.9.9"), "--emit-release"),
                (("--tier", "release"), "runs alone")):
            with self.subTest(extra=extra):
                rc, report, calls = self.run_arm(*extra)
                self.assertEqual((rc, report, calls), (2, None, []))
                self.assertIn(message, self.stderr)
        self.assertTrue(any("--arm must be" in e for e in mod.validate_module_args(
            module_args(arm=mod.LARGE_APK_ARM))))

    def test_standard_metric_set_is_not_polluted(self):
        release = json.loads((SCRIPT.parent / "baselines/v0.9.1.json").read_text())
        self.assertEqual(len(release["metrics"]), 74)
        for names in (release["metrics"], raydo_bench.METRICS):
            self.assertFalse([k for k in names if "large_apk" in k])
        for tier in ("pr", "release"):
            args = mod.build_parser().parse_args(["--tier", tier])
            self.assertIsNone(args.arm)
            self.assertNotIn(mod.LARGE_APK_ARM, mod.tier_config(args, tier)["phases"])
        result = mod.metrics_compare.compare_reports(release, release)
        self.assertEqual(result["counts"]["total"], 74)
        self.assertEqual(result["counts"]["regression"], 0)

    def test_controller_peak_needs_exactly_one_controller(self):
        proc = self.root / "proc"

        def process(pid, ppid, exe, hwm_kib):
            entry = proc / str(pid)
            entry.mkdir(parents=True)
            (entry / "stat").write_text("%d (x y) S %d 0 0" % (pid, ppid))
            (entry / "status").write_text("Name:\tx\nVmHWM:\t  %d kB\n" % hwm_kib)
            (entry / "exe").symlink_to("/opt/%s" % exe)

        process(10, 1, "raydo", 9999)
        process(11, 10, "java", 4096)
        self.assertIsNone(raydo_bench.controller_peak_rss_mib(10, proc))
        process(12, 10, "raydo-art", 2048)
        process(13, 12, "raydo-art", 8192)
        self.assertEqual(raydo_bench.controller_peak_rss_mib(10, proc), 2.0)
        process(14, 10, "raydo-art", 1024)
        self.assertIsNone(raydo_bench.controller_peak_rss_mib(10, proc))

    def test_phase_alternates_order_and_drops_failed_launches(self):
        launched = []

        def fake_launch(_d, base, settle, apk, **_kw):
            launched.append(Path(apk).name)
            return {"wall_ms": 100.0, "envelope": {"ok": len(launched) != 3}}

        def fake_launch_ok(reply):
            return reply["envelope"]["ok"], {"settle": {"settled": True}}

        log = self.root / "launcher.stderr.log"
        log.write_text("raydo-art: stage launch-entry exec=10ms\n"
                       "raydo-art: stage guest-exec exec=50ms\n")
        args = SimpleNamespace(animations="on", scratch=str(self.root / "scratch"), reps=2,
                               raydo=str(self.bins["raydo"]), large_apk=str(self.large))
        with mock.patch.object(raydo_bench.d2_warm, "Serve") as serve, \
                mock.patch.object(raydo_bench, "launch", side_effect=fake_launch), \
                mock.patch.object(raydo_bench, "launch_ok", side_effect=fake_launch_ok), \
                mock.patch.object(raydo_bench, "destroy", return_value={"ok": True}), \
                mock.patch.object(raydo_bench, "newest_launcher_log", return_value=log), \
                mock.patch.object(raydo_bench, "controller_peak_rss_mib", return_value=42.0), \
                mock.patch.dict(os.environ):
            doc = raydo_bench.phase_large_apk(args)
        small, large = "counter.apk", "counter-large.apk"
        self.assertEqual(launched, [small, large, small, large, large, small])
        self.assertEqual([(r["arm"], r["rep"]) for r in doc["rows"]],
                         [("large", 0), ("large", 1), ("control", 1)])
        self.assertEqual(doc["rows"][0]["apk_ready_ms"], 40)
        self.assertFalse(doc["ok"])
        self.assertEqual(doc["failures"]["failed_steps"], 1)
        serve.return_value.close.assert_called_once()


class FirstLaunchTest(unittest.TestCase):
    """Fake install.sh, daemon and eviction; nothing is installed or launched."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.release = self.root / "target/release"
        self.release.mkdir(parents=True)
        for name in mod.BINARIES:
            (self.release / name).write_text(name)
        self.apps = self.root / "apps"
        self.apps.mkdir()
        (self.apps / "counter.apk").write_text("apk")

    def run_arm(self, *extra, cache_rows=1, first_ms=900.0, javac="/usr/bin/javac"):
        out = self.root / "report.json"
        out.unlink(missing_ok=True)
        calls = []

        def phase(name, _raydo, _artifacts, _run_dir, rep, *_args, **_kwargs):
            calls.append((name, rep))
            rows = [{"m3_first_launch_after_install_ms": first_ms + rep,
                     "install_boot_image_ms": 4000 + rep}]
            return 0, {"ok": rep <= cache_rows or cache_rows == 1,
                       "rows": rows if rep <= cache_rows or cache_rows == 1 else []}

        with mock.patch.object(mod, "APPS", self.apps), \
                mock.patch.object(mod, "bench_phase", side_effect=phase), \
                mock.patch.object(mod, "wait_host", return_value={"ok": True, "reasons": []}), \
                mock.patch.object(mod.shutil, "which", return_value=javac), \
                mock.patch.object(mod.benchlib, "provenance", return_value={}), \
                mock.patch.dict(os.environ), \
                contextlib.redirect_stdout(io.StringIO()), \
                contextlib.redirect_stderr(io.StringIO()) as err:
            rc = mod.main(["--arm", "first-launch", "--raydo", str(self.release / "raydo"),
                           "--reps", "4", "--artifacts", str(self.root / "art"),
                           "--out", str(out), *extra])
        self.stderr = err.getvalue()
        return rc, json.loads(out.read_text()) if out.exists() else None, calls

    def test_arm_reports_the_two_new_metrics_only(self):
        rc, report, calls = self.run_arm()
        self.assertEqual((rc, report["overall_verdict"]), (0, "PASS"))
        self.assertEqual(calls, [("first-launch", r) for r in (1, 2, 3, 4)])
        self.assertEqual(report["schema"], mod.FIRST_LAUNCH_SCHEMA)
        self.assertEqual(set(report["metrics"]),
                         {"m3_first_launch_after_install_ms", "install_boot_image_ms"})
        self.assertEqual(report["metrics"]["install_boot_image_ms"]["samples"],
                         [4001, 4002, 4003, 4004])
        baseline = self.root / "baseline.json"
        baseline.write_text(json.dumps(report))
        rc, report, _ = self.run_arm("--compare", str(baseline), first_ms=2000.0)
        self.assertEqual((rc, report["overall_verdict"]), (1, "REGRESSION"))

    def test_a_missing_sample_is_never_a_pass(self):
        rc, report, _ = self.run_arm(cache_rows=2)
        self.assertEqual((rc, report["overall_verdict"]), (2, "INCONCLUSIVE"))
        self.assertIn("2 of 4 first launches measured", report["errors"])

    def test_arm_refuses_unsupported_use(self):
        release = SCRIPT.parent / "baselines/v0.9.1.json"
        for extra, message in (
                (("--compare", str(release)), "--compare needs"),
                (("--accept-baseline", "b.json"), "--accept-baseline"),
                (("--tier", "release"), "runs alone"),
                (("--raydo-art", "x"), "siblings of --raydo")):
            with self.subTest(extra=extra):
                rc, report, calls = self.run_arm(*extra)
                self.assertEqual((rc, report, calls), (2, None, []))
                self.assertIn(message, self.stderr)
        self.assertEqual(self.run_arm(javac=None)[0], 2)
        self.assertIn("run this arm on the Host", self.stderr)

    def test_new_metrics_stay_outside_the_pinned_set(self):
        release = json.loads((SCRIPT.parent / "baselines/v0.9.1.json").read_text())["metrics"]
        self.assertEqual(len(release), 74)
        for key in mod.FIRST_LAUNCH_METRICS:
            self.assertNotIn(key, release)
            self.assertNotIn(key, raydo_bench.METRICS)

    def run_phase(self, cache="hit", boot_line="boot image: built in 4012 ms", after=0):
        """Run the real phase over fakes; returns (doc, Serve kwargs, install kwargs)."""
        scratch = self.root / "scratch"
        home = scratch / "p/share/raydo/9.9.9"

        def install(_argv, **_kwargs):
            (home / "bin").mkdir(parents=True)
            (home / "bin/raydo").write_text("raydo")
            (scratch / "p/share/raydo/current").symlink_to("9.9.9")
            return SimpleNamespace(returncode=0, stdout=boot_line + "\n", stderr="")

        p7 = SimpleNamespace(
            cold_files=lambda _cache: [],
            fadv_drop=lambda paths: {str(p): {"before": 100, "after": after} for p in paths})
        reply = {"wall_ms": 1.0, "envelope": {"ok": True}}
        value = {"settle": {"settled": True}, "boot_image": {"cache": cache}}
        args = SimpleNamespace(animations="on", scratch=str(scratch),
                               raydo=str(self.release / "raydo"))
        B = raydo_bench
        with mock.patch.object(B.subprocess, "run", side_effect=install) as run, \
                mock.patch.object(B, "load_module", return_value=p7), \
                mock.patch.object(B, "wait_host_load", return_value={"ok": True}), \
                mock.patch.object(B.os, "sync"), \
                mock.patch.object(B.d2_warm, "Serve") as serve, \
                mock.patch.object(B, "launch", return_value=reply), \
                mock.patch.object(B, "launch_ok", return_value=(True, value)), \
                mock.patch.object(B.bench_reply, "require_tree_read", return_value=({}, {})), \
                mock.patch.object(B, "count_text", return_value="0"), \
                mock.patch.object(B, "destroy", return_value={"ok": True}), \
                mock.patch.dict(os.environ, {"RAYDO_HOME": "/x", "RAYDO_BOOT_IMAGE_CACHE": "/y",
                                             "RAYDO_RUNTIME_DIR": "/z"}):
            serve.return_value.client.return_value.call.return_value = {"envelope": {"ok": True}}
            doc = B.phase_first_launch(args)
        self.assertFalse((scratch / "p").exists())
        return doc, serve.call_args, run.call_args

    def test_phase_measures_the_installed_wrapper_on_a_hit(self):
        doc, serve, run = self.run_phase()
        self.assertEqual((doc["ok"], doc["errors"]), (True, []))
        self.assertEqual(doc["rows"][0]["install_boot_image_ms"], 4012)
        self.assertGreater(doc["rows"][0]["m3_first_launch_after_install_ms"], 0)
        self.assertTrue(serve.args[0].endswith("/p/bin/raydo"))
        dropped = serve.kwargs["drop_env"]
        self.assertLessEqual({"RAYDO_HOME", "RAYDO_BOOT_IMAGE_CACHE", "RAYDO_CACHE_DIR"}, dropped)
        self.assertNotIn("RAYDO_RUNTIME_DIR", dropped)
        self.assertFalse([k for k in run.kwargs["env"] if k.startswith("RAYDO_")])
        self.assertIn(str(self.release.parent), run.args[0])

    def test_phase_gives_no_row_without_a_hit_a_build_or_an_eviction(self):
        for kwargs, message in (
                ({"cache": "built"}, "'boot_image_cache': 'built'"),
                ({"cache": "fallback"}, "'boot_image_cache': 'fallback'"),
                ({"boot_line": "boot image: hit in 9 ms"}, "built no boot image"),
                ({"boot_line": "boot image: not built"}, "built no boot image"),
                ({"after": 90}, "page cache not evicted")):
            with self.subTest(kwargs=kwargs):
                doc = self.run_phase(**kwargs)[0]
                self.assertEqual((doc["ok"], doc["rows"]), (False, []))
                self.assertIn(message, doc["errors"][0])


if __name__ == "__main__":
    unittest.main()
