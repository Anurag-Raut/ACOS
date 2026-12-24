# W-SENDERS: on-demand PendingIntents and fixed small pools (v0.11.0)

Branch: `v0110/senders` (base `v0110/integration` at `f3d6ad791`, code head `527275371`; this report is committed after it).

## Summary

| Item | Result | Evidence |
|---|---|---|
| 16-sender fixed pool | Removed. Sender nodes are created on demand and freed when a cancelled/one-shot record is released. | 200 mixed live senders in one app process; `pending_intent_senders` test. |
| Refused local launch | Named fatal failure: `START_CANCELED` (-96), no fake `0`/`2`/`3`. | `LaunchMain.java` refusal branches; release build passed. |
| `Activity.createPendingResult` | Served: result reaches the live activity's `onActivityResult` with request code, result code and data. Invalid/finished/missing tokens return null; cancelled sender throws `CanceledException`. | `pending_intent_create_result` tests (4) and live `pending-intent-result`. |
| `OnFinished` on broadcast | Broadcast senders with a finished receiver run ordered delivery by filter priority; `OnFinished` runs after the last receiver with the final result code, data and extras. Abort and `FLAG_RECEIVER_NO_ABORT` work. | AMS unit tests and live `pending-intent-ordered`. |
| Fixed small pool audit | Sensors and display-event connection pools are on demand. Small service caps were removed or raised; AOSP/scripted/authored limits are kept and listed below. | Tests below and live sensors/display scenarios unaffected. |
| Live scenarios | 6 new scenarios (3 positive + 3 negative twins); 2 existing pending-intent scenarios re-run. All match expectation. | Table below. |
| Tests | 562 `acos-services` lib tests, 33 targeted integration tests, 19 doc tests, 2 modules-doc tests: all pass. | Commands below. |

## Files changed

- `crates/acos-services/src/pending_intent.rs`: on-demand `SenderTable`, `SendEvidence`, `IntentSenderService`.
- `crates/acos-services/src/ams.rs`, `crates/acos-services/src/atms.rs`: sender send paths, `createPendingResult`, ordered broadcasts, `finishReceiver`, result delivery, pool edits, docs.
- `crates/acos-services/src/host.rs`, `crates/acos-services/src/registry.rs`: `NodeRegistrar::register_with`, guest release of sender nodes, manifest receiver result slots.
- `crates/acos-services/src/sensors.rs`, `crates/acos-services/src/compositor_client.rs`, `crates/acos-services/src/display_events.rs`: on-demand connection nodes.
- `crates/acos-services/src/intents.rs`, `crates/acos-services/src/modules/jobs.rs`, `crates/acos-services/src/picker_provider.rs`, `crates/acos-services/src/service_start.rs`: pool edits.
- `crates/acos-art/guest/java/dev/acos/art/LaunchMain.java`: `START_CANCELED` named failure on refused local launches.
- `crates/acos-services/src/ams_tests.rs`, `crates/acos-services/tests/pending_intent_senders.rs`, `pending_intent_create_result.rs`, `sensors_module.rs`, `display_events.rs`: new and updated tests.
- `fixtures/apps/task-start-probe/src/dev/acos/fixtures/taskstart/ProbeActivity.java`, `res/layout/probe.xml`: fixture buttons for 200 senders, pending result, cancelled result and ordered broadcast.
- `scenarios/pending-intent-senders.yaml`, `pending-intent-result.yaml`, `pending-intent-ordered.yaml`; `scenarios/negative/pending-intent-sender-limit-wrong.yaml`, `pending-intent-result-cancelled-wrong.yaml`, `pending-intent-ordered-wrong.yaml`.
- `docs/AGENT_GUIDE.md`, module docs in `pending_intent.rs` and `ams.rs`.

Existing tests whose assertion changed because the contract changed: `an_ordered_broadcast_is_a_structured_unsupported` became `an_ordered_broadcast_delivers_first_then_finishes_after_receiver`; `send_intent_sender_refuses_by_name_what_it_does_not_serve` became `send_intent_sender_serves_create_pending_result_and_refuses_unknown_sender`; the broadcast permission arm of `send_intent_sender_delivers_broadcasts_and_services` now expects the ordered OnFinished receiver instead of a refusal. No assertion was weakened.

## What works (live ART runs)

Commands run from the worktree with the local live environment (`source .cache/live-env.sh`):

```bash
art_run timeout 180 "$CARGO_TARGET_DIR/release/acos" verify <scenario> \
  --json --artifacts "$E/runs/<name>" --overwrite --engine art
```

