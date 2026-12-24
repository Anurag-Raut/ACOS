# W-TASK: activity starts choose the task and the instance as AOSP does

Reference: AOSP android-14.0.0_r75 `ActivityStarter`, `RootWindowContainer.FindTaskResult`,
`Task.performClearTop`, `PendingIntentRecord.sendInner`. The lifecycle order was compared
with the source. No emulator run was made.

## Summary

| Item | Result |
|---|---|
| 1. `CLEAR_TOP` on a covered instance | Served. The activities above finish, their results are cancelled, and the target gets `onNewIntent` or is made again |
| 2. `NEW_TASK` and `singleTask` task lookup | Root class first, then the same affinity. A `singleInstance` task is never joined |
| 3. Root class with another intent filter | A new instance in the found task (`isSameIntentFilter`) |
| 4. `launchMode` `singleTop` with `NEW_TASK` | The top of the found task gets `onNewIntent` |
| 5. `IActivityManager.sendIntentSender` | Served for activity, broadcast and service senders |
| Starts by Home, shell, notification, `PendingIntent` | They use the same starter. The covered activity of the same process now pauses first, stops, and returns after a finish |

## Design

- `AmsState::find_reusable_task` and `comply_activity_flags` hold the rules. Every start uses them.
- The host pauses the top of the same process before it delivers a launch, a resume or an
  `onNewIntent`. These frames are now ordered, so the pause arrives first.
- The guest asks the host for the activity order (`acos.launch` code 5) in two cases: an activity
  that it did not start resumes, or the foreground activity finishes. Before this change it resumed
  the activity that was covered, also when a start had put another task in between.
- `START_CANCELED` was 2 (`START_TASK_TO_FRONT`). It is -96 now, so a cancelled
  `PendingIntent` throws `CanceledException`.
- `FLAG_UPDATE_CURRENT` replaces the extras. It merged them before.

Refused by name with `UNSUPPORTED_ANDROID_API`: `OnFinished` on a broadcast that has receivers,
`createPendingResult` senders, and an `IIntentSender` that the system did not create.

## Existing tests and fixtures that AOSP proves wrong

| Where | What changed | AOSP rule |
|---|---|---|
| `pending_intent.rs` `update_current_replaces_the_extras_...` | Extras are replaced | `PendingIntentController.getIntentSender` calls `replaceExtras` |
| `tests/opaque_extras.rs` `a_pending_intent_delivers_stored_updated_and_fill_in_extras` | Same | Same |
| `ams_tests.rs` `a_shell_start_tells_a_new_activity_...` | A front task gives `DELIVERED_TO_TOP` | `recycleTask`, `deliverToCurrentTopIfNeeded` |
| `ams_tests.rs` `single_task_reuse_brings_its_task_to_front_...` (renamed) | One `onNewIntent`, no second resume | `NewIntentItem` resumes |
| `tests/activity_launch_flags.rs` `guest_clear_top_miss_creates_and_a_hit_clears_down_to_the_target` (renamed) | The refusal became the real behaviour | `performClearTop` |
| Same file: `host_open_url_launch_flags_cases`, `clear_task_without_new_task_never_clears`, `guest_single_top_clear_task_reuses_top_without_clearing`, `no_animation_no_user_action_and_plain_intent_flags_are_accepted` | Task choice; the wire helper sends a source activity | A start without a source gets `NEW_TASK` |
| Same file: `task_switch_*`, `no_user_action_suppresses_task_switch_auto_pip`; `tests/wcalls_item10.rs` | `MULTIPLE_TASK` added to get another task | `NEW_TASK` joins the same affinity |
| `tests/recents_documents.rs`, `tests/start_flags_history.rs`, `tests/start_flags_misc.rs`, `tests/launch_origin.rs`, `tests/sysui1_permission_dialog.rs` | Same two reasons | Same |
| Fixture `pip-probe`, `pip-task-switch` | `MULTIPLE_TASK` added | `NEW_TASK` alone stays in the task of the caller, so there is no task switch |
| Fixture `start-flags-probe`, `TaskAActivity` | Own `taskAffinity` and `singleTop` | `NEW_TASK` alone joined the first task, and `CLEAR_TOP` makes a standard target again |

No scenario assertion was changed.

## Results (merged with `v0110/integration`)

| Check | Result |
|---|---|
| Live scenarios: names with flags, task, notif, sysui, multiwindow, mproc, pip, opaque, launch, start, intent, home, link | 77 of 77 gave the declared result: 47 pass, 26 fail twins, 4 non-pass twins or declared unsupported. `wcalls-start-flags` and `pip-task-switch` needed the two fixture corrections above |
| New: `task-start-clear-top`, `task-start-affinity`, `task-start-intent-filter`, `pending-intent-send` | pass; each negative twin fails on its named assertion |
| `notif-perm-granted`, `opaque-extras` (to the end) | pass |
| `cargo test -p acos-services -p acos-binder-peer` | 1838 passed, 0 failed (one new test had a wrong expected code; it was corrected and its file was run again) |
| `cargo test -p acos-mcp` docs, guide, documentation_args | 19 passed |
| `cargo test -p acos-cli adb` | 23 passed |
| `cargo test -p acos-art --lib` | 361 passed; one of them only without the private `ACOS_WEBVIEW_BROKER_SOCKET` of the live setup |
| Start of `hello-views`, 9 alternating pairs, wall time | median 153 ms, against 154 ms for a build of another v0.11 branch without this change |

Not run: an emulator, a phone, the full scenario suite, and a live adb session. No checked-in
scenario has `adb` or `deep` in its name. The adb path was tested by the `acos-cli` tests only.

Items 1 to 4 are one commit, because they replace one function.

## Known limits

- The pool of live `PendingIntent` nodes holds 16. The 17th gives a structured `ResourceLimit`
  error. This is not new.
- When the guest cannot build a local launch, `LaunchMain` logs `UNSUPPORTED_ANDROID_API` and
  returns 2, which an app reads as success. This is not new.
- A task that a local launch moves to the front does not get `FLAG_ACTIVITY_BROUGHT_TO_FRONT` on
  the launch Intent.
- `PendingIntent.getActivities` creates the lower activities at once. AOSP creates them when they
  become visible.
- A start by `PendingIntent` does not put the covered activity of the same process in auto-PiP.

## Cost

There is no extra call at a process start or for a local launch. One small binder call is added
when an activity finishes, or when the host starts one in a running process.
