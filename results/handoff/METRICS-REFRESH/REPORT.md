# METRICS-REFRESH — Fresh ACOS (`origin/main`) vs `v0.4.1` & Stock Android Emulator (2026-12-09)

> Raw JSON, per-phase logs, merged baselines, `ab-compare` output, `emubench` logs/JSON, `emu_gate` output, and P5 loop JSONs are archived outside git on the host at `~/acos-evidence/metrics-refresh-20261209/`.

## 1. Scope & Host Facts

- **Purpose:** Replace stale "inherited from v0.4.1" timing, memory, CPU, and stock-emulator comparison cells in [`results/metrics/README.md`](../../metrics/README.md) with fresh, release-build measurements on `origin/main`.
- **Arm A (`v0.4.1`):** tag `v0.4.1`, commit `e645c6b0239494641f49ff38cb02ff037f9d86a7` (`e645c6b02`), built in detached worktree `.cache/wt-v041` with `RUSTFLAGS="-A invalid_runtime_symbol_definitions"` (required for unmodified `v0.4.1` under host `rustc 1.100.1` on `crates/acos-native-loader/src/bionic/mod.rs:539`, which `origin/main` already allows via `#[allow(invalid_runtime_symbol_definitions)]`; zero code changes to `v0.4.1`).
- **Arm B (`origin/main`):** commit `d9cfb12d3a48215e24262b3ce60cea9724077a43` (`d9cfb12d3`), branch `metrics/refresh-2026-12-09`.
- **Host:** `Linux arch 7.2.11-arch1-1 x86_64`, AMD Ryzen 9 9950X 16-Core Processor (32 hardware threads), `61,908 MiB` (`60.46 GiB`) RAM, 0 swap.
  - Before builds/runs: ~40–42 GiB `MemAvailable` (~30–34% RAM used); `/` 677–681 GiB / 945 GiB (76% used, < 85% limit).
  - During EMUBENCH N=4: peak host RAM used `56.86%` (`26,707 MiB` available), well below the 85%/90% guard ceilings.
- **Toolchain / Emulator:**
  - `rustc 1.100.1 (20ddd0171 2026-11-25)`
  - Stock Android Emulator `35.6.11.0 (build_id 13610412)`, KVM, `system-images;android-34;google_apis;x86_64`, 2048 MiB RAM / 4 vCPU, `swiftshader_indirect`, 1080×2400 @ 420 dpi, private `adb` server on port `5039` (`--one-device none`; port `5037` and physical phone `PHONE_SERIAL` untouched).
- **Binary SHA-256s (release profile):**
  - `v0.4.1` (`e645c6b02`): `acos` `b00fcf472678812c616216327d22d9fe4a066f5d4a4ffec49ed8610b1d248d46`, `acos-art` `a70db5c8e5fff9c0fcefa803fc090a4273f976caf27f30eacaea5033e95112cc`, `acos-netd` `10d130d9eb6fab6e03059c57a565fcc2fbcb10289b7a46037708c976dc9f6472`
  - `main` (`d9cfb12d3`): `acos` `f3c796f77dc261a0ab3702ae894ff8abc90a5b9c4e9b9a878ea9cf16c89ec389`, `acos-art` `a7a03160c3532c2378da1274fbf558b314b86a262155f694de2d07def46bed1a`, `acos-netd` `56443efc834c26a56e6a571f254cb2b2637f2b6fe29e823ab11cf7bfa905979d`

---

## 2. Exact Commands Run

