# ACOS v0.9.0 W5 — What an app sees when an optional module is off

Branch: `v090/w5-modules-when-off`  
Date: 2026-12-16  
Owner decision: ADR-0029 amendment A-c (2026-12-16)

## Summary

| Area | Result |
|---|---|
| Off hardware modules answer like a stock phone without the hardware | Pass — registered off nodes for `auth`/`fingerprint` (`NO_HARDWARE`, false, empty), `usb`/`midi` (empty device lists/null info), `media.camera` (empty camera id list); remaining unattached names stay honest tombstones |
| Launch auto-attach | Pass — `system.permissions: real` when the APK manifest declares a dangerous permission; `webview: real` when the APK has feature `android.software.webview` or DEX references `android.webkit.WebView`; explicit `off`/any spec always wins; launch reply carries `"auto": "<reason>"` |
| Missing system APK refusal | Pass — pre-guest `SYSTEM_APK_MISSING` names module, package, resolved missing file and staging command; also surfaced on interactive `ready` |
| Docs/contracts | Pass — ADR-0029 amendment, `AGENT_GUIDE.md`, regenerated `MODULES.md`, `ERROR_CODES.md`, capabilities status/doc text, glossary/overview/capability-prompts docs, explorer counts/concept note |
| Fixture/scenario acceptance | Pass — positive + negative twins for off no-hardware, auto-attach permissions, auto-attach webview; explicit `off` wins; missing system APK |
| Regression | Pass — perm dialog, webview probe/auto-attach, counter, tail scenarios, Gaten release scenario |
| Real apps | Fossify Gallery passes launch to its gallery UI; Joplin gets past the WebView-provider blocker to a new first failure at `WebSettings.setBuiltInZoomControls(true)` |

## Implementation

- **Off-node model (`module.rs`)**: `Module::off_nodes() -> Vec<OffNode>` replaces the single off-node hook. `ModuleRegistry` tracks installed off nodes, removes a module's off node/tombstone before attaching it, clears `auto`, and restores the off node (or tombstone) on detach. `provided_names()` includes off-node names. `ModuleSpec` carries an internal `auto: Option<String>` that serializes as `"auto"`; JSON input still rejects unknown keys.
- **No-hardware answers**:
  - `modules/biometric.rs`: `auth` answers `BIOMETRIC_ERROR_NO_HARDWARE` (12) through `canAuthenticate`; `fingerprint` reports `isHardwareDetected=false`, `hasEnrolledFingerprints=false`, and an authenticate error with no hardware. Attached `real` behavior is unchanged.
  - `modules/tail_stubs.rs`: `hw.usb` and `hw.midi` (`IUsbManager`, `IMidiManager`) off nodes answer empty device lists and null device info; `hw.nfc`/`hw.bluetooth`/`net.wifi` remain honest `Null` gaps.
  - `modules/camera.rs`: `media.camera` off node reports no cameras; no camera HAL crash.
  - Gaps report marks these as `"off_node"`, `aosp: "no_hardware"`.
- **Auto-attach (`modules/auto_attach.rs`, called from `acos-art/src/launch.rs`)**:
  - Dangerous permissions are detected from `PermissionStore::is_dangerous` and app-declared `<permission>` entries with base protection `0x1` for each `<uses-permission>`; reason `"manifest declares <permission>"`.
  - WebView is detected from manifest feature `android.software.webview` or raw DEX descriptors `Landroid/webkit/WebView;`, `WebViewClient`, `WebChromeClient`, `WebSettings`; reason `"dex references android.webkit.WebView"`.
  - Auto specs are appended only when `services` has no spec for that module id, so an explicit `off` (or any explicit profile) always wins. `verdict_modules()` and `status_json()` expose `auto`.
  - Lean launch reply (`acos-cli/src/engine/serve.rs`) preserves `"auto"` on compact module rows.
