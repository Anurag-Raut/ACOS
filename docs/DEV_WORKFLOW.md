# Raydo Development Workflow

How contributors and AI coding agents build, run, test, and verify changes in Raydo. For the architecture behind these commands, read [`internals/overview.md`](internals/overview.md) and [`../AGENTS.md`](../AGENTS.md). For the full JSON/MCP contract, see [`AGENT_API.md`](AGENT_API.md), [`AGENT_GUIDE.md`](AGENT_GUIDE.md), and [`MCP.md`](MCP.md).

---

## 1. Environment setup

Before building or running tests in any worktree, source the shared environment script (see §14 for details):

```bash
source tools/dev/agent-env.sh
export CARGO_TARGET_DIR="$PWD/.cache/target"
```

For quieter cargo runs, use `tools/dev/q` instead of raw `cargo`. It writes the full output to `.cache/logs/q-<timestamp>-<pid>.log` and filters Cargo progress while showing diagnostics, failures, summaries, exit status and the log path:

```bash
tools/guard/guarded.sh --mem 4G --time 900 -- tools/dev/q check --workspace --tests
tools/guard/guarded.sh --mem 4G --time 900 -- tools/dev/q test -p raydo-services
```

`tools/dev/gen-code-map.py` writes a compact crate/symbol index to `.cache/CODE_MAP.md` for targeted navigation.

Verify that the Host has the extracted API-34 boot image, `bwrap`, `pasta`, and optional WebView binaries:

```bash
cargo run -p raydo-cli -- doctor --json
```

If `.cache/boot/android-34` is missing, extract it from the installed Android SDK system image (see [`INSTALL.md`](INSTALL.md)):

```bash
tools/fetch/extract-bootclasspath.sh
```

---

## 2. Host safety (ADR-0018)

Host RAM must never exceed 90% (internal target ≤ 85%). Wrap builds, test suites, benchmarks, and guest runs with `tools/guard/guarded.sh`:

```bash
tools/guard/guarded.sh --mem 4G --time 900 -- cargo test -p raydo-services
tools/guard/guarded.sh --mem 4G --time 900 -- cargo clippy --workspace -- -D warnings
```

- Never run `sudo` or privileged containers.
- Clean up temporary `.cache/target` directories in worktrees once verification completes so the Host stays within disk budget.
- When running the ART reference emulator (`tools/oracle/emulator.sh`), allow at most one headless instance (≤ 2 GiB RAM) and shut it down immediately after capture (`pgrep -af qemu` must be empty).

---

## 3. Building fixtures and running scenarios

Build test APKs (already self-wraps with `tools/guard/guarded.sh`):

```bash
tools/build/build-apps.sh
```

Run an end-to-end verification scenario on real ART (the default engine):

```bash
tools/guard/guarded.sh --mem 4G --time 300 -- "$CARGO_TARGET_DIR/debug/raydo" verify \
  --apk fixtures/build/apps/counter.apk \
  --scenario scenarios/counter.yaml \
  --json
```

Scenarios that attach `network: real` (`needs_env: [pasta]`) also need the relay supervisor binary next to `raydo`: `cargo build -p raydo-cli -p raydo-art -p raydo-netd`. Without it the launch fails with a `sysroot layout error` naming `raydo-netd` (`tools/verify/run-matrix.sh` builds it). The RefApp scenarios run the prebuilt `.cache/refapp/pinned-release.apk` from the shared cache (`tools/dev/agent-env.sh` links it); `tools/build/build-apps.sh` does not build it. Fixture APKs that tests and scenarios read from `fixtures/build/` come from `tools/build/build-apps.sh` (`RAYDO_APP_ONLY="a b"` builds a subset), `tools/build/build-fixtures.sh` and `tools/build/build-dogfood-apps.sh`.

Interactive agent sessions (launch → observe → tap/type → verify → close) keep one persistent Session alive over MCP via `raydo-mcp`. See [`AGENT_QUICKSTART.md`](AGENT_QUICKSTART.md) and [`AGENT_GUIDE.md`](AGENT_GUIDE.md).

To watch live Sessions in a browser (zero overhead when no viewer is attached; ADR-0027):

```bash
"$CARGO_TARGET_DIR/debug/raydo" view
```

To compare UI-tree parity against a physical phone or recorded captures:

```bash
tools/parity/run-parity.sh scenarios/counter.yaml
```

---

## 4. Regenerating & checking docs

Never hand-edit generated docs; regenerate from code and verify with tests:

