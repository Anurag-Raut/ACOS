# W-REVIEW-SMALL — release review fixes and checked notes

## Summary

| Item | Change | Commit | Checks |
|---|---|---|---|
| A | `finishReceiver` matches its own registered `IApplicationThread` binder or exact receiver binder; manifest receiver keeps uid guard | `f24859ae4` | 3 finish_receiver + 4 ordered tests; live positive pass, negative twin expected fail |
| B | `IAppTask` CLEAR_TOP start finishes cleared activities top-first and cancels their results | `0bb5ba1bb` | 1 unit test; live positive pass, negative twin expected fail |
| C | Reject uniform screens and unsettled last observations; re-observe a placeholder/suspect launch frame once with a strict 3000 ms bound and judge the second observation | `fe9482577` | 166 Python tests; live 9-app run 7 works, 2 genuine degraded |
| D | Install cleanup removes stage, strip dir and restores backup for strip and interrupted swap | `cce8726e4` | `test-install-strip.sh` 93 checks |
| E | Stop an idle legacy v0.10.0 relay supervisor only after two empty status replies, never own state dir | `1b4218735` | 3 legacy_root tests |
| F | Boot image repair reports unrepaired call-shaped mismatches and warns instead of silently accepting | `bd07af4a7` | 5 oat_repair tests |
| G | Checked release-note facts added to task notes draft (outside git) | n/a | Source verified for each claim |

- Branch: `v0110/review-small`
- Base before merge: `c7c5e1c9c`
- Head before this report commit: `d806bb48d` (merge of `v0110/integration` `009b7075a` into the branch)
- Layout and whitespace checks: clean.

## Details

### A — ordered broadcast `finishReceiver`
`finishReceiver` argument 0 is the app's `IApplicationThread` binder (`ActivityThread.mAppThread.asBinder()`), not the registered `IIntentReceiver` binder (`PendingResult.mToken`). The fix records the caller binder from `registerReceiver` / `registerReceiverWithFeature` (both the ATMS handler and the AMS dispatch path), stores it in the ordered record as `current_app_thread`, and matches a dynamic record by that binder or by the exact receiver binder. A manifest record (`current_receiver == 0`) still matches only uid 0 or its owner uid. Contract change: dynamic records no longer fall back to caller uid; this restores AOSP identity matching and keeps a receiver from another process or another receiver from finishing the record.

Live: `pending-intent-ordered` passed with `ordered-high`, `ordered-low` and `ordered-finished` in order. `negative/pending-intent-ordered-wrong` failed at the log assertion because the high-priority receiver runs first.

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
| `cargo test -p acos-services --lib finish_receiver` | 3 passed |
| `cargo test -p acos-services --lib ordered` | 4 passed |
| `cargo test -p acos-services --lib clear_top` | 1 passed |
| `cargo test -p acos-netd-ctl legacy_root` | 3 passed |
| `cargo test -p acos-art oat_repair` | 5 passed |
| `bash tools/tests/test-install-strip.sh` | 93 checks ok |
| `python3 tools/compat/test_run_app_set.py` | 166 passed |
| Live A/B scenarios (positive and negative twins) | expected pass/fail |
| Live C app set (9 apps) | 7 works, 2 genuine degraded |
| `tools/verify/check-layout.sh` | ok |
| `git diff --check c7c5e1c9c..HEAD` | clean |

## Not run

- Full 49-app compatibility sweep.
- Live v0.10.0 relay upgrade shutdown path (item E).
- Live boot image repair warning path (item F).
- Full workspace test suite and doc/MCP tests; no repository docs or MCP API changed.

## Remains and risks

- Wikipedia can end at the settle deadline with `OBSERVATION_UNSETTLED`; this is an honest degraded result, not a false pass.
- The Tuta placeholder retry path is covered by positive and negative runner tests but did not trigger in the final live run.
- Live C runs need matching release `acos-webview` and `acos-netd` binaries; a stale broker from another build causes the WebView gate to replace it and slow guest startup.

## Cost when unused

No new process, thread, guest class load or boot step. Item A adds one map insert at receiver registration and one lookup on ordered delivery. Item C adds a 3000 ms settle bound only when a launch frame is placeholder or suspect. Item D runs only during install. Item E runs only while stopping unused builds. Item F runs only during boot image repair and logs only when sites remain unrepaired.
