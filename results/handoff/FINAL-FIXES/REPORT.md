# FINAL-FIXES — v0.8.0 final-review fixes

## Summary

| Item | Result |
|---|---|
| Branch | `v080/final-fixes` from `origin/release/0.8.0` (`b865a217e`) |
| Scope | All 7 items in `FIX-final.md` implemented; explicitly marked SKIP item untouched |
| Runtime | `crates/acos-cli/src/engine/{art,serve,record}.rs`, `crates/acos-mcp/src/{server,session_backend,descriptors}.rs` |
| Protocol | `ActionRequest` (`verbose`, `diff` bool/\|`"summary"`/`"full"`), `ResetRequest` (`verbose`); generated schemas refreshed |
| Docs | `docs/AGENT_API.md`, `docs/MCP.md`, `docs/AGENT_GUIDE.md` |
| Tests | `acos-cli --bin acos`, `acos-cli --test v060_input_settle`, `acos-protocol`, `acos-mcp`, `acos-services --test modules_doc` all pass |
| Scenarios | `counter`, `text-clear`, `record-counter`, `reset-scope`, `negative/record-double-start` ran under ART |
| Layout | `tools/verify/check-layout.sh` → `check-layout: ok` |
| PR | Not opened; branch pushed for the lead to merge |

## Item summaries

1. **BLOCKER — reset `scope: task` retains app data on failure.** In `ArtSession::reset` every error return after `self.session_data.take()` now restores `self.session_data = Some(data)` before returning: the relaunch loop failure, `bind_first_frame` failure, and placeholder-content path (the clear-data failure already did). The error path requires a guest launch/bind failure and is not reachable in a guest-free unit test; proof is the restored ownership on all three returns by inspection plus the passing `reset-scope` scenario (task reset preserves data, app reset clears it).
2. **`acos_record` liveness and wall time.** `acos_record {action: "start"}` checks `session.liveness()` before `record_action` and returns `guest_exit_envelope` (`APP_CRASHED`/`GUEST_EXITED`) for a dead guest; `stop`/`status` remain allowed on a dead session. The reply reports real `wall_ms` via `started.elapsed()` and applies `lean_art_result` with `verbose`. `RecordFormat::Frames` now returns `NO_FRESH_FRAME` when stopped with zero frames, matching APNG/MP4.
3. **`acos_action` kind `type` parity.** `action()` now receives `allowed_roots` and passes it to `type_text`, so `from_file` reads under `ACOS_ALLOWED_ROOTS`. The obsolete `action.clear` rejection was removed, so `clear: true` behaves exactly as `acos_text`; the legacy session-backend hint was aligned, and docs/integration test were updated (`v060_input_settle` now exercises `acos_action` clear and from_file).
4. **Contract drift.** Added `verbose` to `ActionRequest` and `ResetRequest`, and widened `ActionRequest.diff` to `ActionDiff` (boolean or `"summary"`/`"full"`). Regenerated `crates/acos-protocol/schema/{action-request,commands,reset-request}.json` via `UPDATE_SCHEMA=1 cargo test -p acos-protocol --test schemas`. Unit test `action_and_reset_schemas_publish_verbose_and_diff_modes` verifies the published schemas and deserialization accept both arguments.
5. **Docs `settle: content` table.** `docs/AGENT_API.md` no longer lists `acos_reset` under `settle: content`; the row states reset accepts only `strict` or `fast`.
6. **`from_file` validation.** `validate_call_arguments` treats `from_file: null` as omitted (matching `serve.rs`), and `invalid_call_argument_envelope` returns a `from_file`-specific hint (not the budget/timeout hint). Unit test `from_file_validation_uses_a_from_file_hint_and_treats_null_as_omitted` covers null, empty, combined-with-text, and combined-with-clear cases.
7. **Nits.** Removed the 5 release-added inline `//` comments in `crates/acos-cli/src/engine/art.rs` (doc comments kept); added `"acos_swipe"` to the input arm of `label_timing`; documented `acos_launch {theme: "light"|"dark"}` in `docs/MCP.md` (the generated tool table was verified by `docs_tool_table_matches_descriptors`); updated `docs/AGENT_GUIDE.md` for the action type/diff/verbose behavior.

**SKIP:** masked text leak in `changes` — untouched by design as directed.

## Acceptance

| Check | Result |
|---|---|
| `cargo test -p acos-cli --bin acos` | pass: 414 passed, 0 failed |
| `cargo test -p acos-cli --test v060_input_settle` | pass: 11 passed, 0 failed, 3 ignored |
| `cargo test -p acos-mcp --lib --test docs --test guide --test documentation_args` | pass: lib 111, docs 1, documentation_args 4, guide 14 (with `ACOS_BIN` debug build) |
| `cargo test -p acos-services --test modules_doc` | pass: 2 passed |
| `cargo test -p acos-protocol` | pass: lib 135, golden 3, invariants 7, roundtrip 9, scenarios 10, schemas 2 |
| `cargo build -p acos-cli -p acos-art -p acos-webview` | pass |
| Scenario `counter.yaml` | pass |
| Scenario `text-clear.yaml` | pass |
| Scenario `record-counter.yaml` | pass |
| Scenario `reset-scope.yaml` | pass |
| Scenario `negative/record-double-start.yaml` | expected non-pass: `INVALID_ARGUMENT` (notes: negative control failed exactly as declared) |
| `tools/verify/check-layout.sh` | `check-layout: ok` |

## Notes

- No new committed scenarios were added; the required scenarios above and updated unit/integration tests cover the changed behavior.
- `fixtures/build` and `.cache/refapp` were populated locally from the main checkout/build script for scenario runs and are not tracked.
