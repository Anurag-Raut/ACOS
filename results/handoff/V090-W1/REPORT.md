# V090-W1 — trustworthy metrics report

## Summary

| Item | Result | Evidence |
|---|---|---|
| W1.1 M1 harness accounting | Done: `WarmSampler` subtracts every non-product process in the job cgroup by pid (`exclude_root=serve pid`). M1 under `run-metrics.py` narrow run: p50 **58.431 MiB** (samples `[58.201, 59.653, 58.431]`), down from v0.8.1 80.54 and within ±2 MiB of EFF-A bare (~58.1). | `tools/art-runtime/d2_warm.py`, `tools/bench/acos_bench.py`, unit test `WarmSamplerHarness` |
| W1.2 cold start split | Done: kept `m3_cold_start_ms` meaning, relabelled “first start on a host (boot image built)”; added `m3_cold_start_cached_boot_ms` (fresh scratch + persistent `ACOS_BOOT_IMAGE_CACHE`). Release narrow run medians (≥3 reps): first host **4105.963 ms** (`n=9`), cached boot **395.004 ms** (`n=9`). | `results/art-runtime/evidence/P7/p7.py`, `tools/bench/acos_bench.py`, `metrics_compare.py`, `render_metrics_md.py`, `run-metrics.py`, `ab-compare.py` |
| W1.3 real-app compatibility set | Done: committed `tools/compat/apps.tsv` (9 F-Droid + RefApp path/sha256) and `tools/compat/run-app-set.py`; run reproduced COMP-A: RefApp/Jerboa works, Joplin degraded (APP_CRASHED on first content tap), 7 crash at launch, exit 0. | `.cache/verify/compat-full2.log` (local, not tracked) |
| Docs / baseline handling | Updated `results/metrics/README.md` labels + cached-boot row (`not measured` for old releases), `tools/README.md` compat line; missing baseline renders `no baseline` (PASS with `missing_baseline=true`, never fail). | unit tests + `check-layout: ok` |

## Notes

- M1 narrow run command: `ACOS_METRICS_TIME=1300 tools/bench/metrics.sh --tier pr --phases cold,memory --reps 3 --cold-reps 3 --out .cache/verify/metrics-narrow/report.json --artifacts .cache/verify/metrics-narrow` (release build `acos` + `acos-art`).
- The narrow report verdict was `INCONCLUSIVE` only because the shared host had another worktree's `acos serve` visible as `other_acos` during cold phases (phase noisy flag; metrics all 22/22 PASS). Per-metric cold values remain the measured medians above. A standalone 3-rep cold re-run after per-metric eviction checks showed `cache_evicted=True` / `cached_boot_cache_evicted=True` with medians 4078.076 ms / 531.381 ms (still noisy from the same host process).
- `--phases` was added to `run-metrics.py` for narrow phase runs; when present it skips agent-efficiency/M11 suite so only selected bench phases run.
- `tools/compat/run-app-set.py` never downloads unless `--fetch`; APKs and scratch stay under `.cache/`. RefApp manifest path is `.cache/refapp/refapp-dev-f52df4f-x86_64-debug.apk` (path only).
- Not done: no PR opened (lead merges branch into `release/0.9.0`); APKs/outputs not committed.
