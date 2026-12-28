# V012 Package Installer

## Summary

| Area | Status | Key evidence |
|---|---|---|
| Review fixes 1-5 | Done | Commits `024580e91`, `f5a1f5524`, `a61565caf`, `f8e6018c6`, `cc79d62aa`. Reverse writes, async commit, manifest name checks, signature bindings, SDK checks and pid caching are in place. |
| Point 6: uninstall and update | Done | Commit `cd473e531`. Uninstall removes package data, grants, process state, jobs, alarms, notifications and shortcuts. Update keeps data and grants, deletes the old install folder, and sends AOSP broadcasts. |
| Point 7: preapproval check | Done | Commits `144e2db6b`, `cd473e531`. Commit checks package name and locale-aware label. Label check matches AOSP base-label lookup across base and split APKs. Icon needs no commit check per AOSP. |
| Point 8: update dialog and broadcasts | Done with no emulator rerun | Commit `cd473e531`, `342308bfb`. `FLAG_INSTALLED` selects the stock update dialog and button. Update broadcast sets, extras and order match AOSP `BroadcastHelper`. |
| Changed crate tests | Pass | `acos-apk` 87, `acos-binder-peer` 104, `acos-vm` 217, `acos-services` 1972, `acos-art` 479 passed. Exact counts and skips are in the test table. |
| Package installer scenarios | Pass | 11 of 11 `scenarios/package-installer-*.yaml` pass. `negative/package-installer-wrong.yaml` fails as expected with `ASSERTION_FAILED`. |
| F-Droid Organic Maps | Pass with fallback | F-Droid preapproval is rejected because the index label differs from the APK label. F-Droid falls back to user confirmation, and the install completes. See the store section. |
| Real APK signatures | Pass | 200 of 200 real APKs verify with the Rust verifier. Counts by scheme and key type are below. Zero real v1-only APKs occurred. |
| RustCrypto measurements | Done | Licence, build time and binary size measurements are below. |
| Open items | Listed | Emulator rerun, real v1-only APK absence, F-Droid label mismatch, shifted preapproval reason constants and earlier feature limits remain open. |

## Implementation