- **Missing system APK (`module::missing_system_apk`, `acos-art/src/launch.rs`)**:
  - Preflight runs after APK artifact staging and before extras/guest boot for every `Profile::Real` spec with `system_apps`; a missing `com.android.permissioncontroller` or `com.android.webview` provider returns `SYSTEM_APK_MISSING` (`ErrorCode::SystemApkMissing`, class unsupported, retryable false) with `module`, `package`/`app`, `missing_apk`, `staging`. Interactive serve `ready` line includes the same details. Protocol schemas regenerated.
- **Fixture**:
  - `fixtures/apps/tail-probe` declares dangerous permission `USE_FINGERPRINT` (needed for auto-attach in tail fixture); `showBiometric` logs `isHardwareDetected`/`hasEnrolledFingerprints` before `canAuthenticate`.
  - Updated existing tail scenarios/negative twin to `BIOMETRIC canAuthenticate=NO_HARDWARE`; gave tail scenarios explicit `system.permissions: off` where they intentionally test no module attached.

## Docs updated

- `docs/internals/decisions.md`: ADR-0029 amended 2026-12-16 (off nodes, launch auto-attach with reasons and explicit override, `SYSTEM_APK_MISSING`, core + 32 attachable modules).
- `docs/AGENT_GUIDE.md`: auto-attach explanation, `SYSTEM_APK_MISSING` error row, limits text.
- `docs/MODULES.md`: regenerated via `cargo run -p acos-services --example gen-modules-docs > docs/MODULES.md`.
- `docs/ERROR_CODES.md`: `SYSTEM_APK_MISSING` row.
- `crates/acos-services/src/module.rs`: generated status/capability JSON documents `auto_attach` rules and explicit override; docs text includes auto-attach and off nodes.
- `crates/acos-services/src/capability_prompts.rs`, `docs/CAPABILITY_PROMPTS_PLAN.md`: capability-prompt docs now state launch auto-attach is the only automatic exception and explicit `off` wins.
- `docs/internals/glossary.md`, `docs/internals/overview.md`, `docs/explorer/explorer.html`: module counts updated to 32 optional/33 total (`hw.midi` added) and concept-level auto-attach/off-node/SYSTEM_APK_MISSING note; app-data JSON validated.

## Tests run

| Test target | Result |
|---|---|
| `cargo test -p acos-services --lib --test w5_modules_when_off --test tail_modules --test module_kit --test camera_module --test keystore_module --test modnotif2_permissions` | Pass (450 lib tests + integration tests; `w5_modules_when_off` 5 tests) |
| `cargo test -p acos-services --lib` (module registry/off-node/auto-attach unit tests) | Pass |
| `cargo test -p acos-services --test modules_doc` | Pass |
| `cargo test -p acos-protocol` | Pass |
| `cargo test -p acos-art --lib` | Pass (282 passed, 1 ignored) |
| `cargo test -p acos-cli --bin acos` | Pass (416 passed) |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | Pass (`documentation_args` 4, `guide` 14; docs binary passed) |
| `tools/verify/check-layout.sh` | Pass |

## Scenarios

New/updated scenarios committed:

| Scenario | Observed outcome |
|---|---|
| `scenarios/hw-biometric-off.yaml` | Pass — `canAuthenticate=NO_HARDWARE`, fingerprint false/not enrolled, Authenticate error code 12 |
| `scenarios/negative/hw-biometric-off-wrong.yaml` | Expected fail — `ASSERTION_FAILED` against `NO_HARDWARE` |
| `scenarios/auto-attach-permissions.yaml` | Pass — no `services:`; `system.permissions` auto-attached `real` with `auto: "manifest declares android.permission.CAMERA"`; real Allow dialog grants CAMERA + ACCESS_FINE_LOCATION |
| `scenarios/negative/auto-attach-permissions-wrong.yaml` | Expected fail — `ASSERTION_FAILED` asserting ungranted state |
| `scenarios/auto-attach-explicit-off.yaml` | Pass — explicit `system.permissions: off` wins; `service_ctl state` returns `SERVICE_MODULE_REJECTED` |
| `scenarios/auto-attach-webview.yaml` | Pass — no `services:`; `webview` auto-attached `real` with `auto: "dex references android.webkit.WebView"`; WebSettings probe reports expected defaults |
| `scenarios/negative/auto-attach-webview-wrong.yaml` | Expected fail — `ASSERTION_FAILED` when explicit `webview: off`; defaults assertion never passes |
| `scenarios/missing-system-apk.yaml` | Expected `SYSTEM_APK_MISSING` — module `system.permissions`, package `com.android.permissioncontroller`, `missing_apk` path and staging instructions in details; status `unsupported`, retryable false |
| `scenarios/tail-detached.yaml`, `scenarios/tail-off-tombstones.yaml`, `scenarios/tail-biometric.yaml` | Pass |

