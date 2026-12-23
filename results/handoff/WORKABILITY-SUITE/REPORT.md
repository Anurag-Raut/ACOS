# Workability Regression Suite — Track 1

## Summary

| Item | Result |
|---|---|
| Branch | `feat/workability-suite` (from `main` `31c132eef`) |
| Unified runner | `tools/verify/workability.sh` + `tools/verify/workability.py` |
| Tiers | Tier 0 static (<60s, no ART), Tier 1 curated real ART, Tier 2 strict release gate |
| Report contract | `acos.workability.v1` at `tools/verify/schemas/workability.schema.json` |
| Tier 0 verification | Passed: 8/8 items, `ok: true`, 0 skipped, 0 `SKIP SUMMARY:` |
| Tier 1 verification (debug) | Passed: 47 items (29 passed, 18 pinned negative failures), `false_pass: 0`, 0 skipped, `ok: true` |
| Baseline diff | `--diff-only` on Tier 1 report vs itself: `ok: true`, exit 0 |
| Full MCP smoke | All 25 advertised tools exercised over real-ART `acos-mcp` stdio |
| Module kit | 32/32 modules covered; explicit named `sensors` test added |
| New honesty twins | 11 pinned negatives under `scenarios/negative/` |
| Tail-off tombstones | `scenarios/tail-off-tombstones.yaml` covers all 10 tail modules |
| Unit tests | `tools/tests/test-workability.py`: 26/26 tests passing |
| Targeted Tier 2 | `webview:wv-settings` 8/8 executed; `w50_serve_art --ignored` 2 passed; no nested-lock deadlock |
| Silent-skip audit | `SILENT-SKIP SITES: 0` |
| Layout | `check-layout: ok` |
| PR status | Branch pushed; no PR opened, not merged |

## What changed

- **Unified tiered runner**:
  - Tier 0 runs layout, status, silent-skip audit, `acos-protocol` tests,
    explicit `acos-cli` build, MCP doc/guide/documentation-args tests,
    `acos-services` `modules_doc` + `module_kit`, and the scenario `app:` /
    `extra_apks:` containment audit (8 default items).
  - Tier 1 runs Tier 0, builds/searches all five required binaries, runs the 36
    curated scenarios in `tools/verify/suites/tier1-workability.yaml` on real
    ART, runs `tools/release/mcp_smoke.py --mode full`, and runs
    `tools/release/smoke-system-apps.sh` with the selected profile (47 items).
  - Tier 2 runs the superset: all scenario YAMLs, ignored real-ART Rust tests
    for `acos-cli` and `acos-mcp` with `--ignored --test-threads=1`,
    `webview:wv-settings` with `ACOS_WEBVIEW_TEST=1`, opt-in
    `test-webview-heavy.sh` and `test-s8-live.sh`, and optional installed-prefix
    smoke with `--with-install`.
  - CLI supports `--tier`, `--strict`, `--profile`, `--baseline`,
    `--diff-only BASE CAND`, `--only`, `--list`, `--no-build`, `--with-install`,
    and `--out`.
  - Shell wrapper bypasses guards before sourcing the build env for `--list`,
    `-h`/`--help`, and `--diff-only`.
