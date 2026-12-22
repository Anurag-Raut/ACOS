# ACOS Development Workflow

How contributors and AI coding agents build, run, test, and verify changes in ACOS. For the architecture behind these commands, read [`internals/overview.md`](internals/overview.md) and [`../AGENTS.md`](../AGENTS.md). For the full JSON/MCP contract, see [`AGENT_API.md`](AGENT_API.md), [`AGENT_GUIDE.md`](AGENT_GUIDE.md), and [`MCP.md`](MCP.md).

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
tools/guard/guarded.sh --mem 4G --time 900 -- tools/dev/q test -p acos-services
```

`tools/dev/gen-code-map.py` writes a compact crate/symbol index to `.cache/CODE_MAP.md` for targeted navigation.

Verify that the Host has the extracted API-34 boot image, `bwrap`, `pasta`, and optional WebView binaries:

```bash
cargo run -p acos-cli -- doctor --json
```

If `.cache/boot/android-34` is missing, extract it from the installed Android SDK system image (see [`INSTALL.md`](INSTALL.md)):

```bash
tools/fetch/extract-bootclasspath.sh
```

---

## 2. Host safety (ADR-0018)

Host RAM must never exceed 90% (internal target ≤ 85%). Wrap builds, test suites, benchmarks, and guest runs with `tools/guard/guarded.sh`:

```bash
tools/guard/guarded.sh --mem 4G --time 900 -- cargo test -p acos-services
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
tools/guard/guarded.sh --mem 4G --time 300 -- "$CARGO_TARGET_DIR/debug/acos" verify \
  --apk fixtures/build/apps/counter.apk \
  --scenario scenarios/counter.yaml \
  --json
```

Scenarios that attach `network: real` (`needs_env: [pasta]`) also need the relay supervisor binary next to `acos`: `cargo build -p acos-cli -p acos-art -p acos-netd`. Without it the launch fails with a `sysroot layout error` naming `acos-netd` (`tools/verify/run-matrix.sh` builds it). The RefApp scenarios run the prebuilt `.cache/refapp/refapp-dev-*-x86_64-release-unsigned.apk` from the shared cache (`tools/dev/agent-env.sh` links it); `tools/build/build-apps.sh` does not build it. Fixture APKs that tests and scenarios read from `fixtures/build/` come from `tools/build/build-apps.sh` (`ACOS_APP_ONLY="a b"` builds a subset), `tools/build/build-fixtures.sh` and `tools/build/build-dogfood-apps.sh`.

Interactive agent sessions (launch → observe → tap/type → verify → close) keep one persistent Session alive over MCP via `acos-mcp`. See [`AGENT_QUICKSTART.md`](AGENT_QUICKSTART.md) and [`AGENT_GUIDE.md`](AGENT_GUIDE.md).

To watch live Sessions in a browser (zero overhead when no viewer is attached; ADR-0027):

```bash
"$CARGO_TARGET_DIR/debug/acos" view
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
cargo run -p acos-services --example gen-modules-docs > docs/MODULES.md

# Regenerate docs/MCP.md tool table
cargo run -p acos-mcp --example gen-tools-docs

# Regenerate docs/WINDOW_LAYERS.md from AOSP reference
python3 tools/build/gen-window-layer-table.py

# Verify all doc, guide, schema, and module-table invariants
tools/guard/guarded.sh --mem 4G --time 600 -- cargo test -p acos-mcp --test docs --test guide --test documentation_args
tools/guard/guarded.sh --mem 4G --time 600 -- cargo test -p acos-services --test modules_doc
```

`crates/acos-mcp/tests/documentation_args.rs` scans top-level `docs/*.md` for `acos_*` tool call examples and asserts that every documented argument is accepted by the published closed MCP schema.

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
audits, `acos-protocol` tests, MCP docs/guide/documentation-args tests,
`acos-services` `modules_doc` + `module_kit` (all 35 modules: `core` + 34 attachable), and the scenario
`app:` resolution audit. Tier 1 accumulates Tier 0 and runs the curated
`tools/verify/suites/tier1-workability.yaml` manifest (18 positive pillars and
18 pinned negative twins), `tools/release/mcp_smoke.py --mode full` over all 25
advertised MCP tools, and `tools/release/smoke-system-apps.sh` on real ART.
Tier 2 accumulates Tier 0/1, runs every scenario YAML, the ignored real-ART
Rust tests in `acos-cli` and `acos-mcp` with `--ignored --test-threads=1`,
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
  `ACOS_HOME` stripped.
- `--out FILE`: report path (default `.cache/verify/workability-<stamp>.json`).

Reports use the `acos.workability.v1` schema at
`tools/verify/schemas/workability.schema.json`. Waivers live in
`tools/verify/quarantine.yaml`; each entry has `id`, `reason`, `owner`, and
`expires` (YYYY-MM-DD), expired entries hard-fail, and active entries only
convert `FAIL` into `QUARANTINED`. Raw logs and per-scenario artifacts stay
under `.cache/verify/`.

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

`BRIEF_COMMON` asks agents to create `.cache/env.sh` (a stable path, because
worktree names are not); make it a one-liner so there is nothing to keep in sync:

```bash
mkdir -p .cache && echo 'source tools/dev/agent-env.sh' > .cache/env.sh
```

What it exports:

| variable | value | why |
|---|---|---|
| `RUSTC_WRAPPER` | `~/.cargo/bin/sccache` | the cache wrapper |
| `SCCACHE_DIR` | `/home/user/.cache/sccache` | one cache for the host (disk, LRU-evicted) |
| `SCCACHE_CACHE_SIZE` | `40G` | ~2x a full workspace build |
| `SCCACHE_BASEDIRS` | `/home/user/.t3/worktrees/acos:/home/user/acos/.cache:/home/user/acos` | these are the layouts worktrees are checked out in; they are interchangeable checkouts, so the same sources under any of them hash to one key |
| `CARGO_INCREMENTAL` | `0` | sccache cannot cache incremental compiles at all |
| `CARGO_PROFILE_{DEV,TEST,RELEASE}_DEBUG` | `0` | target dirs several times smaller (the brief's rule) |
| `ACOS_FONT_DIR`, `ACOS_VIEW_TEST_DIR`, `.cache/{boot/android-34,art,refapp}` symlinks | as `BRIEF_COMMON` | the ART/fixture test env |

It does **not** set `CARGO_TARGET_DIR`: keep one target directory per track — the
cache is what makes that cheap. It never sets `ACOS_BOOT_DIR` or
`XDG_RUNTIME_DIR`, and it never touches `ACOS_HOME` or `~/.local`.

Notes:

* The cache is shared by *all* agents on the host, so a crate compiled on one
  branch is reused on another as long as its sources and flags are identical.
  Cross-worktree hits are what the patch in `tools/sccache/` exists for; stock
  sccache only reuses artifacts inside one checkout.
* A crate that bakes an absolute path into its artifact (`env!("CARGO_MANIFEST_DIR")`
  — `acos-mcp` does) is never served another checkout's build: its key keeps the
  real path, so it is recompiled per worktree. That is intentional.
* `sccache --show-stats` reports hits/misses and the cache size;
  `sccache --zero-stats` resets the counters. If a build seems uncached, check
  that `$RUSTC_WRAPPER` is set in the shell that runs `cargo` and that
  `sccache --show-stats` shows the expected `Base directories`.
* Rebuild/reinstall the wrapper with `tools/sccache/build.sh` (see
  `tools/sccache/README.md` for the one patch it applies and why).
* Measurements (cold vs warm vs a second worktree, hit rates, cache size):
  `results/handoff/BUILDCACHE/README.md`.
