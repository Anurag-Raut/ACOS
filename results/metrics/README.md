# results/metrics/ — per-release metrics tracker

One place to see how ACOS moves release over release, and how it compares with the stock Android
emulator. **Every number here is copied from a tracked repo source and cites it; nothing is
estimated.** A cell that was not measured says so. Raw JSON stays out of git (AGENTS.md "What may be
committed"); the cited `.md` reports are the record.

Per-release snapshots: [`v0.3.0`](v0.3.0.md) · [`v0.4.0`](v0.4.0.md) · [`v0.4.1`](v0.4.1.md) ·
[`v0.6.3`](v0.6.3.md) · [`v0.6.4`](v0.6.4.md)

## Latest comparison: stock emulator vs Waydroid vs ACOS

- **Stock Android Emulator (Measured):** `BENCHMARKS.md` §13.4 (`results/bench/emubench-2026-11-18.json`,
  emulator 35.6.11.0, API 34 x86_64 `google_apis`, 2048 MiB / 4 vCPU, SwiftShader, KVM; median of ≥5 reps).
  Warm launch at the settled-tree boundary; RELGATE4/5 live re-runs gave 4956 / 5050 ms.
- **Waydroid (Architectural Reference — not emubench-measured on this host):** no Waydroid benchmark
  artifact exists in the repo (Waydroid appears only as the source of the Mesa/minigbm GPU method,
  `results/handoff/GPUSPIKE/README.md`). Its cells describe the architecture only; no number is given.
- **ACOS (Measured):** latest full A/B gate, `results/release/v0.4.1-gate/relgate6/README.md`
  (v0.4.1 arm, release build, 3 interleaved reps; strict = median of per-rep p50s, fast = ADR-0028
  trimmed mean). Install and emulator-gate rows from RELGATE5 Step 6 (`results/release/v0.4.1-NOTES.md`).
  v0.6.3 and v0.6.4 did not re-run this gate: their numbers are **inherited from v0.4.1 relgate6
  (not re-run; 0 ms / 0 MiB off-path invariant verified)**.

| # | Metric | Stock emulator (measured) | Waydroid (architectural ref) | ACOS (measured, v0.4.1 relgate6) |
|---:|---|---:|---|---:|
| 1 | Cold boot → first app frame | 13632 ms | full Android userspace boot in an LXC container — not measured | 4079.06 ms (`m3_cold_start_ms`; emu-gate row 4120 ms, RELGATE5) |
| 2 | Warm launch → settled tree (strict) / fast settle | 5004.9 ms / no fast-settle route | `am start` + `uiautomator` route, as the emulator — not measured | 300.61 ms / 147.48 ms |
| 3 | Install → APK ready | 1358.8 ms (`adb install`, first install) | `pm install` + dexopt inside the container — not measured | 10.0 ms (`m9_apk_ready_ms`, 10 ms granularity; RELGATE5) |
| 4 | Tap → settled, counter (strict / fast) | 1931 ms / — | not measured | 947.50 ms / 24.80 ms |
| 5 | Tap → settled, form (strict / fast) | 1946 ms / — | not measured | 923.91 ms / 29.64 ms |
| 6 | UI tree read (strict / fast) | 1928 ms (`uiautomator dump`) / — | not measured | 41.65 ms / 0.63 ms |
| 7 | Fresh PNG screenshot | 527.1 ms (`screencap -p`) | not measured | 12.13 ms |
| 8 | Reset → first correct screen (strict / fast) | 530.8 ms / — | not measured | 337.76 ms / 189.73 ms |
| 9 | N=1 memory: PSS / anon+shmem | 3578.0 / 3531.6 MiB | one full Android system per container — not measured | 241.14 / 59.78 MiB (`m1_idle_pss_mib` / `m1_idle_mem_mib`); per-session N=1 221.19 / 57.77 MiB |
| 10 | Multi-N memory per instance: PSS / anon+shmem | N=2 3479 MiB, N=4 3454 MiB (mean PSS per instance, throughput run); anon+shmem not reported | not measured | N=5 74.15 / 56.35 MiB; N=10 55.60 / 56.41 MiB per session |
| 11 | Idle CPU N=1 / N=5 / N=10 (% of one core, total) | 13.1 % / not measured (owner limit N≤4) / not measured | not measured | 0.216 % / 0.989 % / 1.962 % |
| 12 | Verified tasks / GiB-min | 2.54 (N=4, its best point) | not measured | 62.84 (N=10, `BENCHMARKS.md` §12 W52; not re-measured since) |
| 13 | Isolation / privileges | full KVM VM per instance; needs `/dev/kvm` | LXC container sharing the host kernel; needs the binder kernel driver and root for setup | unprivileged `bwrap` (user/mount/pid/net namespaces, seccomp, Landlock); no root, no kernel modules (`acos-sandbox`) |
| 14 | Unused module overhead | n/a — the stock image boots every system service | n/a — full Android system image | 0 ms / 0 MiB for `off` modules (`v0.6.4-NOTES.md` invariant; declared budgets in `docs/MODULES.md`) |

Emulator gate result on the last measured ACOS RC (RELGATE5 Step 6): **12/12 metrics compared, 0 worse
for ACOS.**

## Release-over-release trend

ACOS-only. Fast M4/M6/M8 = ADR-0028 trimmed mean; other latency (incl. tree fast) = median of per-rep p50s (or the §13.4 value
where marked). `inh.` = inherited from v0.4.1 relgate6 (not re-run; 0 ms / 0 MiB off-path invariant
verified).

| Metric | [v0.3.0](v0.3.0.md) | [v0.4.0](v0.4.0.md) | [v0.4.1](v0.4.1.md) | [v0.6.3](v0.6.3.md) | [v0.6.4](v0.6.4.md) |
|---|---:|---:|---:|---:|---:|
| Cold start `m3` (ms) | 4148.25 | 4087.76 | 4079.06 | inh. | inh. |
| Warm launch strict / fast (ms) | 288.4¹ / 143.59 | 287.33 / 148.50 | 300.61 / 147.48 | inh. | inh. |
| Install → APK ready (ms) | 10.0 | 0.0 | 10.0 | inh. | inh. |
| Tap counter strict / fast (ms) | 949.2¹ / 24.93 | 953.78 / 24.76 | 947.50 / 24.80 | inh. | inh. |
| Tap form strict / fast (ms) | 920.0¹ / 29.60 | 924.52 / 29.16 | 923.91 / 29.64 | inh. | inh. |
| UI tree strict / fast (ms) | 41.4¹ / 0.627 | 41.64 / 0.61 | 41.65 / 0.63 | inh. | inh. |
| Screenshot (ms) | 11.7¹ | 11.99 | 12.13 | inh. | inh. |
| Reset strict / fast (ms) | 308.8¹ / 185.46 | 332.94 / 185.09 | 337.76 / 189.73 | inh. | inh. |
| Idle PSS / anon+shmem N=1 (MiB) | 233.49 / 57.94 | 239.99 / 59.36 | 241.14 / 59.78 | inh. | inh. |
| Per-session PSS N=10 (MiB) | 54.62 | 55.28 | 55.60 | inh. | inh. |
| Idle CPU N=1 / 5 / 10 (%) | 0.65 / 2.31 / 3.60 | 0.531 / 2.424 / 4.249 | 0.216 / 0.989 / 1.962 | inh. | inh. |
| Verified tasks / GiB-min | 62.84² | 62.84² | 62.84² | 62.84² | 62.84² |
| Service modules | n/a³ | 24 | 28 | 29 | 31 |
| Scenario YAML files at tag | 165 | 213 | 237 | 246 | 259⁴ |
| Release matrix (`false_pass`) | 33 rows (0) | 34 rows (0) | 43 rows (0) | not run | not run |
| Emulator gate | 12/12 better | 12/12 better | 12/12 better | not run | not run |
| Release gate | RELGATE3 PASS | RELGATE4 + RELFIX4 PASS | RELGATE5 FAIL → RELGATE6 PASS | per-PR only | per-PR only |

1. `BENCHMARKS.md` §13.4 (RELGATE2, RC `169bfa5e`); the final v0.3.0 gate (RELGATE3) reported these
   strict rows only as within noise. v0.3.0 fast/memory/CPU come from RELGATE3; v0.4.0 from the
   `v0.4.0` arm of RELGATE6; v0.4.1 from the `v0.4.1` arm of RELGATE6.
2. One measurement (W52, N=10, 2026-11) reused by every emulator gate; never re-measured per release.
3. The module registry (ADR-0029) arrived in v0.4.0.
4. 257 at `d2326d576` per the v0.6.4 notes; 259 at tag `a51196aa7`.

## Release checklist

Every new release `vX.Y.Z` must, in its release PR:

1. Add `results/metrics/vX.Y.Z.md`, following the per-release template above (header with tag,
   gate RC and sources; latency; memory/CPU; correctness and corpus). Cite the exact repo source of
   every number.
2. Append a `vX.Y.Z` column to the trend table here, and update the ACOS column of the comparison
   table if the release re-ran the A/B gate.
3. If the A/B timing gate was not re-run, write
   `inherited from <last gated release> (not re-run; …)` — never copy old numbers as new ones.
4. If the emulator baseline is re-measured (host, kernel, emulator or image changed), update the
   emulator column and its source. Waydroid stays "architectural reference" until a measured artifact
   exists in the repo.
