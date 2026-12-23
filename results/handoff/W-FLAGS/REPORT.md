# W-FLAGS: activity start flags and IAppTask

## Summary

| Item | Result |
|---|---|
| Branch | `v0110/start-flags` (base `v0110/integration` at `1b45e50c4`; not pushed) |
| Head | `899c8ffe8` |
| Status | Complete for the W-FLAGS brief; no known W-FLAGS failure |
| Main live scenario | `scenarios/wcalls-start-flags.yaml`: **pass**, 129 steps (`start-flags-run14`) |
| Negative twin | `scenarios/negative/wcalls-start-flags-wrong.yaml`: **pinned failure**, `ASSERTION_FAILED` (`start-flags-neg2`) |
| Twire live | **pass**, 7 steps, `continue_circle` then `SKIP` reaches `Streams` (`twire-live10`) |
| Element Classic live | **pass** on a temporary merge with `v0110/media-first-use` (`IAudioService.setMode`), 3 steps (`element-live10`) |
| W-FLAGS tests | 116 passed across 10 `acos-services` integration suites; 0 failed |
| New unit test | `package_info_activities_follow_get_activities_flag` passed |
| Not run | Element Classic on this branch alone (needs `v0110/media-first-use`); full repository test suite; phone or emulator parity run |
| Cost when unused | Zero new threads, processes or guest classes on flag-free launches; new work runs only inside AMS/ATMS transactions and the existing guest launch watcher |

## Behaviour table

| Flag or API | Implemented behaviour | Proof |
|---|---|---|
| `NO_ANIMATION` (`0x10000`) | Accepted and carried on the Intent. C1 has no window transition animations, so a phone emulator also shows no visible animation. | `activity_launch_flags::no_animation_no_user_action_and_plain_intent_flags_are_accepted`; Twire live no longer crashes at `0x10000` |
| `NO_USER_ACTION` (`0x40000`) | Clears `PauseActivityItem.mUserLeaving`, so the outgoing Activity receives no `onUserLeaveHint`. | `no_user_action_clears_user_leaving_and_default_keeps_it` |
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

## Live runs

- Main scenario: `scenarios/wcalls-start-flags.yaml` passed all 129 steps on `899c8ffe8` with the rebuilt `start-flags-probe.apk` (`sha a3718405984b`). Log: `verify-run14.log`.
- Negative twin: `scenarios/negative/wcalls-start-flags-wrong.yaml` returned exit 1 with the pinned `ASSERTION_FAILED` (`flags=0x10000` instead of `0x0`). Log: `verify-neg2.log`.
- Twire 5.38: `continue_circle`, then `SKIP` reached `Streams` and `assert_no_crash` passed (7 steps, `twire-live10.log`). The first WebView load needs a matching `acos-webview` binary; a stale shared broker causes a harness `NO_FRESH_TREE` stall during LoginActivity, not an app failure.
- Element Classic 1.6.62: passed 3 steps (`element-live10.log`) on a temporary merge with `v0110/media-first-use` for `IAudioService.setMode`. Launch reached the onboarding sign-in page (`Own your conversations.`, `SIGN IN`) with no crash under the default 2000 ms readiness budget. The temporary merge carried the parallel branch's PiP fields and was not committed. This branch also fixes `PackageInfo.activities` and launch readiness tracking of the current resumed Activity after a launcher alias redirects and finishes.

## Tests

Commands used on `899c8ffe8` (release profile):

- `start_flags_history`: 12 passed.
- `start_flags_misc`: 6 passed.
- `recents_documents`: 10 passed.
- `app_tasks`: 16 passed.
- `activity_launch_flags`: 20 passed.
- `client_transaction`: 10 passed.
- `mproc_pms`: 9 passed.
- `parcelable`: 22 passed.
- `sysui1_permission_dialog`: 8 passed.
- `sysui4_result_ordering`: 3 passed.
- Total: 116 passed, 0 failed.

## Not run

- Element Classic on `v0110/start-flags` alone, because it needs `IAudioService.setMode` from `v0110/media-first-use`.
- Full workspace test suite and `acos-services` library tests; `cargo check -p acos-services --lib` already fails on a pre-existing `overflowing_literals` error at `crates/acos-services/src/instrumentation.rs:1030` in test configuration.
- `opaque_extras` was not rerun on the final head; its pre-existing failure `a_styled_element_and_an_impossible_count_are_refused` is outside W-FLAGS.
- Phone or emulator parity replay for the new scenario.

## Remaining risks and limits

- Host bring-to-front and recents task moves do not pause or stop a displaced top Activity in every task transition; the AOSP-visible lifecycle order is tested for the covered W-FLAGS paths, not for every multi-process combination.
- A duplicate `activityPaused` report for an already paused, stopped or destroyed record is ignored like AOSP `ActivityRecord.activityPaused`; unusual guest ordering beyond that is refused or ignored by the existing lifecycle checks.
- `ActivityInfo` gained `document_launch_mode` and `max_recents`; every literal was updated, but future constructors must carry both fields.
- `PackageInfo.activities` is present only under `GET_ACTIVITIES`; receivers, services, providers and instrumentation still encode as absent lists.
- `LAUNCH_ADJACENT` has no split-screen effect because ACOS has no multi-window pane support; phone emulator behaviour is the reference.
- The launch readiness fix polls the resumed Activity every 50 ms until its first traversal, bounded by the existing hard deadline. It adds no timer to normal launches after readiness.

## Docs and layout

- No MCP, module registry, or architecture contract changed, so generated docs were not regenerated.
- `tools/verify/check-layout.sh` and `git diff --check` are expected to stay clean for the branch files and this report.
