# W-FLAGS: activity start flags, IAppTask, user-leaving and auto-PiP

## Summary

| Item | Result |
|---|---|
| Branch | `v0110/start-flags`; merged `v0110/integration` (`a70529509`) into pre-merge head `acb31a80a`; not pushed |
| Merge status | Complete; both sides' features and tests are kept |
| Required tests | `cargo test --no-fail-fast -p acos-services -p acos-wm -p acos-protocol -p acos-apk -j 8`: **2063 passed**, 0 failed, 3 ignored (165 result lines) |
| Workspace check | `cargo check --workspace --all-targets -j 8`: **pass** |
| Main live scenario | `scenarios/wcalls-start-flags.yaml`: **pass**, 129 steps |
| Negative twin | `scenarios/negative/wcalls-start-flags-wrong.yaml`: **pinned failure**, `ASSERTION_FAILED` |
| New auto-PiP scenario | `scenarios/pip-task-switch.yaml`: **pass**, 16 steps |
| Full live matrix | **51 of 51** scenarios match their YAML `expectation:` (33 pass, 15 pinned fail, 2 pinned non-pass `UNSUPPORTED_BACKEND`, 1 unsupported `UNSUPPORTED_ANDROID_API`) |
| Twire live | **pass**, 7 steps (`twire-merge-1`) |
| Element Classic live | **pass**, 3 steps (`element-merge-1`); `<aux binder is not a service>` count: **0** |
| Final differences from expectations | **0** |
| Not run | Full repository test suite; phone or emulator parity run |
| Cost when unused | Zero new threads, processes or guest classes on flag-free launches; new work runs only inside AMS/ATMS transactions and the existing guest launch watcher |

## Merge with `v0110/integration`

### Conflict resolutions

| File | Both sides / conflict | Kept answer | Why |
|---|---|---|---|
| `crates/acos-apk/src/manifest.rs` | W-FLAGS activity attributes (`noHistory`, `excludeFromRecents`, `documentLaunchMode`, `maxRecents`, `autoRemoveFromRecents`) and integration `supportsPictureInPicture` | All fields and both parsers | Both manifest features stay available; neither branch's data is dropped |
| `crates/acos-services/src/modules/gms.rs`, `crates/acos-services/src/ams_tests.rs` | Both sides extended the same `Component` literal field set | Union of all fields | Keeps both PiP and W-FLAGS manifest data in every literal |
| `crates/acos-services/src/pms.rs` | W-FLAGS `ActivityInfo` flag bits (`0x200` accelerated, `0x20` exclude from recents, `0x80` no history) and integration PiP bit (`0x0040_0000`) | All bits combined; `document_launch_mode`, `max_recents` and `flags: info_flags` kept | AOSP `ActivityInfo` carries all flags together; both features are observable through the same parcelable |
| `crates/acos-services/src/ams.rs` | Integration added `clear_activity_attributes` helper; W-FLAGS added new attribute tables | Kept helper and added `picture_in_picture_activities` cleanup inside it | One cleanup path clears every per-package activity attribute from both branches |
| `crates/acos-services/src/ams.rs` | W-FLAGS delivered-Intent reuse and integration `SINGLE_TOP` `onNewIntent` branch for a reused task | Kept W-FLAGS delivered Intent (with merged flags) and integration `SINGLE_TOP` branch | AOSP reuses the task, delivers the new Intent to `singleTop`, and keeps the launch flags correct |
| `crates/acos-services/src/ams.rs` | W-FLAGS `pending_resumes` and integration task-switch bookkeeping | Kept integration structure plus W-FLAGS `pending_resume_user_leaving` map | Preserves `FLAG_ACTIVITY_NO_USER_ACTION` when a reused task or task-to-front start resumes an activity |
| `crates/acos-services/src/atms.rs` | Both sides changed `PauseActivity` and `top_of_task` user-leaving rules | Kept both `PauseActivity` fields (`user_leaving`, `auto_entering_pip`) and their parcel encoding; unified `top_of_task` | AOSP `PauseActivityItem` carries both values, and every start needs the same user-leaving rule |
| `crates/acos-services/src/atms.rs` | W-FLAGS `user_leaving` from `NO_USER_ACTION`; integration Home-only `home_leaving`, shade overlay, pinned skip and deferred stop | Kept integration task/pinned/Home/shade/deferred-stop structure; replaced Home-only flag with unified `user_leaving` and added task-switch auto-PiP | Matches AOSP: every start without `NO_USER_ACTION` gives `onUserLeaveHint`; only a task switch with auto-enter enabled enters PiP |
| `crates/acos-services/tests/activity_launch_flags.rs`, `app_tasks.rs`, `lifecycle.rs`, `mproc5_top_of_task.rs`, `sysui4_result_ordering.rs` | Both sides added or changed tests and `PauseActivity` literals | Kept both sides' tests; updated shared literals to carry both fields, with `user_leaving: true, auto_entering_pip: false` where the start has no `NO_USER_ACTION` | No test coverage is lost; expected wire values match AOSP item fields |

