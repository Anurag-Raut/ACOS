# V0.12.0 last gaps handoff

## Summary

| Item | Result | Evidence |
|---|---|---|
| 1. Fossify folder picker | Done | Host-backed `com.android.externalstorage.documents` provider serves tree and document URIs only inside selected shared-storage trees. Selected trees and URI grants persist across `session reset --scope task`. `storage-tree-picker` passes; its negative twin fails with `ASSERTION_FAILED`. Fossify starts 5/5 and records, saves and plays a file after tree selection; a second recording after task reset uses the persisted tree. |
| 2. Conversations ARM SIGSEGV | Done | `NativeAllocationRegistry.applyFreeFunction` now runs the ARM guest callback through `libndk_translation.so` `GuestCall` instead of calling an ARM pointer from x86_64. `guest-free-callback` passes; its negative twin fails with `ASSERTION_FAILED`. Conversations starts 5/5 with no crash. |
| 3. Featherline first traversal | Done | The add reply sets `ADD_FLAG_APP_VISIBLE`, so a visible window draws on its first traversal. The short skipped-traversal budget applies only to visibility skips; app-postponed pre-draws wait for the normal startup deadline. `traversal-first-visible` and `traversal-delayed-predraw` pass; both negative twins fail with `ASSERTION_FAILED`. Featherline starts 5/5. |
| 4. Hoop Draw second observation | Done | A window with no recorded draw binds the newest drawn UI layer of the window. The first-frame budget default is 10000 ms for slow native renderers. `traversal-surface-swap` passes; its negative twin fails with `ASSERTION_FAILED`. Hoop starts 5/5; all observations return a meaningful frame and the tap settles. |
| 5. TypeAssist accessibility settings | Done | `ACTION_ACCESSIBILITY_SETTINGS` opens the Settings accessibility screen. The fixture service appears with its real state, and the switch binds and unbinds it. `findFocus` and `focusSearch` are relayed. `a11y-settings-toggle` passes; its negative twin fails with `ELEMENT_NOT_FOUND`. TypeAssist starts 5/5 and the accessibility switch toggles on. |
| 6. iyox serial | Done | `device_identifiers` answers `getSerial` and `getSerialForPackage` with `"unknown"`, like stock Android without `READ_PRIVILEGED_PHONE_STATE`. `device-id-serial` passes; its negative twin fails with `ASSERTION_FAILED`. iyox starts 5/5. |
| Tests | Pass | `acos-art` 471 passed, 0 failed, 1 ignored. `acos-services` 1860 passed, 0 failed, 3 ignored. `acos-wm` 128 passed, 0 failed. `acos-protocol` 186 passed, 0 failed. `acos-mcp` 204 passed, 0 failed, 2 ignored. `acos-cli` 639 passed, 0 failed, 32 ignored. Doc tests 21 passed, 0 failed. Layout check ok. |
| Scenarios | Pass | 27 positive scenarios pass. 23 negative twins fail as expected: 19 verdict failures and 4 verify-level refusals. |
| x86_64 start time | No regression | 10 baseline and 10 final launches of x86_64 `hello-jni` all pass. Wall median 273 ms before, 276 ms after. |

## Item 1: Fossify folder picker

- Root cause: the ACOS system image (`art-v0110`) has no stock `ExternalStorageProvider` APK. `ACTION_OPEN_DOCUMENT_TREE` was refused and no provider served `com.android.externalstorage.documents`.
- Fix:
  - `crates/acos-services/src/external_storage.rs` adds a host-backed `ExternalStorageProviderService`. It runs in the Session Controller with no guest process and attaches only when queried.
  - The provider serves queries, opens, creates, renames and deletes only inside selected trees. It rejects traversal document IDs.
  - `picker_provider.rs` registers selected trees. `uri_grants.rs` stores URI grants. Both persist in `.acos-picker-trees.json` and `.acos-uri-grants.json` across `session reset --scope task`.
  - `intents.rs` captures `ACTION_OPEN_DOCUMENT_TREE`. `launch.rs` adds the `intents` `pick_tree` control. `capability_prompts.rs` names the folder prompt.
  - `parcelable.rs` adds the three `android.net.Uri` subclass specs.
- Tests:
  - Unit tests: `parses_tree_and_document_uris`, `rejects_traversal_doc_ids`, `tree_registry_enforces_tree_roots`, and picker/URI grant tests.
  - Scenarios: `storage-tree-picker` passes; `negative/storage-tree-picker-wrong` fails with `ASSERTION_FAILED`. `storage-picker-family` passes; `negative/storage-picker-family-wrong` fails with `ASSERTION_FAILED`.
- Real app:
  - Fossify starts 5/5.
  - In Fossify, `Download` is on the app's restricted list and takes a direct path. Selecting `Documents` or `Music` opens `ACTION_OPEN_DOCUMENT_TREE` (request code 1003).
  - `pick_tree {"path":"Documents"}` returns `content://com.android.externalstorage.documents/tree/primary%3ADocuments`.
  - The app takes the persistable grant, records an `.m4a` file in `@shared/volume/Documents`, saves it, and the Player tab shows the title and advances playback time.
  - After `session reset --scope task`, a second recording writes a new `.m4a` file without a folder prompt.
  - Full flow result: 5/5 runs return `ok=true` with no errors. Each run records a first `.m4a` file, plays it, resets the task, and records a second `.m4a` file without a folder prompt.

