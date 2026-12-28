# V012 Package Installer

## Summary

| Item | Status | Evidence |
|---|---|---|
| `PackageInstaller` sessions | Done | `IPackageInstaller`, `IPackageInstallerSession`, callbacks, delete observers and preapproval; `package_installer_callbacks` 7 pass, `package_installer_sessions` 10 pass. |
| Install, start, update, split, uninstall | Done | 5 scenarios pass on ACOS: `package-installer-{install-start,update,split,uninstall,action-view}`. All install through `PmsState::install_prepared_extra_package`. |
| Bad signature, wrong key, missing permission, denied consent, abandoned session, wrong expectation | Done | 5 negative-behavior scenarios pass; `negative/package-installer-wrong.yaml` fails with `ASSERTION_FAILED` on purpose. |
| Same fixture on `emulator-5700` | Done with wording differences | Statuses match for install, update, split, uninstall, denied consent, bad signature, wrong key and abandoned session. See the emulator table. |
| F-Droid-style store | Done | Real F-Droid 2.0.3 installs Organic Maps through its own screen; repo fixture `pkg-store` and `package-installer-store` pass. |
| Docs and report | Done | `docs/AGENT_GUIDE.md` names the package manager path and limits; `docs/MODULES.md` regenerated. Release note line added. |
| Tests | Pass | `acos-apk` 86, `acos-binder-peer` 104, `acos-services` 1960, `acos-art` 479; 4 doc-check suites pass. |
| Signature schemes (part 2) | Done | Generic verifier in `crates/acos-services/src/apk_verify.rs` supports v1, v2, v3, v3.1, RSA/PSS/ECDSA/DSA, verity digests and POR; 5 new integration tests pass; 200/200 real APKs verify. |

## Implementation

- `crates/acos-services/src/package_installer.rs`: `IPackageInstaller` (createSession, updateSessionAppIcon/Label, abandonSession, openSession, getSessionInfo, getAllSessions, getMySessions, register/unregisterCallback, uninstall, setPermissionsResult) and `IPackageInstallerSession` (progress, getNames, openWrite, openRead, write, removeSplit, close, seal, commit, abandon, fetchPackageNames, installer name, multi-package queries, requestUserPreapproval).
- `crates/acos-services/src/pms.rs`: runtime package state changes use package manager paths. `install_prepared_extra_package` installs a prebuilt `InstalledPackage` record. `rebind_uid` updates UIDs for an update. `can_request_package_installs` throws `SecurityException` when the caller does not declare `REQUEST_INSTALL_PACKAGES`, matching AOSP `throwIfPermNotDeclared=true`.
- `crates/acos-art/src/launch.rs`: per-session `/data/app-stage` and `/data/app-installed` mounts, stock `com.google.android.packageinstaller` staging, live secondary process lifecycle events. The stock installer stages only for manifests that declare install/delete permissions, or when `ACOS_PACKAGE_INSTALLER_APK` is set.
- Staging is untrusted input: file names are limited to 255 UTF-16 units and refuse `/` and `..`; offsets, lengths and total bytes are capped at 512 MiB; rejected writes do not increase byte counters; bridges close on abandon, commit failure and drop; stage and install directories are removed on session close. All staged APKs, including inherited splits and base APKs, pass signature verification.
- Signature verification lives in `crates/acos-services/src/apk_verify.rs`. It verifies v2, v3 and v3.1 with RSA/PKCS#1, RSA-PSS, ECDSA P-256/P-384/P-521, DSA, fs-verity digests, v3 min/max SDK selection, v3.1 proof-of-rotation, and the v2 stripped-v3 attribute. It also verifies v1 JAR signatures (RSA, DSA, ECDSA; MD5, SHA-1, SHA-2; with or without signed attributes) and enforces the `X-Android-APK-Signed` rollback check. A v1-only APK is refused when target SDK is 30 or more. Unknown algorithm IDs are skipped when a supported signature verifies; tampered content, tampered signatures, mismatched keys, unsigned entries, duplicate signers and trailing bytes fail. Tampered APK failures return status 4, legacy -103, `INSTALL_PARSE_FAILED_NO_CERTIFICATES`, `pkg=null`.
- User confirmation: without `INSTALL_PACKAGES`, commit checks `REQUEST_INSTALL_PACKAGES` and its app op. It sends `STATUS_PENDING_USER_ACTION` to the stock installer for consent. Deny returns status 3, legacy -115, `INSTALL_FAILED_ABORTED`. Accepted consent installs through the same package manager path.
- Preapproval: `requestUserPreapproval` validates details, owner, receiver and session state. It shows the stock `CONFIRM_PRE_APPROVAL` screen, returns preapproval status with `EXTRA_PRE_APPROVAL=true`, checks the package name at commit, and installs on commit without a second prompt.
- App ops: `IAppOpsService` retains mode watchers and delivers `opChanged(int op, int uid, String package)` on mode changes. The Settings fixture handles `android.settings.MANAGE_UNKNOWN_APP_SOURCES` with the per-package `request_install_packages` switch.
- `ACTION_VIEW`/`ACTION_INSTALL_PACKAGE` with an APK content URI grants URI access to the stock installer and records the installer package.
- Status messages no longer repeat the status code. Update and uninstall broadcasts follow package visibility rules. Package lifecycle events start, stop and replace secondary processes.

