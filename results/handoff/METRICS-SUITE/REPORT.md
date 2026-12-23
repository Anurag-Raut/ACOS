# METRICS-SUITE — Track 2 Metrics & Performance Regression Suite

| Field | Value |
|---|---|
| Branch | `feat/metrics-regression-suite` |
| Base | `main` `31c132eef` |
| Scope | Deterministic frozen suite inputs, agent-efficiency suite, statistical comparison engine, unified metrics runner, markdown release renderer, docs/tests, review-fix hardening |
| New code tests | `test-metrics-compare.py` 65 passed / 0 failed; `test-agent-efficiency.py` 65 passed / 0 failed |
| Deterministic fixture rebuild | 72/72 APK hashes byte-identical across a full clean rebuild (output directory deleted between builds; includes `webview-provider.apk`); all 31 entries in `scenarios/suite/frozen-inputs.json` match |
| Release build | `tools/dev/q build --offline --release -p acos-cli -p acos-art -p acos-mcp -p acos-netd -p acos-webview` exit 0 |
| Live agent efficiency | `agent_efficiency.py` live release run exit 0 (`PASS`): launch 4,064 B / 1,016 tokens, covered ratio 0.7143, tree cap 1.0, overhead −0.2325 ms |
| Live PR metrics tier | `tools/bench/metrics.sh --tier pr` verdict `PASS`, exit 0, 33/33 metrics PASS (host gate ok) |
| Live PR self-comparison | `tools/bench/metrics.sh --tier pr --compare <prior pr report>` verdict `PASS`, exit 0, 33/33 metrics PASS, 0 WARN/REGRESSION/INCONCLUSIVE |
| Frozen M11 suite (prior run, pre-review-fix) | `tools/verify/run-suite.sh --frozen --rounds 1 --concurrency 4` exit 0, `ACCEPTED`, 11/11 expressible tasks, `false_pass=0`, `false_fail=0`; `gate_eligible=false` by design (rounds=1, N=4) |
| Audits | `SILENT-SKIP SITES: 0`; `check-layout: ok` |
| Raw evidence | Local only: `.cache/metrics/` (report JSON, logs, suite artifacts); not committed |

## Summary

Implemented the Track 2 metrics and performance regression suite end to end on a
single branch, without editing `docs/DEV_WORKFLOW.md`, and then fixed all review
findings (validation before scoring, directional bootstrap, stale-output and noise
propagation, M11 verdict handling, publication refusal rules, PR self-comparison,
sample/lattice classification, scoped daemon probes, lock/env forwarding, and
deterministic WebView provider signing):

- **Deterministic fixture builds** — `tools/build/apk_append.py` re-packs every
  APK with sorted ZIP entries and a fixed timestamp, and `build-apps.sh`,
  `build-dogfood-apps.sh` and `build-webview-provider.sh` all derive a PKCS12
  debug keystore at build time from the checked-in test PEM pair
  via `tools/build/gen-debug-keystore.py` (fixed SHA-256 seed, zero checked-in keys). The PKCS12 container itself
  is regenerated with a random salt on each build, but the signing key and
  certificate are identical, so the signed APK outputs are byte-identical:
  deleting `fixtures/build/apps` and rebuilding both fixture scripts from
  scratch reproduced all 72/72 APK SHA-256s byte-for-byte, including
  `webview-provider.apk`, and all 31 entries of
  `scenarios/suite/frozen-inputs.json` match.
- **Frozen suite mode** — `tools/verify/run-suite.sh --frozen` validates the
  checked-in manifest and cannot be combined with `--inputs`/`--freeze-inputs`,
  while preserving `gate_eligible` semantics (full eligibility still requires
  frozen inputs, eligible release binaries, host gate, exactly 3 rounds at N=10).
- **Agent efficiency benchmark** — `tools/bench/agent_efficiency.py` drives the
  live MCP server to measure deterministic byte/token budgets (help skeleton and
  largest topic, launch/observe/tree/tap replies), covered-node occlusion ratio,
  tree-cap compliance, and MCP-vs-CLI `acos_inspect` overhead
  (`median_mcp - median_cli`; `--skip-overhead` omits the metric). Launch counter
  session id is compacted (`c%x`) so the live launch reply stays within the
  4096-byte budget (4,064 B / 1,016 tokens).
