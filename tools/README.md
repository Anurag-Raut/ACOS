# ACOS tooling

## Layout

Scripts live in a topic folder, never loose in `tools/` (only this README does;
`tools/verify/check-layout.sh` enforces it).

| Folder | What lives there |
|---|---|
| `build/` | fixture, app, Flutter, RN, arm64 and WebView-provider builds; generators (`gen-*.py`); `apk_append.py` |
| `fetch/` | one-time downloads/extracts: AOSP reference, bionic sysroot, qemu, boot classpath |
| `gms/` | opt-in microG APK fetcher (`fetch-microg.sh`) |
| `guard/` | `guarded.sh` (mandatory host memory/wall-clock wrapper) and `ramguard.sh` |
| `dev/` | developer environment: `agent-env.sh`, `q` (quiet cargo wrapper), `gen-code-map.py` (crate/symbol index), `link-worktree-prereqs.sh`, `check-tree-clean.sh` |
| `verify/` | gates and suites: `workability.sh`, `verify-all.sh`, `run-suite.sh`, `run-matrix.sh`, `accept-bundle.sh`, `check-layout.sh`, … |
| `bench/` | benchmark harnesses, A/B drivers, the unified metrics runner, statistical comparison and `benchlib.py` |
| `probes/` | one-off investigation probes and comparison drivers |
| `phone/`, `parity/`, `oracle/`, `compat/`, `art-runtime/`, `release/`, `view/`, `metro/`, `sccache/`, `wvkill/`, `tests/`, `keystore-k5b/` | as named |

New script? Pick the folder above; if none fits, add a folder and a row here.

## microG opt-in APKs

`tools/gms/fetch-microg.sh` downloads the pinned official microG Services and
Companion release pair into the private cache (`$ACOS_CACHE/.cache/microg` or
`.cache/microg`). It verifies the release tag, both package names, versions,
release signer, SHA-256 digests and LICENSE before publishing the pair with
LICENSE and NOTICE. Set `ANDROID_HOME` or `ANDROID_SDK_ROOT` and have
`apksigner` on `PATH` (or in the SDK build-tools). Cached APKs stay outside Git.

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
  --acos "$CARGO_TARGET_DIR/release/acos" --acos-art "$CARGO_TARGET_DIR/release/acos-art" \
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
alongside the matching ACOS timing and emulator results.

Fixture and suite APK builds are deterministic: `tools/build/apk_append.py`
normalizes ZIP entries and timestamps, and `tools/build/gen-debug-keystore.py`
derives a deterministic PKCS12 debug keystore at build time from a fixed seed
(zero checked-in keys or binaries). The frozen suite input manifest lives at
`scenarios/suite/frozen-inputs.json`; `run-suite.sh --frozen` verifies every
APK, reference image and scenario against it before running.

## Workability regression suite

`tools/verify/workability.sh` runs static checks, curated real-ART scenarios,
the full 25-tool MCP stdio smoke, system-app install smoke, ignored real-ART
Rust tests, and opt-in heavy tests, then writes an `acos.workability.v1`
report matching `tools/verify/schemas/workability.schema.json`.

```bash
tools/verify/workability.sh --tier 0 --profile debug
tools/verify/workability.sh --tier 1 --profile debug
tools/verify/workability.sh --tier 2 --strict --profile release
tools/verify/workability.sh --diff-only base.json candidate.json
python3 tools/tests/test-workability.py
```

- Tier 0 (<60s, no ART): layout, status, silent-skip audit, `acos-protocol`
  tests, MCP doc/contract tests, `acos-services` module-kit and module-doc
  tests, and the scenario `app:` path audit.
- Tier 1 (~3-5 min, real ART): Tier 0 plus the curated pillar manifest
  `tools/verify/suites/tier1-workability.yaml` (18 positive scenarios and 18
  pinned negative twins), `tools/release/mcp_smoke.py --mode full`, and
  `tools/release/smoke-system-apps.sh`.
