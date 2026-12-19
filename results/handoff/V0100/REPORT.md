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