- **Statistical comparison** — `tools/bench/benchlib.py` adds `iqr`, `mad`,
  `trimmed_mean`, `summary`, `mann_whitney_u`, and deterministic
  `bootstrap_diff_ci`. `tools/bench/metrics_compare.py` validates candidate
  blocks before scoring, combines statistical and practical thresholds into
  `PASS` / `WARN` / `REGRESSION` / `INCONCLUSIVE` (exit codes 0/0/1/2), uses
  directional bootstrap support, requires raw samples for fast-lattice gating,
  uses the median of `rep_p50s` for strict metrics when present, keeps
  `mcp_overhead_ms` as non-deterministic latency, treats zero-median spread as
  inconclusive, and lets correctness, hard-budget and ceiling violations
  override statistics. Host-gate, provenance, error, noisy-phase,
  spread/sample-size, M11 `verdict_vs_bar` and M11 eligibility failures gate to
  `INCONCLUSIVE`/`REGRESSION` as appropriate.
- **Unified runner and wrapper** — `tools/bench/run-metrics.py` implements
  `--tier pr|release|ab`, emits `acos-metrics-report/1`, clears stale phase and
  merge JSON before every subprocess, forwards `errors`/`noisy_phases`, supports
  `--compare`, `--accept-baseline`, `--emit-release`, `--allow-partial-baseline`,
  and `--wait-host` (INCONCLUSIVE exit 2 on host-gate timeout). Baseline/release
  publication refuses partial or non-PASS reports unless overridden; AB runs use
  distinct merged filenames and carry baseline provenance/hashes; all five
  release binary paths are forwarded via `ACOS_*_BIN`. The PR tier runs 3 outer
  reps so cohort-level metrics have at least two samples; release includes the
  `install` phase. `tools/bench/metrics.sh` wraps only when
  `ACOS_ART_LOCK_SLOT != all` and keeps the guard wrapper.
- **Benchmark harness gaps** — `tools/bench/acos_bench.py` fills form type-strict
  (`m8_type_form_strict_ms`) with separate `text_ack_ms` samples, scopes daemon
  probes by the daemon control/broker socket inode and descendants (no process
  name matching; probes report `measured=false` on readiness timeout or zero
  PIDs), labels daemon RSS as `RSS_ANON_SHMEM`, requires strict `settled: true`,
  records cold `noisy`/`gate_eligible` with honest before/after host snapshots,
  and uses verbose tap/text replies so `settle.ack_ms` timing fields are present.
- **Release markdown renderer** — `tools/bench/render_metrics_md.py` renders
  category tables and comparison deltas into `results/metrics/vX.Y.Z.md` and
  updates the trend table and backticked snapshot navigation in
  `results/metrics/README.md` without duplicating links or overwriting existing
  non-placeholder history on partial/non-release updates.
- **Docs and tests** — `tools/README.md` registers all new/updated scripts and
  the frozen-input flow; `tools/bench/baselines/README.md` documents accepted
  report baselines. No fake baseline or raw evidence JSON is committed.

## Files Changed

| Path | Change |
|---|---|
| `tools/bench/agent_efficiency.py` | New live MCP agent efficiency benchmark; difference-of-medians overhead, `--skip-overhead` |
| `tools/bench/metrics_compare.py` | New four-state comparison engine; validation, directional bootstrap, M11 bar and lattice/rep-p50 handling |
| `tools/bench/run-metrics.py` | New unified PR/release/AB metrics runner; stale cleanup, publication refusal, provenance, env forwarding |
| `tools/bench/metrics.sh` | New guarded runner wrapper; lock-slot check |
| `tools/bench/render_metrics_md.py` | New release metrics markdown renderer; history and link preservation |
| `tools/bench/baselines/README.md` | New baseline storage convention |
| `tools/bench/benchlib.py` | Statistics helpers and summary/CI extensions |
| `tools/bench/acos_bench.py` | Form type, socket-scoped daemon probes, cold/verbose/strict-settled fixes |
| `tools/tests/test-metrics-compare.py` | New comparison/stats tests including M1/M2/M4/M7 cases |
| `tools/tests/test-agent-efficiency.py` | New agent-efficiency and README-render tests |
| `tools/verify/run-suite.sh` | `--frozen` manifest mode, exact `rounds == 3` gate, eligibility detail |
| `tools/build/apk_append.py` | Deterministic sorted/fixed-timestamp ZIP rewrite |
| `tools/build/build-apps.sh` | Deterministic PKCS12 keystore from checked-in PEM |
| `tools/build/build-dogfood-apps.sh` | Deterministic PKCS12 keystore from checked-in PEM |
| `tools/build/build-webview-provider.sh` | Deterministic PKCS12 keystore from checked-in PEM (replaced random keytool key) |
| `tools/build/gen-debug-keystore.py` | Pure-stdlib deterministic RSA-2048 debug keystore generator (zero checked-in keys) |
| `scenarios/suite/INDEX.yaml` | Updated deterministic suite APK SHA-256s |
| `scenarios/suite/frozen-inputs.json` | Checked-in frozen input manifest |
| `tools/README.md` | Metrics suite and frozen suite documentation |
| `results/handoff/METRICS-SUITE/REPORT.md` | This report |