```bash
# Regenerate docs/MODULES.md from ModuleRegistry::standard()
cargo run -p raydo-services --example gen-modules-docs > docs/MODULES.md

# Regenerate docs/MCP.md tool table
cargo run -p raydo-mcp --example gen-tools-docs

# Regenerate docs/WINDOW_LAYERS.md from AOSP reference
python3 tools/build/gen-window-layer-table.py

# Verify all doc, guide, schema, and module-table invariants
tools/guard/guarded.sh --mem 4G --time 600 -- cargo test -p raydo-mcp --test docs --test guide --test documentation_args
tools/guard/guarded.sh --mem 4G --time 600 -- cargo test -p raydo-services --test modules_doc
```

`crates/raydo-mcp/tests/documentation_args.rs` scans top-level `docs/*.md` for `raydo_*` tool call examples and asserts that every documented argument is accepted by the published closed MCP schema.

---

## 4a. Workability regression suite

One tiered command replaces stitching manual verification scripts together:

```bash
tools/verify/workability.sh --tier 0 --profile debug
tools/verify/workability.sh --tier 1 --profile debug
tools/verify/workability.sh --tier 2 --strict --profile release
python3 tools/tests/test-workability.py
```

Tier 0 is static and fixture-free (<60s, no ART): layout/status/silent-skip
audits, `raydo-protocol` tests, MCP docs/guide/documentation-args tests,
`raydo-services` `modules_doc` + `module_kit` (all 39 modules: `core` + 38 attachable), and the scenario
`app:` resolution audit. Tier 1 accumulates Tier 0 and runs the curated
`tools/verify/suites/tier1-workability.yaml` manifest (18 positive pillars and
18 pinned negative twins), `tools/release/mcp_smoke.py --mode full` over all 25
advertised MCP tools, and `tools/release/smoke-system-apps.sh` on real ART.
Tier 2 accumulates Tier 0/1, runs every scenario YAML, the ignored real-ART
Rust tests in `raydo-cli` and `raydo-mcp` with `--ignored --test-threads=1`,
`test-webview-heavy.sh`, `test-s8-live.sh`, and `--with-install` private-prefix
smoke.

Useful flags:

- `--profile debug|release`, `--no-build`, `--list`.
- `--baseline FILE`: compare the new report against a saved report; hard-fail
  on false passes, expectation-code mismatches, `PASS -> FAIL/SKIP/UNSUPPORTED/
  QUARANTINED`, `FAIL(pinned) -> PASS`, expired quarantine, missing items, or
  strict partial runs.
- `--diff-only BASE CAND`: compare two reports without running anything; exit
  0 when clean and 1 on hard failures.
- `--only PATTERN`: select checks/items by id or path and mark the report
  `partial: true` (rejected under `--strict`).
- `--with-install`: add the private-prefix installed smoke from `/tmp` with
  `RAYDO_HOME` stripped.
- `--out FILE`: report path (default `.cache/verify/workability-<stamp>.json`).

Reports use the `raydo.workability.v1` schema at
`tools/verify/schemas/workability.schema.json`. Waivers live in
`tools/verify/quarantine.yaml`; each entry has `id`, `reason`, `owner`, and
`expires` (YYYY-MM-DD), expired entries hard-fail, and active entries only
convert `FAIL` into `QUARANTINED`. Raw logs and per-scenario artifacts stay
under `.cache/verify/`.

## 4b. Release benchmarks for Android simulators

