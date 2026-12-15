# Workability Regression Suite — Track 1

## Summary

| Item | Result |
|---|---|
| Branch | `feat/workability-suite` (from `main` `d6ed4a02a`) |
| Unified runner | `tools/verify/workability.sh` + `tools/verify/workability.py` |
| Tiers | Tier 0 static (<60s, no ART), Tier 1 curated real ART, Tier 2 strict release gate |
| Report contract | `acos.workability.v1` at `tools/verify/schemas/workability.schema.json` |
| Tier 0 verification | Passed: 7/7 items, `false_pass: 0`, `ok: true` |
| Tier 1 verification (debug) | Passed: 47 items (29 passed, 18 pinned negative failures), `false_pass: 0`, `ok: true` |
| Full MCP smoke | All 25 advertised tools exercised over real-ART `acos-mcp` stdio |
| Module kit | 32/32 modules covered |
| New honesty twins | 11 pinned negatives under `scenarios/negative/` |
| Tail-off tombstones | `scenarios/tail-off-tombstones.yaml` covers all 10 tail modules |
| Unit tests | `tools/tests/test-workability.py`: 10/10 tests passing |
| Silent-skip audit | `SILENT-SKIP SITES: 0` |
| Layout | `check-layout: ok` |
| PR status | Branch pushed; no PR opened, not merged |

## What changed

- **Path and provenance fix (`tools/verify/run-matrix.sh`)**: resolves `app:`
  and `extra_apks:` relative to both repo root and scenario parent (fixing the
  11 `../fixtures/build/apps/...` scenarios), adds `--suite-manifest` YAML/JSON
  parsing, resolves fixture build detection in both coordinate systems, and
  hashes resolved paths for SHA-256 provenance.
- **Unified tiered runner**:
  - Tier 0 runs layout, status, silent-skip audit, `acos-protocol` tests, MCP
    doc/guide/documentation-args tests, `acos-services` `modules_doc` +
    `module_kit`, and the scenario `app:` containment audit.
  - Tier 1 runs Tier 0, builds/searches the required binaries, runs the 36
    curated scenarios in `tools/verify/suites/tier1-workability.yaml` on real
    ART, runs `tools/release/mcp_smoke.py --mode full`, and runs
    `tools/release/smoke-system-apps.sh` with the selected profile.
  - Tier 2 runs the superset: all scenario YAMLs, ignored real-ART Rust tests
    for `acos-cli` and `acos-mcp` with `--ignored --test-threads=1`, opt-in
    `test-webview-heavy.sh` and `test-s8-live.sh`, and optional installed-prefix
    smoke with `--with-install`.
  - CLI supports `--tier`, `--strict`, `--profile`, `--baseline`,
    `--diff-only BASE CAND`, `--only`, `--list`, `--no-build`, `--with-install`,
    and `--out`.
  - Shell wrapper enforces host safety: Tier 0 under `guarded.sh --mem 6G
    --time 600`; Tier 1/2 under `run-exclusive.sh --task workability` plus a
    bounded guard; `--list` and `--diff-only` bypass guards.
- **Verdicts, quarantine, baseline diffing**:
  - Items carry `expected`/`expect_error`, status (`PASS`, `FAIL`,
    `FAIL(pinned)`, `SKIP`, `UNSUPPORTED`, `QUARANTINED`), `false_pass`,
    `expectation_error`, outcome, error code, log/artifact paths, and wall time.
  - `tools/verify/quarantine.yaml` documents `id`, `reason`, `owner`, `expires`;
    expired or malformed entries hard-fail; active entries suppress only plain
    `FAIL`.
  - Baseline diff hard-fails on false passes, expectation-code mismatches,
    `PASS -> FAIL/SKIP/UNSUPPORTED/QUARANTINED`, `FAIL(pinned) -> PASS` or other
    pinned regressions, missing/removed items, expired quarantine, and
    `partial: true` under `--strict`.