| Scenario | Expectation | Observed | Key evidence |
|---|---|---|---|
| `pending-intent-senders.yaml` | pass | pass (669 ms) | Status `many=200` with 50 activity, 50 broadcast, 50 service and 50 notification content/action senders. |
| `pending-intent-result.yaml` | pass | pass (673 ms) | Logs `Main1 result sent` and `Main1 onActivityResult 100 -1 result=ok`. |
| `pending-intent-ordered.yaml` | pass | pass (657 ms) | Ordered logs: `ordered-high code=5`, `ordered-low code=42 data=from-high stage=high`, `ordered-finished code=43 data=from-low stage=done`; `ordered-sent`. |
| `pending-intent-send.yaml` (existing) | pass | pass (2827 ms) | Activity, service, one-shot, broadcast and cancelled senders still pass. |
| `negative/pending-intent-sender-limit-wrong.yaml` | fail | fail (666 ms) | Assertion expected `many=16`, observed `many=200`. |
| `negative/pending-intent-result-cancelled-wrong.yaml` | fail | fail (3722 ms) | Logs only `Main1 result canceled`; no `onActivityResult 101`. |
| `negative/pending-intent-ordered-wrong.yaml` | fail | fail (5711 ms) | Assertion expected low-priority receiver first; high ran first. |
| `negative/pending-intent-cancelled-wrong.yaml` (existing) | fail | fail (667 ms) | Cancelled sender starts nothing. |

Raw evidence is local under `~/acos-evidence/v0110/W-SENDERS/runs/`.

## Tests run

Environment: `source tools/dev/agent-env.sh; export CARGO_TARGET_DIR=$PWD/.cache/target; unset TMPDIR`, under `flock /tmp/acos-senders.lock tools/guard/guarded.sh --mem 8G --time 1500 -- ...`.

| Command | Result |
|---|---|
| `cargo test -j 4 -p acos-services --lib` | 562 passed, 0 failed (includes 72 `ams::tests`, `pending_intent::tests`, pool tests) |
| `cargo test -j 4 -p acos-services --test pending_intent_create_result --test pending_intent_senders --test sensors_module --test display_events` | 4 + 1 + 16 + 12 = 33 passed, 0 failed |
| `cargo test -j 4 -p acos-services --test modules_doc` | 2 passed, 0 failed |
| `cargo test -j 4 -p acos-mcp --test docs --test guide --test documentation_args` | 19 passed, 0 failed |
| `tools/verify/check-layout.sh` | pass (`check-private: ok`, `check-layout: ok`) |
| `git diff --check` | pass |

Also built `acos-cli`, `acos-art`, `acos-mcp`, `acos-netd` and `acos-webview` in release (`release_build`); build rc=0.

## Fixed small pool audit