## Acceptance evidence

All scenarios run with the full five-program build (`acos-art`, `acos-cli`, `acos-mcp`, `acos-netd`, `acos-webview`).

| Scenario | Result | Key evidence |
|---|---|---|
| `package-installer-install-start` | pass | `INSTALL_STATUS=0 legacy=1 pkg=dev.acos.fixtures.pkgtarget`; `INSTALL_SUCCEEDED`; `PACKAGE_ADDED replacing=false`; target starts with code 1, version 1.0, installer `dev.acos.fixtures.pkginstallerprobe`. |
| `package-installer-update` | pass | Second session `status=0 legacy=1`; target restarts as code 2, version 2.0; `PACKAGE_ADDED replacing=true` then `PACKAGE_REPLACED replacing=false`. |
| `package-installer-split` | pass | Session with base + feature split installs code 3, version 3.0-split; target reports `splits=feat marker=SPLIT_FEAT_LOADED`. |
| `package-installer-uninstall` | pass | Confirmation dialog, `DELETE_SUCCEEDED`, `PACKAGE_REMOVED replacing=false`; state `ABSENT`; target start reports `NOT_FOUND`. |
| `package-installer-action-view` | pass | `ACTION_VIEW` installs package through installer ownership; final installer is `com.google.android.packageinstaller`. |
| `package-installer-bad-signature` | pass | `INSTALL_STATUS=4 legacy=-103 pkg=null`; `INSTALL_PARSE_FAILED_NO_CERTIFICATES`; target `ABSENT`. |
| `package-installer-wrong-key` | pass | Update with another key fails `INSTALL_STATUS=5 legacy=-7 pkg=dev.acos.fixtures.pkgtarget`; `INSTALL_FAILED_UPDATE_INCOMPATIBLE`; version 1 stays installed. |
| `package-installer-abandoned-session` | pass | `ABANDONED sid=1 infoNull=true`; callback `finished:1:false`; a new session gets `sid=2`. |
| `package-installer-denied-consent` | pass | Cancel returns `INSTALL_STATUS=3 legacy=-115`; `INSTALL_FAILED_ABORTED`; target `ABSENT`. |
| `package-installer-missing-permission` | pass | `canRequestPackageInstalls` throws `SecurityException` with the AOSP message; uninstall throws `SecurityException`; commit without the installer app returns `UnsupportedOperationException`; no install. |
| `negative/package-installer-wrong` | fail | Expected `INSTALL_STATUS=0` against observed `4`; verdict `ASSERTION_FAILED` proves the check is live. |
| `package-installer-store` | pass | `Pkg Store` stages the APK, requests preapproval (`status=-1` pending, `status=0` accepted), commits (`status=0`, `pkg=dev.acos.fixtures.pkgtarget`, `preapproval=false`), and shows `STATUS: INSTALLED`. |

