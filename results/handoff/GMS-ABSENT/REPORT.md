# GMS-ABSENT: honest-absent Google Play services path (S1a, S1b, S1c, S2, S3)

Branch `feat/gms-absent`, based on `spec/play-services` (59893779d, the plan commit on top of
origin/main f33c86aae). Plan: `docs/PLAY_SERVICES_PLAN.md`, option (a). No module, no attach, no
process, no boot cost; nothing about GMS is faked.

## What changed

| Slice | Change | Where |
|---|---|---|
| S1a | `bindService` of an unresolved service returns `false` (AOSP `bindServiceLocked` -> `0`), `startService` returns a `null` `ComponentName`, `stopService` returns `false`. No `IllegalStateException`. | `ams.rs` (`find_service`, `start_service`/`bind_service`/`stop_service` return `Option`), `acos-runtime/src/ams_java.rs` (frozen legacy bridge, adapted only) |
| S1b | `resolveService`, `queryIntentServices`, `queryIntentReceivers` computed from `ManifestDb`; `getInstalledPackages`; `checkSignatures` (-4 for a missing package, `compareSignatureArrays` otherwise). `ResolveInfo` can now carry a `ServiceInfo` (new `FieldOp::ComponentUnion`, marker 1/2/3). | `ams.rs`, `pms.rs`, `parcelable.rs` |
| S1c | `PackageInfo.signingInfo` under `GET_SIGNING_CERTIFICATES` from the APK signing certificates `acos-apk` already parses; new `SigningInfo` + `SigningDetails` specs, DEX-verified `Full`; scheme version from the detected v1/v2/v3 block. Same certificate list as `signatures` and `checkSignatures`. | `pms.rs`, `parcelable.rs` |
| S2 | Fixture `fixtures/apps/gms-probe` (sources only, wired into `tools/build/build-apps.sh`), `scenarios/gms-absent.yaml` (pass), `scenarios/negative/gms-absent-wrong.yaml` (fail, `ASSERTION_FAILED`). The fixture also declares its own service and receiver and asserts they DO resolve, so the absent answers are not an everything-is-null stub. | `fixtures/`, `scenarios/` |
| S3 | `gms_probed`: counts of probes of `com.google.android.gms` / `com.android.vending` / `com.google.android.gsf`, GMS/Play actions and GMS provider authorities that ACOS answered absent. First probe raises one `info_only` capability prompt (`trigger: gms_probed`). `services list/status` carries `gms_probed`; `verdict.json` carries `gms_probed` and a `notes` line (via `art-frames/gms-probed.json`, written only when something probed). Documented in `docs/AGENT_GUIDE.md`. A GMS package that IS installed (microG `--extra-apk`) is never counted as absent. | `capability_prompts.rs`, `ams.rs`, `pms.rs`, `registry.rs`, `acos-art/launch.rs`, `acos-cli/verify.rs`, `failure.rs` |

## AOSP evidence (android-14.0.0_r75, `.cache/aosp`)

`services/core/java/com/android/server/am` and `.../pm` were NOT in the sparse checkout. I added them
(`git sparse-checkout add --skip-checks`, local gitignored cache) and read:

* `ActiveServices.retrieveServiceLocked` returns `null` for an unresolved service ("Unable to start
  service ...: not found"); `startServiceLocked` -> `return null` (line 932-935), `bindServiceLocked`
  -> `return 0` (3962-3970), `stopServiceLocked` -> `0` (1714-1730). `res.record == null` (a permission
  refusal) is `ComponentName("!", ...)` / `-1`: not an absence, unchanged and not produced by ACOS today.
* `ContextImpl.validateServiceIntent` (guest framework, so already Android's own): implicit service
  intent with no package on targetSdk >= 21 throws `IllegalArgumentException("Service Intent must be
  explicit")`. The fixture proves the guest still throws it; ACOS code adds no throw.
* `ResolveIntentHelper.resolveServiceInternal` returns the first `queryIntentServicesInternal` element
  or `null`; `queryIntentReceivers`/`queryIntentServices` return lists (`IPackageManagerBase`).
* `ComputerEngine.checkSignatures` -> `SIGNATURE_UNKNOWN_PACKAGE` for an unknown package;
  `PackageManagerServiceUtils.compareSignatureArrays` (length + set equality);
  `PackageInfoUtils.generate` sets `signingInfo` only for `GET_SIGNING_CERTIFICATES` and only when the
  signing details are known; `SigningDetails.writeToParcel` order (bool, signers, scheme, ArraySet,
  past certificates).

## Behaviour before and after (real ART, `gms-probe`)

| Call (GMS absent) | Before | After (Android) |
|---|---|---|
| `bindService(gms action / explicit class)` | `IllegalStateException` | `false` |
| `startService(c2dm.REGISTER@gms)` | `IllegalStateException` | `null` |
| `stopService(...@gms)` | `IllegalStateException` | `false` |
| `resolveService` | `UnsupportedOperationException` | `null` |
| `queryIntentServices`, `queryBroadcastReceivers` | `UnsupportedOperationException` | `[]` |
| `getInstalledPackages(0)` | `UnsupportedOperationException` | session packages only, no gms/vending/gsf |
| `checkSignatures(own, gms)` | `UnsupportedOperationException` | `-4` |
| `getPackageInfo(own, GET_SIGNING_CERTIFICATES).signingInfo` | `null` | 1 signer, equals `signatures[0]` |
| own service / receiver (`queryIntentServices`, `resolveService`, `queryBroadcastReceivers`) | `UnsupportedOperationException` | found (`ServiceInfo` / `ActivityInfo`) |
| service filter without `CATEGORY_DEFAULT` (implicit bind) | not found (`Filter::matches` demanded DEFAULT) | found, as AOSP |

## Results

* Scenarios on real ART (`acos verify --engine art`): `gms-absent` **pass** (33 `assert_text`: 22 absent, 11 controls); `negative/gms-absent-wrong` **fail / `ASSERTION_FAILED`** (never a pass). Verdict of both
  carries `gms_probed` (17 probes: `com.google.android.gms` x13, `com.android.vending` x2, `com.google.android.gsf` x2;
  actions `c2dm.REGISTER` x4, `gms...service.START` x1, `iid.TOKEN_REQUEST` x1) and the note.
* No regression, real ART: `mproc8-bind-only` (cross-process bind spawns the service process) pass,
  `mproc3-two-process` pass, `mproc1-multi-package` pass, `w15-service-provider` (startService) pass,
  `sysui1-permission-allow` (permissioncontroller) pass, `webview-probe` pass.
  `a11y-probe` fails `ASSERTION_FAILED installed=2 vs installed=1` identically on the unmodified base
  (`spec/play-services`): the fixture declares two accessibility services, the scenario expects one.
  Pre-existing, not touched here.
* Local real-library oracle `gms-libs-probe` (proprietary Google jars from the owner's Gradle cache, built in the
  spec worktree, NOT committed): `GoogleApiAvailability.isGooglePlayServicesAvailable` = **9**
  (`SERVICE_INVALID`), `FirebaseApp` init OK (`getApps()==1`), `FirebaseMessaging.getToken` still fails
  honestly (20 s timeout, `Google Play services missing or without correct permission`), Play `ReviewManager`
  `-1 PLAY_STORE_NOT_FOUND`, no crash, 0 `FATAL`/`AndroidRuntime` lines. Identical to the pre-change measurement;
  `gms_probed` total 5 (gms x3, vending x2).
* Tests (`cargo test --no-fail-fast -p acos-services -p acos-apk -p acos-cli -p acos-verify -p acos-mcp`):
  **1772 passed, 15 failed, 28 ignored**. The same 15 fail identically on the unmodified base worktree
  (environment only: worktree fixtures symlinked outside the allowed roots -> `UNSAFE_PATH`/`INVALID_ARGUMENT`,
  fixture APKs not built `APK_IO` (`native-hello`, `broken-*`, `wifi-probe`, flutter, rn), `ACOS_S8_LIVE_HOSTILE`
  unset). New: `tests/gms_absent.rs` 7, `ams.rs` 3, `capability_prompts.rs` 2, all pass.
  DEX oracle `codec_field_orders_match_the_framework_dex`: 110 specs verified, 66 `Full`, including
  `SigningDetails` 5/5, `SigningInfo` 1/1 and `ResolveInfo` 20/20 calls.
* `cargo test -p acos-mcp --test docs --test guide --test documentation_args` ok; `cargo test -p acos-services
  --test modules_doc` ok; `tools/verify/check-layout.sh` ok.

## Known limits (honest)

* Package visibility (`<queries>` filtering of other apps) is not modelled; a lookup of an installed package is
  never hidden. Irrelevant when GMS is absent (the default; if a GMS/microG APK is installed via
  `--extra-apk`, queries for it are answered normally and not counted as absent probes), noted for completeness.
* `PackageInfo.signatures` is still filled without `GET_SIGNATURES` (AOSP gates it); not changed here to avoid
  surprising existing apps. `checkUidSignatures` stays `UNSUPPORTED_ANDROID_API`.
* `SigningDetails.mPublicKeys` and the key-rotation lineage (`mPastSigningCertificates`) are sent as null.
* Receiver `ResolveInfo.activityInfo` is built from the declared component (name, package, exported); no
  receiver meta-data or permission.
* A bind from the app to a service in its OWN package returned `true` but `onServiceConnected` was not seen within
  the probe's lifetime (20 s wait); a cross-process bind (`mproc8`) works. Not investigated (unrelated to GMS, not
  compared against the base), so the fixture's own `bindService` line asserts only `true`.
* `gms_probed` is counted per answered-absent probe through the package manager and activity manager. A content
  provider probe is counted only at `resolveContentProvider` (a provider lookup that never reaches the package
  manager is not counted).
* The `gms` module (S5+), the ADR (S4) and microG (S7) are untouched and still spec only.
