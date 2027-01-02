#!/usr/bin/env python3
import os
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(REPO / "tools/art-runtime"))

import raydo_bench as B
import d2_warm
import metrics_compare
import render_metrics_md


def write_proc(proc_root, pid, ppid, anon_mib, shmem_mib, cgroup_rel,
               exe="/usr/bin/python3", name=None):
    p = Path(proc_root) / str(pid)
    p.mkdir(parents=True, exist_ok=True)
    (p / "stat").write_text("%d (proc%d) S %d 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n"
                            % (pid, pid, ppid))
    (p / "status").write_text("Name:\t%s\nRssAnon:\t%d kB\nRssShmem:\t%d kB\n"
                              % (name or ("proc%d" % pid), int(anon_mib * 1024),
                                 int(shmem_mib * 1024)))
    (p / "cgroup").write_text("0::%s\n" % cgroup_rel)
    if exe is not None:
        os.symlink(exe, p / "exe")


class WarmSamplerHarness(unittest.TestCase):
    def test_subtracts_every_harness_process_not_product(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            proc = root / "proc"
            cg_root = root / "cgroup"
            job = cg_root / "job.scope"
            job.mkdir(parents=True)
            (job / "memory.stat").write_text(
                "anon %d\nshmem %d\n" % (30 * 1024 * 1024, 10 * 1024 * 1024))
            (job / "memory.current").write_text(str(40 * 1024 * 1024))
            write_proc(proc, 100, 1, 20.0, 2.0, "/job.scope")
            write_proc(proc, 101, 100, 9.0, 0.5, "/job.scope")
            write_proc(proc, 102, 101, 2.75, 0.0, "/job.scope")
            write_proc(proc, 103, 102, 50.0, 0.0, "/job.scope")
            write_proc(proc, 104, 1, 1.0, 0.0, "/job.scope")
            write_proc(proc, 105, 1, 99.0, 0.0, "/other.scope")
            sampler = d2_warm.WarmSampler(
                job, 101, exclude_root=102, proc_root=proc,
                cgroup_root=cg_root)
            row = sampler.sample_once()
            self.assertEqual(sampler.harness_pids, [100, 101, 104])
            self.assertAlmostEqual(row["sampler_mib"], 9.5, places=3)
            self.assertAlmostEqual(row["harness_mib"], 32.5, places=3)
            self.assertAlmostEqual(row["net_anon_shmem_mib"], 7.5, places=3)
            self.assertNotIn(102, sampler.harness_pids)
            self.assertNotIn(103, sampler.harness_pids)
            self.assertNotIn(105, sampler.harness_pids)


class WarmSamplerReparentedProduct(unittest.TestCase):
    def test_reparented_product_process_is_never_subtracted(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            proc = root / "proc"
            cg_root = root / "cgroup"
            job = cg_root / "job.scope"
            job.mkdir(parents=True)
            (job / "memory.stat").write_text(
                "anon %d\nshmem %d\n" % (30 * 1024 * 1024, 10 * 1024 * 1024))
            (job / "memory.current").write_text(str(40 * 1024 * 1024))
            write_proc(proc, 100, 1, 20.0, 2.0, "/job.scope")
            write_proc(proc, 101, 100, 9.0, 0.5, "/job.scope")
            write_proc(proc, 102, 101, 2.75, 0.0, "/job.scope")
            write_proc(proc, 106, 1, 6.0, 0.0, "/job.scope",
                       exe="/opt/raydo/bin/raydo-netd", name="python3")
            write_proc(proc, 107, 1, 7.0, 0.0, "/job.scope",
                       exe="/usr/bin/python3", name="raydo-netd")
            write_proc(proc, 108, 1, 8.0, 0.0, "/job.scope",
                       exe="/opt/android/bin/dalvikvm64", name="proc108")
            sampler = d2_warm.WarmSampler(
                job, 101, exclude_root=102, proc_root=proc,
                cgroup_root=cg_root)
            sampler.sample_once()
            self.assertNotIn(106, sampler.harness_pids)
            self.assertNotIn(108, sampler.harness_pids)
            self.assertIn(107, sampler.harness_pids)
            self.assertIn(100, sampler.harness_pids)


class ColdMetricParsing(unittest.TestCase):
    def test_both_cold_metrics_parse_from_payloads(self):
        original = {"rows": [{"rep": 0, "m3_ms": 4011.3, "ok": True}]}
        cached = {"rows": [{"rep": 0, "m3_ms": 301.2, "ok": True},
                           {"rep": 1, "m3_ms": 310.0, "ok": True}]}
        rows = B.cold_metric_rows(original, cached)
        self.assertEqual([(k, r["m3_ms"]) for k, r in rows],
                         [("m3_cold_start_ms", 4011.3),
                          ("m3_cold_start_cached_boot_ms", 301.2),
                          ("m3_cold_start_cached_boot_ms", 310.0)])
        self.assertIn("m3_cold_start_ms", B.METRICS)
        self.assertIn("m3_cold_start_cached_boot_ms", B.METRICS)
        self.assertIn("first start on a host (boot image built)",
                      B.METRICS["m3_cold_start_ms"]["label"])
        self.assertIn("cached persistent boot image",
                      B.METRICS["m3_cold_start_cached_boot_ms"]["label"])
        samples = {}
        for key, row in rows:
            B.add(samples, key, row["m3_ms"], row["ok"],
                  {"daemon_start_ms": 45.0})
        B.finish_samples(samples)
        self.assertAlmostEqual(samples["m3_cold_start_cached_boot_ms"]["median"], 305.6)

    def test_missing_baseline_is_no_baseline_not_fail(self):
        cand = {"samples": [301.2, 310.0, 305.0], "category": "latency",
                "direction": "lower", "unit": "ms"}
        row = metrics_compare.evaluate_metric(
            "m3_cold_start_cached_boot_ms", None, cand)
        self.assertEqual(row["verdict"], "PASS")
        self.assertTrue(row["missing_baseline"])
        report = {
            "schema": "raydo-metrics-report/1", "tier": "pr",
            "metrics": {"m3_cold_start_cached_boot_ms": dict(
                cand, p50=305.0, label="M3 cached boot")},
            "comparison": {"m3_cold_start_cached_boot_ms": row},
            "comparison_summary": {"overall_verdict": "PASS"},
        }
        md = render_metrics_md.render_markdown(report, "0.9.0")
        self.assertIn("no baseline", md)
        self.assertEqual(
            render_metrics_md.trend_cells(report)["Cold start cached boot"],
            "305.00")


if __name__ == "__main__":
    unittest.main()
