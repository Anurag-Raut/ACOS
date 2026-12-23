# Strict scenario and argument validation report

## Summary

| Item | Result |
| --- | --- |
| Branch / base | `v0110/integration` from `4e42cf33c` |
| Commits | `dadc2078a`, `25f1dc9be`, `feef043bd`, `af3b2784d`, `244444820` |
| Unknown keys | Rejected in every scenario input type, protocol input type, nested MCP argument type and annotation node |
| `wait_for` text | Rejected beside `selector` with the correct `selector: {id: ..., text: {...}}` form |
| Checked-in scenarios | 32 positive and negative scenarios corrected; all live statuses match expectation |
| False passes | Fixed unknown assertion mode, empty assertion lists, null text matcher and empty expectations |
| Verdict audit | 543 existing `verdict.json` files; 360 pass files, 3014 passed assertions, 0 skipped-check passes |
| Tests | Required protocol, schema, MCP docs and guide tests pass; new Python guard test passes 14 cases |
| Push | Not pushed, as requested |

## Commits

- `dadc2078a` `fix: reject unknown keys in scenario and protocol inputs`
- `25f1dc9be` `fix: reject unknown keys in nested MCP and annotation arguments`
- `feef043bd` `fix: fail skipped assertions instead of passing`
- `af3b2784d` `fix: fail skipped assertions in benchmark drivers`
- `244444820` `fix: correct emu-config-probe configuration-change counts`

## Unknown key validation

- `crates/acos-protocol/src/scenario.rs:3561` validates scenario YAML with the generated JSON schema before typed decoding.
- `#[serde(deny_unknown_fields)]` covers scenario and protocol input types, including `Assertion`, `Action`, `DisplaySpec` and `CommandRequest`.
- Schema recursion now follows `additionalProperties` maps. The schemas in `crates/acos-protocol/schema/` are regenerated and closed.
- `crates/acos-protocol/src/scenario.rs:3750` reports `text` beside `selector` with the key, step path and the form `selector: {id: ..., text: {...}}`.
- `crates/acos-mcp/src/args.rs:81` recursively checks closed MCP schemas. It resolves `$ref`, selects a matching `anyOf`/`oneOf` branch, walks properties, items and map values, and names the unknown key plus valid keys.
- `crates/acos-cli/src/engine/annotations.rs:514` rejects unknown keys in annotation node metadata.
- The optional top-level `trust` key is accepted as `trusted|untrusted` because the CLI documents it.

## Corrected scenarios

- Removed ignored `wait_for.text` and moved each matcher into `selector.text` in positive and negative scenarios.
- Removed ignored `allow_anr` and `timeout_ms` keys from `assert_no_crash`; normalized bare `assert_no_crash` entries to `{}`.
- `scenarios/emu-config-probe.yaml` had configuration-change counts one too high. The fixture starts `configChanges = 0` in `fixtures/apps/emu-config-probe/src/dev/acos/fixtures/emuconfigprobe/MainActivity.java:36`, and live logcat confirms `cb=0 bc=0` at create. The old ignored `text` hid this error. The counts now match the deterministic live output.

## False-pass audit

| Location | Old behavior | Fix |
| --- | --- | --- |
| `crates/acos-cli/src/engine/serve.rs:4967` | Unknown `mode` fell through to exact match; missing or non-string `expect` could pass; unknown `settle` values were handled loosely | `validate_assert_settle` and `parse_assert_mode_and_expect` reject bad values with `INVALID_ARGUMENT` |
| `crates/acos-verify/src/assertions.rs:567` | `eval_state` with no flags passed | Returns `ASSERTION_FAILED` |
| `crates/acos-verify/src/assertions.rs:677` | `eval_log` with empty `patterns` passed | Returns `ASSERTION_FAILED` |
| `crates/acos-protocol/src/scenario.rs:2840` | `assert_state` omitted `selected` from its flag list; empty `record.expect` and `service_ctl.expect` were accepted | Validation requires at least one flag and a non-empty object expectation |
| `tools/art-runtime/agent_loop.py:386` | Unknown `assert_mode` fell through to contains; missing node used empty text | Unknown mode, missing node and empty expected text fail; regex is supported |
| `tools/phone/replay_scenario.py:158` | Null text became `""` and could match; empty `assert_log.patterns` passed | Null text never matches; empty patterns fail with `LOG_PATTERNS_EMPTY` |

The existing verdict audit scanned 543 `verdict.json` files under `/home/user/acos-evidence` and repo `results/`. It checked empty log pattern lists, state assertions with no flags, bad or empty text matchers and empty window order lists. It found no skipped-check pass.

## Tests run

| Command | Result |
| --- | --- |
| `ACOS_ALLOW_ART_SKIP=1 cargo test -j 4 -p acos-protocol --test scenarios --test schemas` | 14 scenario tests passed, 2 schema tests passed; 16 artifact tests skipped |
| `cargo test -p acos-protocol --lib scenario::tests` | 28 passed |
| `cargo test -j 4 -p acos-mcp --test docs --test guide --test documentation_args` | docs 1 passed, guide 14 passed, documentation_args 4 passed |
| `cargo test -p acos-mcp --lib args` | 7 passed |
| `cargo test -p acos-verify --lib` | 233 passed |
| `cargo test -p acos-cli --bin acos daemon_assert_rejects_invalid_settle_mode_and_missing_expect` | 1 passed |
| `cargo test -p acos-cli --bin acos annotations::tests` | 7 passed |
| `python3 tools/tests/test-assert-false-passes.py` | 14 passed |
| `tools/verify/check-layout.sh` | Passed before final commit |
| `git diff --check` | Clean |

## Live runs

Built the release binaries with `release_build`, then ran every scenario touched by the correction commits against live ART. Each scenario used:

`art_run timeout 280 "$CARGO_TARGET_DIR/release/acos" verify <scenario> --json --artifacts "$E/live-run/results/<name>" --overwrite --engine art`

Result: 24 positive scenarios passed and 8 negative twin scenarios failed as expected. Evidence is under `/home/user/acos-evidence/v0110/LIVE-1/live-run`.

The live cases cover activity theme override, binder pid, emu config probe, emu time, GMS FCM push and token, initial display bounds, mproc8 bind only, multiwindow freeform/split/two-activity, requested orientation, orientation restore and secondary, rot1 rotate, same package bind, started services, and theme backstack/config/dark-light/multiwindow/service_ctl.

## Not run or limited

- The full scenario test without fixture skips was not run. The scenarios test ran with `ACOS_ALLOW_ART_SKIP=1`; 16 artifact tests skipped.
- `tools/tests/test-agent-loop.sh` did not reach the driver in this Host state. The driver's host gate refused the run with `MemAvailable 28.1 GiB < 30.0 GiB`. The focused Python guard test covers the changed `evaluate_assert` path.

## Risks and cost when unused

- Closed schemas now reject scenarios or calls that carried stray keys. This is the requested contract change.
- Validation runs only while parsing scenarios or checking MCP arguments. It adds no threads, processes, guest work or startup cost when these paths are unused.
