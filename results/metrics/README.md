# results/metrics/ — per-release metrics tracker

One place to see how ACOS moves release over release, and how it compares with the stock Android
emulator. **Every number here is copied from a tracked repo source and cites it; nothing is
estimated.** A cell that was not measured says so. Raw JSON stays out of git (AGENTS.md "What may be
committed"); the cited `.md` reports are the record.

Per-release snapshots: [`v0.3.0`](v0.3.0.md) · [`v0.4.0`](v0.4.0.md) · [`v0.4.1`](v0.4.1.md) · [`v0.6.3`](v0.6.3.md) · [`v0.6.4`](v0.6.4.md) · [`v0.7.0`](v0.7.0.md) · [`v0.8.0`](v0.8.0.md) · [`v0.8.1`](v0.8.1.md) · [`v0.9.0`](v0.9.0.md) · [`v0.9.1`](v0.9.1.md) · [`v0.10.0`](v0.10.0.md)

## Latest comparison: stock emulator vs ACOS

- **Stock Android Emulator (Measured):** [`results/handoff/METRICS-REFRESH/REPORT.md`](../handoff/METRICS-REFRESH/REPORT.md) §5
  (2026-12-09 `run-emubench.sh` rerun; raw `emubench-2026-12-09.json` archived outside git;
  emulator 35.6.11.0, API 34 x86_64 `google_apis`, 2048 MiB / 4 vCPU, SwiftShader, KVM; median of ≥5 reps,
  except N=2 where 3 of 5 reps succeeded and 2 failed with `raw screencap short`, and idle CPU (`n=3`)).
- **ACOS (Measured):** [`results/handoff/METRICS-REFRESH/REPORT.md`](../handoff/METRICS-REFRESH/REPORT.md) §3
  (`origin/main` `d9cfb12d3` arm of the 2026-12-09 interleaved A/B vs `v0.4.1`, release build, 3 interleaved reps;
  strict = median of per-rep p50s, fast M4/M6/M8 = ADR-0028 5%-trimmed mean `n=120`; `m9_apk_ready_ms` from
  `install` phase `n=5`).

| # | Metric | Stock emulator (measured, 2026-12-09) | ACOS (measured, `main` `d9cfb12d3`) |
|---:|---|---:|---:|
| 1 | First start on a host (boot image built) → first app frame | 13880.7 ms (`REPORT.md` §5.1) | 4132.80 ms (`m3_cold_start_ms`, noisy cold phase; `REPORT.md` §3.2) |
| 2 | Warm launch → settled tree (strict) / fast settle | 4736.7 ms / no fast-settle route (`REPORT.md` §5.1) | 301.19 ms / 157.24 ms (`REPORT.md` §3.1–3.2) |
| 3 | Install → APK ready | 1158.2 ms (`adb install`, first install; `REPORT.md` §5.1) | 10.0 ms (`m9_apk_ready_ms`, 10 ms granularity, `n=5`; cold scratch 3640 ms; `REPORT.md` §3.2) |
| 4 | Tap → settled, counter (strict / fast) | 1931.7 ms / — (`REPORT.md` §5.1) | 477.80 ms / 25.22 ms (`REPORT.md` §3.1–3.2) |
| 5 | Tap → settled, form (strict / fast) | 1942.0 ms / — (`REPORT.md` §5.1) | 464.19 ms / 26.81 ms (`REPORT.md` §3.1–3.2) |
| 6 | UI tree read (strict / fast) | 1930.1 ms (`uiautomator dump`) / — (`REPORT.md` §5.1) | 41.61 ms / 0.51 ms (`REPORT.md` §3.2) |
| 7 | Fresh PNG screenshot | 551.9 ms (`screencap -p`; `REPORT.md` §5.1) | 11.43 ms (`REPORT.md` §3.2) |
| 8 | Reset → first correct screen (strict / fast) | 453.0 ms / — (`REPORT.md` §5.1) | 321.50 ms / 182.64 ms (`REPORT.md` §3.1–3.2) |
| 9 | N=1 memory: PSS / anon+shmem | 3617.0 / 3570.1 MiB (`REPORT.md` §5.1) | 264.26 / 59.35 MiB (`m1_idle_pss_mib` / `m1_idle_mem_mib`); per-session N=1 244.68 / 57.56 MiB (`REPORT.md` §3.2) |
| 10 | Multi-N memory per instance: PSS / anon+shmem | N=2 3502.2 MiB (`n=3/5`), N=4 3437.2 MiB (mean PSS per instance, throughput run); anon+shmem 3481.0 / 3431.9 MiB/instance (`REPORT.md` §5.1) | N=5 78.75 / 56.57 MiB; N=10 57.56 / 56.30 MiB per session (`REPORT.md` §3.2) |
| 11 | Idle CPU N=1 / N=5 / N=10 (% of one core, total) | 14.40 % / not measured (owner limit N≤4) / not measured (`REPORT.md` §5.1) | 0.266 % / 1.121 % / 1.994 % (`REPORT.md` §3.2) |
| 12 | Verified tasks / GiB-min | 2.54 (`N=4`, `n=5`, its best point; `REPORT.md` §5.1) | not re-measured (`run-suite.sh` W52 pins Nov APK sha256s; held-daemon P5 N=10 loop: 912.31 `s3c` / 459.30 `net` tasks/GiB-min, 50/50 verified, 0 false passes; `REPORT.md` §4) |
| 13 | Isolation / privileges | full KVM VM per instance; needs `/dev/kvm` | unprivileged `bwrap` (user/mount/pid/net namespaces, seccomp, Landlock); no root, no kernel modules (`acos-sandbox`) |
| 14 | Unused module overhead | n/a — the stock image boots every system service | 0 ms / 0 MiB for `off` modules (`v0.6.4-NOTES.md` invariant; declared budgets in `docs/MODULES.md`) |

Emulator gate result on `origin/main` (`d9cfb12d3` vs 2026-12-09 `emubench`, [`METRICS-REFRESH`](../handoff/METRICS-REFRESH/REPORT.md) §5.2): **12/12 metrics compared, 0 worse for ACOS** (11/12 freshly measured on both sides; row 12 `Verified tasks / GiB-minute` used `emu_gate.py`'s built-in W52 fallback `62.84` because `run-suite.sh` is pinned to Nov APK hashes).

## Release-over-release trend

ACOS-only. Fast M4/M6/M8 = ADR-0028 trimmed mean; other latency (incl. tree fast) = median of per-rep p50s (or the §13.4 value
where marked). `inh.` = inherited from v0.4.1 relgate6 (not re-run; 0 ms / 0 MiB off-path invariant
verified).

| Metric | [v0.3.0](v0.3.0.md) | [v0.4.0](v0.4.0.md) | [v0.4.1](v0.4.1.md) | [v0.6.3](v0.6.3.md) | [v0.6.4](v0.6.4.md) | [v0.7.0](v0.7.0.md)¹¹ | [v0.8.0](v0.8.0.md)¹⁵ | main `d9cfb12d3` (2026-12-09, unreleased)⁵ | [v0.8.1](v0.8.1.md) | [v0.9.0](v0.9.0.md) | [v0.9.1](v0.9.1.md) | [v0.10.0](v0.10.0.md) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Cold start first host `m3` (ms) | 4148.25 | 4087.76 | 4079.06 | inh. | inh. | inh.¹¹ | inh.¹⁵ | 4132.80 | 4011.3 | 3990.4 | 4118.9 | 4134.5 |
| Cold start cached boot `m3_cold_start_cached_boot_ms` (ms) | not measured | not measured | not measured | not measured | not measured | not measured | not measured | not measured | not measured | 630.86 | 625.25 | 616.19 |
| Warm launch strict / fast (ms) | 288.4¹ / 143.59 | 287.33 / 148.50 | 300.61 / 147.48 | inh. | inh. | inh.¹¹ | inh.¹⁵ | 301.19 / 157.24 | 302.81 / 149.28 | 301.58 / 149.47 | 303.20 / 157.10 | 308.93 / 162.23 |
| Install → APK ready (ms) | 10.0 | 0.0 | 10.0 | inh. | inh. | inh.¹¹ | inh.¹⁵ | 10.0 | 10.00 | 10.00 | 10.00 | 10.00 |
| Tap counter strict / fast (ms) | 949.2¹ / 24.93 | 953.78 / 24.76 | 947.50 / 24.80 | inh. | inh. | inh.¹¹ | inh.¹⁵ | 477.80¹⁰ / 25.22 | 484.01 / 49.77 | 486.69 / 40.76 | 482.90 / 24.99 | 482.95 / 42.35²⁸ |
| Tap form strict / fast (ms) | 920.0¹ / 29.60 | 924.52 / 29.16 | 923.91 / 29.64 | inh. | inh. | inh.¹¹ | inh.¹⁵ | 464.19¹⁰ / 26.81 | 466.01 / 28.51 | 466.02 / 27.94 | 466.04 / 27.01 | 464.92 / 41.96²⁸ |
| UI tree strict / fast (ms) | 41.4¹ / 0.627 | 41.64 / 0.61 | 41.65 / 0.63 | inh. | inh. | inh.¹¹ | inh.¹⁵ | 41.61 / 0.51 | 41.63 / 0.65 | 41.48 / 0.56 | 41.57 / 0.64 | 41.43 / 0.57 |
| Screenshot (ms) | 11.7¹ | 11.99 | 12.13 | inh. | inh. | inh.¹¹ | inh.¹⁵ | 11.43 | 11.80 | 11.32 | 10.25 | 10.03 |
| Reset strict / fast (ms) | 308.8¹ / 185.46 | 332.94 / 185.09 | 337.76 / 189.73 | inh. | inh. | inh.¹¹ | inh.¹⁵ | 321.50 / 182.64 | 333.34 / 189.99 | 333.21 / 190.97 | 333.45 / 193.46 | 341.33 / 199.57 |
| Idle PSS / anon+shmem N=1 (MiB) | 233.49 / 57.94 | 239.99 / 59.36 | 241.14 / 59.78 | inh. | inh. | inh.¹¹ | inh.¹⁵ | 264.26 / 59.35 | 244.10 / 80.54²² | 270.11 / 58.46²² | 250.37 / 110.32 | 253.30 / 107.07 |
| Per-session PSS N=10 (MiB) | 54.62 | 55.28 | 55.60 | inh. | inh. | inh.¹¹ | inh.¹⁵ | 57.56 | 56.33 | 58.65 | 61.96 | 62.11 |
| Idle CPU N=1 / 5 / 10 (%) | 0.65 / 2.31 / 3.60 | 0.531 / 2.424 / 4.249 | 0.216 / 0.989 / 1.962 | inh. | inh. | inh.¹¹ | inh.¹⁵ | 0.266 / 1.121 / 1.994 | 0.28 / 1.12 / 2.00 | 0.25 / 1.02 / 1.90 | 0.23 / 1.03 / 1.92 | 0.22 / 0.95 / 1.85 |
| Verified tasks / GiB-min | 62.84² | 62.84² | 62.84² | 62.84² | 62.84² | 281.28 (diag.)¹⁴ | 274.14 (diag.)¹⁶ | not re-measured⁶ | 281.26¹⁹ | 292.46 (INCONCLUSIVE)²² | 271.25 | 268.53 |
| Service modules | n/a³ | 24 | 28 | 29 | 31 | 32⁷ | 32⁷ | 32⁷ | 32⁷ | 33 (core + 32)²³ | 33 (core + 32)²⁶ | 35 (core + 34)²⁸ |
| Scenario YAML files at tag | 165 | 213 | 237 | 246 | 259⁴ | 305¹² | 361¹⁷ | 274⁸ | 376²⁰ | 408²³ | 444²⁶ | 508²⁸ |
| Release matrix (`false_pass`) | 33 rows (0) | 34 rows (0) | 43 rows (0) | not run | not run | 72 rows (0)¹³ | 99 rows (0)¹⁸ | not run | Tier 1 46 items (0)²¹ | Tier 1 46 items (0)²⁴ | Tier 1 46 items (0)²⁶ | Tier 1 46 items (0)²⁸ |
| Emulator gate | 12/12 better | 12/12 better | 12/12 better | not run | not run | not run | not run¹⁵ | 12/12 better⁹ | not run | not run²⁴ | not run²⁶ | not run²⁸ |
| Release gate | RELGATE3 PASS | RELGATE4 + RELFIX4 PASS | RELGATE5 FAIL → RELGATE6 PASS | per-PR only | per-PR only | RC gate `e822fc38b` + clean-host `752ae89f3`, local¹³ | clean-host `60b0956c4`, local¹⁵ (2 initial failures fixed on `v080/gate-2fixes`) | METRICS-REFRESH A/B PASS | Metrics + Tier 1 PASS¹⁹ | INCONCLUSIVE²² | PASS | 2 regressions, owner accepted²⁸ |

1. `BENCHMARKS.md` §13.4 (RELGATE2, RC `ea1bf366`); the final v0.3.0 gate (RELGATE3) reported these
   strict rows only as within noise. v0.3.0 fast/memory/CPU come from RELGATE3; v0.4.0 from the
   `v0.4.0` arm of RELGATE6; v0.4.1 from the `v0.4.1` arm of RELGATE6.
2. One measurement (W52, N=10, 2026-11) reused by every emulator gate; never re-measured per release.
3. The module registry (ADR-0029) arrived in v0.4.0.
4. 257 at `d55c70e95` per the v0.6.4 notes; 259 at tag `25bea4861`.
5. `main` `d9cfb12d3` arm of the 2026-12-09 interleaved A/B (`results/handoff/METRICS-REFRESH/REPORT.md` §3).
6. W52 `tools/verify/run-suite.sh` could not re-run (`scenarios/suite/INDEX.yaml` pins Nov APK sha256s and requires `widget-gallery.apk`); held-daemon P5 N=10 loop measured `912.31` `s3c` / `459.30` `net` tasks/GiB-min (50/50 verified, 0 false passes; `REPORT.md` §4).
7. `core` + 31 attachable modules per `docs/MODULES.md`.
8. `git ls-tree -r --name-only d9cfb12d3 scenarios | grep -c '\.yaml$'` = 274.
9. 11/12 metrics freshly measured on both sides; row 12 used `emu_gate.py`'s W52 fallback `62.84` (`REPORT.md` §5.2).
10. Strict tap ~50% faster because guest ripples switched to software `STYLE_SOLID` (`26e80b43f`, `ec9a06824` / `0b54e63fa`): a ~450 ms shorter ripple animation; the strict settle boundary is unchanged (`REPORT.md` §3.2).
11. `v0.7.0` (RC `e822fc38b`, [`v0.7.0.md`](v0.7.0.md)): latency, memory and CPU are `inh.` from `main` `d9cfb12d3` (the right-hand column); **not re-run on `v0.7.0`** because an external `refapp-verify` emulator kept Host `loadavg1 > 4.0`. `started_services` and `accessibility` are `off` by default: `0 ms / 0 MiB` off-path overhead (invariant, not a measurement).
12. `git ls-tree -r --name-only e822fc38b scenarios | grep -c '\.yaml$'` = 305 (RC commit; no tag yet).
13. Strict matrix (`run-matrix.sh --strict --no-build --profile release`): 72/72 correct (1 positive, 71 negative), 0 false pass, 0 false fail, 0 unclassified; re-run clean-host on `752ae89f3` with the same result and both `summary` and `provenance` `verdict_eligible=true`, plus 13/13 `v0.7.0` positives. Also: doc/contract tests 19/19 + 2/2, workspace tests 3,683 passed with 10 env-gated failures and 0 genuine, private-prefix install smoke. Local evidence archived outside git; caveats in [`v0.7.0.md`](v0.7.0.md).
14. `run-suite.sh --rounds 3 --concurrency 10` on `752ae89f3`: `281.28` tasks/GiB-min (rounds 281.01 / 278.12 / 284.78, spread 2.368%, 11/11 verified per round, 0 false pass), **`gate_eligible=false` (`frozen inputs required`: historical APK sha256 pins differ)**. Diagnostic on an unfrozen workload; **not comparable** to the W52 `62.84` (the earlier columns still show `62.84`, a one-off 2026-11 measurement).
15. `v0.8.0` (release branch `60b0956c4`, [`v0.8.0.md`](v0.8.0.md)): latency, memory and CPU are `inh.` from `main` `d9cfb12d3` (the right-hand column); **not re-run on `v0.8.0`**. `started_services` and `accessibility` are `off` by default: `0 ms / 0 MiB` off-path overhead (invariant, not a measurement). Clean-host gate on `60b0956c4`: workspace 3,866 passed / 46 ignored / 19 opt-in-prereq failures / 0 genuine; doc/contract 19/19 + 2/2 + `acos-protocol` 169/169; silent-skip audit 0 sites; strict matrix 99/99 correct (1 positive, 98 negative), 0 false pass / false fail / unclassified / harness-or-timeout, both `verdict_eligible=true`; **two initial gate failures, fixed and re-verified on `v080/gate-2fixes`**: key sweep positive `record-counter` initially failed (`duration_ms 636 < min_duration_ms 1000`; 5/6 positives pass, 3/3 negatives correct), now clean **9/9** (`6/6` positives PASS, `3/3` negatives correct, both `verdict_eligible=true`; `.cache/rc080/v080-sweep-r2.json`); private-prefix `mcp_smoke.py --mode counter` initially failed (`acos_help` `{"overview_chars": 3031, "full_chars": 0}` because `topic: "all"` returns `guide_path` instead of inline `guide`), now **100% PASS** (`{"smoke": "ok"}`, exit 0), with version/doctor/installed verify passing. Emulator gate not run for `v0.8.0`.
16. `run-suite.sh --rounds 3 --concurrency 10` on `60b0956c4`: `274.14` tasks/GiB-min (rounds 273.27 / 270.75 / 278.51, spread 2.833%, 11/11 verified per round, 0 false pass), **`gate_eligible=false` (`frozen inputs required`: historical APK sha256 pins differ)**. Diagnostic on an unfrozen workload; **not comparable** to the W52 `62.84` or the v0.7 diagnostic `281.28`.
17. `git ls-tree -r --name-only 60b0956c4 scenarios | grep -c '\.yaml$'` = 361 (release branch; no tag yet).
18. Strict matrix (`run-matrix.sh --strict --no-build --profile release`) on `60b0956c4`: 99/99 correct (1 positive, 98 negative), 0 false pass / false fail / unclassified / harness-or-timeout; both `summary` and `provenance` `verdict_eligible=true`; local evidence archived outside git; caveats in [`v0.8.0.md`](v0.8.0.md).
19. `v0.8.1` (`release/0.8.1` off `17bf1f72d`, [`v0.8.1.md`](v0.8.1.md), baseline [`tools/bench/baselines/v0.8.1.json`](../../tools/bench/baselines/v0.8.1.json)): **all 73 metrics freshly measured** by `tools/bench/metrics.sh --tier release` on an idle host (`loadavg1=0.69`, `54.86 GiB` free RAM; **zero `inh.` cells**). First frozen, **`gate_eligible=true`** M11 measurement (`run-suite.sh --frozen --rounds 3 --concurrency 10`): `281.26` median / `282.19` mean tasks/GiB-min (`round_spread_pct: 1.74%`, `66/66` distinct scopes, `0` false pass, `workload_sha256: 0972d152...`). Self-comparison via `tools/bench/metrics_compare.py` returned `PASS` (`73/73` PASS, exit 0). Emulator gate not re-run.
20. `git ls-tree -r --name-only HEAD scenarios | grep -c '\.yaml$'` = 376 at `v0.8.1` (`17bf1f72d`).
21. Workability Tier 1 (`tools/verify/workability.sh --tier 1 --profile release --no-build`): **46/46 items PASS** (`28` passed including 18 curated positive scenarios, `mcp:full` 25-tool sweep, `smoke:system-apps`, protocol/doc/layout/silent-skip/status checks + `18` pinned negative twins `FAIL(pinned)`, `0` failed, `0` false pass, `0` expectation mismatches); Tier 0 **7/7 PASS**. Local evidence in `.cache/verify/`.
22. `v0.9.0` (`v090/gate2` work branch `v090-gate2-work` at `a528ba96f`, [`v0.9.0.md`](v0.9.0.md), raw `.cache/metrics/release8`, local only; **baseline not pinned**): `tools/bench/metrics.sh --tier release` host gate ok (`loadavg1=1.69`, `49.80 GiB` free) measured **74 metrics**; comparison against `tools/bench/baselines/v0.8.1.json` via `metrics_compare.py`: **71 PASS, 2 WARN, 0 REGRESSION, 1 INCONCLUSIVE**, overall **INCONCLUSIVE** (exit 2). WARNs: `daemon_webview_anon_shmem_mib` `+6.53 MiB` (`100.48 -> 107.01`, warn budget `5.02`; cause not isolated — stable across reps/runs, binary `+6.9 KiB`, likely long-lived Host-shared broker heap, not attributed to a specific change) and `m8_tap_counter_fast_ms` `slot-shift +30.0 pp` (pooled trimmed mean improved `49.77 -> 40.76 ms`, `-18.11%`; W4 allocation-free occlusion walk restored lower-frame-slot fast taps after the strict burst, samples `<40 ms` `6/120 -> 47/120`). INCONCLUSIVE: `m11_tasks_per_gib_min` `gate_eligible=false` (`host-level/per-run integrals disagree beyond noise`, `SCOPE_MISMATCH`; report p50 `292.46` / mean `291.24`, scope `66/66`, `0` false pass) and saved-report error `noisy phase loop5 rep 3` (`run-suite.sh exited 1`); `accept-baseline` / `emit-release` refused on report errors. Clean targeted reruns (not merged): loop5 `.cache/metrics/release8-loop5-rerun/report.json` PASS 3/3 reps, `noisy_phases: []`; standalone M11 `.cache/metrics/m11rerun/m11.json` `gate_eligible=true`, `PASS`, `293.95` mean / `293.94` median, `round_spread_pct 0.798%`, `0` false pass, `11/11` (+1 UNSUPPORTED). **M1 method correction:** v0.9.0 uses W1's corrected `WarmSampler` that charges every non-product process in the job cgroup back by pid (`m1_idle_mem_mib 58.46 MiB`, `270.11 MiB` PSS); v0.8.1's `80.54 MiB` was a harness accounting artifact, so the `-27.42%` delta is a method correction, not a saving (`results/handoff/V090-W1/REPORT.md`).
23. `v0.9.0` adds `m3_cold_start_cached_boot_ms` (`630.86 ms`; fresh scratch with persistent `ACOS_BOOT_IMAGE_CACHE`, page cache evicted per rep; older columns `not measured`). Module count is `core` + 32 attachable modules = 33 total per `docs/MODULES.md`; scenario count is 408 YAML files at `a528ba96f` (`git ls-tree -r --name-only HEAD scenarios | grep -c '\.yaml$'`).
24. Workability release suite (`tools/verify/workability.sh --profile release --no-build` at `a528ba96f`): Tier 0 **7/7 PASS**, Tier 1 **46/46 items PASS** (`28` passed + `18` pinned negative twins `FAIL(pinned)`, `0` failed, `0` false pass, `0` expectation mismatches; local `.cache/workability-tier{0,1}.json`). Tier 2 and stock emulator gate not run.
25. `v0.9.1` earlier host runs (`v091/gate` work branch at `f4197cc8f`, raw `.cache/metrics/r1` and `.cache/metrics/r2`, local only; superseded by the container-isolated baseline²⁷): both produced **INCONCLUSIVE** because of noisy phases and M11 gate failures. **r1** (host gate ok, `loadavg1=0.97`, `51.6 GiB` free): 74 metrics, **69 PASS, 4 WARN, 1 REGRESSION**; errors `loop10 rep 1 ok=false` and 5 noisy phases; `loop_n1_tasks_per_gib_min` regression `164.03 -> 138.014` (`-15.86%`, cause unknown) was not reproduced in r2. WARNs: `binary_size_bytes.acos-webview` `+309056 B` (`+17.45%`; real growth from WebView provider/broker work W1/W3), `daemon_webview_anon_shmem_mib` `+8.62` (not reproduced in r2: `105.312`, PASS), `m4_launch_fast_ms` slot-shift `-11.7 pp`, `m8_tap_counter_fast_ms` slot-shift `+40.8 pp`. r1 M11 was clean (`gate_eligible=true`, `PASS`, `291.97` p50 / `291.37` mean, `66/66` scopes, `0` false pass, `11/11` +1 UNSUPPORTED). **r2** (host gate ok, `loadavg1=1.33`, `48.77 GiB` free): 74 metrics, **70 PASS, 3 WARN, 0 REGRESSION, 1 INCONCLUSIVE**; WARNs `binary_size_bytes.acos-webview` `+309056 B`, `m4_launch_fast_ms` slot-shift `-23.3 pp`, `m8_tap_counter_fast_ms` slot-shift `+47.5 pp`; `m11_tasks_per_gib_min` was INCONCLUSIVE because the suite host gate failed with `loadavg1 5.79 > 4.00` at `12:24:33Z` (`contaminated_host_gate=true`), although the suite verified `11/11` and `66/66` scopes (`291.89` p50 / `290.77` mean, spread `2.05%`). Saved-report errors: 6 noisy phases (`cold` rep 1/2/3, `loop10` rep 1/3, `loop5` rep 3) and `run-suite.sh exited 1`.
26. `v0.9.1` (`f4197cc8f`): module count `33` (`core` + 32 attachable modules, `docs/MODULES.md`); `444` scenario YAML files (`git ls-tree -r --name-only HEAD scenarios | grep -c '\.yaml$'`). Workability release suite: Tier 0 **7/7 PASS**, Tier 1 **46/46 items PASS** (`28` passed + `18` pinned negative twins `FAIL(pinned)`, `0` failed, `0` skipped, `0` false pass, `0` expectation mismatches). WebView scenarios (19 positive + 19 negative, plus `w3-remove-task-second-task` and its negative twin) all matched expectations; `webview-pinch-clamp` 5/5 PASS; `webview-fair` 6/6 PASS (known pre-existing first-run flake after a fresh broker start is carried as a limitation); `ACOS_WEBVIEW_TEST=1 cargo test --release -p acos-webview` 117 passed / 0 failed / 0 ignored; framework overlay real-jar `5` tests OK (no skip); `tools/compat/test_run_app_set.py` 48 tests OK. Tier 2 and stock emulator gate not run.
27. `v0.9.1` container-isolated baseline (`release/0.9.1` merge `0328ef1c1`, [`v0.9.1.md`](v0.9.1.md), baseline [`tools/bench/baselines/v0.9.1.json`](../../tools/bench/baselines/v0.9.1.json), raw `.cache/metrics/iso-r3`, local only): one `tools/bench/isolated/run.sh --tier release --accept-baseline tools/bench/baselines/v0.9.1.json --emit-release v0.9.1` run inside a Docker container (`--cpuset-cpus=0-23 --cpus=24 --memory=40g --cgroupns=private`, private `/sys/fs/cgroup` with a user-scope shim) and `ACOS_METRICS_ISOLATION=container` produced **74/74 PASS**, `overall_verdict=PASS`, `exit_code=0`, `errors=[]`, `noisy_phases=[]`. The container image includes the Chromium/WebView runtime libraries and uses the shared webview cache, so both `daemon_netd_anon_shmem_mib` (`62.04 MiB`) and `daemon_webview_anon_shmem_mib` (`104.76 MiB`) were measured. The isolated host gate passed on allocation-local signals: cgroup memory headroom `39.97 GiB` (limit `40 GiB`, minimum `30 GiB`), CPU pressure `some avg10=0.00%` (maximum `10%`), affinity/cpuset `0-23`, and the local process scan found no other ACOS process. Across the 21 phase windows, CPU pressure `some avg10` stayed `0.00-4.25%` and cgroup headroom `39.64-40.01 GiB`. M11: **`gate_eligible=true`** (`N=10 x 3 rounds`), `11/11` verified (`1` UNSUPPORTED T05), `0` false pass/fail, `66/66` distinct scopes, `round_m11 271.25 / 268.36 / 271.44` (`round_spread_pct 1.141%`), median `271.25` / mean `270.34` tasks/GiB-min, `verdict_vs_bar=PASS`; `provenance.verdict_eligible=true`. `--accept-baseline` pinned the generated report and `--emit-release` regenerated [`v0.9.1.md`](v0.9.1.md) and the trend table (no hand-edits). The pinned baseline has no comparison rows, like `v0.8.1`; differences against `v0.8.1` remain a separate `metrics_compare.py` comparison, not part of this self-pass.
28. `v0.10.0` (runtime `aa15837ad`, [`v0.10.0.md`](v0.10.0.md)): one container-isolated `tools/bench/isolated/run.sh --tier release` run against the v0.9.1 baseline: 70 pass, 2 warn, 2 regressions, no noisy phase. The owner accepted both regressions (quick counter and form taps) on 2026-12-23: a quick reply now waits for the frame that shows the change. **Baseline not pinned.** Scenario YAML count from `git ls-files scenarios`; 507 of them run. The emulator gate did not run.

Cold start metrics: `m3_cold_start_ms` is the first start on a host (boot image built): fresh session
scratch including boot-image `dex2oat`, page cache evicted per rep. `m3_cold_start_cached_boot_ms`
is a fresh session scratch with an already-built persistent boot-image cache
(`ACOS_BOOT_IMAGE_CACHE`), page cache evicted per rep. Older releases did not measure the cached-boot
variant and are labelled `not measured`.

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
   emulator column and its source.