Run this comparison for each release candidate as part of the
[release metrics checklist](../results/metrics/README.md#release-checklist).
Use the [v0.12.0 report](../results/handoff/V012-SIMULATOR-BENCH/REPORT.md) for the
input versions, APK checksums, and commands.

| Workload | Record for each runtime |
|---|---|
| Counter APK | Launch readiness, idle PSS and anonymous plus shared memory at one and five instances, and the memory increase per extra instance |
| APKSim public Compose app APK | Launch readiness and idle PSS with one instance |
| 76 CTS 14 utility tests | Exact test outcomes and wall time with one and four workers |
| 32 public Compose and Views tests | Exact test outcomes with one and four workers, including runner errors |

1. Run the previous Raydo release and the candidate on the same Linux Host.
   Alternate their order across repeats. Use the same APK bytes, CPU affinity, and render settings.
2. Use the pinned APKSim and droidsim versions from the last comparison.
   If a workload or simulator version changes, measure both Raydo builds and both simulators again.
   Record the runtime versions, APK checksums, Host, and timing endpoints.
   Note whether each test timer includes APK installation.
3. Run each arm in its own guarded scope. Use an exclusive ART lock for the run.
   Collect at least 20 launch samples per build and three memory cohorts.
   Report p50, p95, and spread. Use the first instance in each Counter cohort for launch timing.
   Repeat each CTS worker configuration at least three times.
4. Compare the candidate with the previous Raydo release.
   Rerun timing or memory regressions above the noise floor before review.
   Use the larger of 5% and the observed run-to-run spread as the
   [noise floor](../BENCHMARKS.md#2-methodology-rules).
   Investigate any test that passed on the baseline and now fails, skips, or lacks a result.
5. Fix confirmed regressions or record the maintainer's decision in the release PR.
   Use APKSim and droidsim results to identify gaps for future work.
   Report timing deltas only for matching endpoints and memory deltas only for matching metrics.
   Compare only complete runs with zero failures and the same passed and skipped test IDs.

Use the runner below for one block of the Counter arm.
Run four five-sample blocks per Raydo build, alternating the order within each pair.
Set the binary and APK paths and give each block its own output path.
Set a CPU list that selects the same four physical cores for every arm.

```sh
RAYDO_ART_MEM_MAX=768M tools/art-runtime/run-exclusive.sh --task SIMMETRICS --exclusive -- \
  tools/guard/guarded.sh --mem 6G --time 300 -- taskset -c "$BENCH_CPUS" \
  python3 tools/bench/compare-android-simulators.py launch raydo \
  --binary "$RAYDO_BIN" --apk "$COUNTER_APK" \
  --parallel 5 --rounds 5 --out .cache/sim-bench/candidate-counter-1
```

If an input is unavailable, record the blocked arm and the missing input.
Use the full upstream suite when investigating test coverage or throughput.
Keep its results with the raw evidence. Use the fixed workloads above for the release trend.

## 5. Checking AOSP sources before guessing

Before reverse-engineering Android framework or Binder wire formats, inspect the local read-only AOSP `android-14.0.0_r75` checkout (`.cache/aosp/`, recreated with `tools/fetch/fetch-aosp-reference.sh`; see [`AOSP_REFERENCE.md`](AOSP_REFERENCE.md)) and [`IMAGE_ABI_NOTEBOOK.md`](IMAGE_ABI_NOTEBOOK.md).

---

## 14. Shared compiler cache (sccache) — source `tools/dev/agent-env.sh` first

Every agent worktree on this host shares one compiler cache, so a worktree does
not recompile the crates another worktree already compiled. There is exactly one
place that sets it up:

```bash
source tools/dev/agent-env.sh          # in the worktree, before any build
```

Agents create `.cache/env.sh` (a stable path, because
worktree names are not); make it a one-liner so there is nothing to keep in sync:

```bash
mkdir -p .cache && echo 'source tools/dev/agent-env.sh' > .cache/env.sh
```

What it exports:

| variable | value | why |
|---|---|---|
| `RUSTC_WRAPPER` | `~/.cargo/bin/sccache` | the cache wrapper |
| `SCCACHE_DIR` | `~/.cache/sccache` | one cache for the host (disk, LRU-evicted) |
| `SCCACHE_CACHE_SIZE` | `40G` | ~2x a full workspace build |
| `SCCACHE_BASEDIRS` | `~/.t3/worktrees/raydo:<main checkout>/.cache:<main checkout>` | these are the layouts worktrees are checked out in; they are interchangeable checkouts, so the same sources under any of them hash to one key |
| `CARGO_INCREMENTAL` | `0` | sccache cannot cache incremental compiles at all |
| `CARGO_PROFILE_{DEV,TEST,RELEASE}_DEBUG` | `0` | target dirs several times smaller (the brief's rule) |
| `RAYDO_FONT_DIR`, `RAYDO_VIEW_TEST_DIR`, `.cache/{boot/android-34,art}` symlinks | shared caches of the main checkout | the ART/fixture test env |

It does **not** set `CARGO_TARGET_DIR`: keep one target directory per track — the
cache is what makes that cheap. It never sets `RAYDO_BOOT_DIR` or
`XDG_RUNTIME_DIR`, and it never touches `RAYDO_HOME` or `~/.local`.

Notes:

* The cache is shared by *all* agents on the host, so a crate compiled on one
  branch is reused on another as long as its sources and flags are identical.
  Cross-worktree hits are what the patch in `tools/sccache/` exists for; stock
  sccache only reuses artifacts inside one checkout.
* A crate that bakes an absolute path into its artifact (`env!("CARGO_MANIFEST_DIR")`
  — `raydo-mcp` does) is never served another checkout's build: its key keeps the
  real path, so it is recompiled per worktree. That is intentional.
* `sccache --show-stats` reports hits/misses and the cache size;
  `sccache --zero-stats` resets the counters. If a build seems uncached, check
  that `$RUSTC_WRAPPER` is set in the shell that runs `cargo` and that
  `sccache --show-stats` shows the expected `Base directories`.
* Rebuild/reinstall the wrapper with `tools/sccache/build.sh` (see
  `tools/sccache/README.md` for the one patch it applies and why).
* Measurements (cold vs warm vs a second worktree, hit rates, cache size):
  `results/handoff/BUILDCACHE/README.md`.