```bash
# Build origin/main (Arm B) & fixtures
source tools/dev/agent-env.sh
export CARGO_TARGET_DIR="$PWD/.cache/target"
unset TMPDIR
tools/guard/guarded.sh --mem 12G --time 900 -- cargo build --release --offline -p acos-cli -p acos-art -p acos-netd
tools/build/build-apps.sh

# Build v0.4.1 (Arm A) & fixtures in detached worktree .cache/wt-v041
cd .cache/wt-v041
source tools/dev/agent-env.sh
export CARGO_TARGET_DIR="$PWD/.cache/target"
export RUSTFLAGS="-A invalid_runtime_symbol_definitions"
unset TMPDIR
tools/guard/guarded.sh --mem 12G --time 900 -- cargo build --release --offline -p acos-cli -p acos-art -p acos-netd
tools/build/build-apps.sh

# Interleaved 3-rep A/B (reps 1..3: A latency,cold -> A memory -> B latency,cold -> B memory)
# Each group run under:
tools/art-runtime/run-exclusive.sh --task REFRESH-AB --exclusive -- \
  tools/guard/guarded.sh --mem <8G|16G> --time 600 -- \
  python3 tools/bench/acos_bench.py --bundle <latency,cold|memory> --acos <bin> \
    --out-dir <repdir> --scratch-root <scratch> \
    --reps 20 --fast-reps 40 --p11-reps 3 --loops 0 --animations on

# Install (m9_apk_ready_ms, n=5) on both arms
tools/art-runtime/run-exclusive.sh --task REFRESH-INSTALL --exclusive -- \
  tools/guard/guarded.sh --mem 12G --time 300 -- \
  python3 -I tools/bench/acos_bench.py --phase install --acos <bin> \
    --scratch <scratch> --out <install.json> --reps 5

# Merge & compare
python3 tools/bench/acos_bench.py --merge --run-dir .cache/ab/run-v041 \
  --acos .cache/wt-v041/.cache/target/release/acos --out .cache/ab/v041.json --markdown .cache/ab/v041.md --mode full
python3 tools/bench/acos_bench.py --merge --run-dir .cache/ab/run-main \
  --acos .cache/target/release/acos --out .cache/ab/main.json --markdown .cache/ab/main.md --mode full
python3 tools/bench/ab-compare.py \
  --a .cache/ab/v041.json --b .cache/ab/main.json \
  --label-a "v0.4.1 (e645c6b02)" --label-b "main (d9cfb12d3)" \
  --json .cache/ab/ab-compare.json

# P5 held-daemon agent loop (N=1,5,10) on origin/main
tools/art-runtime/run-exclusive.sh --task REFRESH-LOOP --exclusive -- \
  tools/guard/guarded.sh --mem 16G --time 600 -- \
  python3 tools/bench/acos_bench.py --bundle loop1,loop5,loop10 \
    --acos .cache/target/release/acos --out-dir .cache/ab/loop-main \
    --scratch-root .cache/ab/scratch/loop-main --reps 20 --fast-reps 40 --p11-reps 3 --loops 0 --animations on

# Stock emulator baseline (isolated ADB port 5039) & gate
ANDROID_ADB_SERVER_PORT=5039 /usr/bin/adb --one-device none start-server
ANDROID_ADB_SERVER_PORT=5039 tools/art-runtime/emubench/run-emubench.sh
python3 tools/art-runtime/emubench/emu_gate.py \
  --acos .cache/ab/main-gate-doc.json \
  --emu results/bench/emubench-2026-12-09.json \
  --noise 5 --md .cache/ab/emu-gate.md --json .cache/ab/emu-gate.json
```

---

## 3. ACOS Interleaved A/B (`v0.4.1` vs `origin/main`)

All 18 phase runs (`run-v041/rep-{1,2,3}/{latency,cold,memory}.json` and `run-main/rep-{1,2,3}/{latency,cold,memory}.json`) completed `ok=True` with zero failures.
- **Noisy-phase audit:** all 6 `latency` phases (`loadavg1` `0.96–2.57`) and all 6 `memory` phases (`loadavg1` `0.57–2.29`) were clean (`noisy: false`). All 6 `cold` phases were flagged `noisy: true` (`v0.4.1` `loadavg1` `7.33–10.67`; `main` `loadavg1` `6.03–9.30`), matching RELGATE6 (`4.17–9.16`) as the 1-minute load tail after 20 back-to-back cold boots (`M3` delta `+0.61%`).

### 3.1 ADR-0028 Lattice Gate (Fast-Settle Metrics, `n=120/120`) — **PASS (0 regressions)**