## Item 2: Conversations ARM SIGSEGV

- Root cause: `NativeAllocationRegistry.applyFreeFunction` called an ARM guest callback pointer directly from x86_64. The GC cleaner thread (`ReferenceQueueDaemon`) then crashed in `libconscrypt_jni.so` at offset `0x25106c`.
- Fix:
  - `crates/acos-art/shim/render_shim.c` registers a host JNI `applyFreeFunction`. It checks whether the callback address is executable. For an ARM guest callback, it resolves `libndk_translation.so` and calls `GuestCall::AddArgInt64` and `GuestCall::RunVoid`.
  - `RenderNat.installGuestFreeFunction` registers the native method. `LaunchMain.main` installs it when `ACOSLAUNCH_TRANSLATED=1` and logs `ACOSLAUNCH MARK guest-free-function installed`.
  - Shared-artefact isolation: `build_driver` and `build_launch_guest` build in private cache staging. `SecondaryShared` binds `guest_dex` at `/data/app/launch-guest/classes.dex`. `app.rs` and `lib.rs` return the staged path.
- Tests:
  - Unit/integration tests: `crates/acos-art/tests/guest_free_native.rs` and `tests/native/guest_free_test.c`.
  - Scenario: `guest-free-callback` passes; `negative/guest-free-callback-wrong` fails with `ASSERTION_FAILED`.
- Real app: Conversations starts 5/5 with no crash.

## Item 3: Featherline first traversal

- Root cause: ACOS did not set `ADD_FLAG_APP_VISIBLE` in the `addToDisplay` reply. `ViewRootImpl` therefore saw `mAppVisible=false` on its first traversal and skipped the draw (`view_not_visible`). The short skipped-traversal budget also treated app-postponed pre-draws as visibility failures.
- Fix:
  - `crates/acos-wm/src/wms.rs` adds `ADD_FLAG_APP_VISIBLE = 0x2`. `window_session.rs::add_result_code` ORs it into `ADD_OKAY` for an added window.
  - `launch.rs` adds `skipped_traversal_fails_fast`. Only `traversal:view_not_visible` and `traversal:not_visible` use the 2000 ms short budget. App-postponed pre-draws wait for the normal startup deadline.
- Tests:
  - Unit test: `an_app_postponed_predraw_draw_is_not_the_short_visibility_budget`.
  - Window session tests assert the new add result flag.
  - Scenarios: `traversal-first-visible` and `traversal-delayed-predraw` pass; both negative twins fail with `ASSERTION_FAILED`.
- Real app: Featherline starts 5/5.

## Item 4: Hoop Draw second observation

- Root cause: when a window had no recorded draw (the listeners missed the draw, or the current `Surface` never queued one), `LaunchMain.windowDrawJson` set `surface_ns` to the current time and the controller looked only at the exact replaced layer. The next observation then failed with `window-undrawn`. Slow native renderers also hit the 5000 ms first-frame budget.
- Fix:
  - `LaunchMain.windowDrawJson` leaves `surface_ns` at 0 when the root has no recorded draw.
  - `surface_client.rs::window_surface_drawn_layer` picks the newest drawn UI layer from the replaced index.
  - `window_bind.rs::window_frame` uses that fallback only when `queued == 0`, `!pending` and `surface_ns == 0`.
  - `crates/acos-cli/src/engine/art.rs` raises the `ACOS_ART_FIRST_FRAME_MS` default from 5000 ms to 10000 ms. `docs/MCP.md` is updated.
- Tests:
  - Unit test: `a_window_without_a_recorded_draw_binds_its_newest_drawn_ui_layer`.
  - Scenario: `traversal-surface-swap` passes; `negative/traversal-surface-swap-wrong` fails with `ASSERTION_FAILED`.
- Real app: Hoop starts 5/5. Each run has three observations after launch and one after a tap; all return `ok=true` with a meaningful frame. The tap settles with `content-stable`.

## Item 5: TypeAssist accessibility settings

- Root cause: `android.settings.ACCESSIBILITY_SETTINGS` raised `ActivityNotFoundException`.
- Base state: the base branch already had the Settings accessibility screen and the `system.settings` auto-attach. This change does not claim to add that screen.
- Fix:
  - `fixtures/apps/settings` adds the `settings_a11y_switch` id.
  - `fixtures/apps/settings-probe` adds a probe button, an accessibility service and its metadata.
  - `crates/acos-services/src/a11y_bind.rs` relays `findFocus` and `focusSearch` (interaction codes 4 and 5, connection codes 6 and 7).
- Tests:
  - Unit test: `find_focus_and_focus_search_are_relayed_with_the_interaction_codes`.
  - Scenario: `a11y-settings-toggle` passes; `negative/a11y-settings-toggle-wrong` fails with `ELEMENT_NOT_FOUND`.
