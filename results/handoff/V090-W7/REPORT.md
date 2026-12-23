# V090-W7 — per-session memory: display buffers + zygote measurement

## Summary

| Item | Result | Evidence |
|---|---|---|
| Display buffers (spike + implement if safe) | **Not implemented** — no safe saving ≥ 5 MiB/session exists. Stock double buffering is 2×1080×2400×4 = 19.775 MiB/session (10,368,000 B per buffer): one latched/latest frame held by C1 for capture, one being drawn. Both are already lazy (2 of 4 pool slots used) and exact window-sized; forcing `ACOS_MAX_ACQUIRED_BUFFERS=1` still allocates 2 buffers, and releasing the latest early allows in-place overwrite of the memfd (torn/stale capture). Before/after numbers are therefore identical. | gralloc spike logs `.cache/verify/w7-spike2/guest-stderr.log`, `.cache/verify/w7-acq1/guest-stderr.log` (local, not tracked); `crates/acos-services/src/compositor_client.rs` (`DEFAULT_MAX_ACQUIRED_BUFFERS=2`), `crates/acos-services/src/surface_client.rs` |
| Zygote measurement (`ACOS_ART_ZYGOTE=on` vs default exec) | Done, no default change. ON saves memory vs default exec only at **N ≥ 4** (break-even ~3.5 sessions/serve): costs **−27.50 MiB** at N=1, saves **+4.18 MiB/session** at N=5 and **+7.17 MiB/session** at N=10. Warm launch is ~50–65 ms faster and reset ~40–50 ms faster; first launch per serve is ~45–85 ms slower (keeper boot). Recommendation: keep zygote **opt-in** for v0.9.0. | 3-rep medians below; raw `.cache/w7m/warmcheck/*.json` (local, not tracked) |
| Harness accounting | Used W1-corrected `WarmSampler` from merged `release/0.9.0` (`exclude_root=serve pid`); prior W1 `ChurnSampler`-based `d2_warm` mem matrix was discarded because it double-counted the serve job cgroup. One-line d2_warm fix committed so N=10 no longer hits the default 8-session cap. | `tools/art-runtime/d2_warm.py` (`Serve(..., max_sessions=max(8, args.n))`), commit `f12fcd333` |

## Method

- Branch `v090/w7-session-memory`, merged latest `origin/release/0.9.0` (includes W1 `WarmSampler` + W2/W5) before final measurement.
- Release binaries `.cache/target/release/acos`, `acos-art`, `acos-netd` (sccache).
- One `serve` per rep, run inside `run-exclusive.sh --exclusive` under `tools/guard/guarded.sh --mem 16G`; 3 reps per arm × N=1/5/10; all reps `ok=true`, reset_good 5/5, no sampler errors.
- Metric: 100 ms sampling of serve job+guest cgroup anon+shmem minus every harness PID (`WarmSampler`), 4 s bare baseline, 12 s settle after last first frame, last 5 s window. `total` = median of rep totals; per-session incremental = `(total − bare) / N`; latency = median of rep medians. Latency values in ms.
- Arms:
  - **OFF default**: `ACOS_ART_ZYGOTE` unset, `ACOS_BOOT_IMAGE_CACHE=$PWD/.cache/w7boot` (copied global fixed boot-image cache `fixed-ff39b037f1d6b9ff`).
  - **OFF lz4** (control for ON, which requires lz4): `ACOS_ART_BOOT_IMAGE=lz4`.
  - **ON**: `ACOS_ART_ZYGOTE=on ACOS_ART_ZYGOTE_BUILD=$PWD/.cache/z3-build ACOS_ART_ZYGOTE_ROOT=/home/user/.t3/w7z ACOS_ART_BOOT_IMAGE=lz4`; keeper proof in `.cache/w7z/**/keeper.log` (`ZP1 ready epoch=...`, `forked tag=...`). Zygote on lz4 because `-Xzygote` rejects the shared-fixed `/data/img/boot.oat` (ADR-0026 F11).
- Data dir `ACOS_ART_DATA=$PWD/.cache/w7data`; fixture APKs via `fixtures/build` symlink (untracked). Raw results and logs stay under `.cache/`, not committed.

## Display buffers: spike findings (no change)

- Per session shmem from gralloc: two buffers of 1080×2400×4 B = 10,368,000 B each = **19.775 MiB** (matches EFF-B ~19.84 MiB with 1080×2408 default display sizing).
- Stock reason for two: `BLASTBufferQueue.cpp` sets `maxDequeued=2`, `maxAcquired=2` (ACOS `DEFAULT_MAX_ACQUIRED_BUFFERS=2`), and `BufferQueueCore.cpp` sets pool = `maxAcquired+maxDequeued`. One buffer is latched/latest in C1 (`surface_client.rs` keeps its memfd for capture), the second is being drawn by the producer. Pool has 4 slots; only 2 allocated — already lazy.
- Spike: guest stderr shows two `allocate: 1080x2400 fmt=0x1 layers=1 10368000 B` per launch and two releases (`w7-spike2`). Re-running with `ACOS_MAX_ACQUIRED_BUFFERS=1` (`w7-acq1`) still produces two allocations — no saving (would only remove buffer reuse/safety margin).
- Sizing to display/scale changes pixels; releasing the latest early lets the producer overwrite the memfd in place → torn/stale capture; slots are not freed while surface connected. Therefore no safe ≥ 5 MiB/session saving exists and no frame/pixel/record scenario is touched.