- **Post-review hardening (M1–M9 + minor findings)**:
  - **M1/M2 — verdict classification**: `INFRA_TIMEOUT` always fails (never
    pinned or pass); a pass envelope requires `rc == 0`, `ok: true`,
    `status: pass`, `fidelity: art-reference`, `result.verdict` pass with
    `verdict.fidelity: art-reference` and `verdict.engine: art`, and no
    error/failure (capped pass replies resolve their `verdict_path`); non-pass
    envelopes with `rc == 0` are rejected as `INVALID_FAILURE_ENVELOPE`;
    pinned and unsupported expectations require the matching error code and
    optional reason. Invalid pass evidence is never counted as pass.
  - **M3 — baseline diff integrity**: both reports are structurally validated
    (schema, provenance, summary, items, duplicate ids, statuses/kinds/fields);
    summary counts and `false_pass`/`expectation_mismatch`/expired/quarantine
    errors are recomputed from raw items and quarantine; added items always
    hard-fail; `PASS -> non-PASS` and `FAIL(pinned) -> non-FAIL(pinned)`
    transitions hard-fail; transitions to `SKIP`/`UNSUPPORTED`/`QUARANTINED`
    are rejected; pinned error-code mismatches (including `None`) are rejected;
    `partial: true` is rejected under `--strict`.
  - **M4 — strict parsers**: quarantine and suite-manifest parsers reject
    flow-style entries, unknown/duplicate keys/fields, missing
    `id`/`reason`/`owner`/`expires`, glob or `check:` quarantine ids, empty or
    duplicate scenario lists, and pillar entries outside the scenario list;
    inline YAML comments are stripped correctly.
  - **M5 — build/protocol ordering**: `check:build` sits in the base plan before
    `check:mcp-docs-tests`; Tier 0 builds only `-p acos-cli`, Tier >= 1 builds
    all five binaries, and `--no-build` omits the build; protocol tests run
    explicit `--lib` plus `golden`, `invariants`, `roundtrip`, `schemas`, and
    `services_block`; skip-enabling env vars are removed and check logs
    containing `SKIP SUMMARY:` fail.
  - **M6 — exact test execution counts**: ignored Rust counts are pinned
    (`acos-cli: 30`, `acos-mcp: 2`), `wv_settings` requires 8 executed tests,
    counts are parsed from `test result:` lines in the q log, and skipped or
    mismatched counts fail.
  - **M7 — host locking and budgets**: the wrapper no longer holds a whole-suite
    `run-exclusive.sh` lock for Tier 1/2; each scenario/MCP/system-smoke/
    rust-ignored/install/webview-settings command is wrapped with
    `run-exclusive.sh --task … -- guarded.sh --mem NG --time T -- cmd`.
    Self-locking heavy scripts are not wrapped again. The wrapper exports an
    internal work budget (570/870/3570s) below the guard timeout
    (600/900/3600s); SIGTERM/SIGINT writes a partial interrupted report
    (`partial: true`, `interrupted: true`, `ok: false`) and exits nonzero.
  - **M8 — suite manifest failures**: `run-matrix.sh --suite-manifest` captures
    parser output/exit status, aborts nonzero on JSON/YAML parse errors, and
    aborts nonzero with no fallback when a manifest selects zero scenarios.
  - **M9 — MCP network refusal**: `mcp_smoke.py` requires
    `status != pass` and an exact `SERVICE_MODULE_REJECTED` refusal
    (`INVALID_ARGUMENT` with `details.art_code` and `details.reply.code`, or a
    direct code) whose message/reply says the network module is off and that
    `"status"` was not applied.
  - **Minor hardening**: `run-matrix.sh` passes `SUITE_MANIFEST` to the driver,
    records `provenance.suite_manifest {path, sha256}`, resolves and hashes
    `extra_apks` per row, and falls back `apk_sha256` through `--apk` override;
    `mcp_smoke.py` creates/cleans scratch only in full mode while legacy modes
    write `artifacts/<stem>.scenario.yaml`; report schema requires non-empty
    `items`, non-empty provenance/summary/item objects, `pinned_failed`, adds
    optional `interrupted` fields and `webview_settings` kind;
    `security-keystore-off-wrong.yaml` asserts the realistic
    `launch_fidelity pass=[1-9]… fail=0` regex; `w50_serve_art.rs` prefers
    existing `ACOS_ART_BIN`; named `sensors` conformance test added.
