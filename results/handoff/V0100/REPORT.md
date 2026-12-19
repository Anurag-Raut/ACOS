# V0100 Handoff Report

## W1 · `v0100/nav-order`

### Summary

| Item | Result |
|---|---|
| Branch | `v0100/nav-order` from `origin/release/0.10.0` (`1bf2e253a`) |
| Unit tests | `81 passed; 0 failed; 0 ignored` (`cargo test -p acos-webview --lib`) |
| New unit tests | 6 ordered-delivery tests in `crates/acos-webview/src/cdp.rs` |
| Engine test | `lifecycle_identity` passed on pinned engine (`1 passed; 0 failed`) |
| Layout check | `check-layout: ok` |

### Changes

- `crates/acos-webview/src/cdp.rs`: Added ordered per-session queue items (`Event`, `Fence`, `Ordered`) and `CdpClient::send_ordered` for navigation. Fences are queued before dispatch. Ordered replies resolve only when the pump consumes them. Timeout, stale reply, and disconnect cleanup cover both direct and ordered pending senders.
- `crates/acos-webview/src/view.rs`: Pump consumes queue items in FIFO order and delivers ordered replies. Lifecycle events are enabled on both fresh and adopted targets.
- `crates/acos-webview/tests/engine_bare.rs`: Added `lifecycle_identity` engine test for a fresh target and an adopted target. It proves matching tagged load with loader/context correlation, and rejects setup replay and child loads.
- `tools/verify/test-prereq-optouts.txt`: Listed `lifecycle_identity` with the existing heavy cases.

### Tests Added

- `ordered_delivery_keeps_enqueue_order`
- `delayed_reader_keeps_old_events_before_the_fence`
- `ordered_reply_before_pump_waits_for_queue_consumption`
- `stale_ordered_reply_after_drop_is_ignored`
- `ordered_timeout_unregisters_pending_reply`
- `disconnect_wakes_ordered_waiter_immediately_without_pump`
- Engine test `lifecycle_identity`

### Verification

- `tools/guard/guarded.sh --mem 12G --time 1800 -- cargo test -p acos-webview --lib` → `81 passed; 0 failed; 0 ignored`.
- `ACOS_WEBVIEW_TEST=1 tools/art-runtime/run-exclusive.sh --task v0100-wv -- tools/guard/guarded.sh --mem 12G --time 1800 -- cargo test --release -p acos-webview --test engine_bare lifecycle_identity` → `1 passed; 0 failed`.
- `tools/verify/check-layout.sh` → `check-layout: ok`.

### Skipped / Notes

- No W1 items skipped.
- No MCP or services documentation interfaces changed, so MCP doc tests and `modules_doc` were not run.
- Replacement of the old navigation path remains W2 scope; W1 proves the ordered path and engine identity on the pinned engine.

## W6 · `v0100/nav-app`

### Summary

| Item | Current result |
|---|---|
| Branch / base | `v0100/nav-app` from `origin/release/0.10.0` (`8c13ced5a`) |
| Fixture | `webview-probe` opt-in `arm=nav` and `nav.html` asset |
| Positive scenario | `scenario:webview-nav` — **FAIL** at step 4 (`nav finish#3`) with `ASSERTION_FAILED`; waiting on W3 |
| Negative twin | `scenario:negative/webview-nav-wrong` — **FAIL(pinned)** with expected `ASSERTION_FAILED`; actual finish title is `acos nav route` |
| Existing control | `scenario:webview-probe` — **PASS** (1/1) |
| Scenario run | `total=2 passed=0 pinned_failed=1 failed=1 false_pass=0` for the new pair |
| Layout check | `tools/verify/check-layout.sh` — `check-layout: ok` |

### Changes

- `fixtures/apps/webview-probe/src/dev/acos/fixtures/webview/MainActivity.java`: added the opt-in `arm=nav` path. It logs callback order and per-kind counts (`nav start#N`, `nav finish#N`, `nav error#N`) with URL, `getTitle()` title and error fields, then emits `nav summary finishes=... errors=... started=...` and `nav done`. It loads the titled first asset (`test.html`), the second asset (`nav.html`), the explicit fragment (`nav.html#detail`) and the missing asset (`nav-missing.html`).
- `fixtures/apps/webview-probe/assets/nav.html`: local second page. Its inline script changes the route to `#/home` with `history.replaceState` and sets the document title to `acos nav route`.
- `scenarios/webview-nav.yaml`: positive scenario. Asserts `nav finish#1` (first asset title), `nav finish#2` (final route and title), `nav finish#3` (fragment finish without a spurious error), the one missing-asset error on `nav-missing.html` with code `-2`, and `nav summary finishes=3 errors=1`.
- `scenarios/negative/webview-nav-wrong.yaml`: negative twin. Asserts the complete second finish line with the old first-page title (`acos asset page`) and requires `ASSERTION_FAILED`.

### Verification

- Release build: `tools/guard/guarded.sh --mem 12G --time 1800 -- cargo build --release -p acos-cli -p acos-art -p acos-mcp -p acos-netd -p acos-webview` succeeded.
- Fixture build: `ACOS_APP_ONLY="webview-provider webview-probe" tools/guard/guarded.sh --mem 12G --time 1800 -- tools/build/build-apps.sh` succeeded after implementing the fixture.
- New pair: `run-exclusive.sh --task v0100-nav-app -- tools/verify/workability.sh --tier 2 --profile release --no-build --only 'scenario:webview-nav,scenario:negative/webview-nav-wrong'`:
  - `scenario:webview-nav`: FAIL, `ASSERTION_FAILED` at step 4 after 20057 ms. Actual status reached `nav finish#2 url=file:///android_asset/nav.html#/home title=acos nav route` and logged `nav step: load fragment file:///android_asset/nav.html#detail`, but no `nav finish#3` arrived. The base has no W3 same-document fragment completion.
  - `scenario:negative/webview-nav-wrong`: FAIL(pinned) with `ASSERTION_FAILED`, the declared negative outcome. Actual second finish line had `title=acos nav route`; the assertion expected `title=acos asset page`.
- Existing control: `--only 'scenario:webview-probe'` → PASS (1/1).

### Waiting on W3

- The positive scenario is blocked after the second page finish. W3 must land the same-document typed fragment start and `navigatedWithinDocument` completion so `nav finish#3` fires once for `file:///android_asset/nav.html#detail` with the retained title `acos nav route`.
- After that finish, the fixture issues the missing-asset load and expects one error line for the attempted URL and `nav summary finishes=3 errors=1`. That remaining path also depends on W2/W3 ownership and error-page Finish suppression and was not reached in the current base run.
- No file under `crates/acos-webview/src` was changed.