| Metric | `v0.4.1` trimmed | `main` trimmed | Delta | Delta % | Threshold | First slot A → B | Verdict |
|---|---:|---:|---:|---:|---|---|---|
| `m4_launch_fast_ms` | 151.25 | 157.24 | +6.00 ms | +3.97% | > +5% & +2 ms | 25% → 7% | **within-noise (`SLOT-SHIFT -18 pp`)** |
| `m6_reset_fast_ms` | 189.88 | 182.64 | -7.23 ms | -3.81% | > +5% & +2 ms | 7% → 9% | **within-noise** |
| `m8_tap_counter_fast_ms` | 24.79 | 25.22 | +0.43 ms | +1.72% | > +5% & +2 ms | 50% → 48% | **within-noise** |
| `m8_tap_form_fast_ms` | 28.66 | 26.81 | -1.85 ms | -6.46% | > +5% & +2 ms | 100% → 100% | **within-noise** |

### 3.2 Full Old-Gate Metric Table (Medians of Per-Rep p50s, `ab-compare.py` `rc=0`) — **PASS (0 regressions)**

| Metric | `v0.4.1` median (per-rep) | `main` median (per-rep) | `main` pooled p50 / p95 | Delta | Delta % | Threshold (rel / abs) | Verdict |
|---|---:|---:|---:|---:|---:|---|---|
| `m3_cold_start_ms` | 4107.81 (`[4084.08, 4123.28, 4107.81]`) | 4132.80 (`[4137.81, 4132.80, 4090.15]`) | 4121.73 / 4256.53 | +24.99 ms | +0.61% | ±5.00% / 2.00 | within-noise (noisy cold) |
| `m4_launch_strict_ms` | 287.16 (`[299.93, 287.16, 286.06]`) | 301.19 (`[302.40, 301.19, 287.50]`) | 300.90 / 311.72 | +14.03 ms | +4.89% | ±10.00% / 2.00 | within-noise (~1 frame) |
| `m4_launch_fast_ms` | 151.76 (`[151.76, 151.46, 152.38]`) | 159.10 (`[159.92, 159.10, 151.51]`) | 152.51 / 169.01 | +7.34 ms | +4.84% | ±10.00% / 2.00 | within-noise |
| `m5_screenshot_ms` | 11.60 (`[11.74, 11.60, 11.40]`) | 11.43 (`[11.43, 11.30, 11.47]`) | 11.38 / 12.10 | -0.17 ms | -1.50% | ±5.00% / 2.00 | within-noise |
| `m6_reset_strict_ms` | 335.72 (`[335.72, 339.08, 327.91]`) | 321.50 (`[321.50, 320.57, 333.65]`) | 330.96 / 348.54 | -14.22 ms | -4.24% | ±8.00% / 2.00 | within-noise |
| `m6_reset_fast_ms` | 191.20 (`[191.20, 197.00, 183.73]`) | 178.29 (`[174.45, 178.29, 189.97]`) | 181.17 / 205.73 | -12.91 ms | -6.75% | ±14.00% / 2.00 | within-noise |
| `m7_tree_strict_ms` | 41.44 (`[41.44, 41.58, 41.33]`) | 41.61 (`[41.61, 41.68, 41.43]`) | 41.54 / 41.86 | +0.16 ms | +0.39% | ±5.00% / 2.00 | within-noise |
| `m7_tree_fast_ms` | 0.60 (`[0.62, 0.60, 0.46]`) | 0.51 (`[0.46, 0.51, 0.66]`) | 0.55 / 0.90 | -0.09 ms | -15.35% | ±40.00% / 2.00 | within-noise |
| **`m8_tap_counter_strict_ms`** | 947.11 (`[946.67, 947.11, 948.65]`) | **477.80** (`[477.80, 476.36, 479.82]`) | 477.51 / 490.24 | **-469.31 ms** | **-49.55%** | ±5.00% / 2.00 | **improved** |
| `m8_tap_counter_fast_ms` | 24.61 (`[24.61, 24.60, 24.76]`) | 24.72 (`[31.08, 24.72, 24.27]`) | 30.42 / 34.41 | +0.11 ms | +0.46% | ±40.00% / 2.00 | within-noise |
| **`m8_tap_form_strict_ms`** | 928.90 (`[928.90, 924.22, 930.38]`) | **464.19** (`[464.19, 465.05, 463.62]`) | 464.46 / 475.26 | **-464.71 ms** | **-50.03%** | ±5.00% / 2.00 | **improved** |
| **`m8_tap_form_fast_ms`** | 29.13 (`[29.13, 29.70, 27.57]`) | **26.63** (`[26.63, 26.60, 27.01]`) | 26.67 / 28.38 | **-2.50 ms** | **-8.57%** | ±5.00% / 2.00 | **improved** |
| `tap_ack_ms` | 5.00 (`[5.0, 5.0, 5.0]`) | 5.00 (`[5.0, 5.0, 5.0]`) | 5.00 / 5.00 | 0.00 ms | +0.00% | ±5.00% / 2.00 | within-noise |
| `teardown_ms` (GL1) | 21.00 (`[21.0, 21.0, 21.0, 23.5, 21.0, 20.0]`) | 21.25 (`[20.0, 22.0, 21.0, 21.5, 21.0, 23.0]`) | 21.00 / 24.00 | +0.25 ms | +1.19% | ±17.00% / 2.00 | within-noise |
| `teardown_wall_ms` | 21.85 (`[21.56, 22.06, 21.85, 24.41, 21.85, 21.25]`) | 22.22 (`[21.45, 22.61, 21.97, 22.47, 21.92, 23.96]`) | 21.87 / 24.92 | +0.37 ms | +1.69% | ±16.00% / 2.00 | within-noise |
| `cpu_active_tap_strict_pct` | 41.88 (`[41.88, 42.56, 36.08]`) | 43.19 (`[43.19, 40.36, 44.63]`) | 43.19 / 44.48 | +1.30 | +3.12% | ±14.00% / 0.20 | within-noise |
| `cpu_idle_n1_pct` | 0.299 (`[0.315, 0.299, 0.249]`) | 0.266 (`[0.282, 0.249, 0.266]`) | 0.266 / 0.280 | -0.033 | -11.04% | ±13.00% / 0.20 | within-noise |
| `cpu_idle_n5_pct` | 1.038 (`[1.088, 1.022, 1.038]`) | 1.121 (`[1.121, 0.956, 1.121]`) | 1.121 / 1.121 | +0.083 | +8.00% | ±30.00% / 0.20 | within-noise |
| `cpu_idle_n10_pct` | 1.911 (`[2.160, 1.863, 1.911]`) | 1.994 (`[2.221, 1.993, 1.994]`) | 1.994 / 2.198 | +0.083 | +4.34% | ±23.00% / 0.20 | within-noise |
| `cpu_idle_n1_per_session_pct` | 0.299 | 0.266 | 0.266 / 0.280 | -0.033 | -11.04% | ±13.00% / 0.20 | within-noise |
| `cpu_idle_n5_per_session_pct` | 0.208 | 0.224 | 0.224 / 0.224 | +0.016 | +7.69% | ±30.00% / 0.20 | within-noise |
| `cpu_idle_n10_per_session_pct` | 0.191 | 0.199 | 0.199 / 0.220 | +0.008 | +4.19% | ±24.00% / 0.20 | within-noise |
| `wakeups_idle_n1_per_s` | 1.211 (`[1.212, 1.211, 1.211]`) | 1.228 (`[1.227, 1.228, 1.228]`) | 1.228 / 1.228 | +0.017 | +1.40% | ±10.00% / 0.20 | within-noise |
| `wakeups_idle_n5_per_s` | 2.078 (`[2.078, 2.076, 2.092]`) | 2.160 (`[2.160, 2.192, 2.126]`) | 2.160 / 2.189 | +0.082 | +3.95% | ±10.00% / 0.20 | within-noise |
| `wakeups_idle_n10_per_s` | 3.121 (`[3.191, 3.121, 3.104]`) | 3.219 (`[3.234, 3.202, 3.219]`) | 3.219 / 3.232 | +0.098 | +3.14% | ±10.00% / 0.20 | within-noise |
| `m1_idle_mem_mib` | 57.93 (`[60.80, 57.93, 57.34]`) | 59.35 (`[59.46, 58.14, 59.35]`) | 59.35 / 59.45 | +1.43 MiB | +2.46% | ±5.00% / 0.50 | within-noise |
| `m1_idle_pss_mib` | 240.15 (`[240.15, 238.77, 262.00]`) | 264.26 (`[241.24, 264.26, 265.79]`) | 264.26 / 265.64 | +24.11 MiB | +10.04% | ±18.00% / 0.50 | within-noise (note 1) |
| `m2_per_session_anon_shmem_n1` | 56.20 (`[59.12, 56.20, 55.65]`) | 57.56 (`[57.66, 56.39, 57.56]`) | 57.56 / 57.65 | +1.36 MiB | +2.42% | ±5.00% / 0.50 | within-noise |
| `m2_per_session_anon_shmem_n5` | 56.37 (`[56.61, 56.37, 55.81]`) | 56.57 (`[56.69, 55.85, 56.57]`) | 56.57 / 56.68 | +0.20 MiB | +0.36% | ±3.00% / 0.50 | within-noise |
| `m2_per_session_anon_shmem_n10` | 56.29 (`[56.29, 56.53, 56.01]`) | 56.30 (`[56.30, 55.93, 56.35]`) | 56.30 / 56.35 | +0.01 MiB | +0.02% | ±3.00% / 0.50 | within-noise |
| `m2_per_session_pss_n1` | 221.27 (`[221.27, 219.46, 242.66]`) | 244.68 (`[220.85, 244.68, 245.47]`) | 244.68 / 245.39 | +23.42 MiB | +10.58% | ±20.00% / 0.50 | within-noise (note 1) |
| `m2_per_session_pss_n5` | 73.96 (`[73.96, 73.64, 78.13]`) | 78.75 (`[74.42, 78.75, 79.32]`) | 78.75 / 79.26 | +4.79 MiB | +6.47% | ±11.00% / 0.50 | within-noise (note 1) |
| `m2_per_session_pss_n10` | 57.44 (`[55.30, 57.98, 57.44]`) | 57.56 (`[55.40, 57.56, 57.89]`) | 57.56 / 57.86 | +0.12 MiB | +0.21% | ±8.00% / 0.50 | within-noise |
| `m9_apk_ready_ms` (separate `install` phase, `n=5`) | 10.0 (`[10.0, 10.0, 10.0, 10.0, 10.0]`) | 10.0 (`[10.0, 10.0, 10.0, 10.0, 10.0]`) | 10.0 / 10.0 | 0.0 ms | 0.00% | — | equal (10 ms tick; cold scratch 3670 → 3640 ms) |

