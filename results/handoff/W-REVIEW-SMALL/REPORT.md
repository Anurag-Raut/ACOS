# W-REVIEW-SMALL — release review fixes and checked notes

## Summary

| Item | Change | Commit | Checks |
|---|---|---|---|
| A | Serialize ordered broadcasts per process on `IApplicationThread` or owner uid; wait at finish and clean up on timeout, unregister, abort and process death | `f24859ae4`, `732a4db56` | 7 new AMS unit tests (83 AMS, 573 lib); live positive pass, negative twin expected fail; 18 name-matched live scenarios |
| B | `IAppTask` CLEAR_TOP start finishes cleared activities top-first and cancels their results | `0bb5ba1bb` | 1 unit test; live positive pass, negative twin expected fail |
| C | Reject uniform screens and unsettled last observations; re-observe a placeholder/suspect launch frame once with a strict 3000 ms bound and judge the second observation | `fe9482577` | 166 Python tests; live 9-app run 7 works, 2 genuine degraded |
| D | Install cleanup removes stage, strip dir and restores backup for strip and interrupted swap | `cce8726e4` | `test-install-strip.sh` 93 checks |
| E | Stop an idle legacy v0.10.0 relay supervisor only after two empty status replies, never own state dir | `1b4218735` | 3 legacy_root tests |
| F | Boot image repair reports unrepaired call-shaped mismatches and warns instead of silently accepting | `bd07af4a7` | 5 oat_repair tests |
| G | Checked release-note facts added to task notes draft (outside git) | n/a | Source verified for each claim |

- Branch: `v0110/review-small`
- Base before merge: `c7c5e1c9c`
- Head before this report commit: `732a4db56` (on merge `c0aa8e233` of `v0110/integration` `9b6e56c1f`)
- Layout and whitespace checks: clean.

## Details

### A — ordered broadcast serialization per process
`finishReceiver` argument 0 is the app's `IApplicationThread` binder (`ActivityThread.mAppThread.asBinder()`), not the registered `IIntentReceiver` binder (`PendingResult.mToken`). `f24859ae4` records the caller binder from `registerReceiver` / `registerReceiverWithFeature`, stores it as the dynamic receiver's application thread, and matches a dynamic finish by that binder or the exact receiver binder. A manifest finish still matches only uid 0 or its owner uid.

`732a4db56` makes ordered delivery serial per process:

- A receiver target resolves to a process identity: dynamic receivers use the recorded application-thread binder plus owner uid; manifest receivers use owner uid with no application thread. Two known application threads compare by thread; otherwise a nonzero uid is the process key.
- An active ordered record holds the current receiver, application thread, uid and delivery deadline. A new ordered broadcast whose first target process has an active ordered receiver waits in `pending_ordered_broadcasts` in arrival order. Finishing, aborting, unregistering or timing out the active receiver advances the record and starts waiting records whose target process is free. Independent processes still run in parallel.
- Two dynamic receivers registered by one process share the same application thread, so both serialize against each other and against manifest receivers of the same owner uid.
- Contract change: dynamic receivers with the same uid and no recorded application thread are treated as one process by uid. Distinct processes sharing a uid stay parallel when both recorded application threads are known. The old same-uid test now records two distinct application threads; its assertions are unchanged.
- Unordered broadcasts keep ACOS present behavior: they are delivered immediately, in parallel with an active ordered receiver. AOSP differs: `BroadcastProcessQueue` runs one active delivery per process at a time; registered unordered receivers are marked `assumeDelivered` at scheduling, but a newly queued unordered delivery still waits for an active ordered receiver to finish. Item A does not change unordered delivery.
- Timeout uses `ORDERED_BROADCAST_TIMEOUT` = 10 s, matching AOSP `BroadcastConstants` default. `ServiceHost::next_timed_deadline` includes the earliest ordered deadline, and `take_receiver_deliveries` expires due records. Expiry drops the timed-out receiver's undrained delivery, keeps the current result fields like AOSP `DELIVERY_TIMEOUT`, advances, frees the process and starts waiting records. No ordered deadline means no new wakeup.
- `unregisterReceiver` on an active receiver advances its record with preserved result fields; a queued-only receiver is removed from waiting targets, and a record left empty completes its `resultTo` with preserved fields. The ATMS `unregisterReceiver` branch drains resulting deliveries immediately.
- Abort completes `resultTo` with the aborted result and releases the process for waiting records.
- Process death captures the dead `(app_thread, uid)` before removing the `ProcessRecord`. AMS removes dead receivers from `receiver_callers`, strips dead dynamic or manifest targets from active and waiting records, fails active dead receivers with preserved result fields, drops undrained deliveries, and advances or completes affected records. ATMS removes matching `receiver_registrations` and releases their binder references.

