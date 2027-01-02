# Raydo tooling

## Layout

Scripts live in a topic folder, never loose in `tools/` (only this README does;
`tools/verify/check-layout.sh` enforces it).

| Folder | What lives there |
|---|---|
| `build/` | fixture, app, Flutter, RN, arm64 and WebView-provider builds; generators (`gen-*.py`); `apk_append.py` |
| `fetch/` | one-time downloads/extracts: AOSP reference, bionic sysroot, qemu, boot classpath, SwiftShader ICD build |
| `gms/` | opt-in microG APK fetcher (`fetch-microg.sh`) |
| `guard/` | `guarded.sh` (mandatory host memory/wall-clock wrapper) and `ramguard.sh` |
| `dev/` | developer environment: `agent-env.sh`, `q` (quiet cargo wrapper), `gen-code-map.py` (crate/symbol index), `link-worktree-prereqs.sh`, `check-tree-clean.sh` |
| `verify/` | gates and suites: `workability.sh`, `verify-all.sh`, `run-suite.sh`, `run-matrix.sh`, `accept-bundle.sh`, `check-layout.sh`, `check-private.py`, … |
| `bench/` | benchmark harnesses, A/B drivers, the unified metrics runner, statistical comparison and `benchlib.py` |
| `probes/` | one-off investigation probes and comparison drivers |
| `phone/`, `parity/`, `oracle/`, `compat/`, `art-runtime/`, `release/`, `view/`, `metro/`, `sccache/`, `wvkill/`, `tests/`, `keystore-k5b/` | as named |

New script? Pick the folder above; if none fits, add a folder and a row here.

## microG opt-in APKs

`tools/gms/fetch-microg.sh` downloads the pinned official microG Services and
Companion release pair into the private cache (`$RAYDO_CACHE/.cache/microg` or
`.cache/microg`). It verifies the release tag, both package names, versions,
release signer, SHA-256 digests and LICENSE before publishing the pair with
LICENSE and NOTICE. Set `ANDROID_HOME` or `ANDROID_SDK_ROOT` and have
`apksigner` on `PATH` (or in the SDK build-tools). Cached APKs stay outside Git.

## Third-party notices

`tools/release/gen-third-party-notices.py` regenerates the Rust section of
`THIRD_PARTY_NOTICES.md` from `cargo metadata --offline`. Run it after each
`Cargo.lock` change. `--check` reports an out-of-date file.

## Agent ergonomics

| Command | What it does |
|---|---|
| `tools/dev/q check\|build\|test\|clippy [cargo args...]` | Runs cargo with full output in `.cache/logs/q-<timestamp>-<pid>.log` and filters Cargo progress while showing diagnostics, failures, summaries, exit status and the log path. Respects `CARGO_TARGET_DIR` and wraps cleanly under `tools/guard/guarded.sh`. |
| `python3 tools/dev/gen-code-map.py [--out PATH]` | Writes a compact crate/module/public-symbol index to `.cache/CODE_MAP.md` (or `PATH`), excluding frozen crates, generated AIDL tables and tests. |

## Hill climbing with the ART task suite

Build the release binaries and prepare the standard and dogfood fixtures first.
Freeze the inputs once per experiment. Reuse the same APKs, reference pixels and
task definitions for both builds on the same Host. A new snapshot starts a new
comparison series. Keep the input manifest and raw JSON outside git.

```bash
source tools/dev/agent-env.sh
export CARGO_TARGET_DIR="$PWD/.cache/target"
mkdir -p .cache/hill
tools/verify/run-suite.sh --freeze-inputs .cache/hill/inputs.json
# Repeat for the candidate with its own release binaries and candidate.json.
tools/art-runtime/run-exclusive.sh --task HILL --exclusive -- \
  tools/guard/guarded.sh --mem 16G --time 900 -- tools/verify/run-suite.sh \
  --inputs .cache/hill/inputs.json --rounds 3 --concurrency 10 \
  --raydo "$CARGO_TARGET_DIR/release/raydo" --raydo-art "$CARGO_TARGET_DIR/release/raydo-art" \
  --out .cache/hill/base.json
python3 tools/bench/compare-suite.py .cache/hill/base.json .cache/hill/candidate.json
```