- `crates/acos-services/src/package_installer.rs`: `IPackageInstaller` and `IPackageInstallerSession` cover sessions, callbacks, delete observers, user confirmation, preapproval, uninstall and permission results. Runtime installs use `PmsState::install_prepared_extra_package`.
- `crates/acos-services/src/pms.rs`: installed packages use `manifest.application_flags_installed()`, which adds `FLAG_INSTALLED`. An update preserves prior granted permissions that the new manifest still requests.
- `crates/acos-services/src/apk_verify.rs`: the generic verifier supports v1, v2, v3 and v3.1 with RSA PKCS#1, RSA-PSS, ECDSA, DSA, fs-verity digests, v3 SDK selection, v3.1 proof-of-rotation and v1 rollback protection. A v1-only APK is refused when target SDK is 30 or more. Unknown algorithm IDs are skipped when a supported signature verifies. Tampered APKs return status 4, legacy -103, `INSTALL_PARSE_FAILED_NO_CERTIFICATES`, `pkg=null`.
- `crates/acos-services/src/package_installer.rs` and `crates/acos-art/src/launch.rs`: uninstall removes app data, `.device-protected` data, emulated storage, stale install folders, permission state, force-stops processes, clears stopped state and removes alarms, jobs, notifications and shortcuts. Uninstall sends `PACKAGE_REMOVED` to visible receivers and to the installer, `PACKAGE_REMOVED_INTERNAL` to `android`, `PACKAGE_FULLY_REMOVED` and `UID_REMOVED` to visible receivers. `UID_REMOVED` carries no package data. Extras match AOSP `BroadcastHelper` (`UID`, `DATA_REMOVED=true`, `SYSTEM_UPDATE_UNINSTALL=false`, `DONT_KILL_APP=false`, `USER_INITIATED=true`, `REMOVED_FOR_ALL_USERS=true`, no `REPLACING`).
- Update removes the old install generation after the new generation is ready. If no process owns the package, services delete the old folder at once. If a process exists, `PackageLifecycleEvent::Installed.old_install_dir` passes the folder to `SecondaryPool`, which deletes it when no guest uses the package. Update keeps app data and storage. Update sends `PACKAGE_REMOVED`, `PACKAGE_ADDED` and `PACKAGE_REPLACED` in that order to visible and installer receivers. `REPLACING=true` is set on all three. `DATA_REMOVED=false`, `DONT_KILL_APP=false`, `USER_INITIATED=true` and `REMOVED_FOR_ALL_USERS=false` match AOSP. `PACKAGE_REMOVED_INTERNAL` goes to `android`. `MY_PACKAGE_REPLACED` goes only to the updated package uid, with no data or extras.
- Preapproval commit checks the package name with message `PreapprovalDetails package {given} inconsistent with {staged}`. The label check first compares the installed label from PMS when the package exists. Otherwise it reads the base manifest application label resource id and resolves that id in each APK resource table. It checks splits from last to first and then the base APK, using the `PreapprovalDetails` locale. A mismatch returns status 1, legacy -110, `INSTALL_FAILED_INTERNAL_ERROR`, message `PreapprovalDetails label {label} inconsistent with app label`. Failure to open the base APK or read its manifest returns legacy -2 (`INSTALL_FAILED_INVALID_APK`) with message `Failure to obtain package info from APK files: ...`. Missing split resources return `INSTALL_FAILED_INVALID_APK` with `Failure to get resources from package archive ...`.
- `crates/acos-apk/src/arsc.rs`: `resolve_string_with_locale` resolves string resources for a locale such as `en_US` or `en-GB`. It scores exact language and country first, language only next, and default last. Reference chains keep the locale. Uppercase or lowercase letters and `-` or `_` separators are accepted.
- `crates/acos-art/src/launch.rs`: the per-session package installer config receives `app_data_root` and `storage_root`, so uninstall removes the real private and storage directories.
- User confirmation sends `STATUS_PENDING_USER_ACTION` to the stock installer. Deny returns status 3, legacy -115, `INSTALL_FAILED_ABORTED`. Accepted consent installs through the package manager path. Preapproval shows the stock `CONFIRM_PRE_APPROVAL` screen, returns preapproval status with `EXTRA_PRE_APPROVAL=true`, then installs on commit without a second prompt.
- `IAppOpsService` retains mode watchers and delivers `opChanged(int op, int uid, String package)`. The Settings fixture handles `android.settings.MANAGE_UNKNOWN_APP_SOURCES` with the `request_install_packages` switch.
- `ACTION_VIEW` and `ACTION_INSTALL_PACKAGE` with an APK content URI grant URI access to the stock installer and record the installer package.
- `crates/acos-vm/src/natives/fwk_conscrypt.rs`: `Mac::update(h, data)` disambiguates the trait method under feature unification. Commit `f9a0d9bd1`.
- `crates/acos-art/src/lib.rs`: two test package names now start with a letter after the dot (`com.acos.zygote.p{pid}`, `com.acos.fail.p{pid}`). Commit `344140c37`.

## AOSP evidence for points 7 and 8