Live: `ordered-broadcast-same-process` launches the fixture, taps `pi_ordered_twice`, and sends two ordered broadcasts in one process while the first receiver holds `goAsync()` for 800 ms. The tap and first receive were 4 ms apart; `slow-finish one` arrived 802 ms after the first receive. The verified log order was `slow-receive one code=1`, `slow-finish one`, `slow-result one code=111 data=slow`, `slow-receive two code=2`, `slow-result two code=222 data=fast`. `negative/ordered-broadcast-same-process-wrong` failed at `assert_log` with `ASSERTION_FAILED` while the logs still showed `111` for one and `222` for two.

The name-matched live sweep ran 18 scenarios (`pending`, `notif`, `broadcast`, `receiver`, `sender`, `alarm`): 11 positive scenarios passed and 7 negative twins failed as expected with `ASSERTION_FAILED`.

### B — CLEAR_TOP task start
The `CLEAR_TOP` branch of `start_activity_in_task` calls `finish_for_start` with cleared activities in top-first order and cancels their pending results. Only the CLEAR_TOP branch is touched; finish-path ownership stays with the other builder.

Live: `task-start-clear-top` passed; `negative/task-start-clear-top-wrong` failed on the expected text assertion (`Main1` kept instead of `Main2`).

### C — compat runner honesty and placeholder retry
- Uniform screenshot regions and unsettled final observations now degrade the app instead of reporting `works`.
- A final observation requires a bound frame (`settle.frame_bound != false`, `frame.frame_seq > 0`, matching non-empty frame/screenshot fields) unless an endless animation is active.
- A placeholder or suspect launch frame now triggers one more observation with `--settle-timeout-ms 3000`; the runner judges that last observation. If it is still placeholder, empty tree, or not settled (with the same endless-animation allowance), the result stays `PLACEHOLDER_CONTENT`. The app JSON records `second_observation_needed: true`.
- Tests were updated to the real observe shape (`settle`, `frame`, `screenshot`). Existing assertions were kept.

Live 9-app run after the integration merge: 7 works (Joplin, Material Files, Tusky, Feeder, Tuta Calendar, AnkiDroid, Organic Maps); 2 genuine degraded: Unitto (`TEXT_UNVERIFIED`, one covered text) and Wikipedia (`OBSERVATION_UNSETTLED`, deadline / newer-store).

### D — install cleanup trap
`cleanup_install` now removes `STAGE_INSTALL` and `STRIP_DIR` and restores `OLD_BACKUP`; the duplicate trap is removed. The test covers a post-strip failure, strip cleanup, and SIGINT during the fallback swap. All 93 checks pass.

### E — legacy relay supervisor
`stop_legacy_supervisor` skips the own state directory, requires two `status` replies with `ok: true` and an empty session list, then sends `shutdown`. It runs only from `stop_unused_builds`. The three legacy-root unit tests pass.