Use `--only T02,T07` for targeted feedback. Only full, eligible runs can earn
a throughput win. The comparison returns keep (0), reject (1) or inconclusive
(2) and lists changed or failing cases. Its noise threshold is the larger of
5% and the two round spreads. A keep applies to throughput only. Before accepting
a patch, also check the feature scenarios, negative controls and latency and memory
with `tools/bench/ab-compare.py`. Record the hypothesis, revisions and outcome
in the experiment log. Pass the eligible suite JSON to `emu_gate.py --suite`
alongside the matching Raydo timing and emulator results.

Fixture and suite APK builds are deterministic: `tools/build/apk_append.py`
normalizes ZIP entries and timestamps, and `tools/build/gen-debug-keystore.py`
derives a deterministic PKCS12 debug keystore at build time from a fixed seed
(zero checked-in keys or binaries). The frozen suite input manifest lives at
`scenarios/suite/frozen-inputs.json`; `run-suite.sh --frozen` verifies every
APK, reference image and scenario against it before running.

## Workability regression suite

`tools/verify/workability.sh` runs static checks, curated real-ART scenarios,
the full 25-tool MCP stdio smoke, system-app install smoke, ignored real-ART
Rust tests, and opt-in heavy tests, then writes an `raydo.workability.v1`
report matching `tools/verify/schemas/workability.schema.json`.

```bash
tools/verify/workability.sh --tier 0 --profile debug
tools/verify/workability.sh --tier 1 --profile debug
tools/verify/workability.sh --tier 2 --strict --profile release
tools/verify/workability.sh --diff-only base.json candidate.json
python3 tools/tests/test-workability.py
```

- Tier 0 (<60s, no ART): layout, status, silent-skip audit, `raydo-protocol`
  tests, MCP doc/contract tests, `raydo-services` module-kit and module-doc
  tests, and the scenario `app:` path audit.
- Tier 1 (~3-5 min, real ART): Tier 0 plus the curated pillar manifest
  `tools/verify/suites/tier1-workability.yaml` (18 positive scenarios and 18
  pinned negative twins), `tools/release/mcp_smoke.py --mode full`, and
  `tools/release/smoke-system-apps.sh`.
- Tier 2 (release gate): Tier 0/1 plus every scenario YAML, the ignored
  real-ART `raydo-cli` and `raydo-mcp` tests, `test-webview-heavy.sh`,
  `test-s8-live.sh`, and optional installed-prefix smoke with `--with-install`.
- Flags: `--tier 0|1|2`, `--strict`, `--profile debug|release`,
  `--baseline FILE`, `--diff-only BASE CAND`, `--only PATTERN`,
  `--list`, `--no-build`, `--with-install`, `--out FILE`.
- `--only PATTERN` marks the run `partial: true`; strict mode rejects partial
  runs. Known waivers live in `tools/verify/quarantine.yaml`; expired entries
  hard-fail, and quarantine never hides expected-negative pins or false passes.
- The runner resolves `app:` and `extra_apks:` in both repo-root and
  scenario-parent coordinates (see `tools/verify/run-matrix.sh` as well), and
  records SHA-256 provenance for manifests, quarantine, baseline, and binaries.

## Metrics and regression suite