Where both sides answered the same question, the kept answer is:

- **Pause item shape:** kept both fields, `PauseActivity { finished, user_leaving, auto_entering_pip }`. Both values are required by the stock five-argument `PauseActivityItem.obtain`.
- **Pause visibility rule:** kept integration's pinned-task skip, shade handling, Home path and deferred stop after `onUserLeaveHint`; kept W-FLAGS's source of truth for `user_leaving` (`NO_USER_ACTION` from launch facts and resumed tokens), applied to every start instead of Home only.
- **Task reuse flags:** kept W-FLAGS delivered Intent and integration `SINGLE_TOP` behavior, because both are needed for AOSP `NEW_TASK` reuse.
- **Activity metadata:** kept both manifest, `ActivityInfo` flag and `Component` literal field sets, because each side adds separate observable attributes.

### AOSP user-leaving and auto-PiP basis

- `ActivityStarter.java:2520` sets `mUserLeaving = (launchFlags & FLAG_ACTIVITY_NO_USER_ACTION) == 0`. Every activity start without `FLAG_ACTIVITY_NO_USER_ACTION` must pause the previous resumed activity with `user_leaving=true`, so it receives `onUserLeaveHint`. `NO_USER_ACTION` clears that value.
- Home and the permission dialog follow the same rule. `PackageManager.buildRequestPermissionsIntent` builds only `ACTION_REQUEST_PERMISSIONS` with package and extras, and adds no `NO_USER_ACTION`; ACOS adds `FLAG_ACTIVITY_NEW_TASK` for the host launch. The caller therefore pauses with `user_leaving=true`, as on AOSP.
- `Task.startActivityLocked` and `Task.enableEnterPipOnTaskSwitch` select an auto-PiP candidate only when a start switches to another task. `TaskFragment.startPausing` enters PiP only when the old activity is resumed, the resuming activity occludes its parent, `autoEnterEnabled` is true, `userLeaving` is true, and no pinned task exists. AOSP then schedules `PauseActivity(userLeaving=false, autoEnteringPip=true)` (`ActivityTaskManagerService.java:3769`). A same-task start keeps the ordinary user-leaving pause and stays fullscreen.
- ACOS implements this explicit non-PiP2 path because the local sysroot artifacts lack the wm shell `Flags.enablePip2Implementation` flag.

### Auto-PiP implementation