- Update dialog: in stock `GooglePackageInstaller.apk`, `initiateInstall` treats `mAppInfo != null && (flags & FLAG_INSTALLED)` as an update. `startInstallConfirm` then shows `install_confirm_question_update` (`Do you want to update this app?`) and button `string/update` (`Update`). The owner reminder variant appears only when the update-owner label is non-empty and the reason is not `REMIND_OWNERSHIP`; the probe flow does not hit it. ACOS now sets `FLAG_INSTALLED` in `AppInfo`, and the update scenario observes the update question and button.
- Preapproval icon: `PackageInstallerSession.assertPreapprovalDetailsConsistentIfNeededLocked` (`PackageInstallerSession.java:4033`) checks only package name and label. AOSP uses `PreapprovalDetails.icon` for `SessionInfo.appIcon` (`PackageInstallerSession.java:1323`). ACOS already writes the preapproval icon into SessionInfo. No commit icon check is required.
- Update broadcasts: AOSP `BroadcastHelper` sends removed broadcasts, visible `PACKAGE_ADDED`, targeted installer `PACKAGE_ADDED`, visible `PACKAGE_REPLACED`, targeted installer `PACKAGE_REPLACED`, then targeted `MY_PACKAGE_REPLACED`. Extras on update are `REPLACING=true`, `DATA_REMOVED=false`, `DONT_KILL_APP` from install flags, `USER_INITIATED=true`, `REMOVED_FOR_ALL_USERS=false`. ACOS matches these sets and order. Probe logs show two deliveries for visible actions because the probe is both a visible receiver and the installer-targeted receiver; AOSP also sends both broadcasts.
- Uninstall broadcasts: AOSP sets `REPLACING` absent, `DATA_REMOVED=true`, `DONT_KILL_APP=false`, `USER_INITIATED=true`, `REMOVED_FOR_ALL_USERS=true`. ACOS matches and also sends `PACKAGE_FULLY_REMOVED`, `UID_REMOVED` and `PACKAGE_REMOVED_INTERNAL`.
- Async commit ordering: the async commit worker queues broadcasts before `send_install_status` and emits `onSessionFinished(true)` last. Delivery of the result Intent and callback still races with broadcast delivery across guest processes. Scenarios assert callback/result/broadcast presence without order where that race applies. The update scenario separately asserts ordered `PACKAGE_REMOVED` then `PACKAGE_ADDED` then `PACKAGE_REPLACED`.

## Acceptance evidence

All scenarios ran with the five-program release build (`acos-art`, `acos-cli`, `acos-mcp`, `acos-netd`, `acos-webview`). The final release build after the commit-flow reorder succeeded in 35.22 s with the shared target.

| Scenario | Result | Key evidence |
|---|---|---|
| `package-installer-install-start` | pass | `INSTALL_STATUS=0 legacy=1 pkg=dev.acos.fixtures.pkgtarget`; `INSTALL_SUCCEEDED`; `PACKAGE_ADDED replacing=false`; target starts with code 1, version 1.0, installer `dev.acos.fixtures.pkginstallerprobe`. |
| `package-installer-update` | pass | Dialog asks `Do you want to update this app?` with button `Update`. Second session returns `status=0 legacy=1`. Broadcast order is `PACKAGE_REMOVED replacing=true`, `PACKAGE_ADDED replacing=true`, `PACKAGE_REPLACED replacing=true`. Target restarts as code 2, version 2.0. |
| `package-installer-split` | pass | Base plus feature split installs code 3, version 3.0-split; target reports `splits=feat marker=SPLIT_FEAT_LOADED`. |
| `package-installer-uninstall` | pass | Confirmation dialog, `DELETE_SUCCEEDED`, `PACKAGE_REMOVED replacing=false`; state `ABSENT`; target start reports `NOT_FOUND`. |
| `package-installer-action-view` | pass | `ACTION_VIEW` installs through installer ownership; final installer is `com.google.android.packageinstaller`. |
| `package-installer-bad-signature` | pass | `INSTALL_STATUS=4 legacy=-103 pkg=null`; `INSTALL_PARSE_FAILED_NO_CERTIFICATES`; target `ABSENT`. |
| `package-installer-wrong-key` | pass | Update with another key fails `INSTALL_STATUS=5 legacy=-7 pkg=dev.acos.fixtures.pkgtarget`; `INSTALL_FAILED_UPDATE_INCOMPATIBLE`; version 1 stays installed. |
| `package-installer-abandoned-session` | pass | `ABANDONED sid=1 infoNull=true`; callback `finished:1:false`; a new session gets `sid=2`. |
| `package-installer-denied-consent` | pass | Cancel returns `INSTALL_STATUS=3 legacy=-115`; `INSTALL_FAILED_ABORTED`; target `ABSENT`. |
| `package-installer-missing-permission` | pass | `canRequestPackageInstalls` throws `SecurityException` with the AOSP message; uninstall throws `SecurityException`; commit without the installer app returns `UnsupportedOperationException`; no install. |
| `negative/package-installer-wrong` | fail as expected | Step 4 `assert_text` expected `INSTALL_STATUS=0` and observed `INSTALL_STATUS=4 legacy=-103 pkg=null`. Verdict is `ASSERTION_FAILED`. |
| `package-installer-store` | pass | `Pkg Store` stages the APK, requests preapproval (`status=-1` pending, `status=0` accepted), commits (`status=0`, `pkg=dev.acos.fixtures.pkgtarget`, `preapproval=false`), and shows `STATUS: INSTALLED`. |