| Script | What it does |
|---|---|
| `tools/bench/metrics.sh` | Wraps `tools/bench/run-metrics.py` in a host-wide ART lock and `guarded.sh` when not already inside one, then forwards all arguments. |
| `tools/bench/compare-android-simulators.py` | Measures launch, memory, and instrumentation for Raydo, APKSim, and Google's droidsim. Use the [release benchmark procedure](../docs/DEV_WORKFLOW.md#4b-release-benchmarks-for-android-simulators). |
| `tools/bench/isolated/run.sh` | Runs `tools/bench/metrics.sh` in a resource-allocated Docker container (24 CPUs, 40 GiB, private cgroup namespace, delegated cgroup subtree). Sets `RAYDO_METRICS_ISOLATION=container` so the gate uses local cgroup signals instead of host loadavg/MemAvailable. Set `RAYDO_ISO_TMPFS=.cache/metrics` to keep the scratch files in memory when another program uses the disk. |
| `tools/bench/isolated/entrypoint.sh` | Delegates a container-local cgroup subtree to the host user and drops privileges before starting the metrics wrapper. |
| `tools/bench/isolated/systemd-run` | Minimal `systemd-run --user --scope` shim for the container; creates cgroup v2 scopes and applies memory, PID and OOM properties. |
| `tools/bench/isolated/Dockerfile` | Defines the Arch Linux base image (`raydo-iso-base`) used by `tools/bench/isolated/run.sh`. |
| `tools/bench/run-metrics.py` | Unified metrics runner (`--tier pr\|release\|ab\|modules`) emitting `raydo-metrics-report/1` (release tiers) or `raydo-module-metrics-report/1` (`modules` tier), with `--compare`, `--accept-baseline`, `--emit-release` and host-gate waiting. |
| `tools/build/make-large-apk.py` | Builds the signed ~100 MiB padded copy of `counter.apk` (`fixtures/build/apps/counter-large.apk`, never committed) for `run-metrics.py --arm large-apk`. |
| `tools/build/hwui-abi-row.py` | Prints the private `libhwui` functions of one image as a table row for `crates/raydo-art/shim/window_replay.c`; `--check` compares a library with the table. |
| `tools/build/build-compose-layer-probe.sh` | Builds the `compose-layer-probe` fixture with Compose 1.7.8 and 1.9.0. Downloads 8 MB of libraries at the first run and checks their SHA-256. |
| `tools/build/build-compose-instrumented.sh` | Builds the `compose-instrumented` app and androidTest APKs (Compose 1.7.8, Kotlin 2.0.21, AndroidX Test, Compose test) without Gradle. Downloads and SHA-256 checks 66 library files and 7 Kotlin toolchain jars at the first run. |
| `tools/bench/test_run_metrics.py` | Unit tests for the unified runner, the large-APK and first-launch arms, module manifest and sample validation and the live module sampler. Use it as the measurement gate for MA and MG8. |
| `tools/bench/test_metrics_truth.py` | Unit tests for metrics truth, warm sampling and baseline rendering. |
| `tools/bench/metrics_compare.py` | Compares two report JSONs with statistical and practical thresholds into four states (`PASS`, `WARN`, `REGRESSION`, `INCONCLUSIVE`), exit codes 0/0/1/2. |
| `tools/bench/agent_efficiency.py` | Live MCP budget suite for help size, counter replies, covered-node ratio, tree caps and MCP-vs-CLI inspection overhead. |
| `tools/bench/render_metrics_md.py` | Renders an accepted report into `results/metrics/vX.Y.Z.md` and updates the trend table and snapshot links in `results/metrics/README.md`. |
| `tools/bench/raydo_bench.py` | Phase benchmark harness (latency, cold, memory, loop1/5/10) merged into reports by the runner. |
| `tools/bench/benchlib.py` | Shared statistics (`iqr`, `mad`, `trimmed_mean`, `summary`, `mann_whitney_u`, `bootstrap_diff_ci`), host gate and JSON helpers. |
| `tools/compat/run-app-set.py` | Real-app compatibility report over the manifest `tools/compat/apps.tsv` (inspect → launch → observe → up to 2 taps; report only, exit 0). Result values: `works` (non-empty non-placeholder tree and ≥1 tap OK), `launched` (tree present, no tappable targets), `degraded` (empty/placeholder tree or backend error), `hang`, `unsupported`, `crash`. When no target is visible, the runner polls for up to 6 s. The paint check reads the complete tree. Widely spaced labels in a transparent window can still be read as a blank screen, so check the screenshot before you trust `blank`. Text that the runner cannot check, or an incomplete tree, gives `degraded`/`TEXT_UNVERIFIED`, never `works`. A Session with earlier app data gives `degraded`/`SESSION_REUSED`. All sweeps share one boot image in `.cache/compat-boot-image` (override: `RAYDO_BOOT_IMAGE_CACHE`); an unmeasured warm-up launch validates or builds it first. An attempt that still builds the image counts as a warm-up and runs again once. `--retries N` repeats an app that does not work; `summary` in the JSON always reports the first-attempt and final pass rates, the app hangs, the timeouts before the boot image was ready (`boot_image_unready`), the `TEXT_UNVERIFIED` count and the skipped apps (not in the rates). |
| `tools/compat/run-emulator-set.py` | Stock API 34 emulator counterpart of `run-app-set.py` over the same manifest (install → launch → settle → screenshot → uiautomator tree → up to 2 taps → crash/ANR check from logcat → uninstall). It imports the classification helpers from `run-app-set.py`. Use `--serial` (default `emulator-5556`), `--adb-port` (default 5154), `--out` for raw evidence and `--emulator-pid-file` for the emulator host RSS. It sets the three animation scales to 0 so `uiautomator dump` reaches idle on animated screens. Nodes with invalid bounds or non-clickable text shorter than one glyph line (21 px) are not visible, which drops uiautomator bounds slivers and matches the Raydo covered-text strip threshold. Launch uses the package `resolve-activity` result and waits for the `Displayed` logcat line, so launch redirects and permission dialogs do not block. WebView pages are verified from the screenshot because a uiautomator tree has no virtual page nodes; Chromium error text, blank text regions and blank WebView rectangles still fail. A `screencap` failure names `FLAG_SECURE` when the window blocks screenshots. Non-`works` apps run once more (`--retries`, default 1) and keep the first attempt in `attempt_history`. |
| `tools/compat/apps.tsv` | Text manifest (name, framework, F-Droid version URL, sha256) of the 9 real F-Droid apps and one local control app. |
| `tools/compat/pick-apps.py` | Builds a seeded random sample of 100 unseen F-Droid apps from `index-v2.json` (seed 20261225). It selects the suggested preferred-signer version, filters minSdk <= 34, last update within 24 months of 2024-12-25, APK <= 150 MB, old-manifest exclusion (repeat `--old-manifest` for several lists), and no native code or x86_64 native code. It counts dropped ARM-only candidates, checks the launcher activity with aapt2, verifies sha256, detects the framework from APK content, and writes a manifest. Run it with `python3 -I` because downloaded APKs are untrusted. |
| `tools/compat/apps-new-100.tsv` | Frozen 100-app manifest from `tools/compat/pick-apps.py` (name, framework, F-Droid URL, sha256, license). |
| `tools/compat/apps-new-100-set2.tsv` | Frozen second 100-app manifest from `tools/compat/pick-apps.py` (seed 20261228), excluding apps from `apps.tsv`, `apps-new-100.tsv`, `apps-arm-30.tsv` and `apps-arm-30-set2.tsv`. |
| `tools/compat/long-use-30.yaml` | 30 long-use tasks for `apps-new-100-set2.tsv`, tested on the API 34 emulator: 5 to 8 steps each, optional first-run setup, and required final text. Format documented at the top of the file. |
| `tools/compat/run-long-use.py` | Runs the long-use tasks of `long-use-30.yaml` on Raydo with one new `raydo` CLI session per app, setup and steps with `launch` as task reset with app data, saves the tree and screenshot after each step in `.cache`, checks visible `final_text` after the last step, and retries a failed task once. |
| `tools/compat/scan-sdk-gaps.py` | Scans local APK DEX files (`python3 -I`) and ranks public API 34 SDK manager methods that reach unsupported or tombstoned Raydo Binder APIs by APK count. |
| `tools/compat/run-cts-module.py` | Runs one Android 14 CTS module APK (with its helper APKs) through `raydo test` or an emulator `am instrument`, counts passed/failed/skipped/not-run tests per the `am instrument -w -r` text, and writes a `result.json`; use `python3 -I` on downloaded APKs. |

