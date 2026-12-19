# ACOS v0.10.0 slice W5 — WebView navigation wire tests

## Summary

| Item | Result |
|---|---|
| Branch | `v0100/nav-wire` from `origin/release/0.10.0` (`1bf2e253a`) |
| Scope | Heavy wire tests only. No runtime or provider changes. |
| Files changed | `crates/acos-webview/tests/wv_fix_b.rs`, `crates/acos-webview/tests/wv_provider.rs` (history only), `tools/verify/test-prereq-optouts.txt` |
| Tests added | 12 heavy engine tests: 11 in `wv_fix_b`, 1 in `wv_provider` |
| Base result | 1 pass, 11 fail as expected against the unfixed base |
| Check | `tools/verify/check-layout.sh` pass; `git diff --check` pass; both test targets compile |

The failing commit stays outside `release/0.10.0` until W1–W4 land, as the wave
table requires. The tests assert the v0.10.0 navigation contract: per-caller
ownership, quiet `NAVIGATION_ABORTED`, same-document handling, data base
overrides and error-page suppression.

## Tests added

| Test | Target | Base | Base failure cause |
|---|---|---|---|
| `initial_replacement_wire_result_and_events` | `wv_fix_b` | FAIL | Replacement `B` works, but the next explicit load `C` returns `B`'s URL and title. Old navigation state leaks into later callers. |
| `deferred_popup_replacement_wire_result_and_events` | `wv_fix_b` | FAIL | Adopted popup load `B` works, then the next explicit load `C` returns `B`'s URL and title. |
| `stalled_interception_replacement_is_quiet` | `wv_fix_b` | FAIL | Superseded intercepted load returns `NAVIGATION_FAILED` with `ERR_ABORTED`, not `NAVIGATION_ABORTED`. |
| `equal_url_overlap_isolates_callers` | `wv_fix_b` | FAIL | First same-URL caller does not wake while the old request is held; no quiet abort for the losing caller. |
| `late_superseded_load_failure_is_ignored` | `wv_fix_b` | FAIL | Superseded committed load returns the replacement's URL and title instead of `NAVIGATION_ABORTED`. |
| `malformed_current_load_reports_failure_and_keeps_document` | `wv_fix_b` | FAIL | Malformed URL returns `INTERNAL` from the CDP error instead of structured `NAVIGATION_FAILED`. |
| `fragment_navigation_wire_result_and_finish` | `wv_fix_b` | FAIL | Explicit fragment load returns the old base URL and title; no new fragment URL or Finish. |
| `spa_boot_navigation_keeps_live_route_and_title` | `wv_fix_b` | FAIL | Second load returns the previous page's URL and title instead of the live SPA route and new title. |
| `data_base_override_drives_wire_urls` | `wv_fix_b` | FAIL | `view.loadData` result returns the `data:` URL, not the request's `baseUrl` override. |
| `blocked_port_load_emits_no_finish_and_recovers` | `wv_fix_b` | FAIL | Blocked-port error emits `navigation.committed` with `chrome-error://chromewebdata/`; the commit must be suppressed. |
| `child_frame_failure_does_not_fail_main_navigation` | `wv_fix_b` | PASS | Positive control: main load completes and no main-frame failure is emitted. |
| `renderer_history_same_and_cross_document_wire_events` | `wv_provider` | FAIL | After-load `pushState` emits no same-document `navigation.finished` event. |

The history test also covers `replaceState`, hash change, same-document
`history.back`, cross-document back and forward with committed and finished
event assertions. The wire tests also cover stalled interception, equal-URL
overlap, late replacement cleanup, malformed current loads, fragment, inline
SPA boot, data with base and blocked-port recovery. The losing caller assertions
check that the winner's title never appears in the loser result or events.

## Commands run

| Command | Result |
|---|---|
| `tools/guard/guarded.sh --mem 12G --time 1800 -- cargo build --release -p acos-cli -p acos-art -p acos-mcp -p acos-netd -p acos-webview` | Pass |
| `cargo test --release -p acos-webview --test wv_fix_b --test wv_provider --no-run` | Pass |
| `ACOS_WEBVIEW_TEST=1 tools/art-runtime/run-exclusive.sh --task v0100-nav-wire -- tools/guard/guarded.sh --mem 12G --time 1800 -- cargo test --release -p acos-webview --test <target> -- --exact --nocapture <name>` (12 new tests) | 1 pass, 11 fail on base |
| `tools/verify/check-layout.sh` | Pass |

The tests use deterministic HTTP server gates instead of sleeps for request
stalls and release barriers. They use the existing `Gate`, `WireGuest` and
provider HTTP harnesses. No production source, wire schema or provider Java
file changed.