Fixture sources: `fixtures/apps/pkg-target`, `fixtures/apps/pkg-installer-probe`, `fixtures/apps/pkg-installer-noperm`, `fixtures/apps/pkg-store`. Build assets are local under `fixtures/build/`.

## Emulator comparison

The same `pkg-installer-probe` fixture ran on `emulator-5700` (API 34). Status codes, legacy codes and package names match.

| Flow | ACOS | Emulator | Difference |
|---|---|---|---|
| Install and start | `0/1`, `INSTALL_SUCCEEDED`, target starts | `0/1`, `INSTALL_SUCCEEDED`, target starts | None |
| Update | `0/1`; `PACKAGE_ADDED replacing=true`, `PACKAGE_REPLACED replacing=false` | `0/1`; `PACKAGE_REPLACED replacing=true`, duplicate broadcasts | Dialog says "Do you want to update this app?" and button "Update". ACOS says "install this app" and "Install". Broadcast extras and count differ. |
| Split | `0/1`, `splits=feat marker=SPLIT_FEAT_LOADED` | `0/1`, `splits=feat marker=SPLIT_FEAT_LOADED` | None |
| Uninstall | `0/1`, `DELETE_SUCCEEDED`, `PACKAGE_REMOVED replacing=false` | `0/1`, `DELETE_SUCCEEDED`, duplicate status message | ACOS emits one clean status message. |
| Denied consent | `3/-115`, `INSTALL_FAILED_ABORTED` | `3/-115`, `INSTALL_FAILED_ABORTED` | None |
| Bad signature | `4/-103`, `pkg=null`, `INSTALL_PARSE_FAILED_NO_CERTIFICATES` | `4/-103`, `pkg=null`, `INSTALL_PARSE_FAILED_NO_CERTIFICATES` | None |
| Wrong key | `5/-7`, `pkg=dev.acos.fixtures.pkgtarget`, `INSTALL_FAILED_UPDATE_INCOMPATIBLE` | `5/-7`, `pkg=dev.acos.fixtures.pkgtarget`, `INSTALL_FAILED_UPDATE_INCOMPATIBLE` | None |
| Abandoned session | Session info is null; callbacks report false; new session gets a new ID | Same | None |
| Missing permission | `canInstall` and uninstall throw `SecurityException`; install commit returns `UnsupportedOperationException` because the stock installer is not staged | `canInstall` throws `SecurityException`; uninstall throws `SecurityException`; install returns transient `PENDING_USER_ACTION`, then the installer logs the missing permission and closes | Same no-install outcome. ACOS fails earlier and names the missing dependency. |

## Store evidence

Real F-Droid 2.0.3 (`org.fdroid.fdroid_2000053.apk`, SHA-256 `dac55a0d17b1edf7e7286b48cfbd70c7c52fbb32a00af062c68830a437c47959`, local artifact not committed) installed Organic Maps through its own UI. The scenario used `settle: content` on taps and no post-toggle switch assertion.

Log lines from the passing run:

```text
I o.f.i.SessionInstallManager: Requesting pre-approval for app.organicmaps...
I o.f.i.SessionInstallManager: Sending pre-approval intent for app.organicmaps: Intent { act=android.content.pm.action.CONFIRM_PRE_APPROVAL pkg=com.google.android.packageinstaller (has extras) }
I o.f.i.AppInstallManager: Got pre-approval result Success(sessionId=1) for app.organicmaps
I o.f.i.SessionInstallManager: Committing session...
I o.f.i.AppInstallManager: Install result: Installed(... Organic Maps ...)
I o.f.u.d.AppDetailsViewModel: Install result was: Installed(...)
```

The final screen showed the Organic Maps page with `Open` and `Installed`. Verdict: pass. The repeatable repository fixture `fixtures/apps/pkg-store` reproduces the same preapproval flow with local assets, no network and no private APK.

## Signature verification (part 2)