```bash
python3 tools/bench/agent_efficiency.py --out .cache/metrics/agent-eff.json
tools/bench/metrics.sh --tier pr --out .cache/metrics/pr.json --artifacts .cache/metrics/pr
python3 tools/bench/metrics_compare.py --baseline tools/bench/baselines/vX.Y.Z.json --candidate .cache/metrics/pr.json
tools/bench/metrics.sh --tier release --accept-baseline tools/bench/baselines/vX.Y.Z.json --emit-release vX.Y.Z
```

Accepted baselines are report JSON files under `tools/bench/baselines/` (see
`tools/bench/baselines/README.md`). Raw phase outputs stay under
`.cache/metrics/` and are never committed. Run the unit tests with:

```bash
python3 tools/tests/test-metrics-compare.py
python3 tools/tests/test-agent-efficiency.py
python3 tools/bench/test_metrics_truth.py
python3 tools/bench/test_run_metrics.py
```

### Large-APK arm

`--arm large-apk` measures the cost of APK size. The release fixtures are
smaller than 25 KB, so the standard tiers cannot show it. The arm launches the padded APK and
its base `counter.apk` in ABBA order. It records strict launch time, APK-ready
time and Session Controller peak RSS for both, and `size_cost` holds the median
differences. It writes its own `raydo-large-apk-report/1` report, so the standard
74 metrics and their baselines do not change. `--compare` accepts only an earlier
report of this arm with the same two APKs. `--reps` sets the outer repetitions
(default 3) and `--latency-reps` the launches per APK (default 10).