Fixture sources: `fixtures/apps/pkg-target`, `fixtures/apps/pkg-installer-probe`, `fixtures/apps/pkg-installer-noperm`, `fixtures/apps/pkg-store`. Build assets stay local under `fixtures/build/`.

## Store evidence

Real F-Droid 2.0.3 (`org.fdroid.fdroid_2000053.apk`, SHA-256 `dac55a0d17b1edf7e7286b48cfbd70c7c52fbb32a00af062c68830a437c47959`) ran on ACOS and installed Organic Maps through its own UI.

| Step | Observed |
|---|---|
| Preapproval request | F-Droid logged `Requesting pre-approval for app.organicmaps...` and sent `CONFIRM_PRE_APPROVAL` to `com.google.android.packageinstaller`. F-Droid took the app label from its index metadata: `Organic Maps・Offline Map & GPS`. |
| Preapproval result | The installer broadcast failed with `INSTALL_FAILED_INTERNAL_ERROR: PreapprovalDetails label Organic Maps・Offline Map & GPS inconsistent with app label`. The APK manifest uses `@0x7f140031` (`string/app_name`), whose default value is `Organic Maps`. |
| Fallback | F-Droid logged `UserConfirmationNeeded` and `Requesting user confirmation for app.organicmaps`. A normal install confirmation with title `Organic Maps` appeared. |
| Completion | After tapping `Install`, F-Droid logged `User confirmation for app.organicmaps Installed(...)`. The final screen showed `Installed` and `Open`. |

This is a pass for the F-Droid install flow with fallback, not a preapproval success. The rejection is correct for AOSP: the index metadata label differs from the APK label. F-Droid tracks this index metadata gap in fdroidserver issue #1303. The repeatable local fixture `fixtures/apps/pkg-store` and scenario `package-installer-store` still pass the labels-matching preapproval path without network.

## Emulator comparison

The current environment has no attached emulator (`adb -P 5167 devices` returned no device), so this round did not rerun the emulator comparison. The table records the earlier `emulator-5700` (API 34) probe run and the repair status for each difference.

| Flow | ACOS | Earlier emulator run | Status |
|---|---|---|---|
| Install and start | `0/1`, `INSTALL_SUCCEEDED`, target starts | Same | No difference. |
| Update | `0/1`; dialog `Do you want to update this app?`, button `Update`; `PACKAGE_REMOVED` then `PACKAGE_ADDED` then `PACKAGE_REPLACED`, all with `REPLACING=true` | Dialog and button were as above; broadcasts had different extras and count | Repaired in `cd473e531` and `342308bfb`. Evidence is AOSP source plus the update scenario. No emulator rerun. |
| Split | `0/1`, `splits=feat marker=SPLIT_FEAT_LOADED` | Same | No difference. |
| Uninstall | `0/1`, `DELETE_SUCCEEDED`; `PACKAGE_REMOVED` plus `PACKAGE_FULLY_REMOVED` and `UID_REMOVED` per AOSP | Duplicate status message | ACOS sends one clean status message and the AOSP broadcast set. No emulator rerun. |
| Denied consent | `3/-115`, `INSTALL_FAILED_ABORTED` | Same | No difference. |
| Bad signature | `4/-103`, `pkg=null`, `INSTALL_PARSE_FAILED_NO_CERTIFICATES` | Same | No difference. |
| Wrong key | `5/-7`, `pkg=dev.acos.fixtures.pkgtarget`, `INSTALL_FAILED_UPDATE_INCOMPATIBLE` | Same | No difference. |
| Abandoned session | Session info is null; callbacks report false; new session gets a new ID | Same | No difference. |
| Missing permission | `canInstall` and uninstall throw `SecurityException`; commit returns `UnsupportedOperationException` because the stock installer is not staged | Commit returns transient `PENDING_USER_ACTION`, then the installer logs missing permission and closes | Same no-install outcome. ACOS fails earlier and names the missing dependency. |