- Real app: TypeAssist starts 5/5. On the first start, the accessibility screen shows the title `Accessibility` and the fixture service, and the switch changes from unchecked to checked.

## Item 6: iyox serial

- Root cause: `IDeviceIdentifiersPolicyService` was missing, so the binder was null and `getSerialForPackage` returned null.
- Fix:
  - `crates/acos-services/src/extras.rs` adds `DeviceIdentifiersService`. It answers `getSerial` and `getSerialForPackage` with `"unknown"` (`Build.UNKNOWN`), matching stock Android for an app without `READ_PRIVILEGED_PHONE_STATE`.
  - `registry.rs` registers `device_identifiers`. `docs/MODULES.md` is regenerated.
- Tests:
  - Unit test: `crates/acos-services/tests/device_identifiers_service.rs`.
  - Scenario: `device-id-serial` passes; `negative/device-id-serial-wrong` fails with `ASSERTION_FAILED`.
- Real app: iyox starts 5/5.

## Tests

Fresh logs from this run:

| Command | Result |
|---|---|
| `cargo test -p acos-art` | 23 bins, 471 passed, 0 failed, 1 ignored |
| `cargo test -p acos-services` | 157 bins, 1860 passed, 0 failed, 3 ignored |
| `cargo test -p acos-wm` | 9 bins, 128 passed, 0 failed, 0 ignored |
| `cargo test -p acos-protocol` | 8 bins, 186 passed, 0 failed, 0 ignored |
| `cargo test -p acos-mcp -- --test-threads=1` | 22 bins, 204 passed, 0 failed, 2 ignored |
| `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-cli` | 42 bins, 639 passed, 0 failed, 32 ignored |
| Doc tests (rule 5) | 4 bins, 21 passed, 0 failed, 0 ignored |
| `tools/verify/check-layout.sh` | `check-private: ok`, `check-layout: ok` |

Notes:

- `acos-mcp` tests run with `--test-threads=1` to avoid an `ETXTBSY` flake.
- `acos-cli` needs `ACOS_ALLOW_ART_SKIP=1` for the prereq-gated live hostile test. Without it, that opt-in test fails by design because `ACOS_S8_LIVE_HOSTILE=1` is unset. With it, the run reports one counted skip and all 42 bins pass.
- `negative/arm64-missing-translator` requires `ACOS_ART_SYSROOT` to point at a sysroot without `libndk_translation.so`. The main scenario run did not set it, so the launch passed and the negative reported `INTERNAL`. A separate run with a shadow sysroot without the translator returned `UNSUPPORTED_ABI` as expected.

## Scenarios

All 50 scenarios ran on the final debug build with fresh output:

- 27 positive scenarios pass.
- 23 negative twins fail as expected:
  - 19 verdict failures: 18 `ASSERTION_FAILED` and 1 `ELEMENT_NOT_FOUND`.
  - 3 verify-level refusals with no verdict file: `arm64-crash` (`APP_CRASHED`), `split-archive-traversal` (`APK_ARCHIVE_UNSAFE`), `split-arm-only` (`UNSUPPORTED_ABI`).
  - `arm64-missing-translator` returned `UNSUPPORTED_ABI` in the separate shadow-sysroot run.

## Real apps

Fresh runs on the final debug build:

| App | Starts | Result |
|---|---|---|
| Fossify Voice Recorder | 5/5 | Launch and observe pass. Full tree, record, save, play and restart flow: 5/5 `ok=true`. |
| Conversations | 5/5 | Launch and observe pass, no crash. |
| Featherline | 5/5 | Launch and observe pass. |
| Hoop Draw | 5/5 | Launch and observe pass; all follow-up observations pass with meaningful frames; tap settles. |
| TypeAssist | 5/5 | Launch and observe pass; accessibility screen and switch toggle pass on the first start. |
| iyox Wormhole | 5/5 | Launch and observe pass. |

## x86_64 start time

`hello-jni.apk` (x86_64) was launched 10 times on baseline `4b98b14c2` and 10 times on the final release build, with 1 discarded warmup each. Each launch used a fresh session and the same runtime directory.

| Build | Outcomes | Wall ms median (mean) | ABI |
|---|---|---:|---|
| Baseline `4b98b14c2` | 10/10 ok | 273 (272.0) | `x86_64`, `translated=false` |
| Final | 10/10 ok | 276 (279.9) | `x86_64`, `translated=false` |

The 3 ms median difference is launch noise.

## Commits

- `953285b32` feat: serve ACTION_OPEN_DOCUMENT_TREE with ExternalStorageProvider
- `920cf8891` fix: dispatch translated guest free callbacks through ndk_translation
- `a811fcc40` fix: mark added windows visible and bind the newest drawn layer
- `4aac2b404` feat: list installed accessibility services in Settings
- `7feb487ba` feat: answer IDeviceIdentifiersPolicyService serial queries with unknown
- Report commit: `results/handoff/V012-LAST-GAPS/REPORT.md`