```bash
tools/build/make-large-apk.py            # on the Host: needs the Android SDK and Java
tools/bench/metrics.sh --arm large-apk --out .cache/metrics/large-apk.json
```

To measure an older build, pass both `--raydo` and `--raydo-art`.

### First-launch arm

`--arm first-launch` measures what `install.sh` moves out of the first launch.
Each repetition installs into a new prefix (about 1.7 GB, deleted afterwards),
evicts the page cache and launches `counter.apk` once from that prefix. Its
`raydo-first-launch-report/1` report holds two metrics outside the standard 74:

- `m3_first_launch_after_install_ms`: spawn the installed `raydo serve` to the
  first correct screen. A launch without `boot_image.cache=hit` gives no sample.
- `install_boot_image_ms`: the boot-image step of `install.sh`.

`m3_cold_start_ms` and `m9_apk_ready_cold_ms` keep their definitions. The arm
needs `javac`, so run it on the Host and not in the metrics container. `--reps`
sets the number of installs (default 5).

```bash
tools/bench/metrics.sh --arm first-launch --raydo target/release/raydo --out .cache/metrics/first-launch.json
```

### Module workload tier (MI)

`tools/bench/run-metrics.py --tier modules` measures opt-in modules without
changing release reports. It requires `RAYDO_METRICS_ISOLATION=container` and
rejects Host mode. Arguments:

- `--arm {matrix,media,keystore}` selects one MI mode.
- `--batch ID` is a nonempty batch ID. `matrix` requires `1..6`.
- `--concurrency {1,5}` sets the Session count.
- `--reps N` sets fresh repetitions per arm (`1..5`).

The runner reads only `.cache/module-inputs/manifest.json` (schema
`raydo-module-inputs/1`). The manifest pins the workload and input files with
relative paths and SHA-256 digests. It must not contain `command`, `cmd`,
`argv`, `shell` or `shell_command` hooks. The runner validates every path,
digest, file and arm inventory before use.

The workload is a hash-validated executable from the manifest. The runner
feeds it only fixed MI arguments, never a shell command:

```text
<workload> --mode <matrix|media|keystore> --arm <control>
  --concurrency <1|5> --rep <N> --batch <ID> --manifest <path>
  --progress <path> --out <path>
```

The workload writes Session cgroups to `--progress` as JSON:
`{"sessions": [{"session": 0, "cgroup": "path"}]}`. Cgroup paths resolve under
`RAYDO_CGROUP_ROOT` or `/sys/fs/cgroup`. The sampler validates each PID against
the Session cgroup membership in `/proc/<pid>/cgroup` and identifies it by
`(pid, start_time)`.

The workload writes one result JSON to `--out` (schema
`raydo-module-workload-result/1`) with:

- Invocation identity: `mode`, `arm`, `batch_id`, `concurrency` and `rep`.
  Every field must match the runner request. Swapped or mislabeled results
  are rejected.
- `verdict` and `label`; successful measurements require `PASS`.
- `workload_sha256`, required in the result and never backfilled by the
  sampler. Optional `apk_sha256` or `input_hash` are validated when present
  and required when the manifest defines them.
- `timings` with `inject_monotonic_ns`, `app_monotonic_ns` and separate `cold`
  and `warm` phase bounds.
- `events` array with paired `dispatch` and `callback` IDs and monotonic times.
- `modules` status for the target module (`matrix`: `gms`, `media`:
  `media.session`, `keystore`: `security.keystore`), with label, profile,
  `attached`, optional `fidelity_label`, optional `auto` and, for
  `microg-installed-unused`, `installed_packages`.