Regression scenarios run:

| Scenario | Result |
|---|---|
| `scenarios/sysui1-permission-allow.yaml` (permission dialog) | Pass |
| `scenarios/webview-probe.yaml` | Pass |
| `scenarios/webview-settings.yaml` (earlier run after building `acos-webview`) | Pass |
| `scenarios/v2-art-counter.yaml` (counter) | Pass |
| `scenarios/gaten-home.yaml` (Gaten release APK default) | Pass — 14/14 steps |
| `scenarios/gaten-home.yaml --apk /home/Qui/Projects/acos/.cache/gaten/gaten-dev-f52df4f-x86_64-debug.apk` | Timed out at the Home `wait_for` (`Recently looked up`, 30 s) after the three onboarding Skip taps; repeatable twice, no crash, JS bundle evaluated. Same code path passes on the release APK, so this is fresh-debug-APK behavior rather than a W5 off-node/auto-attach failure; not fixed here. |

## Real apps

Commands ran with `acos launch --engine art --json` / a local non-committed verify scenario under `.cache`, using `/home/Qui/Projects/acos/.cache/compat-apks/`.

- **Fossify Gallery 1.14.3** (`org.fossify.gallery_50.apk`): **Pass** at launch — stages `process`, `activity_resumed`, `first_frame`; no `hw.biometric` tombstone crash and no missing-service crash. Launch reply shows `system.permissions` `real` auto-attached with `auto: "manifest declares android.permission.WRITE_EXTERNAL_STORAGE"`; `hw.biometric` stays off and answers the no-hardware path. First tree is the gallery UI (`Search folders`, empty-media placeholder). No new blocker at launch; deeper media-library browsing was not exercised.
- **Joplin 3.7.14** (`net.cozic.joplin_2097823.apk`): gets past the COMP-A blocker. Launch reply auto-attaches `system.permissions` `real` (`manifest declares android.permission.ACCESS_FINE_LOCATION`) and `webview` `real` (`dex references android.webkit.WebView`). Note list renders; tapping `Welcome to Joplin` reaches WebView creation and now fails at a **new first failure**: `java.lang.UnsupportedOperationException: ACOS WebView provider: WebSettings.setBuiltInZoomControls(true) cannot be honoured: the engine has no built-in zoom controls` from `com.android.webview.chromium.WebSettingsChromium.setBuiltInZoomControls` via `RNCWebViewManagerImpl.createViewInstance` → `APP_CRASHED` (`LOOPER_THREW`). This is a provider setting gap, not the old missing-`webview`/`WebViewFactory` blocker, and is left for a follow-up.

## Limitations / notes

- `hw.nfc`, `hw.bluetooth`, and `net.wifi` remain honest `Null` gaps (their managers already return absent/no-hardware through existing paths or are not hardware-safe to model); off nodes cover the modules listed in ADR-0029 amendment.
- Real-app tests were bounded to launch + first interaction; no new test suite was added beyond unit tests for auto-attach decision/no-hardware answers and the scenarios above.
- Fresh Gaten debug APK timeout documented above; release Gaten regression passes.
- No binaries, frames, logs, or verdict artifacts are committed; only source, docs, scenarios, fixture sources and this report.