- Tier 2 (release gate): Tier 0/1 plus every scenario YAML, the ignored
  real-ART `acos-cli` and `acos-mcp` tests, `test-webview-heavy.sh`,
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
| `tools/bench/isolated/run.sh` | Runs `tools/bench/metrics.sh` in a resource-allocated Docker container (24 CPUs, 40 GiB, private cgroup namespace, delegated cgroup subtree). Sets `ACOS_METRICS_ISOLATION=container` so the gate uses local cgroup signals instead of host loadavg/MemAvailable. |
| `tools/bench/isolated/entrypoint.sh` | Delegates a container-local cgroup subtree to the host user and drops privileges before starting the metrics wrapper. |
| `tools/bench/isolated/systemd-run` | Minimal `systemd-run --user --scope` shim for the container; creates cgroup v2 scopes and applies memory, PID and OOM properties. |
| `tools/bench/isolated/Dockerfile` | Defines the Arch Linux base image (`acos-iso-base`) used by `tools/bench/isolated/run.sh`. |
| `tools/bench/run-metrics.py` | Unified metrics runner (`--tier pr\|release\|ab`) emitting `acos-metrics-report/1` JSON, with `--compare`, `--accept-baseline`, `--emit-release` and host-gate waiting. |
| `tools/bench/metrics_compare.py` | Compares two report JSONs with statistical and practical thresholds into four states (`PASS`, `WARN`, `REGRESSION`, `INCONCLUSIVE`), exit codes 0/0/1/2. |
| `tools/bench/agent_efficiency.py` | Live MCP budget suite for help size, counter replies, covered-node ratio, tree caps and MCP-vs-CLI inspection overhead. |
| `tools/bench/render_metrics_md.py` | Renders an accepted report into `results/metrics/vX.Y.Z.md` and updates the trend table and snapshot links in `results/metrics/README.md`. |
| `tools/bench/acos_bench.py` | Phase benchmark harness (latency, cold, memory, loop1/5/10) merged into reports by the runner. |
| `tools/bench/benchlib.py` | Shared statistics (`iqr`, `mad`, `trimmed_mean`, `summary`, `mann_whitney_u`, `bootstrap_diff_ci`), host gate and JSON helpers. |
| `tools/compat/run-app-set.py` | Real-app compatibility report over the manifest `tools/compat/apps.tsv` (inspect → launch → observe → up to 2 taps; report only, exit 0). Result values: `works` (non-empty non-placeholder tree and ≥1 tap OK), `launched` (tree present, no tappable targets), `degraded` (empty/placeholder tree or backend error), `hang`, `unsupported`, `crash`. |
| `tools/compat/apps.tsv` | Text manifest (name, framework, F-Droid version URL, sha256) of the 9 real F-Droid apps + RefApp control. |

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
```

## Fixture tooling

Build scripts for the executable fixture corpus. They need the Android SDK
(`ANDROID_HOME`, default `/home/user/Android/Sdk`) and OpenJDK 17. Both are
idempotent and write only under `fixtures/build/` (gitignored) plus the
intentionally checked-in `fixtures/expected/`.

| Script | What it does |
|---|---|
| `guarded.sh` | Runs any command under a hard host memory + wall-clock bound (systemd `MemoryMax` / `ulimit -v`, `timeout`), kills the whole process group on exit/timeout/error, exports `ACOS_HOST_RSS_MAX`/`ACOS_WALL_MAX_SECS`, and removes its scratch. **Every** `cargo test`, `acos run-dex`, benchmark or build must go through it. |
| `ramguard.sh` | Host RAM watchdog loop. Kills `target/*/acos*` processes when `MemAvailable` drops below ~9 GiB (~85% used) or a single ACOS process exceeds 8 GiB RSS, logging to `results/tmp/ramguard.log`. |
| `build-fixtures.sh` | Compiles every `fixtures/dexprogs/<name>/` with `javac --release 11`, runs it on the host JVM to capture `fixtures/expected/dexprogs/<name>.{stdout,exit[,stderr]}`, then converts it to DEX with `d8` into `fixtures/build/dexprogs/<name>/classes.dex`. |
| `build-apps.sh` | Builds `fixtures/apps/hello-views` and `fixtures/apps/hello-jni` into signed, zipaligned APKs under `fixtures/build/apps/` using `aapt2 + javac + d8 + zipalign + apksigner` (and NDK clang for the JNI libs). Verifies each with `apksigner verify` and `aapt2 dump badging`. |
| `apk_append.py` | Helper used by `build-apps.sh` to add `classes.dex` / `lib/**` to an `aapt2`-linked APK without a synthetic `META-INF/MANIFEST.MF`. |
| `verify-all.sh` | CI-style honesty gate (HONESTY_AUDIT #11 / W94-A #1): builds the DEX/apps/NDK fixtures, exports `ACOS_REQUIRE_FIXTURES=1`, then runs the fixture gate test plus every fixture-dependent differential/e2e test. A missing fixture is a failure, never a `SKIP`. `--no-build` reuses a warm cache. |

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
tools/guard/guarded.sh --mem 4G --time 300 -- cargo test -p acos-vm
tools/guard/guarded.sh --mem 2G --time 60  -- ./target/release/acos run-dex x.dex --main Main
tools/guard/guarded.sh --mem 6G --time 3600 -- tools/bench/bench-vm.sh
```

* `guarded.sh` prefers a systemd user scope (`MemoryMax`, swap off) and falls
  back to `ulimit -v`; it always wraps the command in `timeout`, kills the
  process group on every exit path, and exports `ACOS_HOST_RSS_MAX` (default
  `2G`) and `ACOS_WALL_MAX_SECS` so the VM aborts with the structured errors
  `HOST_MEMORY_LIMIT` / `TIMEOUT` even without the wrapper.
* `tools/build/build-fixtures.sh` and `tools/build/build-apps.sh` re-exec themselves under
  `guarded.sh` automatically.
* Run `tools/guard/ramguard.sh &` during a parallel wave. It acts *before* 90% by
  killing ACOS processes once `MemAvailable < 9 GiB` (≈85% used); pass `--once`
  for a single check, `--dry-run` to log without killing.
* Scratch artifacts live under `target/tmp/` (gitignored) and are removed by
  the runner on exit. Do not leave processes, fds, temp dirs or `.cache`
  scratch behind; `ramguard.log` and `guarded.log` are the only retained
  evidence, under `results/tmp/`.

## Running tests

```bash
tools/guard/guarded.sh --mem 4G --time 900 -- cargo test -p acos-vm
tools/guard/guarded.sh --mem 4G --time 900 -- cargo clippy --workspace -- -D warnings
tools/guard/guarded.sh --mem 2G --time 300 -- tools/verify/diff-dexprogs.sh --corelib real
tools/guard/guarded.sh --mem 6G --time 3600 -- tools/verify/verify-all.sh
```

`tools/verify/diff-dexprogs.sh`, `tools/bench/bench-vm.sh` and the build scripts invoke
`guarded.sh` themselves; the explicit wrapper above is the rule for ad-hoc
`cargo`/`acos` commands.