- `network` state string; every arm requires `off`.
- `retries`, `off_work`, `egress_attempts` and a `failures` array.

Each arm requires an exact observed module state. `matrix`: `reference` and
`scripted-fcm` attach `gms` with profile `scripted` and no fidelity label;
`candidate-off` is detached with profile `off`; `microg-installed-unused` is
detached with profile `off` and installed packages
`com.android.vending` and `com.google.android.gms`; `microg-active` attaches
profile `microg` with fidelity label `gms:microg+spoofed-signature`. For
`media` and `keystore`, unused and off arms are detached with profile `off`;
`omitted-first-use` attaches the module with `auto` set to the first-use
transaction reason; `explicit-attached` attaches it with no `auto` reason.
Silence arms (`candidate-off`, `microg-installed-unused`, `pre-auto-unused`,
`candidate-omitted-unused`, `explicit-off`) must report zero events. Active
arms must report at least one paired dispatch/callback event.

The sampler emits `raydo-module-sample/1` records. For every Session process it
reads `smaps_rollup` PSS, anonymous, shared and private memory, CPU ticks and
voluntary context switches. A snapshot verifies `(pid, start_time)` before and
after the reads and against the registered Session identity. The sampler
discards ticks before Session registration, ticks with zero PIDs and ticks
without complete concurrent PID coverage for all `concurrency` Sessions. Cold and warm phase metrics use only valid ticks inside the phase bounds;
CPU ticks and voluntary context switches are interval deltas between
consecutive complete ticks with matching `(pid, start_time)` identities and
positive elapsed time. Every Session needs at least one measurable interval
per phase, or the phase counters are rejected as incomplete. A measured zero
delta remains valid. Lifecycle totals sum each process final
cumulative counters, including exited processes, and keep memory peaks
separate. `wakeups` is always null with a `wakeups_unavailable_reason`;
`nonvoluntary_ctxt_switches` is reported separately and is never counted as
wakeups. Host costs stay separate from Session metrics.

The runner polls for workload exit before each new tick. A clean exit zero
during collection ignores missing process files without adding errors, but
phase coverage still must be complete for the sample to validate. If the Host
gate fails, the runner writes an incomplete report and returns before starting
any workload.

Validation rejects missing or mismatched invocation identity, missing workload
hashes, non-list `failures`, missing `events`, empty events on active arms,
events on silence arms, wrong per-arm module/attachment/fidelity/network
state, missing PIDs, recycled PIDs, duplicate PIDs, wrong cgroup membership,
incomplete phase coverage, negative or non-monotonic timing, unpaired
dispatch/callback IDs, numeric wakeups, nonzero retries or egress, failed
verdicts, absent modules, wrong labels, arm or mode mismatches, missing
manifests, non-executable workloads and all-empty sample sets. A report is
complete only when every required arm/repetition sample is valid, isolation is
container and the counters are zero. Module reports never publish release
baselines or metrics.

Run `python3 tools/bench/test_run_metrics.py` before MA and MG8 measurement
dispatches. Both slices gate on successful sampler tests. They also require
`python3 tools/bench/test_metrics_truth.py` and
`python3 tools/tests/test-metrics-compare.py` to pass.

## Release tooling

| Script | What it does |
|---|---|
| `tools/tests/test-install-strip.sh` | Smoke test for `tools/release/install.sh` with tiny ELF binaries: `--strip` and `--symbols-dir` (installed copies are stripped, originals stay untouched, archived symbols match their SHA-256) and the boot-image step (environment, order, failure, `--no-boot-image`). |

## Fixture tooling

Build scripts for the executable fixture corpus. They need the Android SDK
(set `ANDROID_HOME`) and OpenJDK 17. Both are
idempotent and write only under `fixtures/build/` (gitignored) plus the
intentionally checked-in `fixtures/expected/`.