## Signature verification (part 2)

| Area | Coverage |
|---|---|
| v2/v3/v3.1 algorithms | RSA PKCS#1 and PSS (SHA-256/512), ECDSA P-256/P-384/P-521 (SHA-256/512), DSA SHA-256, fs-verity RSA/ECDSA/DSA variants. Each algorithm has positive and negative tests: changed content, changed signature and another key in the certificate. |
| v3/v3.1 rules | min/max SDK selection, v3.1 fallback to v3 and v2, unsupported v3 does not fall back to v2, rotation min SDK attribute, dev-release attribute, stripping protection `0xbeeff00d`, proof-of-rotation chain and terminal certificate check, duplicate POR rejection. |
| v1 JAR rules | Manifest and `.SF` digests, PKCS#7 signer for RSA/DSA/ECDSA and MD5/SHA-1/SHA-2, signed attributes and bare signatures, unsigned entry rejection, changed entry rejection, target SDK >= 30 refusal, `X-Android-APK-Signed` rollback check. |
| microG | Uses the generic verifier, requires v2 or newer and exactly one signer, and keeps the pinned release signer SHA-256. |

Real APK check on the read-only 200-APK corpus (`set2-apks` 100 plus `set3-apks` 100): all 200 verified with the Rust verifier, with 0 errors. Selected scheme counts are v2: 68 and v3: 132. `apksigner` scheme and key combinations:

| Schemes | Key type | Count |
|---|---|---|
| v1+v2 | RSA | 11 |
| v1+v2+v3 | RSA | 51 |
| v2 | ECDSA | 2 |
| v2 | RSA | 55 |
| v2+v3 | RSA | 63 |
| v3 | ECDSA | 1 |
| v3 | RSA | 17 |
| v1 only | none | 0 |

ECDSA examples: `com.bupkis.tirailleur_43.apk` (v2 EC), `io.github.luantak.fokuslauncher_55.apk` (v2 EC), `com.github.muelli.kabelwacht_236.apk` (v3 EC). A scan of 728 unique cached APK files found zero real v1-only APKs; the only v1-only candidates were debug-signed test APKs with no APK Signing Block. v1-only positive and negative coverage exists in `crates/acos-services/tests/apk_verify.rs` with synthetic APKs.

RustCrypto crates:

| Crate | Version | Licence |
|---|---|---|
| `rsa` | 0.9.10 | MIT OR Apache-2.0 |
| `p256` | 0.13.2 | Apache-2.0 OR MIT |
| `p384` | 0.13.1 | Apache-2.0 OR MIT |
| `p521` | 0.13.3 | Apache-2.0 OR MIT |
| `dsa` | 0.6.3 | Apache-2.0 OR MIT |
| `md-5` | 0.10.6 | MIT OR Apache-2.0 |
| `sha1` | 0.10.7 | MIT OR Apache-2.0 |
| `sha2` | 0.10.9 | MIT OR Apache-2.0 |

Build and size measurements on this Host with cache off and `-j 8`: fresh isolated RustCrypto measurement crate debug build 2.83 s, release build 2.93 s.

| Measurement binary | Unstripped bytes | Stripped bytes |
|---|---|---|
| `plain` (hashes only) | 915,464 | 716,240 |
| `verify` (hashes plus signature verification) | 2,917,768 | 2,088,288 |

Adding signature verification adds 1,372,048 bytes stripped and 2,002,304 bytes unstripped. The tests build APKs and keys at test time with `openssl`; no APK binaries are committed.

## Tests and checks

| Check | Result |
|---|---|
| `cargo test -p acos-apk --no-fail-fast` | 87 passed, 0 failed, 1 counted skip (`ACOS_ALLOW_ART_SKIP=1`, fixture absent); 1 doc-test passed. |
| `cargo test -p acos-binder-peer --no-fail-fast` | 104 passed, 0 failed. |
| `cargo test -p acos-vm --no-fail-fast` | 217 passed, 0 failed, 2 counted skips (`ACOS_ALLOW_ART_SKIP=1`, fixture absent). |
| `cargo test -p acos-services --no-fail-fast` | 1972 passed, 0 failed, 3 ignored (pre-existing: 1 in `frame_hash`, 2 in `window_visibility_delivery`). |
| `cargo test -p acos-art --no-fail-fast` | 479 passed, 0 failed, 1 ignored, 9 counted skips (`ACOS_ALLOW_ART_SKIP=1`, fixture absent). |
| Service test groups | `apk_verify` 5, `package_installer_callbacks` 7, `package_installer_sessions` 16, `appops_checks` 15, `modules_doc` 2 passed. |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | 19 passed (1 + 4 + 14), 0 failed. |
| `tools/verify/check-layout.sh` | pass, including `check-private`. |

