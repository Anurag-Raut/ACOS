# V090-W2 — missing Android calls + provider resource authorities

Branch: `v090/w2-compat-calls` · Base: `aa580b552` (`origin/release/0.9.0`)

## Summary

| # | Item | Status | Fix | Unit test | Positive scenario | Negative twin |
|---|---|---|---|---|---|---|
| 1 | `IWindowManager.getWindowInsets` (113) | done | `WmsService` returns `Bool(true)` + real `InsetsState` for focused window, falling back to reference state; unknown display id is `BadRequest`; new `RoundedCorner` parcelable spec | `wms::get_window_insets_returns_the_display_insets_state` | `w2-get-window-insets.yaml` pass | `negative/w2-get-window-insets-wrong.yaml` fail `ASSERTION_FAILED` |
| 2 | `IUserManager.getProfileType` (70) | done | empty string for primary user, `null` for unknown user id | `user_manager_honesty::unknown_user_is_not_reported_unlocked` + test expansion | `w2-get-profile-type.yaml` pass | `negative/w2-get-profile-type-wrong.yaml` fail `ASSERTION_FAILED` |
| 3 | `IActivityTaskManager.getAppTasks` (38) + `IAppTask` | done | real per-package `AppTaskService` binders (`IAppTask`): `finishAndRemoveTask`, `getTaskInfo` (custom 51-field `RecentTaskInfo` parcel), others honest `EX_UNSUPPORTED_OPERATION`; missing/removed task `EX_ILLEGAL_ARGUMENT`; task lifecycle removal | `tests/app_tasks.rs` | `w2-get-app-tasks.yaml` pass | `negative/w2-get-app-tasks-wrong.yaml` fail `ASSERTION_FAILED` |
| 4 | `TaskDescription.icon` parcelable | done | wired `Icon` codec (`FieldOp::Icon`) instead of unsupported; existing resource/URI/data icon handling reused | `parcelable::task_description_round_trips_a_resource_icon` | `w2-task-description-icon.yaml` pass | `negative/w2-task-description-icon-wrong.yaml` fail `ASSERTION_FAILED` |
| 5 | provider authority `@string` refs | done | `Apk::manifest` loads `resources.arsc` when manifest uses component string refs; manifest authority attributes resolve `@string` through resources; unresolved stays absent | `acos-apk` `provider_authorities_references_resolve_against_resource_table` (+ resource-gated parser tests) | `w2-provider-string-authority.yaml` pass | `negative/w2-provider-string-authority-wrong.yaml` fail `ASSERTION_FAILED` |
| all | combined probe fixture | done | `fixtures/apps/compat-calls-probe` (`dev.acos.fixtures.compatcalls`) built by `tools/build/build-apps.sh` | — | `w2-compat-probe.yaml` pass | per-item negative twins |

## Changes

- `crates/acos-services/src/wms.rs`: `getWindowInsets` transaction (code 113). Checks display id (mismatch -> `ServiceError::BadRequest`), returns `Bool(true)` and a present `InsetsState` from focused window state or reference state, with 1080x2400 screen/display frame. Added parse test.
- `crates/acos-services/src/declared.rs`: `UserService` `getProfileType` (code 70): empty string for primary user id (`state.user_id`), `null` for unknown user.
- `crates/acos-services/src/atms.rs`: `getAppTasks` returns package-scoped real task binders; `AppTaskService` dynamic binder node (`android.app.IAppTask`) implements code 1 `finishAndRemoveTask`, code 2 `getTaskInfo`, codes 3–5 `EX_UNSUPPORTED_OPERATION`; absent/removed task returns `EX_ILLEGAL_ARGUMENT`. Added task lifecycle removal (`remove_task` drops AMS task/activity entries and marks records finished); `RecentTaskInfo` writer. `getDisplayId` and `setTaskDescription` after-`onCreate` calls adopt unknown guest tokens so fixture/apps calling `getAppTasks` during `onCreate` see a real task/activity record.
- `crates/acos-services/src/parcelable.rs`: `TaskDescription.icon` uses `FieldOp::Icon`; added `RoundedCorner` `ParcelableSpec` (4 ints); custom `RecentTaskInfo` parcel writer/reader (`RECENT_TASK_INFO_FIELDS`, 51 fields) plus `read_payload` support for `RECENT_TASK_INFO_CLASS`.
- `crates/acos-apk/src/manifest.rs` + `crates/acos-apk/src/apk.rs`: `attr_string_resolved` resolves manifest string attributes through `resources.arsc`; `has_component_string_reference` gates loading resources in `Apk::manifest` only when needed (avoids changing unrelated manifest parses). Provider `authorities` now resolves `@string/...`.
- Tests: new `crates/acos-services/tests/app_tasks.rs`; additions in `crates/acos-services/tests/parcelable.rs` and `user_manager_honesty.rs`; `acos-apk` manifest unit tests.
- Fixture: `fixtures/apps/compat-calls-probe/` (MainActivity, ProbeProvider, manifest with `@string` authority, drawable icon, layout); added `build_apk compat-calls-probe` in `tools/build/build-apps.sh`.