- **MCP full smoke (`tools/release/mcp_smoke.py`)**: adds `--mode full`
  exercising all 25 advertised tools on real ART (`acos_capabilities`,
  `acos_help`, `acos_doctor`, `acos_inspect`, `acos_run_dex`, `acos_run`,
  `acos_launch`, `acos_observe`, `acos_observe_tree`, `acos_tap`, `acos_action`,
  `acos_text`, `acos_key`, `acos_swipe`, `acos_logs`, `acos_files`,
  `acos_services`, `acos_service_ctl`, `acos_net`, `acos_annotations`,
  `acos_record`, `acos_reset` task/app, `acos_status`, `acos_verify`,
  `acos_destroy`), with all 25 tools asserted called; existing counter/refapp
  modes remain intact.
- **Module and scenario coverage**:
  - `crates/acos-services/tests/module_kit.rs` explicitly names all 32
    registry modules and tightens the registry count assertion.
  - Added 11 negative honesty twins for `sensors`, `feedback.vibrator`,
    `location`, `net.telephony`, `hw.bluetooth`, `hw.biometric`, `net.wifi`,
    `media.session`, `security.keystore`, `system.battery`, and `network`; each
    pins `ASSERTION_FAILED` and fails correctly on debug real ART.
  - Added `scenarios/tail-off-tombstones.yaml` covering the 10 tail/off modules
    through the tail probe UI, attach refusals (`SERVICE_MODULE_REJECTED`), and
    detached control-op refusals.
- **Fixtures/installer profile support**: `tools/release/install.sh` and
  `tools/release/smoke-system-apps.sh` accept `--profile debug|release`
  (default release); `install.sh --from-target DIR` selects `DIR/<profile>`.
- **Docs and tests**: registered the suite in `tools/README.md`, documented
  tier/flags/report semantics in `docs/DEV_WORKFLOW.md`, and added
  `tools/tests/test-workability.py` covering diff regressions, false passes,
  expectation-code mismatches, pinned flips, partial strict rejection, missing
  items, quarantine expiry/active suppression, and CLI diff exit codes.

## Verification

| Check | Result |
|---|---|
| `python3 tools/tests/test-workability.py` | 10 tests, OK |
| `tools/dev/q test --offline -p acos-services --test module_kit --test modules_doc` | Passed |
| `ACOS_BIN="$PWD/.cache/target/debug/acos" tools/dev/q test --offline -p acos-mcp --test docs --test guide --test documentation_args` | Passed |
| `tools/verify/workability.sh --tier 0 --profile debug` | `ok=True`, 7 passed, 0 failed, `false_pass=0` |
| `tools/verify/workability.sh --tier 1 --profile debug` | `ok=True`, 47 items: 29 passed, 18 `FAIL(pinned)`, 0 failed, 0 skipped, `false_pass=0`; includes all 11 new twins, `tail-off-tombstones`, `mcp_smoke.py --mode full`, `smoke-system-apps.sh` |
| Every new negative twin + `tail-off-tombstones.yaml` on real ART | Covered in Tier 1: 12/12 behaved as pinned/expected |
| `tools/verify/audit-silent-skips.sh` | `SILENT-SKIP SITES: 0` |
| `ACOS_LAYOUT_BASE=origin/main bash tools/verify/check-layout.sh` | `check-layout: ok` |

## Decisions and notes

- Tier 1 manifest uses 36 scenarios (18 positive, 18 pinned negative) across
  `core-ui`, `input-display`, and `services` pillars. `w21-hello-jni` was
  replaced by `hello-views` because the debug-tier fixture build had no
  `libhellojni.so`; `hello-views` passes on debug real ART and keeps the pillar
  coverage self-contained.
- Tier 0's `acos-protocol` test runs with `ACOS_ALLOW_ART_SKIP=1` because the
  pure-static tier does not build the full fixture corpus; scenario parsing and
  validation still runs, and the separate scenario `app:` audit checks path
  resolution/containment for all 375 scenario YAMLs.
- Full Tier 2 (all scenarios, ignored Rust tests, heavy scripts) is implemented
  but was not run end-to-end for this handoff; Tier 0 and Tier 1 were run and
  passed. `--with-install` install smoke is implemented and left opt-in.
- Raw reports/logs remain under ignored `.cache/verify/`; no binaries or run
  evidence were committed.