New point 6-8 tests in `package_installer_sessions`: `uninstall_cleans_state_and_sends_aosp_broadcasts`, `update_preserves_data_and_grants_and_sends_aosp_broadcasts`, `preapproval_rejects_mismatched_label_and_package_at_commit`. Point 3 tests: `reverse_mode_write_requires_shell_root_or_system`, `reverse_mode_write_releases_installer_lock_while_copying`. `package_installer_sessions` is now 16 tests.

## Commits

- `a679a7a06` partial session support
- `e755535a0` `IPackageInstaller` and session service
- `c5fbee337` runtime staging, secondary lifecycle, stock installer in `acos-art`
- `bedaefaac` stock installer flows, URI grants, fixture apps
- `979c58cfe` stage stock package installer only when requested
- `30bb69a03` harden sessions, signatures, ownership and cleanup
- `456b30ce9` AppOps mode watchers
- `5ea1397ad` Settings `MANAGE_UNKNOWN_APP_SOURCES`
- `ec4b61e3f` clean status message
- `1f58bd6c7` tampered APK and split resource fixtures
- `d3deab666` `SecurityException` for undeclared install permission
- `5a4b7baf0` target package on validation failure
- `d2efca498` user preapproval flow
- `fda15fed8` `pkg-store` fixture and scenario
- `e10ae9552` package installer scenarios
- `1c02170cf`, `ccd643f20` `acos-art` test fixture updates
- `024580e91` validate manifest package and split names
- `f5a1f5524` verify v1, v2 and v3 APK signatures in the shared module
- `a61565caf` refuse deprecated target and future min SDK
- `f8e6018c6` cache guest namespace pid on process connection
- `cc79d62aa` restrict reverse writes and offload commit
- `144e2db6b` resolve resource strings with locale
- `f9a0d9bd1` disambiguate `Mac::update` call
- `344140c37` use valid package names in installer tests
- `cd473e531` clean uninstall state and check preapproval labels
- `342308bfb` align package installer async and update expectations

## Limits and open points

- No emulator device was attached this round. The point 8 dialog and broadcast repairs rest on AOSP source and ACOS unit and scenario evidence, not a new emulator run.
- Real APK corpus and cache scans found zero v1-only APKs. v1-only signatures have synthetic test coverage only. v1-only JAR signatures install only when target SDK is below 30, matching Android 11+.
- F-Droid Organic Maps preapproval is rejected because the F-Droid index label differs from the APK label. F-Droid falls back to normal user confirmation and installs successfully. This is expected AOSP behavior and the external fdroidserver issue #1303; it is not a preapproval success.
- `PackageInstaller` reason constants in ACOS are shifted from AOSP (`REASON_UNSPECIFIED=0`, `REASON_CONFIRM_PACKAGE_CHANGE=1`; AOSP has `REASON_CONFIRM_PACKAGE_CHANGE=0`, `REASON_OWNERSHIP_CHANGED=1`, `REASON_REMIND_OWNERSHIP=2`). The current stock dialog flow does not require the numeric difference, so this stays open.
- Staged sessions (`setStaged`) and multi-package sessions return `UNSUPPORTED_ANDROID_API` at `createSession`.
- User confirmation and uninstall confirmation need the stock `com.google.android.packageinstaller` APK. If it is absent, commit or uninstall returns `UNSUPPORTED_ANDROID_API` and installs nothing.
- Installer session state is in memory only and does not survive a Session restart.
- The per-session staging cap is 512 MiB.
- Missing-permission install fails earlier than the earlier emulator result because ACOS does not stage the stock installer for a manifest with no install or delete permissions.