### Before/after per-session memory — default OFF (MiB, medians of 3 reps)

| N | Before total | After total | Before MiB/session (incremental) | After MiB/session (incremental) |
|---|---|---|---|---|
| 1 | 57.606 | 57.606 | 55.817 | 55.817 |
| 5 | 285.390 | 285.390 | 56.721 | 56.721 |
| 10 | 560.733 | 560.733 | 55.894 | 55.894 |

(No change: display-buffer code untouched; before = after.)

## Zygote measurement: memory (MiB, medians of 3 reps)

| Arm | N | Total MiB | Incremental MiB/session | Rep incremental values |
|---|---|---|---|---|
| OFF default | 1 | 57.606 | 55.817 | 55.817 / 54.914 / 58.598 |
| OFF default | 5 | 285.390 | 56.721 | 56.763 / 55.792 / 56.721 |
| OFF default | 10 | 560.733 | 55.894 | 55.794 / 56.043 / 55.894 |
| OFF lz4 | 1 | 71.940 | 70.167 | 67.730 / 70.524 / 70.167 |
| OFF lz4 | 5 | 348.640 | 69.373 | 69.837 / 69.056 / 69.373 |
| OFF lz4 | 10 | 692.140 | 69.036 | 69.036 / 69.159 / 68.811 |
| ON zygote (lz4) | 1 | 85.089 | 83.312 | 81.502 / 83.554 / 83.312 |
| ON zygote (lz4) | 5 | 264.469 | 52.538 | 52.229 / 52.625 / 52.538 |
| ON zygote (lz4) | 10 | 489.047 | 48.727 | 48.481 / 48.727 / 48.899 |

### ON savings vs default exec and vs OFF lz4 (MiB)

| N | Incremental vs OFF default | Total vs OFF default | Incremental vs OFF lz4 | Total vs OFF lz4 |
|---|---|---|---|---|
| 1 | −27.495 (cost) | −27.483 | −13.145 (cost) | −13.149 |
| 5 | +4.183 | +20.921 | +16.835 | +84.171 |
| 10 | +7.167 | +71.686 | +20.309 | +203.093 |

Linear model: ON fixed ≈ 40.205 MiB + 44.884 MiB/session (marginal); OFF default fixed ≈ 1.703 MiB + 55.903 MiB/session. Break-even ≈ (40.205−1.703)/(55.903−44.884) ≈ **3.5 sessions per serve**. ON's keeper is a fixed per-serve cost; only N ≥ 4 pays off.

## Zygote measurement: latency (ms, medians of 3 reps)

| Arm | N | First launch | Subsequent launch p50 | Reset M6 p50 |
|---|---|---|---|---|
| OFF default | 1 | 321.634 | — | 335.561 |
| OFF default | 5 | 306.839 | 299.928 | 343.113 |
| OFF default | 10 | 301.537 | 283.400 | 325.760 |
| OFF lz4 | 1 | 324.524 | — | 334.133 |
| OFF lz4 | 5 | 316.993 | 299.582 | 349.705 |
| OFF lz4 | 10 | 327.245 | 299.950 | 333.992 |
| ON zygote (lz4) | 1 | 368.082 | — | 290.624 |
| ON zygote (lz4) | 5 | 357.918 | 249.655 | 286.917 |
| ON zygote (lz4) | 10 | 386.411 | 234.289 | 294.311 |

- Warm cached-boot first launch: ON is ~45–85 ms slower than OFF (keeper boot included in first launch); subsequent launch ~50–65 ms faster; reset ~40–50 ms faster.
- Earlier d2_warm context (local, not recomputed here): fresh-scratch cold OFF default first launch ~3.99–4.16 s (dex2oat) vs warm boot cache ~0.30 s; ON lz4 first launch ~0.36–0.39 s; screenshot (M5) ~11–14 ms and tree (M7) ~41.2–41.7 ms unchanged across arms.

## Recommendation

Keep `ACOS_ART_ZYGOTE` **opt-in** (default exec) for v0.9.0. It reduces per-session memory only above ~3.5 concurrent sessions per serve, costs ~27.5 MiB at N=1, and shifts launch/reset latency (first launch slower, warm launch/reset faster). Revisit with per-child accounting (F3) and an owner decision. No default change made.

## Files changed

- `tools/art-runtime/d2_warm.py` — `Serve(args.acos, scratch, max_sessions=max(8, args.n))` so the mem phase runs to N=10.
- `results/handoff/V090-W7/REPORT.md` — this report.

## Not done / not committed

- No display-buffer code change (no ≥ 5 MiB safe saving; every affected scenario stays byte-identical by leaving it untouched).
- No default zygote flip (measurement only, per task).
- No PR opened; branch pushed to origin only.
- Raw measurements, spike logs, build artifacts and caches remain local under `.cache/` (not tracked).