- `AtmsState::auto_enter_pip_on_start` runs after a successful `START_SUCCESS` with a new pending launch. It compares the old foreground task with the new launch task, checks resumed state, `NO_USER_ACTION`, `can_auto_enter_pip` and no existing pin, then pins the old task.
- For a primary guest local launch, the host pins the old task and records a one-shot placeholder token in `auto_pip_pending`. The `acos.launch` mint code 4 reply writes an `auto_pip` boolean after the strong binder. `LaunchMain` reads it, schedules the stock `PauseActivityItem(autoEnteringPip=true)` with `userLeaving=false`, and does not start the ordinary stop watcher for the auto-pinned activity.
- For a host-delivered or another-process launch, the host queues `PauseActivity(userLeaving=false, autoEnteringPip=true)` itself.
- `pin_activity_in_picture_in_picture` has a `schedule_pause` parameter so the primary local path can let the guest own the pause while host and Home paths keep the host pause.
- `top_of_task` skips a pinned loser, so Home and later resumes do not pause or stop it a second time.
- `pending_resume_user_leaving` keeps the `NO_USER_ACTION` decision for starts that resume an existing token through task reuse or task-to-front.

### New auto-PiP proof

- `fixtures/apps/pip-probe` gained button `btn_plain_task` (`FLAG_ACTIVITY_NEW_TASK` start of `PlainActivity`) and log line `openPlainTask`.
- `scenarios/pip-task-switch.yaml` proves two cases:
  1. Same task with `autoEnterEnabled=true`: `onUserLeaveHint` runs, `Pip.onPause inPip=false`, and the window stays fullscreen.
  2. Another task: `Pip.onPause inPip=true`, `onPictureInPictureModeChanged inPip=true cb=1 wmode=2`, and default PiP bounds `[440, 1959, 1038, 2295]`.
- Rebuilt `fixtures/build/apps/pip-probe.apk` (`sha ed710b255d24`).

## Live matrix

All runs used the matching release `acos`, `acos-art` and shared `acos-webview` binaries, rebuilt `notif-perm-probe.apk`, `systemui.apk` and `compat-calls-probe.apk`, and a fresh artifact directory per scenario. Logs are in the local `matrix2-logs` evidence folder.

| Group | Scenarios | Result |
|---|---|---|
| W-FLAGS | `wcalls-start-flags` and negative twin | 2 of 2 match (1 pass, 1 pinned fail `ASSERTION_FAILED`) |
| PiP | `pip-home-auto`, `pip-lifecycle`, `pip-task-switch`, two negative PiP twins | 5 of 5 match (3 pass, 2 pinned fail `ASSERTION_FAILED`) |
| System UI | `sysui1-*` (4), `sysui2-*` through `sysui11-*` (10), two negative twins | 16 of 16 match (14 pass, 2 pinned fail `ASSERTION_FAILED`) |
| Multi-window | `multiwindow-*` (3 positive), three negative twins, two stale-hit twins | 8 of 8 match (3 pass, 3 pinned fail, 2 pinned `UNSUPPORTED_BACKEND`) |
| Multi-process | `mproc1-intents`, `mproc1-multi-package`, `mproc3-two-process`, `mproc8-bind-only` | 4 of 4 pass |
| Orientation | `requested-orientation-rotate` and negative twin | 2 of 2 match (1 pass, 1 pinned fail) |
| Launch | `launch-extras`, `launch-extras-parcelable`, `launcher-home`, `launcher-lifecycle`, two negative twins | 6 of 6 match (3 pass, 1 unsupported `UNSUPPORTED_ANDROID_API`, 2 pinned fail) |
| App tasks and recents | `w2-compat-probe`, `w2-get-app-tasks`, `w2-task-description-icon`, `w3-remove-task-second-task`, three negative twins, `reset-task-clears-data-wrong` | 8 of 8 match (4 pass, 4 pinned fail) |
| Twire 5.38 | `continue_circle`, `SKIP`, `Streams`, `assert_no_crash` | **pass**, 7 steps |
| Element Classic 1.6.62 | onboarding sign-in and `assert_no_crash` | **pass**, 3 steps |

### Differences