## Scenario results

All runs: `tools/art-runtime/run-exclusive.sh --task <id> -- tools/guard/guarded.sh --mem 12G --time 600 -- .cache/target/debug/acos verify --engine art <scenario.yaml>`.

| Scenario | Result |
|---|---|
| `scenarios/w2-compat-probe.yaml` | pass |
| `scenarios/w2-get-window-insets.yaml` | pass |
| `scenarios/w2-get-profile-type.yaml` | pass |
| `scenarios/w2-get-app-tasks.yaml` | pass |
| `scenarios/w2-task-description-icon.yaml` | pass |
| `scenarios/w2-provider-string-authority.yaml` | pass |
| `scenarios/negative/w2-get-window-insets-wrong.yaml` | fail, `ASSERTION_FAILED` |
| `scenarios/negative/w2-get-profile-type-wrong.yaml` | fail, `ASSERTION_FAILED` |
| `scenarios/negative/w2-get-app-tasks-wrong.yaml` | fail, `ASSERTION_FAILED` |
| `scenarios/negative/w2-task-description-icon-wrong.yaml` | fail, `ASSERTION_FAILED` |
| `scenarios/negative/w2-provider-string-authority-wrong.yaml` | fail, `ASSERTION_FAILED` |
| regression `scenarios/rel3p-pms-parcel.yaml` | pass |
| regression `scenarios/w7-insets-report.yaml` | pass |

## Real-app re-tests

APKs from `/home/Qui/Projects/acos/.cache/compat-apks/` (not committed). Launched with `.cache/target/debug/acos launch --engine art --json`, destroying session `s_cli` between launches. Before -> after:

| App | APK | Before (reported) | After this workstream |
|---|---|---|---|
| Breezy Weather | `org.breezyweather_60202.apk` | `getProfileType` crash | launch pass |
| Tusky | `com.keylesspalace.tusky_145.apk` | `TaskDescription.icon` crash | launch pass |
| NewPipe | `org.schabi.newpipe_1017.apk` | `getAppTasks` crash | advances past `getAppTasks`; `APP_CRASHED` RuntimeException starting MainActivity: NPE `BatteryManager.getIntProperty(int)` on null |
| Material Files | `me.zhanghai.android.files_40.apk` | provider authority crash / package init | advances past provider/init; `APP_CRASHED` SecurityException: `Permission denied` at `InetAddress.getLocalHost` / `Inet6AddressImpl.lookupHostByName` |
| Aves | `deckers.thibault.aves.libre_18804.apk` | `getWindowInsets` crash | advances past `getWindowInsets`; `blocked` `PLACEHOLDER_CONTENT` (window skeleton only, 138 traversals / 1662 ms) |
| FluffyChat | `chat.fluffy.fluffychat_3580.apk` | `getWindowInsets` crash | advances past `getWindowInsets`; `APP_CRASHED` exit 139 SIGSEGV before first live frame |

Post-launch `observe --apk` on Breezy/Tusky returned `unsupported UNSUPPORTED_BACKEND` (`bind_application` stage reached, no completed frame); subsequent `tap` returned `SESSION_NOT_FOUND`, so the "1 tap" observe check could not be completed through that session path.

## Verification commands

```bash
source tools/dev/agent-env.sh
export CARGO_TARGET_DIR="$PWD/.cache/target"
unset TMPDIR
cargo test -p acos-apk --lib
cargo test -p acos-services --lib
cargo test -p acos-services --test parcelable --test app_tasks --test user_manager_honesty
cargo test -p acos-mcp --test docs --test guide --test documentation_args
cargo test -p acos-services --test modules_doc
tools/verify/check-layout.sh
```

Results: `acos-apk --lib` 40 passed; `acos-services --lib` 445 passed; scenario tests 3/16/1 passed; doc tests passed; `check-layout: ok`.

## Notes / decisions

- API-34 DEX/AIDL layouts treated as authoritative over the cached AOSP tree where they differ.
- `TaskDescription.icon`: Tusky's icon is handled by the existing `Icon` codec (resource/URI/data). Bitmap icon payloads remain a structured unsupported path rather than a guessed decode.
- `getWindowInsets` frame geometry uses display 1080x2400 (scenario config) and reports `sources=present`, `consumed=true`.
- `getAppTasks` returns real task state even when called during `onCreate`: `getDisplayId` and `setTaskDescription` handlers adopt guest activity tokens when the record does not yet exist. Finished/removed task records are hidden from lookup so repeat `getTaskInfo` fails honestly.
- `@string` provider authorities only trigger `resources.arsc` loading when the manifest actually contains component string references; unresolved authorities stay absent (no fabricated authority).
- Docs/generated docs were not affected (no MCP schema or module docs change); no stock-phone adb comparison was performed because the local fixture/scenarios exercised the answers.
- Nothing from `.cache/`, `fixtures/build/`, or real-app artifacts is committed.