- **Verdicts, quarantine**:
  - Items carry `expected`/`expect_error`, status (`PASS`, `FAIL`,
    `FAIL(pinned)`, `SKIP`, `UNSUPPORTED`, `QUARANTINED`), `false_pass`,
    `expectation_error`, outcome, error code, log/artifact paths, and wall time.
  - `tools/verify/quarantine.yaml` documents `id`, `reason`, `owner`, `expires`;
    expired or malformed entries hard-fail; active entries suppress only plain
    `FAIL`.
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
  tier/flags/report semantics in `docs/DEV_WORKFLOW.md`, and expanded
  `tools/tests/test-workability.py` to cover verdict interpretation/forged
  envelopes/capped verdicts, diff structural validation and tampering, strict
  quarantine/manifest parsing, manifest CLI failures, test-result count
  parsing, quarantine expiry/active suppression, and CLI diff exit codes.

## Verification

| Check | Result |
|---|---|
| `python3 tools/tests/test-workability.py` | 26 tests, OK |
| `tools/guard/guarded.sh --mem 8G --time 1200 -- tools/dev/q test --offline -p acos-services --test module_kit --test modules_doc` | 41 + 2 passed, 0 failed |
| `ACOS_BIN="$PWD/.cache/target/debug/acos" tools/guard/guarded.sh --mem 8G --time 1200 -- tools/dev/q test --offline -p acos-mcp --test docs --test guide --test documentation_args` | 1 + 4 + 14 passed, 0 failed |
| `tools/verify/workability.sh --tier 0 --profile debug` | `ok=True`, 8/8 passed, 0 skipped, `false_pass=0`, no `SKIP SUMMARY:` |
| `tools/verify/workability.sh --tier 1 --profile debug` | `ok=True`, 47 items: 29 passed, 18 `FAIL(pinned)`, 0 failed, 0 skipped, `false_pass=0`; includes 11 twins, `tail-off-tombstones`, `mcp_smoke.py --mode full`, `smoke-system-apps.sh` |
| Tier 1 report log scan | 46 logs, 0 `SKIP SUMMARY:` hits |
| `tools/verify/workability.sh --diff-only <tier1.json> <tier1.json>` | `ok: true`, exit 0 |
| `tools/verify/workability.sh --tier 2 --list` | 391 items incl. `rust-ignored:acos-cli`, `rust-ignored:acos-mcp`, `webview:wv-settings`, `heavy:*` |
| Targeted Tier 2 `webview:wv-settings` (`ACOS_WEBVIEW_TEST=1`) | `ok=True`, 8/8 tests executed, 0 failed, 0 skipped, no deadlock |
| Targeted Tier 2 `w50_serve_art --ignored --test-threads=1` under `run-exclusive.sh` + `guarded.sh` | 2 passed, 0 failed, 0 skipped, no deadlock |
| `tools/verify/audit-silent-skips.sh` | `SILENT-SKIP SITES: 0` |
| `ACOS_LAYOUT_BASE=origin/main bash tools/verify/check-layout.sh` | `check-layout: ok` |

## Decisions and notes

- Tier 1 manifest uses 36 scenarios (18 positive, 18 pinned negative) across
  `core-ui`, `input-display`, and `services` pillars. `w21-hello-jni` was
  replaced by `hello-views` because the debug-tier fixture build had no
  `libhellojni.so`; `hello-views` passes on debug real ART and keeps the pillar
  coverage self-contained.
- Tier 0's `acos-protocol` tests run without skip-enabling env vars and with
  explicit test targets, so missing test coverage cannot hide behind skip
  summaries. The separate scenario `app:`/`extra_apks:` audit checks path
  resolution/containment for all 375 scenario YAMLs.
- `--tier 2 --list` now also supports a symlinked out-of-worktree
  `fixtures/build`: the MCP smoke allowed roots include the resolved fixtures
  root only when its real path lies outside the checkout.
- Full Tier 2 (all scenarios, all ignored Rust tests, heavy scripts) is
  implemented but was not run end-to-end for this handoff; Tier 0, Tier 1, and
  targeted Tier 2 checks (`wv-settings`, `w50_serve_art`) were run and passed.
  `--with-install` install smoke is implemented and left opt-in.
- Raw reports/logs remain under ignored `.cache/verify/`; no binaries or run
  evidence were committed.