**Note 1 (`m1_idle_pss_mib` / `m2_per_session_pss_n1`):** `ab-compare.py` scored these `within-noise` because `+10.04%` and `+10.58%` are inside its `±18%` / `±20%` thresholds. Both arms saw the same one-way step of about +24 MiB in total PSS that began mid-run (inside `v0.4.1` rep 2, between its N=5 and N=10 phases) and persisted for every later phase of both arms (`v0.4.1` rep 3: `262.00 MiB`; `main` reps 2–3: `264.26 / 265.79 MiB`; earlier reps 238.77–241.24 MiB). The step is a constant ~24 MiB of total PSS independent of N (+24 at N=1, ≈+4.8×5 at N=5, ≈+2.4×10 at N=10), and every phase recorded `other_acos: []`. Private `anon+shmem` stayed flat (`57.93 → 59.35 MiB` at N=1, `56.29 → 56.30 MiB` at N=10). This points to a host-side change in shared/file-backed page residency rather than private memory growth on `main`; the exact mappings were not measured (no `smaps` diff), so the cause is a hypothesis.

**Regressions:** **None.** Zero metrics regressed under either the old p50 gate or the ADR-0028 lattice gate. Strict tap settle improved by ~50% (`947.1 → 477.8 ms` counter, `928.9 → 464.2 ms` form). Cause: `26e80b43f` (v0.6.2) and `ec9a06824` / `0b54e63fa` (PR #45) switched guest `RippleDrawable` from Android 14's default `STYLE_PATTERNED` (`RippleAnimationSession`, 450 ms enter + 375 ms exit) to `STYLE_SOLID` with `setForceSoftware(true)` (`RippleForeground`, 225 ms hold + 150 ms exit) in `LaunchMain.java`, so the ripple animation the strict settle waits out is ~450 ms shorter. The strict settle boundary itself is unchanged (`LaunchMain.checkSettle()`, `tools/bench/acos_bench.py` and the host `draw_seq` wait are identical on both arms); launch, reset and fast tap stayed flat.

---

## 4. Throughput (`verified tasks / GiB-min`)

1. **W52 Suite M11 (`tools/verify/run-suite.sh --rounds 3 --concurrency 10`):** **Not re-measured** on `origin/main`. `run-suite.sh` enforces pinned November 2026 `apk_sha256` values in `scenarios/suite/INDEX.yaml` (e.g. `counter.apk` `e037aee2...`, whereas freshly built `fixtures/build/apps/counter.apk` is `ce6a144c...`) and requires `widget-gallery.apk`, which `tools/build/build-apps.sh` no longer builds (`run-suite` exited rc=2 before running). Per task honesty rules, the historical W52 number (`62.84`) is **not** copied as a fresh `main` measurement.
2. **Held-daemon P5 Agent Loop (`acos_bench.py --bundle loop1,loop5,loop10`, 1 rep, `origin/main`):**

| N | Verified / Measured | False passes | Loop p50 (ms/task) | Tasks / s | Tasks / GiB-min (cgroup `memory.current`) | Tasks / GiB-min (`anon+shmem`) | Tasks / GiB-min (`anon+shmem`, churn-safe `s3c`) |
|---:|---|---:|---:|---:|---:|---:|---:|
| 1 | 21 / 21 | 0 | 936.12 | 0.841 | 229.10 | 356.56 | 847.77 |
| 5 | 25 / 25 | 0 | 932.10 | 2.368 | 539.95 | 378.94 | 1055.61 |
| 10 | 50 / 50 | 0 | 939.66 | 4.019 | 892.15 | 459.30 | 912.31 |

---

## 5. Stock Emulator Baseline (`emubench`) & Gate

### 5.1 Fresh Emulator Run (`emubench-2026-12-09.json`)

- `n1-cold` (`n=5`, 0 errors), `n1-warm` (`n=5`/`10`/`3`, 0 errors), `n4` (`n=5`, 0 errors), `n2` (`n=3` of 5 succeeded; reps 2 and 4 failed with `raw screencap short: 3079440 < 10368000` and `8185680 < 10368000` and are recorded honestly in `errors`). Zero `qemu-system-x86_64` processes remained after postflight.

| Metric | p50 | p90 | n | Spread % | Notes |
|---|---:|---:|---:|---:|---|
| `cold_first_frame_ms` (`cold_boot` + `cold_launch`) | 13880.7 ms | 20778.0 ms | 5 | 71.9% | `cold_boot_ms` 12947.8 ms + `cold_launch_ms` 932.8 ms |
| `warm_boot_snapshot_ms` | 849.3 ms | 1056.0 ms | 5 | 25.0% | quickboot snapshot boot |
| `warm_launch_tree_ms` | 4736.7 ms | 5067.4 ms | 5 | 10.6% | settled-tree boundary; frame-only ref `warm_launch_ms` 288.7 ms |
| `install_ms` (first install) | 1158.2 ms | 1345.8 ms | 5 | 32.4% | `n4.install_ms` warm reinstall 290.4 ms (`n=20`) |
| `tap_counter_ms` | 1931.7 ms | 1947.0 ms | 10 | 1.9% | `adb input tap` + `uiautomator dump` |
| `tap_form_ms` | 1942.0 ms | 1957.4 ms | 10 | 2.2% | `Name is required` oracle |
| `ui_tree_ms` | 1930.1 ms | 2172.0 ms | 10 | 27.7% | `uiautomator dump /dev/tty` |
| `screenshot_ms` | 551.9 ms | 588.8 ms | 10 | 15.2% | `adb exec-out screencap -p` |
| `reset_ms` | 453.0 ms | 464.5 ms | 5 | 10.6% | `force-stop` + `pm clear` + launch |
| `idle_pss_mib` / `idle_anon_shmem_mib` | 3617.0 / 3570.1 MiB | 3617.0 / 3570.1 MiB | 5 | 0.0% | `idle_rss_mib` 3622.3 MiB; `app_pss_mib` 40.3 MiB |
| `cpu_idle_pct` | 14.40 % | 14.96 % | 3 | 11.2% | 10 s idle window on QEMU |
| `n2_pss_mib_per_instance` / `n2_tasks_per_gib_min` | 3502.2 MiB / 2.44 | 3504.5 / 2.48 | 3 | 0.3% / 10.6% | 2 of 5 reps failed (`raw screencap short`); anon+shmem per instance 3481.0 MiB (`n=3`) |
| `n4_pss_mib_per_instance` / `n4_tasks_per_gib_min` | 3437.2 MiB / 2.54 | 3441.7 / 2.56 | 5 | 0.6% / 10.5% | 60/60 verified tasks, `n4_cpu_pct_per_instance` 127.6%; anon+shmem per instance 3431.9 MiB (`n=5`) |

### 5.2 Emulator Gate (`emu_gate.py`) — **PASS (12/12 better, 0 worse)**

Note: `emu_gate.py` reads pooled `p50` from `main-gate-doc.json` (`main.json` + `m9_apk_ready_ms` from `install-main.json`) and uses its built-in W52 fallback (`62.84`) for row 12 (`m11_tasks_per_gib_min_n10`) because W52 `run-suite.sh` could not be re-run on `main`. On all **11/11** freshly measured rows, ACOS `origin/main` beats the 2026-12-09 emulator baseline (`0` worse).

| Metric | ACOS (`main`) | Emulator (`2026-12-09`) | Unit | Better | Delta | Verdict |
|---|---:|---:|---|---|---:|---|
| Cold boot → first app frame | 4122 | 13881 | ms | ACOS | -70.3 % | better |
| Warm launch → readable settled UI tree | 300.9 | 4737 | ms | ACOS | -93.6 % | better |
| Tap → settled UI result (counter) | 477.5 | 1932 | ms | ACOS | -75.3 % | better |
| Tap → settled UI result (form) | 464.5 | 1942 | ms | ACOS | -76.1 % | better |
| UI tree read with text | 41.5 | 1930 | ms | ACOS | -97.8 % | better |
| Fresh PNG screenshot | 11.4 | 551.9 | ms | ACOS | -97.9 % | better |
| Install → APK ready to launch | 10.0 | 1158 | ms | ACOS | -99.1 % | better |
| Reset → first correct screen | 331.0 | 453.0 | ms | ACOS | -26.9 % | better |
| Instance memory, PSS | 264.3 | 3617.0 | MiB | ACOS | -92.7 % | better |
| Instance memory, anon+shmem | 59.4 | 3570.1 | MiB | ACOS | -98.3 % | better |
| Idle CPU | 0.3 | 14.4 | % of one core | ACOS | -98.2 % | better |
| Verified tasks / GiB-minute *(W52 fallback)* | 62.84 *(W52)* | 2.54 | tasks/GiB-min | ACOS | -96.0 % | better *(not re-measured)* |
| Warm launch → launcher-frame change *(ref only)* | 300.9 | 288.7 | ms | -- | -- | REFERENCE (not gated) |