| Pool / limit | App sees when reached | Action |
|---|---|---|
| PendingIntent sender nodes, 16 | `ResourceLimit` on the 17th sender | Removed; nodes created on demand via `NodeRegistrar::register_with`; cancelled/one-shot record removed on guest release, node dropped when `held_refs == 0`. |
| `MAX_SPAWN_REQUESTS = 64` | Extra process spawn requests silently dropped | Removed; dedup by `(component, reason)` remains. |
| `MAX_PENDING_STARTS = 256` (`service_start.rs`) | Start refused (`start_refused` event) | Removed. |
| `MAX_PENDING_COMPLETIONS = 256` (`modules/jobs.rs`) | Oldest alarm listener completion detached | Removed; completed/detached completions still pruned. |
| `MAX_CAPTURES = 32` (`intents.rs`) | Oldest intent capture dropped | Raised to 256. |
| `MAX_PICKER_ENTRIES = 64` (`picker_provider.rs`) | Oldest picker entry evicted, staged file released | Raised to 1024. |
| Sensor event connections, 8 (`sensors.rs`) | `ResourceLimit` on the 9th connection | On-demand connection nodes; no fixed cap. |
| Display event connections, 4 (`display_events.rs`) | Slot reused/reset `BitTube`/stolen previous receiver | On-demand connection nodes; no fixed cap. |
| `MAX_ALARMS_PER_UID = 500` | AOSP `IllegalStateException` message | Kept (AOSP `DEFAULT_MAX_ALARMS_PER_UID`). |
| `MAX_JOBS_PER_APP = 150` | AOSP "Apps may not schedule more than 150 distinct jobs" | Kept (AOSP). |
| `MAX_SHORTCUTS_PER_ACTIVITY = 5` | AOSP shortcut limit value | Kept (AOSP). |
| `MAX_POINTERS = 16`, `MAX_AXES = 30` | Input event validation refusal | Kept (AOSP `InputMessage`/`PointerCoords`). |
| `MAX_STATE_DATA_SIZE = 128` | `EX_ILLEGAL_ARGUMENT` "Data size is too large" | Kept (AOSP `setProcessStateSummary`; existing test). |
| `MAX_BINDER_OWNERS = 8192` | Binder record refused with diagnostic | Kept; safety bound for host owner table. |
| `MAX_PENDING_ACKS = 64` (`modules/gms.rs`) | Scripted GMS push "pending ack limit (64) reached" | Kept; control plane holds acks until consumed; existing test asserts rejection. |
| `MAX_PROVIDER_LOOKUPS = 10_000`, `MAX_GMS_KEYS = 64`, `MAX_PROMPTS = 32`, `MAX_SAVED_INTENTS = 16` | Oldest history/script entry evicted | Kept; bounded diagnostic/script books, not functional capacity. |
| Event/log rings: `service_start` 64, media 128/256, misc 256, jobs 256, widget lifecycle 100, camera calls 128/frame memfds 8, vibrator patterns 64, a11y screenshots 32, location delivered 256, surface stats 32, media codec 64/released tracks 32, shared storage observers/pending changes 1024, misc interactions 128 | Oldest record dropped | Kept; state inspection/history rings, no API refusal. |
| Viewer parse/safety bounds: `MAX_LISTENERS = 64`, `MAX_COMPOSERS = 256`, `MAX_DISPLAYS = 16`, `MAX_UNCACHE_BUFFERS = 1024`, `MAX_COMPOSITE_LAYERS = 16`, `MAX_CALLBACK_IDS = 4096`, `MAX_BUFFER_*`, `LAYER_HANDLE_POOL = 128` (recycled) | Malformed/oversized request refused or pool handle recycled | Kept; parser and memory safety bounds. |
| Keystore limits: `MAX_OPERATIONS = 4096`, `MAX_RETIRED = 4096`, `MAX_ALIAS_LIST = 1024`, `MAX_LIST_ITEMS = 16`, `MAX_KEY_BYTES = 64 KiB`, `MAX_CERT_BYTES = 16 KiB`, `MAX_CHAIN_CERTS = 8`, `MAX_OP_DATA = 16 MiB` | Structured refusal or larger AOSP-equivalent limit | Kept; storage/crypto safety bounds; alias list raised earlier in the tree to 1024. |
| `MAX_REPLACED_RESULTS = 256`, `FRAME_TIMELINES_CAPACITY = 7`, `CACHE_CAP = 64` (`apk_facts`) | Oldest diagnostic/cache entry evicted | Kept; recomputed on miss, no API failure. |

## Not run

- Full workability matrix and full scenario matrix:
  `tools/verify/workability.sh --tier 2 --profile release --no-build`
- Live uninstall test for freeing sender records/nodes; unit test covers `guest_released` and cancel/one-shot records.
- Live ordered broadcast with a manifest `<receiver>`; unit tests cover manifest result slots and `finishReceiver(0, ...)`.
- Real-emulator comparison run; AOSP source and image behavior were used as reference.
- `cargo test --release` for the whole workspace; only the commands above were run.

## Remaining, risks and cost

- Remaining: run the full scenario matrix/workability gate before integration; live-check manifest ordered receivers and app uninstall on a device-like run.
- Risk: removing `MAX_SPAWN_REQUESTS`, `MAX_PENDING_STARTS` and `MAX_PENDING_COMPLETIONS` removes small DoS guards; dedup/pruning remain, but a malicious app could queue many distinct requests before the process attaches or alarm listeners complete.
- Risk: sender node freeing depends on the guest releasing its binder reference (`guest_released`); a cancelled sender held by a live app keeps its record/node until release, which matches the allowed "if the present code can see that; else keep it".
- Risk: `finishReceiver` matches the active ordered broadcast by receiver binder, manifest zero-receiver rule, or current owner uid; two simultaneous manifest ordered broadcasts for one uid could be ambiguous.
- Cost when unused: zero preallocated sender nodes at session install (previously 16); sender table/node allocated only on `getIntentSender`, freed on cancelled release; ordered broadcast record allocated only for ordered sends; sensor/display connection nodes allocated only when an app creates a connection. No new threads, processes or guest class loads. Generated docs unchanged (`modules_doc` and `docs` tests pass).
