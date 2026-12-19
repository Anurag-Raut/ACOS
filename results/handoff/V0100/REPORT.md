
## W2 · `v0100/nav-owner`

### Summary

| Item | Result |
|---|---|
| Branch | `v0100/nav-owner` from `8c13ced5a` |
| Unit tests | `103 passed; 0 failed; 0 ignored` (`cargo test -p acos-webview --lib`) |
| New unit tests | 22 navigation unit tests in `crates/acos-webview/src/view.rs` |
| Heavy engine test | `20 passed; 1 failed` (`cargo test --release -p acos-webview --test wv_fix_b`) |
| Pre-existing failure | `closing_popup_during_adoption_with_no_cache_never_returns_internal` fails on base `8c13ced5a` too: release builds omit its `#[cfg(debug_assertions)]` gate in `server.rs` |
| Layout check | `check-layout: ok` |

### Changes

- `crates/acos-webview/src/view.rs`: Replaced shared completion counters with one current cross-document `NavAttempt`, one committed `NavDocument`, one active caller and one immutable result slot. Orders start tickets and defers release for Fetch-intercepted requests until the main-document request pauses, while keeping replies, close and deadline paths prompt.
- `crates/acos-webview/src/view.rs`: Added typed start handling, exact loader attribution, provisional same-document binding, per-call data base overrides, lifecycle load reads, error-page suppression, failure correlation, context/read ownership checks, seeded frame tree state, terminal cleanup and bounded live state. `load_url`/`load_data` map quiet aborts to `NAVIGATION_FAILED`; `load_url_with_ticket` returns `Ok(LoadOutcome::Aborted)`.
- `crates/acos-webview/src/cdp.rs`: Added `OrderedReply::take_outcome`, `CdpClient::reserve_id` and `CdpClient::send_ordered_with_id` so callers reserve IDs before registering waiters.

### Tests Added

- `navigation_success_orders_publish_one_tuple`
- `redirects_use_the_reply_loader_and_final_url`
- `blank_reload_link_and_history_navigation_types_work`
- `identical_data_payloads_keep_their_own_base_override`
- `overlap_only_second_caller_receives_second_navigation`
- `no_waiter_replacement_ignores_old_generation_events`
- `malformed_request_and_bound_stall_are_real_errors`
- `no_loader_reply_aborts_quietly_on_unrelated_evidence_and_deadline`
- `error_page_commit_and_load_suppress_finish_and_fail_once`
- `unprompted_error_page_emits_one_failure_and_never_finishes`
- `destroyed_context_or_failed_read_cannot_succeed`
- `renderer_failed_read_emits_one_unprompted_failure`
- `loading_failed_correlates_main_frame_loader_and_ignores_aborted`
- `typed_same_document_fragment_waits_for_start_reply_and_event`
- `same_document_requires_exact_url_and_ignores_history_typed_start`
- `loader_reply_wins_over_provisional_fragment_evidence`
- `replacement_aborts_provisional_fragment_and_invalidates_candidate`
- `after_load_same_document_update_uses_cached_title_and_no_new_start`
- `boot_route_changes_finish_with_live_route_and_title_once`
- `old_cleanup_after_new_registration_is_ignored`
- `bounded_navigation_state_drops_old_allocations_after_many_data_loads`
- `initial_no_reply_deadline_is_timeout_and_ticket_releases_on_reply`

### Verification

- `source tools/dev/agent-env.sh && export CARGO_TARGET_DIR="$PWD/.cache/target" && tools/guard/guarded.sh --mem 12G --time 1800 -- cargo test -p acos-webview --lib` → `103 passed; 0 failed; 0 ignored`.
- `source tools/dev/agent-env.sh && export CARGO_TARGET_DIR="$PWD/.cache/target" && ACOS_WEBVIEW_TEST=1 tools/art-runtime/run-exclusive.sh --task v0100-wv -- tools/guard/guarded.sh --mem 12G --time 1800 -- cargo test --release -p acos-webview --test wv_fix_b` → `20 passed; 1 failed; 0 ignored`. The failing test is `closing_popup_during_adoption_with_no_cache_never_returns_internal`.
- Base reproduction: a clean detached worktree at `8c13ced5a` ran the same release test command for `closing_popup_during_adoption_with_no_cache_never_returns_internal` and produced the same `popup close during adoption must return NO_VIEW` panic. The test relies on `ACOS_WEBVIEW_TEST_RELEASE_GATE`, which `crates/acos-webview/src/server.rs` compiles only under `cfg(debug_assertions)`.
- Targeted heavy controls pass in release: `explicit_load_after_create_wins_over_initial_url` and `explicit_load_starts_promptly_behind_stalled_initial_page`.
- `tools/verify/check-layout.sh` → `check-layout: ok`.

### Skipped / Notes

- No W2 test row is skipped.
- I did not change `crates/acos-webview/src/server.rs` or `crates/acos-webview/tests/wv_fix_b.rs`; W2 allows only `view.rs` and `cdp.rs`.
- I did not run MCP and services doc tests because no MCP schema, module docs or service docs changed.
- I did not run `cargo fmt`.