| Area | Coverage |
|---|---|
| v2/v3/v3.1 algorithms | RSA PKCS#1 and PSS (SHA-256/512), ECDSA P-256/P-384/P-521 (SHA-256/512), DSA SHA-256, fs-verity RSA/ECDSA/DSA variants. Each algorithm has positive and negative tests: changed content, changed signature, other key in certificate. |
| v3/v3.1 rules | min/max SDK selection, v3.1 fallback to v3 and v2, unsupported v3 does not fall back to v2, rotation min SDK attribute, dev-release attribute, stripping protection `0xbeeff00d`, proof-of-rotation chain and terminal certificate check, duplicate POR rejection. |
| v1 JAR rules | Manifest and `.SF` digests, PKCS#7 signer for RSA/DSA/ECDSA and MD5/SHA-1/SHA-2, signed attributes and bare signatures, unsigned entry rejection, changed entry rejection, target SDK >= 30 refusal, `X-Android-APK-Signed` rollback check. |
| microG | Uses the generic verifier, requires v2 or newer and exactly one signer, and keeps the pinned release signer SHA-256. |

Real APK check (read-only `wt-v012-apps/.cache/set2-apks` and `set3-apks`, 200 APKs):
all 200 verified with the Rust verifier (68 selected v2, 132 selected v3). Counts by scheme and key type:

| Schemes | Key type | Count |
|---|---|---|
| v2 | RSA | 54 |
| v2 | ECDSA | 2 |
| v2+v1 | RSA | 12 |
| v2+v3 | RSA | 8 |
| v2+v3+v1 | RSA | 123 |
| v2+v3+v1 | ECDSA | 1 |
| v1 only | none | 0 |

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

Build and size measurement on this host (`-j 8`, cache off): isolated release build of the RustCrypto dependency tree 2.75 s, debug 1.88 s. Release `verify_probe` example of `acos-services` built in 86 s with the shared compiler cache. Stripping the release example: 2,088,288 bytes with `verify_apk` vs 716,240 bytes without it (delta 1,372,048 bytes); unstripped 2,917,768 vs 915,464 bytes (delta 2,002,304 bytes). The test suite makes all APKs and keys at test time with `openssl`; no APK binaries are committed.

## Tests and checks

| Check | Result |
|---|---|
| `cargo test -p acos-apk --no-fail-fast` | 86 passed, 0 failed, 1 counted skip (`ACOS_ALLOW_ART_SKIP=1`, corpus APK absent) |
| `cargo test -p acos-binder-peer --no-fail-fast` | 104 passed, 0 failed |
| `cargo test -p acos-services --no-fail-fast` | 1960 passed, 0 failed, 3 ignored (pre-existing ignored tests) |
| `cargo test -p acos-art --no-fail-fast` | 479 passed, 0 failed, 1 ignored, 9 counted skips (`ACOS_ALLOW_ART_SKIP=1`, optional fixture prerequisites absent) |
| `package_installer_callbacks` / `package_installer_sessions` / `appops_checks` | 7 / 10 / 15 pass |
| `cargo test -p acos-services --test modules_doc` | 2 passed |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | 1 + 14 + 4 passed |
| `tools/verify/check-layout.sh` | pass |

## Limits and open points

- v1-only JAR signatures install only when target SDK is below 30, matching Android 11+.
- Staged sessions (`setStaged`) and multi-package sessions return `UNSUPPORTED_ANDROID_API` at `createSession`.
- User confirmation and uninstall confirmation need the stock `com.google.android.packageinstaller` APK. If it is absent, commit or uninstall answers `UNSUPPORTED_ANDROID_API` and installs nothing.
- Installer session state is in memory only and does not survive a Session restart.
- The per-session staging cap is 512 MiB.
- Preapproval checks the package name at commit. It does not enforce label or locale consistency with the staged APK.
- Update wording and broadcast details differ from the emulator as listed above.
- Missing-permission install fails earlier than the emulator because ACOS does not stage the stock installer for a manifest with no install/delete permissions.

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
