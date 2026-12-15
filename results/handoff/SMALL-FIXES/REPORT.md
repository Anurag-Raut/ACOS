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

## v0.8.0 contract changes

- Omitting `session_id` on a session-targeted MCP tool resolves to the only live
  session; with two or more live sessions it returns `SESSION_NOT_FOUND` with
  `details.reason=ambiguous_session` and the live ids in
  `details.live_session_ids` (zero live sessions returns
  `details.reason=no_live_session`).
- Key 187 / `APP_SWITCH` (recents) returns structured `UNSUPPORTED_ANDROID_API`
  (`recents not implemented`) instead of a no-op pass.
- A path-valued screenshot (`screenshot: "<path>"`) writes the PNG and returns
  no inline image preview in the MCP reply; only `screenshot: true` inlines a
  preview.

## Fix round 1 (Neon review)

| Item | Fix | Test |
|---|---|---|
| C9 inline preview | `tool_result` passes args to `append_screenshot_content`; path strings (including quoted paths) skip image/link inlining, `screenshot: true` still inlines. | `server.rs` result-screenshot unit test covers true, plain path and quoted path. |
| C12 unknown fields | `schema_matches` enforces `additionalProperties: false`; unit test puts unknown fields on `service_ctl` and `dev_server` plus another error and asserts every path. | scenario parse unit test. |
| C14 tombstone | Omitted `session_id` with no live session returns the FB5 `idle_ttl_expired` tombstone for the default id or a single expired entry before ambiguous/no-live errors. | `fb5_hygiene.rs` regression test (default + single explicit expired). |
| C11 missing APK / native | APK `is_file()` is checked before claiming; claim happens before `confine_native_launch_with_writable`. | CLI integration test asserts `APK_IO`, no `run.json`, no artifacts dir, then valid reuse. |
| C14 dead sessions / restart | `live_owned_session_ids` excludes daemon entries with `live:false` and forwards the caller's restart policy. | `fb5_hygiene.rs` dead owned session test. |
| D8 daemon logs | Top-level `acos logs` uses `call_running_daemon_with(..., Some(session_logs_text))`. | `rel3f_front_doors.rs` fake-daemon text test. |
| C10 wrong-type app | Only missing/null/blank-string `app` is replaced by `--apk`; `app: 123` reports the type error. | scenario unit test. |
| D2 negative twin | Negative twin now asserts `onPause`+`onStop` and launcher before the wrong `onRestart` claim. | scenario regression run (fail / `ASSERTION_FAILED`). |
| Nits 9-13 | Removed stale verify comment; reworded `UNSAFE_PATH` static hint to `error.details.allowed_roots`; cached scenario schema with `OnceLock`, reused `parsed_scenario`, recursive enum-variant collection; trimmed duplicate omitted-session detail keys and updated help wording; `panel_key` uses the shared recents reply path and the test covers key + panel_key. | protocol/mcp/cli tests and `recents_key_tests`. |

## Tests run

- `cargo test -p acos-protocol --lib` (110 passed)
- `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-protocol --test scenarios` (10 passed; 2 counted skips for fixtures not present in this checkout)
- `cargo test -p acos-cli --test verify` (14 passed)
- `cargo test -p acos-cli --test rel3f_front_doors` (10 passed)
- `cargo test -p acos-cli --bin acos` (356 passed)
- `cargo test -p acos-mcp --test fb5_hygiene --test protocol --test docs --test guide --test documentation_args` (all passed; fb5 21, protocol 14, guide 14, documentation_args 4, docs 1)
- `cargo test -p acos-mcp --lib` (104 passed)
- `cargo test -p acos-verify --lib` (224 passed before merge; merged release tests not touched by this round)
- `cargo test -p acos-services --test modules_doc` (2 passed)
- `cargo test -p acos-art --lib recents_key_tests` (1 passed)
- `UPDATE_SCHEMA=1 cargo test -p acos-protocol --test schemas` (2 passed)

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

- Key 187 is covered by the shared `recents_key_reply` unit test (key + panel_key) and both launch command paths; no scenario step accepts numeric keycodes (scenario `key` uses symbolic `KeyName`).
- Full `cargo test -p acos-mcp` was attempted in the first round; only `flutter_session` failed because `.cache/flutter-1/lib-x86_64/libflutter.so` is missing in this worktree (unrelated prerequisite).
- Fix round merged `origin/release/0.8.0` (modal-dupes, typing-budget, reset-scope) before applying fixes; only conflict was the appended scenario test module, resolved by keeping both test sets.