- First matrix pass: **11 system UI scenarios differed** from `expectation: pass`. `sysui1-shade` failed with `ELEMENT_NOT_FOUND` for `Probe title`; `sysui3-shade-rows` and `sysui4-shade-custom` failed with `INVALID_SCENARIO` because the old APK did not declare `ShadeRowsActivity`; `sysui2-shade-gestures` and `sysui5` through `sysui11` timed out on `state resume=1 pause=0 stop=0 focus=true`. Cause: `fixtures/build/apps/notif-perm-probe.apk` and `systemui.apk` predated the merged fixture sources. Rebuilt both APKs; all 11 scenarios passed on rerun with no scenario or runtime change.
- Final matrix: **0 differences** between actual status and YAML `expectation:`.
- Twire and Element Classic: **0 differences**; both passed their `expectation: pass`. Element Classic did not stop with `<aux binder is not a service>` (count 0). The merged `v0110/media-first-use` side supplies `IAudioService.setMode`.

## Tests

Commands run on the merged tree with the shared compiler cache and `-j 8`:

- `cargo test --no-fail-fast -p acos-services -p acos-wm -p acos-protocol -p acos-apk`: **2063 passed**, 0 failed, 3 ignored across 165 result lines.
- `cargo check --workspace --all-targets`: **pass**.
- Focused suites: `activity_launch_flags` 24 passed (includes 4 new auto-PiP tests), `pip_lifecycle` 19 passed, `app_tasks` 16 passed, `lifecycle` 7 passed, `mproc5_top_of_task` 8 passed, `sysui1_permission_dialog` 8 passed, `sysui4_result_ordering` 3 passed.

New tests in `crates/acos-services/tests/activity_launch_flags.rs`:

- `same_task_start_does_not_auto_enter_pip`
- `task_switch_start_auto_enters_pip_and_primary_guest_schedules_the_pause`
- `no_user_action_suppresses_task_switch_auto_pip`
- `task_switch_from_another_process_queues_auto_enter_pip_pause`

## Behaviour table