### F — boot image repair report
`RepairReport { repaired, unrepaired }` counts call-shaped outside-jump pattern mismatches as unrepaired; `repair_dir` sums reports. `boot_image.rs` prints a warning when `unrepaired > 0`. A file jump with another pattern is reported as unrepaired, not changed; a matching pattern with an entry branch count other than one remains an error.

### G — release note facts
Added checked bullets to the task notes draft for: unknown nested MCP arguments refused, empty `expect` in `service_ctl`/`record` refused with `INVALID_SCENARIO`, old LZ4 boot image refused, MCP `acos_test` listed under instrumented tests, `--stable-for` / `stable_for_ms`, and error codes `STOPPED_BY_DEBUGGER` / `WEBVIEW_ENGINE_UNAVAILABLE`.

## Tests run

| Command / suite | Result |
|---|---|
| `cargo test -p acos-services --lib` | 573 passed, 0 failed |
| `cargo test -p acos-services --lib ams::tests` | 83 passed, 0 failed (includes 7 new ordered tests) |
| `cargo test -p acos-services --test opaque_extras` | 16 passed |
| `cargo test -p acos-services --test w28_intent_filter` | 12 passed |
| `cargo test -p acos-services --test binder_refs` | 16 passed |
| `cargo build --release -j 8 -p acos-cli -p acos-art -p acos-webview -p acos-netd` | ok |
| Live `ordered-broadcast-same-process` and negative twin | pass / expected fail |
| Live name-matched scenario sweep | 18 scenarios: 11 positive pass, 7 negative expected fail |
| `cargo test -p acos-netd-ctl legacy_root` | 3 passed |
| `cargo test -p acos-art oat_repair` | 5 passed |
| `bash tools/tests/test-install-strip.sh` | 93 checks ok |
| `python3 tools/compat/test_run_app_set.py` | 166 passed |
| Live B scenarios (positive and negative twin) | expected pass/fail |
| Live C app set (9 apps) | 7 works, 2 genuine degraded |
| `tools/verify/check-layout.sh` | ok |
| `git diff --check` | clean |

## Not run

- Full workspace test suite and doc/MCP tests; no repository docs or MCP API changed.
- Full 49-app compatibility sweep.
- A live scenario for timeout expiry, process death, unregister while active, abort or manifest-receiver ordering; unit tests cover those paths and live `ordered-broadcast-same-process` covers the goAsync serialization path.
- Live v0.10.0 relay upgrade shutdown path (item E).
- Live boot image repair warning path (item F).

## Remains and risks

- ACOS unordered broadcasts remain parallel with an active ordered receiver; AOSP per-process queues wait behind the active ordered receiver. This difference is intentional and unchanged by item A.
- Dynamic receivers without a recorded application thread serialize by uid, and manifest receivers serialize by owner uid. Separate processes sharing a uid can therefore serialize together when the caller thread is unknown.
- Ordered timeout is deadline-driven and releases waiters without raising an ANR or crash event. If the peer loop is busy with guest traffic, expiry runs on the next delivery drain, broadcast, unregister or process-death event; the idle loop wakes at the earliest ordered deadline.
- Wikipedia can end at the settle deadline with `OBSERVATION_UNSETTLED`; this is an honest degraded result, not a false pass.
- The Tuta placeholder retry path is covered by positive and negative runner tests but did not trigger in the final live run.
- Live C runs need matching release `acos-webview` and `acos-netd` binaries; a stale broker from another build causes the WebView gate to replace it and slow guest startup.

## Cost when unused

No new process, thread, guest class load or boot step. Ordered state adds one `Instant` deadline and waiting-list scans only when an ordered record is active. With no active ordered broadcast, the deadline query returns none, the peer sleeps without a new wakeup, and idle ticks only scan an empty vector. The live fixture adds one button, one receiver and two log-only result receivers to the test app only. Item C adds a 3000 ms settle bound only for placeholder or suspect launch frames. Item D runs only during install. Item E runs only while stopping unused builds. Item F runs only during boot image repair and logs only when sites remain unrepaired.
