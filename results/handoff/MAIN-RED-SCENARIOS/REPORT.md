# MAIN-RED-SCENARIOS: four scenarios red on origin/main 68d3d5b3a

Base `origin/main` 68d3d5b3a, branch `fix/main-red-scenarios`. Every run is real ART
(`acos verify --engine art`) through `run-exclusive.sh` + `guarded.sh --mem 12G`.
Fixtures built with `tools/build/build-apps.sh`; the RefApp APK is the prebuilt
`.cache/refapp/refapp-dev-f344272-x86_64-release-unsigned.apk` (`~/Projects/refapp` untouched).

## Classification

| scenario | red on main | class | fix |
|---|---|---|---|
| `a11y-probe` | `installed=2` vs `installed=1` | (b) stale scenario | scenario asserts `installed=2` |
| `jobs-offline-sync` | guest exit 127 | (a) env: `acos-netd` not built | preflight error, `run-matrix.sh` builds it, doc |
| `refapp-bubble-overlay` | `GUEST_EXITED` (exit 1) | (c) regression | ripple `mForceSoftware` in the guest |
| `refapp-word-lookup` | `GUEST_EXITED` (exit 1) | (c) regression, two links | ripple fix plus `IActivityManager.getMyMemoryState` |

## a11y-probe: stale scenario

The fixture manifest declares two `BIND_ACCESSIBILITY_SERVICE` services (`A11yProbeService`
and the capability-less `A11yBareService`, added with MODA11Y6 step 2). AOSP
`AccessibilityManagerService` (`AccessibilityManagerService.java:2294-2310`) returns every service
the package manager resolves for `AccessibilityService.SERVICE_INTERFACE` that passes
`canRegisterService`, so `installed=2` is the AOSP answer; only the probe's service is enabled, so
`enabled_list=1` stays. The engine is unchanged; the assertion was written for one service.
Already recorded as pre-existing in `results/handoff/GMS-ABSENT/REPORT.md`.

## jobs-offline-sync: exit 127 is `exec: acos-netd: not found`

`session-exit.json` `stderr_tail`: `sh: line 1: exec: acos-netd: not found`. `network: real`
makes the launcher exec `acos-netd run <session> -- bwrap ...` (`spike_net::relay_wrap`); the
binary comes from `ACOS_NETD_BIN`, else next to the running executable, else `PATH`. A bare
`cargo build -p acos-cli -p acos-art` (what the run recipe and `run-matrix.sh` built) never
builds the `acos-netd` crate. With `cargo build -p acos-netd` the scenario passes unchanged.
The scenario's `needs_env: [pasta]` covers the pasta binary only, so the miss surfaced as a
bare 127. Fixes: `spike_net::netd_bin_resolved` is checked before the relay command is built
(`sysroot layout error: the relay arm needs the acos-netd binary ... build it with cargo build -p
acos-netd`; unit tests in `spike_net`), `tools/verify/run-matrix.sh` builds `-p acos-netd`, and
`docs/DEV_WORKFLOW.md` says so. Negative check: `ACOS_NETD_BIN=/nonexistent-acos-dir/acos-netd`
now fails with that message instead of exit 127.

## refapp-bubble-overlay / refapp-word-lookup: regression from 0fc7526ee (0.6.2)

Bisect (first-parent merges, then the PR's own commits; old commits built with
`--cap-lints warn` because the current rustc denies a lint in `acos-native-loader`):
`6ef012fc7`, `5279c706b`, `d20e01582`, `c632248e6` PASS; `0fc7526ee`, `3c9542ee7`, `51be65b68`,
`12c157155`, `3b44db2ff`, `0f6c3a11f`, `d5a7138f7`, `4072dad5d` CRASH with the same signature. First
bad commit `0fc7526ee` "fix(0.6.2): startup compatibility, crash diagnostics, sandbox hygiene, and
MCP ergonomics". Commits before `5279c706b` cannot run against the current shared image state
(`derive_classpath` linker error), so the window is 0.6.1 to 0.6.2.

Two items of that commit interact:

1. Item 8 forces every `RippleDrawable` to `STYLE_SOLID` (`LaunchMain.quietDrawableRipples`) to
   silence a log line. The solid path starts a `RenderNodeAnimator` on the canvas's `RenderNode`
   whenever the canvas is a `RecordingCanvas` (`RippleForeground.draw`: `!mForceSoftware && c
   instanceof RecordingCanvas`). RefApp's Compose `AndroidView` subtree draws into Compose's own
   recording canvas under the guest's software window, so the node is not a view's and
   `RenderNode.isAttached()` is false: `IllegalStateException: Cannot start this animator on a
   detached view!` at the tap on "Floating button" (step 15). The full stack (90 frames, read with a
   temporary depth bump) runs from Compose (`a1.f.invoke`) through `View.draw` to
   `RippleForeground.drawHardware`. Fix: the same pass also calls the framework's own
   `RippleDrawable.setForceSoftware(true)` ("RenderThread animations disabled"), so the ripple takes
   `drawSoftware` on any canvas.