| Flag or API | Implemented behaviour | Proof |
|---|---|---|
| `NO_ANIMATION` (`0x10000`) | Accepted and carried on the Intent. C1 has no window transition animations, so a phone emulator also shows no visible animation. | `activity_launch_flags::no_animation_no_user_action_and_plain_intent_flags_are_accepted`; Twire live no longer crashes at `0x10000` |
| `NO_USER_ACTION` (`0x40000`) | Clears `PauseActivityItem.mUserLeaving`; every other start pauses with `user_leaving=true`, including task reuse, Home and the permission dialog. | `no_user_action_clears_user_leaving_and_default_keeps_it`; `scenarios/wcalls-start-flags.yaml`; `scenarios/pip-task-switch.yaml` |
| Plain Intent flags: `EXCLUDE_STOPPED_PACKAGES`, `INCLUDE_STOPPED_PACKAGES`, `FROM_BACKGROUND`, `DEBUG_LOG_RESOLUTION`, `DIRECT_BOOT_AUTO` | Accepted and carried. ACOS has no package stopped state, background-start gate, resolution log channel, or direct-boot locked user, so no visible difference exists on the phone emulator. | `no_animation_no_user_action_and_plain_intent_flags_are_accepted`; comments on `PLAIN_INTENT_FLAGS` |
| Unknown Intent flag bits | Accepted and carried unchanged, as `ActivityStarter` reads only defined bits. | `no_animation_no_user_action_and_plain_intent_flags_are_accepted` |
| Unknown Binder `startFlags` bits | Refused before state mutation with `UnsupportedAndroidApi`. | `unsupported_start_flags_are_refused_before_mutation`; `a_refused_start_does_not_adopt_its_caller` |
| `START_FLAG_ONLY_IF_NEEDED` (`0x1`) | Starts only when the target differs from the caller, or a fresh instance is required; else returns the Intent to the caller. | `only_if_needed_starts_a_component_other_than_the_caller`; `only_if_needed_for_the_callers_own_component_returns_intent_to_caller` |
| `REORDER_TO_FRONT` (`0x20000`) | Moves an existing instance in the task to the top and delivers the new Intent; with no history match, starts a new instance. | `reorder_to_front_moves_existing_instance_to_top_and_delivers_new_intent`; `reorder_to_front_without_a_history_match_creates_a_new_instance`; `reorder_to_front_pauses_and_stops_the_previous_top_in_the_other_process` |
| `NO_HISTORY` (`0x40000000`) and manifest `noHistory` | Finishes the Activity when another starts instead of keeping it in the back stack; AOSP-shaped pause/stop/destroy order. | `no_history_activity_is_removed_from_the_back_stack_when_another_starts`; `manifest_no_history_follows_the_same_rule`; `no_history_activity_in_a_background_task_finishes_when_another_task_comes_front`; `no_history_lifecycle_order_and_back_stack_are_aosp_shaped` |
| `FORWARD_RESULT` (`0x2000000`) | Transfers the result route to the started Activity and clears the trampoline. A deferred result is delivered to the original caller when the caller is next resumed. Plain starts never deliver a result. | `forward_result_returns_the_result_to_the_original_caller`; `forward_result_transfers_the_result_route_and_clears_the_trampoline`; `plain_start_activity_in_an_other_task_delivers_no_result_on_finish`; `forward_result_conflict_through_dispatch_changes_nothing` |
| `EXCLUDE_FROM_RECENTS` (`0x800000`) and manifest `excludeFromRecents` | Sets the task base Intent flag and filters the task from recents. | `exclude_from_recents_flag_and_manifest_apply_to_base_intent`; `app_task_set_exclude_from_recents_toggles_base_intent_and_filters_recents` |
| `PREVIOUS_IS_TOP` (`0x1000000`) | Uses the previous Activity as the top for `singleTop` checks. | `previous_is_top_uses_the_previous_activity_for_single_top` |
| `NEW_DOCUMENT` (`0x80000`), `MULTIPLE_TASK`, `documentLaunchMode`, `maxRecents` | Creates, reuses, clears and trims document tasks by data and launch mode; manifest values clamp and resolve aliases. | `document_launch_mode_flags_create_reuse_and_ignore_as_configured`; `document_task_reuse_matches_data_and_clears_above_root`; `max_recents_trims_oldest_matching_document_task`; `max_recents_hides_active_trimmed_task`; `manifest_lookups_clamp_max_recents_and_resolve_aliases` |
| `RETAIN_IN_RECENTS` (`0x2000`) | Keeps or drops an empty document task entry in recents. | `retain_in_recents_controls_empty_document_entries` |
| `TASK_ON_HOME` (`0x4000`) | Moves the home task behind the started task and updates it on reuse. | `task_on_home_moves_home_behind_the_task_and_updates_on_reuse` |
| `LAUNCH_ADJACENT` (`0x1000`) | Stripped when AOSP strips it (no `NEW_TASK` or source Activity); otherwise launches normally. A phone without split screen has no adjacent pane. | `launch_adjacent_is_cleared_without_new_task_or_source_activity` |
| `BROUGHT_TO_FRONT` (`0x400000`) | Added only when the start reuses a task that was not the front task. | `brought_to_front_is_set_only_when_another_task_comes_front` |
| `LAUNCHED_FROM_HISTORY` (`0x100000`) | Added to the base Intent when recents restores a task without a running root Activity. | `launched_from_history_is_set_when_recents_restores_a_task` |
| `MATCH_EXTERNAL` (`0x800`) | Accepted and carried unchanged. ACOS has no instant apps, so resolution has no extra effect. | `match_external_is_accepted_and_carried` |
| `REQUIRE_DEFAULT` (`0x200`) | Single or priority winner launches; ambiguous implicit resolution returns `START_NOT_FOUND` (`ActivityNotFoundException`). | `require_default_launches_a_unique_or_priority_winner_and_refuses_ambiguity` |
| `REQUIRE_NON_BROWSER` (`0x400`) | A web Intent that resolves only to browser filters returns `START_NOT_FOUND`. | `require_non_browser_refuses_browser_only_web_intents` |
| URI grant flags | Accepted and carried with the Intent. | `intent_uri_grant_flags_are_accepted_and_recorded` |
| Guest start proxy | Resolves implicit Intents through `PackageManager.resolveActivity`; unresolved non-capture starts return code 3 and log `start-activity-unresolved`. Applies manifest launch flags locally. | `scenarios/wcalls-start-flags.yaml`; `start_flags_misc` |
| `IAppTask` | `getTaskInfo`, `moveToFront`, `startActivity`, `setExcludeFromRecents`, `finishAndRemoveTask` with `AppTaskImpl` caller, package and bad-thread checks and missing-task exceptions. | `app_tasks` suite (16 tests) |
| `ActivityManager.getAppTasks`, `getRunningTasks`, `getRecentTasks` | Return agreeing `RecentTaskInfo` data (`taskId`, `baseIntent`, `baseActivity`, `topActivity`, `numActivities`, `isRunning`); `getAppTasks` returns only the caller's tasks. | `get_app_tasks_returns_the_callers_task_binders_only`; `get_tasks_get_recent_tasks_and_get_app_tasks_agree`; `app_task_get_task_info_returns_a_decodable_recent_task_info` |
| `PackageInfo.activities` | Encoded as `ActivityInfo` parcelables only when `PackageManager.GET_ACTIVITIES` is set. This fixes Element Classic's task-corruption check after `getAppTasks` support. | `package_info_activities_follow_get_activities_flag`; Element Classic live |
| Auto-enter PiP on task switch | Enters PiP with `PauseActivity(autoEnteringPip=true)` only when a start switches to another task and `autoEnterEnabled=true`; same-task starts stay fullscreen; `NO_USER_ACTION` suppresses it. | `activity_launch_flags` new tests; `scenarios/pip-task-switch.yaml`; `scenarios/pip-home-auto.yaml`; `scenarios/pip-lifecycle.yaml` |