`docs/DEV_WORKFLOW.md` is unchanged.

## Verification Results

All builds and live runs used the shared sccache environment
(`source tools/dev/agent-env.sh`, `CARGO_TARGET_DIR="$PWD/.cache/target"`) and
`tools/guard/guarded.sh`; the live metrics runs also held
`tools/art-runtime/run-exclusive.sh --exclusive`.

| Command | Result | Notes |
|---|---|---|
| `python3 tools/tests/test-metrics-compare.py` | Passed (exit 0) | 65 passed, 0 failed |
| `python3 tools/tests/test-agent-efficiency.py` | Passed (exit 0) | 65 passed, 0 failed |
| `rm -rf fixtures/build/apps` then `build-apps.sh` + `build-dogfood-apps.sh`, twice | Passed | 72/72 APK SHA-256s identical between clean builds (`diff` empty), including `webview-provider.apk`; all 31 entries in `frozen-inputs.json` match |
| `tools/dev/q build --offline --release -p acos-cli -p acos-art -p acos-mcp -p acos-netd -p acos-webview` | Passed (exit 0) | Release binaries under `.cache/target/release/`; 16-hex-char SHA prefixes: `acos b8c779bd5182f894`, `acos-art 5615a0fec7757ed7`, `acos-mcp 9a0e30a1ab6a3800`, `acos-netd f03b3b0fb951c0dc`, `acos-webview b386cf2ca0f3150c` |
| `python3 tools/bench/agent_efficiency.py` against release binaries | Passed (exit 0, `PASS`) | Launch 4,064 B / 1,016 tokens; covered ratio 0.7143; tree cap 1.0; overhead −0.2325 ms |
| `tools/bench/metrics.sh --tier pr --wait-host 60 --out .cache/metrics/pr-live-3.json --artifacts .cache/metrics/pr-live-3` | Passed (exit 0, verdict `PASS`) | 33/33 metrics PASS, 0 WARN/REGRESSION/INCONCLUSIVE; host gate ok (loadavg1 1.96, MemAvailable 30.3 GiB); 3 outer reps, launch-strict 301.1 ms, tap-counter-strict 473.0 ms, loop N=1 920.1 ms |
| `tools/bench/metrics.sh --tier pr --compare .cache/metrics/pr-live-3.json --out .cache/metrics/pr-live-4.json --artifacts .cache/metrics/pr-live-4` | Passed (exit 0, verdict `PASS`) | Live self-comparison: 33/33 metrics PASS, 0 WARN/REGRESSION/INCONCLUSIVE; host gate ok (loadavg1 3.22, MemAvailable 30.4 GiB); overhead −0.2462 ms |
| `tools/art-runtime/run-exclusive.sh --task METRICSM11 --exclusive -- tools/guard/guarded.sh --mem 16G --time 1200 -- tools/verify/run-suite.sh --frozen --rounds 1 --concurrency 4 ...` | Passed (exit 0, `ACCEPTED`) | Prior run on base commit before review fixes: 11/11 expressible good variants pass, 11/11 wrong variants fail with expected codes, T05 `UNSUPPORTED_EXPRESSION`, `false_pass=0`, `false_fail=0`; M11 285.69 tasks/GiB·min (host cross-check diff 4.023% < 5%); `gate_eligible=false` because rounds=1/N=4 |
| `python3 tools/bench/render_metrics_md.py --report ... --version v9.9.8 ... --update-readme` | Passed | Covered by unit tests: single normalized `v9.9.8` trend column/link (no `vv` prefix), no duplicate backticked snapshot links, history preserved |
| `bash tools/verify/audit-silent-skips.sh` | Passed | `SILENT-SKIP SITES: 0` |
| `ACOS_LAYOUT_BASE=origin/main bash tools/verify/check-layout.sh` | Passed | `check-layout: ok` |

## Limits and Notes

- The M11 live suite in this task was not re-run after the review fixes; the
  recorded row is from the prior run on the base commit before this pass
  (`--rounds 1 --concurrency 4`). A full eligible row still requires 3 rounds at
  N=10 on a host with at least 30 GiB available RAM and an eligible frozen
  manifest.
- The PR tier uses 3 outer reps with 8 strict and 8 fast latency reps per outer
  rep so cohort-level metrics have at least two samples; the live self-comparison
  still requires a quiet host (no noisy phases, host gate ok) to reach `PASS`.
- Raw outputs (`pr-live-*.json`, logs, artifacts) stay local under
  `.cache/metrics/`; no binaries, APKs, images or raw JSON are committed.
  Accepted release baselines belong under `tools/bench/baselines/` and should be
  produced with `--accept-baseline`, not hand-authored.
- No PR was opened and nothing was merged to `main`.
