# SMALL-FIXES (v0.8.0)

Branch: `v080/small-fixes` (based on `origin/release/0.8.0`)

## Summary

| Item | Change | Verification |
|---|---|---|
| C10 | `acos_verify`/CLI `--apk` injects the override before scenario validation, so `app:` is optional when `--apk` is given; missing `app` without `--apk` still fails at `$.app`. | Scenario parse unit test; CLI reference-run test with and without `--apk`. |
| C11 | Moved artifacts-directory claim after scenario/argument/engine validation and pre-launch resolution; pre-launch `INVALID_SCENARIO`/`INVALID_ARGUMENT` no longer writes `run.json`. | CLI integration test: invalid scenario leaves `run.json` absent, then a valid run reuses the same directory. |
| C12 | Parse YAML into a loose value, validate against the generated scenario schema collecting all missing/invalid/unknown field errors with paths, then run semantic validation; CLI pre-parse helpers preserve the full error list. First-error message keeps the `YAML/format parse failed: ... missing field ...` wording. | Unit tests for multi-field parse errors and wrong types; CLI integration test asserts `details.errors` contains all paths in one pass. |
| C13 | `UNSAFE_PATH` hint is built from the actual allowed roots and details include `allowed_roots`; static hint no longer claims workspace/artifacts only. | Safety unit test; MCP protocol test asserts hint names the repo root. |
| C14 | Omitted `session_id` on a session-targeted MCP tool resolves to the only live owned session; 0 or 2+ live sessions return `SESSION_NOT_FOUND` with live ids in details and message. `acos_launch` and `acos_status` keep their own semantics. | Fake-daemon MCP integration test covers 0, 1 and 2 live sessions. |
| C9 | Screenshot path strings strip one level of matching literal quotes and reject unbalanced quotes; descriptors/schema/guide state that a path writes the file with no inline preview and allowed roots/temp are accepted. Confirmed existing `confine_screenshot_dest` allowed-root and temp behavior with its unit test. | Unit test for quote stripping and rejection; existing allowed-root/temp tests pass. |
| D8 | Logs replies include `matched`; `acos session logs` (and top-level logs text path) render `N records matched (total M)`, so no match prints `0 records matched (total ...)`. | Session text-renderer unit test. |
| D2 | Added `onRestart` logging to the counter fixture; new `scenarios/launcher-lifecycle.yaml` proves HOME -> `onPause`+`onStop` and return via launcher -> `onRestart`+`onResume` (+ state kept), with negative twin `scenarios/negative/launcher-lifecycle-wrong.yaml`. `HOME_UNAVAILABLE` hint names `system.launcher:real`. Key 187/APP_SWITCH returns structured `UNSUPPORTED_ANDROID_API` `recents not implemented` instead of a pass. Docs updated in `AGENT_GUIDE.md`. | Scenario and negative twin pass/fail as expected; unit tests for HOME hint and recents reply. |

## Tests run

- `cargo test -p acos-protocol --lib` (108 passed)
- `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-protocol --test scenarios` (10 passed; 2 counted skips for fixtures not present in this checkout)
- `cargo test -p acos-cli --test verify` (13 passed)
- `cargo test -p acos-cli --bin acos` (348 passed)
- `cargo test -p acos-mcp --test fb5_hygiene --test docs --test guide --test documentation_args --test protocol` (all passed)
- `cargo test -p acos-mcp --lib` (103 passed)
- `cargo test -p acos-verify --lib` (224 passed)
- `cargo test -p acos-services --test modules_doc` (2 passed)
- `cargo test -p acos-art --lib recents_key_tests` (1 passed)
- `UPDATE_SCHEMA=1 cargo test -p acos-protocol --test schemas` (2 passed, refreshed `observe-request.json` and `commands.json`)

## Regression scenarios (`acos verify --engine art`)

| Scenario | Result |
|---|---|
| `launcher-lifecycle.yaml` | pass |
| `negative/launcher-lifecycle-wrong.yaml` | fail / `ASSERTION_FAILED` (expected) |
| `launcher-home.yaml` | pass |
| `negative/launcher-home-wrong.yaml` | fail / `ASSERTION_FAILED` (expected) |
| `counter.yaml` | pass |
| `form-validation.yaml` | pass |
| `hello-views.yaml` | pass |
| `multi-activity.yaml` | pass |
| `todo-list.yaml` | pass |

## Not done / notes

- Key 187 is covered by a unit test and the launch command path; no scenario step accepts numeric keycodes (scenario `key` uses symbolic `KeyName`).
- Full `cargo test -p acos-mcp` was attempted; only `flutter_session` failed because `.cache/flutter-1/lib-x86_64/libflutter.so` is missing in this worktree (unrelated prerequisite).