## Not run

- Full repository test suite (the required service, window manager, protocol and APK suites plus workspace check passed).
- Phone or emulator parity replay for the new scenario.
- Element Classic aux-binder failure path was not triggered on the final tree; both compat apps passed.

## Remaining risks and limits

- Auto-PiP follows the explicit non-PiP2 AOSP path because the local sysroot artifacts lack the wm shell `Flags.enablePip2Implementation` flag; PiP2 transition details are not exercised.
- Auto-PiP requires a successful task-switch start, a resumed old activity, `autoEnterEnabled=true`, no existing pin and no `NO_USER_ACTION`. Same-task starts and non-resumed tasks stay out of PiP.
- Host bring-to-front and recents task moves do not pause or stop a displaced top Activity in every task transition; the AOSP-visible lifecycle order is tested for the covered W-FLAGS paths, not for every multi-process combination.
- A duplicate `activityPaused` report for an already paused, stopped or destroyed record is ignored like AOSP `ActivityRecord.activityPaused`; unusual guest ordering beyond that is refused or ignored by the existing lifecycle checks.
- `ActivityInfo` gained `document_launch_mode` and `max_recents`; every literal was updated, but future constructors must carry both fields plus PiP support data.
- `PackageInfo.activities` is present only under `GET_ACTIVITIES`; receivers, services, providers and instrumentation still encode as absent lists.
- `LAUNCH_ADJACENT` has no adjacent-pane placement in this path; phone emulator behaviour is the reference.
- The launch readiness fix polls the resumed Activity every 50 ms until its first traversal, bounded by the existing hard deadline. It adds no timer to normal launches after readiness.
- `fixtures/build` APKs are generated at build time and are not committed; stale APKs from before a merge can cause apparent scenario failures until rebuilt.

## Docs and layout

- No MCP, module registry, or architecture contract changed, so generated docs were not regenerated.
- `git diff --check` and `tools/verify/check-layout.sh` pass for the branch files and this report.