| Script | What it does |
|---|---|
| `guarded.sh` | Runs any command under a hard host memory + wall-clock bound (systemd `MemoryMax` / `ulimit -v`, `timeout`), kills the whole process group on exit/timeout/error, exports `RAYDO_HOST_RSS_MAX`/`RAYDO_WALL_MAX_SECS`, and removes its scratch. **Every** `cargo test`, `raydo run-dex`, benchmark or build must go through it. |
| `ramguard.sh` | Host RAM watchdog loop. Kills `target/*/raydo*` processes when `MemAvailable` drops below ~9 GiB (~85% used) or a single Raydo process exceeds 8 GiB RSS, logging to `results/tmp/ramguard.log`. |
| `build-fixtures.sh` | Compiles every `fixtures/dexprogs/<name>/` with `javac --release 11`, runs it on the host JVM to capture `fixtures/expected/dexprogs/<name>.{stdout,exit[,stderr]}`, then converts it to DEX with `d8` into `fixtures/build/dexprogs/<name>/classes.dex`. |
| `build-apps.sh` | Builds `fixtures/apps/hello-views` and `fixtures/apps/hello-jni` into signed, zipaligned APKs under `fixtures/build/apps/` using `aapt2 + javac + d8 + zipalign + apksigner` (and NDK clang for the JNI libs). Verifies each with `apksigner verify` and `aapt2 dump badging`. |
| `apk_append.py` | Helper used by `build-apps.sh` to add `classes.dex` / `lib/**` to an `aapt2`-linked APK without a synthetic `META-INF/MANIFEST.MF`. |
| `verify-all.sh` | CI-style honesty gate (HONESTY_AUDIT #11 / W94-A #1): builds the DEX/apps/NDK fixtures, exports `RAYDO_REQUIRE_FIXTURES=1`, then runs the fixture gate test plus every fixture-dependent differential/e2e test. A missing fixture is a failure, never a `SKIP`. `--no-build` reuses a warm cache. |

Expectations under `fixtures/expected/` are labelled **jvm-reference** (host
OpenJDK 17), not Android/ART-verified. See `fixtures/README.md`.

Device install smoke-testing only happens if `adb devices` already lists a
device; no emulator is ever started by these scripts.

## Host-safety rule (ADR-0018, mandatory)

Host RAM must never exceed 90% (internal target 85%; the host has 62 GiB and no
swap, so exceeding it can hard-crash the machine). Every command that can
execute or build guest code runs under a hard memory and wall-clock bound, and
frees its resources as soon as it is done:

```bash
tools/guard/guarded.sh --mem 4G --time 300 -- cargo test -p raydo-vm
tools/guard/guarded.sh --mem 2G --time 60  -- ./target/release/raydo run-dex x.dex --main Main
tools/guard/guarded.sh --mem 6G --time 3600 -- tools/bench/bench-vm.sh
```

* `guarded.sh` prefers a systemd user scope (`MemoryMax`, swap off) and falls
  back to `ulimit -v`; it always wraps the command in `timeout`, kills the
  process group on every exit path, and exports `RAYDO_HOST_RSS_MAX` (default
  `2G`) and `RAYDO_WALL_MAX_SECS` so the VM aborts with the structured errors
  `HOST_MEMORY_LIMIT` / `TIMEOUT` even without the wrapper.
* `tools/build/build-fixtures.sh` and `tools/build/build-apps.sh` re-exec themselves under
  `guarded.sh` automatically.
* Run `tools/guard/ramguard.sh &` during a parallel wave. It acts *before* 90% by
  killing Raydo processes once `MemAvailable < 9 GiB` (≈85% used); pass `--once`
  for a single check, `--dry-run` to log without killing.
* Scratch artifacts live under `target/tmp/` (gitignored) and are removed by
  the runner on exit. Do not leave processes, fds, temp dirs or `.cache`
  scratch behind; `ramguard.log` and `guarded.log` are the only retained
  evidence, under `results/tmp/`.

## Running tests

```bash
tools/guard/guarded.sh --mem 4G --time 900 -- cargo test -p raydo-vm
tools/guard/guarded.sh --mem 4G --time 900 -- cargo clippy --workspace -- -D warnings
tools/guard/guarded.sh --mem 2G --time 300 -- tools/verify/diff-dexprogs.sh --corelib real
tools/guard/guarded.sh --mem 6G --time 3600 -- tools/verify/verify-all.sh
```

`tools/verify/diff-dexprogs.sh`, `tools/bench/bench-vm.sh` and the build scripts invoke
`guarded.sh` themselves; the explicit wrapper above is the rule for ad-hoc
`cargo`/`raydo` commands.