2. Item 2 installs a default `UncaughtExceptionHandler`, so an uncaught exception on a background
   thread now ends the process as on a device. With the ripple fixed, `refapp-word-lookup` died on
   RefApp's `GoogleApiHandler` thread: `unsupported Android API: IActivityManager code 131
   (getMyMemoryState)`. That gap always existed (it used to kill only the thread). Fix: AOSP
   `ActivityManagerService.getMyMemoryState` is answered for the caller's process
   (`atms.rs` `running_app_process_info`; the `RunningAppProcessInfo` wire spec completed in
   `parcelable.rs` from `ActivityManager.java:3909-3946`, including a new
   `FieldOp::StaticComponentName` for the static `ComponentName.writeToParcel` form, so a read never
   desyncs on a non-null `importanceReasonComponent`). Per `ProcessList.fillInProcMemInfoLOSP`:
   - the only flag ACOS reports is `FLAG_HAS_ACTIVITIES` (1<<2), set while the process owns a
     non-finished, non-destroyed activity (the synthetic fixture record never counts); bit 0 is
     `FLAG_CANT_SAVE_STATE`, not a foreground flag;
   - ACOS has no OOM adjuster, so the process state comes from what the host tracks: a started or
     resumed activity is `TOP` (importance 100), a started or bound service of the package is
     `SERVICE` (300), otherwise `CACHED_ACTIVITY` (still has an activity) or `CACHED_EMPTY` (both 400);
   - `isFocused` only for the process owning the resumed activity (top app);
   - the caller is found by its kernel pid, falling back to the primary process only when the pid
     is 0; an unknown non-zero pid gets the default-constructed `RunningAppProcessInfo` (AOSP
     `if (proc != null)` leaves `outState` untouched), never another process's data.

## Review follow-ups (PR #45)

1. Flags: `1 | 4` was wrong (bit 0 is `FLAG_CANT_SAVE_STATE`); only `FLAG_HAS_ACTIVITIES` is set.
2. Process state: finished, destroyed and fixture activities no longer count; backgrounded
   (stopped) processes are cached and unfocused; focus is for the top process only; unknown pids no
   longer fall back to the primary process. Tests in `tests/my_memory_state.rs`: fresh process,
   resumed, backgrounded, finished/destroyed, two processes (focus), unknown pid.
3. `LaunchMain.java`: `ensureRippleFields` resolves `RippleDrawable.setForceSoftware(boolean)`
   (field `mForceSoftware` as fallback). `STYLE_SOLID` is forced only after software forcing
   succeeded on that drawable; if neither is available the stock style is left alone and a single
   `ACOSLAUNCH MARK ripple-force-software unavailable` line is printed.
4. `parcelable.rs`: `FieldOp::StaticComponentName` models both forms (null: one null String16;
   non-null: package + class). `tests/k2_r3.rs` round-trips a non-null component and asserts all 16
   fields decode.

## Results (final build of this branch)

pass: `a11y-probe` (15 steps), `jobs-offline-sync` (15), `refapp-bubble-overlay` (28),
`refapp-word-lookup` (64). Regression sample, pass: `refapp-settings`, `refapp-bubble`, `refapp-home`,
`counter`, `todo-list`. Negative twins, non-pass as declared: `negative/a11y-names-wrong` fail,
`negative/refapp-settings-wrong` fail, `negative/jobs-run-unsatisfied-wrong` fail,
`negative/jobs-off-wrong` error (`INVALID_ARGUMENT`, its declared `expect_error`).

Unit tests (`cargo test --no-fail-fast -p acos-services -p acos-art --lib --tests`, fixtures
built, first pass): 1330 passed, 2 failed. Both failures reproduce identically on unmodified `origin/main`:
`acos-art cleanup::guest_cannot_overwrite_boot_art_or_the_classpath` (the derived `classpath` input
hash changes during the canary run) and `acos-services apk_facts_cache::cache_matches_fresh_reads_and_invalidates_on_change`
(needs `dialogs-menus.apk` from `tools/build/build-dogfood-apps.sh`). Not touched here. New tests: two in
`spike_net`, `tests/k2_r3.rs::running_app_process_info_has_the_image_field_order`, and
`tests/my_memory_state.rs` (2).

After the review follow-ups: `refapp-bubble-overlay` (28 steps), `refapp-word-lookup` (64),
`refapp-bubble` (14) and `a11y-probe` (15) pass; `my_memory_state` (6), `k2_r3` (5), `parcelable`
(15), `w28_intent_filter`, `displayinfo_api34` and the `spike_net` unit tests pass; `check-layout` ok.
