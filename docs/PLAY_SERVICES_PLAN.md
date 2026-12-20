# Google Play Services / Firebase compatibility plan

Status: slices S1a-S3 (option (a), honest-absent plus diagnostics) are implemented on
`release/0.10.0` (results: `results/handoff/GMS-ABSENT/REPORT.md`). S4 working defaults
are **A / A / A** (lead defaults pending owner confirmation): never spoof Google's
signature; one optional `gms` module with `fcm` config; fused location via the apps'
`LocationManager` fallback plus the existing `location` module, no microG. S5a static
contract is recorded in `results/handoff/V0100/REPORT.md` section D. G1-G4 implement
the optional `gms` module (`off` default; `stub`/`scripted`, `hot`) as a labelled
framework test double: synthetic unsigned `com.google.android.gms` (versionCode
`230000000`), package-local SEND grant, host-owned `IMessenger` REGISTER bind without
cold start, configured token replies, delivery acks and data-only RECEIVE push. It
reports `gms:scripted(fcm)` or `gms:stub(fcm)` and `spoofed_signature:false`, never
real Google Play services or FCM. S6 is an optional local real-SDK oracle only, not a
release claim; S7 microG is deferred and excluded from v0.10.0. Evidence for G1-G4 is
in `results/handoff/V0100/REPORT.md`.
Roadmap item: Tier 2 #5 (`docs/ROADMAP.md`).
Baseline measured 2026-12-01 on `origin/main` f33c86aae, real ART (`acos verify --engine art`).

## 1. Summary

- ACOS already answers most "GMS is absent" questions the way Android does
  (`NameNotFoundException`, `null` provider, `ActivityNotFoundException` for
  `market://`). Real Google client libraries (play-services-base, firebase-messaging,
  Play Review, Play Asset Delivery in RefApp) degrade gracefully on that.
- Three paths are **not** Android's, and they are the real risk. Each is a crash or an
  unstructured exception where Android returns a plain "not found" value:
  1. `bindService` / `startService` to a service that does not resolve throws
     `IllegalStateException` (Android: `bindService` returns `false`, `startService`
     returns `null`).
  2. `PackageManager.resolveService`, `queryIntentServices`, `queryBroadcastReceivers`,
     `getInstalledPackages`, `checkSignatures` throw `UnsupportedOperationException`
     (Android: `null` / empty list / `SIGNATURE_UNKNOWN_PACKAGE`). Firebase Messaging's
     `Metadata` and Play Core call `queryIntentServices`.
  3. `PackageInfo.signingInfo` is always `null` (`GET_SIGNING_CERTIFICATES`); only the
     legacy `signatures` array is filled.
- Recommendation: **hybrid (d)**. Fix the three honesty gaps in core (no module, zero
  cost), add agent diagnostics, add an opt-in `gms` module (`off` default, `scripted`)
  limited to FCM token and scripted push. Treat microG as a time-boxed, opt-in
  spike, not a commitment. Never emulate Play Integrity or Billing.

## 2. Entry points: mechanism, library behaviour without GMS, ACOS today

"How common" is a judgement from the library mechanics and RefApp, not a measured
corpus. The only corpus run (`results/compat/K1.md`) is F-Droid style apps, which avoid
GMS by construction, and reported "0 in the launch path"; it does not bound the
production-app share.

| # | Entry point | Mechanism (client lib) | Library behaviour with GMS absent | ACOS today (measured) | Prevalence |
|---|---|---|---|---|---|
| 1 | `GoogleApiAvailability.isGooglePlayServicesAvailable` | `PackageManager.getPackageInfo("com.android.vending")` then `("com.google.android.gms", GET_SIGNATURES)` + Google cert-hash check + `com.google.android.gms.version` meta-data (apps without it throw) | Returns `9` (`SERVICE_INVALID`) when the Play Store package is missing, else `1` (`SERVICE_MISSING`); logs `requires the Google Play Store, but it is missing`. `isUserResolvableError` true, so apps show the "Get Google Play services" dialog or ignore | `9` with that exact log, via gms-libs-probe on play-services-base 18.5.0. Correct | Very high (called by nearly every GMS-dependent app before anything else) |
| 2 | `FirebaseInitProvider` | `ContentProvider`, `initOrder=100`, runs `FirebaseApp.initializeApp` from `google_app_id` etc. string resources + `ComponentDiscoveryService` meta-data | No GMS needed. Fails only if resources/jars are missing | `FirebaseApp initialization successful`; `getApps()==1`. Correct (needs the 0.6.2 `initOrder` fix, present on main) | Very high in apps with `google-services.json` |
| 3 | FCM `FirebaseMessaging.getToken` | `Metadata.getIidImplementation`: `checkPermission("com.google.android.c2dm.permission.SEND", "com.google.android.gms")`, then `queryIntentServices("com.google.android.c2dm.intent.REGISTER")` (pre-O) and `queryBroadcastReceivers("com.google.iid.TOKEN_REQUEST")`; then `Rpc` via Messenger IPC / broadcast to GMS; Firebase Installations (HTTPS to Google) for the FID | Logs `Google Play services missing or without correct permission`; task does not produce a token (older stacks end in `SERVICE_NOT_AVAILABLE` / `MISSING_INSTANCEID_SERVICE`) | `checkPermission` returns `-1`, log matches Android's; `getToken()` timed out at 20 s with network off. **Gap:** `queryBroadcastReceivers`/`queryIntentServices` would throw `UnsupportedOperationException` if the permission check ever passed | Very high (push is the most common GMS feature) |
| 4 | Firebase Analytics / Crashlytics | Analytics: `AppMeasurementService` is in the app; uses GMS only for `ConnectionTracker` / app-set-id; Crashlytics: pure HTTPS/Data Transport | Run on their own; Analytics logs a version warning. Data Transport (`TransportBackendDiscovery`, `JobInfoSchedulerService`) works over network | Not run end to end. RefApp ships Data Transport components and launches | Very high |
| 5 | `FusedLocationProviderClient` | `GoogleApi` -> availability check -> `bindService("com.google.android.gms.location.internal.GoogleLocationManagerService.START", pkg=gms)`; proprietary AIDL | Task fails with `ApiException` (API not available / `SERVICE_MISSING`); well-written apps fall back to `LocationManager` (Expo, `react-native-geolocation-service` do) | Not measured (play-services-location is not in the local cache). Framework side: `bindService` to GMS would throw `IllegalStateException` instead of returning `false`, if a library reached it | High |
| 6 | Play Core: asset packs, in-app review, in-app update | Binds Play Store (`com.android.vending`) services after `PhoneskyVerificationUtils` checks package + Google signature | `AssetPackErrorCode -11 PLAY_STORE_NOT_FOUND`; `ReviewException -1 PLAY_STORE_NOT_FOUND`; no crash | RefApp release APK on main: `Play Store package is not found`, `onError(-11)`, then `RefAppOcr: Could not read the recognition pack's state`, app reaches Home. Review: same error from the real library. Correct | Medium to high |
| 7 | ML Kit | Bundled (`com.google.mlkit:*`): models in the APK, `MlKitInitProvider`, Data Transport telemetry. Unbundled (`play-services-mlkit-*`): module download via GMS | Bundled needs no GMS. Unbundled: `ModuleInstall` API fails with `ApiException` | RefApp (bundled Japanese OCR) launches; OCR itself is a separate native-lib track | Medium |
| 8 | Google Sign-In / Credential Manager | Sign-In: `GoogleApi` + GMS auth service. Credential Manager (API 34): platform `credential` service plus a Google provider that lives in GMS | Sign-In: `ApiException`. Credential Manager: `NoCredentialException`-class errors | `getSystemService("credential")` returned `null`; `AccountManager.getAccountsByType("com.google")` returned 0 accounts. Sign-In not measured | Medium |
| 9 | Play Integrity / SafetyNet | `IntegrityManager.requestIntegrityToken` binds the Play Store / GMS; token is signed server-side by Google over real device and app attestation | Fails with a Play-Store/Play-services-not-found error class | Not measured; same `bindService` gap would apply | Medium (banking, games, anti-abuse) |
| 10 | Play Billing | `BillingClient.startConnection` binds `com.android.vending` `InAppBillingService.BIND` | `onBillingSetupFinished` with `BILLING_UNAVAILABLE` | Not measured. `bindService` gap applies | Medium (paid apps and IAP) |
| 11 | Play Store links | `market://details?id=` and `https://play.google.com/store/apps/details` | `market://` without a Store: `ActivityNotFoundException` | `market://` -> `ActivityNotFoundException`; https link is captured (`intents.rs`) and raises a capability prompt (`capability_prompts.rs`). Correct | High (rate/upgrade prompts) |

### Evidence

All from `fixtures/apps/gms-probe` (framework calls only) and a local-only
`gms-libs-probe` (real Google jars from the owner's Gradle cache, never committed).

Correct today (matches Android without GMS):

```
pm.getPackageInfo(gms|vending|gsf)            THROW NameNotFoundException
pm.getApplicationInfo(gms)                    THROW NameNotFoundException
pm.checkPermission(c2dm.SEND, gms)            -1
pm.resolveContentProvider(gservices)          null      query(...)/acquireProviderClient -> null
startActivity(market://details?id=gms)        THROW ActivityNotFoundException
AccountManager.getAccountsByType(com.google)  0
GoogleApiAvailability.isGooglePlayServicesAvailable -> 9 (SERVICE_INVALID), real lib
Play ReviewManager.requestReviewFlow          ReviewException -1 PLAY_STORE_NOT_FOUND, real lib
RefApp: PlayCore "Play Store package is not found", AssetPack error -11, app continues
```

Pre-S1 baseline (not Android's; S1a-S1c replaced these paths on `release/0.10.0`):

```
bindService(action@gms)            THROW IllegalStateException "no service matches action ..."   (Android: false)
bindService(explicit gms class)    THROW IllegalStateException "... not declared in the manifest" (Android: false)
startService(c2dm.REGISTER@gms)    THROW IllegalStateException                                    (Android: null)
pm.resolveService / queryIntentServices / queryBroadcastReceivers /
   getInstalledPackages / checkSignatures  THROW UnsupportedOperationException (UNSUPPORTED_ANDROID_API)
PackageInfo.signingInfo (GET_SIGNING_CERTIFICATES)  null   (signatures[] has 1 entry: only legacy path)
```

Code pointers (pre-S1 baseline): `crates/acos-services/src/ams.rs` (`resolve_component` returns
`IllegalState`; `bind_service`, `start_service`), `crates/acos-services/src/pms.rs`
(`"resolveService" | "queryIntentServices"` arm returns `UnsupportedAndroidApi`; no arm
for `queryIntentReceivers`, `getInstalledPackages`, `checkSignatures`; `signingInfo`
written as absent). AOSP reference: `ContextImpl.bindServiceCommon` returns `res != 0`,
`startServiceCommon` accepts `cn == null` (`.cache/aosp/base/core/java/android/app/ContextImpl.java`
lines 1926-1981, 2134-2136). `ActiveServices` is not in the sparse AOSP checkout;
add `services/core/java/com/android/server/am` to confirm `retrieveServiceLocked` null
handling in slice S1a.

These gaps affect far more than GMS: Custom Tabs (`queryIntentServices`),
`SpeechRecognizer.isRecognitionAvailable`, TTS engines, any "optional companion app"
bind. Fixing them is worth doing even if no GMS work followed.

## 3. Options

### (a) Honest-absent plus diagnostics

Make the missing-GMS path exactly Android's, and tell the agent why.

- Core fixes: S1a (bind/start return the missing value), S1b (service/receiver
  queries computed from `ManifestDb`, `getInstalledPackages`, `checkSignatures`),
  S1c (`signingInfo`).
- Diagnostics: when the app probes `com.google.android.gms`, `com.android.vending`,
  `com.google.android.gsf`, or binds/queries their actions, count it and raise an
  `info_only` capability prompt through the existing broker
  (`capability_prompts.rs`): "app probed Google Play services; ACOS answered absent
  (as a phone without GMS would). Options: none required / `gms` module (scripted)".
  Also add the count to the verdict notes so a failing flow is explained.
- Cost: S, about 4-5 slices. Metrics: none (no attach, no process, no boot cost).
- Honesty: best possible; nothing is faked.
- Licence: none involved.
- Limit: apps that hard-require GMS stay on their error screen; agents get the reason.

### (b) Targeted Rust-side stubs (module `gms`)

Optional module, `off` by default, `stub`/`scripted` profiles, hot attach. Labelled in
the verdict like `sensors` / `location`.

- FCM (feasible): synthetic `com.google.android.gms` package holding the
  `c2dm.permission.SEND` permission; answers the token request over the Messenger /
  broadcast the real `Rpc` uses; `service_ctl gms push {data, ...}` delivers
  `com.google.android.c2dm.intent.RECEIVE` to the app's `FirebaseInstanceIdReceiver`, so
  the app's real `FirebaseMessagingService.onMessageReceived` runs. Token is a clearly
  synthetic, agent-settable string (`set_token`). The exact IPC (Messenger vs broadcast
  vs `MessengerIpcClient` bind) must be traced against the real jars first (slice S5a).
- Availability (`isGooglePlayServicesAvailable == 0`): needs a Google-signed package
  record and `versionCode >= app's gms.version`. That means **spoofing Google's
  signing certificate in PMS**. A stub without it keeps answering `9`, which is honest.
  Spoofing is an owner decision (section 6), never default.
- Fused location (not feasible as a thin stub): proprietary AIDL
  (`IGoogleLocationManagerService`), no spec. Reimplementing it breaks the reuse
  ladder because microG already has it. Do not build.
- Cost: M for FCM (about 4 slices), L+ for anything wider. Metrics: 0 ms / 0 MiB when
  `off`; module budget about 1 MiB / 5 ms when attached (same class as `sensors`),
  no guest process.
- Honesty: scripted tokens/pushes are explicit and labelled; never `real`.
- Licence: our own code. Tests use framework-only fixtures; real Google jars
  (proprietary, Android SDK licence) stay local-only oracles, not committed
  (AGENTS "no binaries").

### (c) microG GmsCore as an opt-in guest system app

Apache-2.0 (verified at github.com/microg/GmsCore). Installable today through
`--extra-apk` (multi-package install, lazy process, cross-process `bindService`
exists in `service_bind.rs`). Its own status wiki lists: Cloud Messaging full, fused
location full (geofencing none), Play Integrity / SafetyNet "mostly" (see caveat
below), asset delivery "mostly", in-app updates none, Google Sign-In partial, Billing
and Credential Manager not listed. microG also needs `com.android.vending`
(companion/FakeStore) for Play Core.

What blocks or complicates it on ACOS:

1. **Signature spoofing.** Google libs verify Google's certificate on
   `com.google.android.gms`; microG is signed differently, so the platform must lie
   about its signature (`FAKE_PACKAGE_SIGNATURE`). microG documents this as a ROM
   feature. In ACOS this would be a PMS feature: honest only if opt-in, named in the
   verdict (`fidelity: gms:microg+spoofed-signature`), and never on by default.
2. `signingInfo` is `null` today (S1c is a prerequisite), and GET_SIGNATURES for other
   packages must be correct.
3. Privileged-app permissions and "system app" install path (location backends,
   `INSTALL_LOCATION_PROVIDER`): unknown how ACOS PMS grants them; to measure.
4. Size, RAM, boot: not measured. A GMS-class process is far heavier than any module
   (budget: tens of MB APK, hundreds of MiB guest RAM possible). It would be a
   separate lazy process, so it costs nothing when unused, but it breaks the "light
   session" story when used, and every session that attaches it pays a process.
5. FCM through microG talks to Google's real MCS servers with a real device check-in
   (registers a synthetic device identity with Google). Needs the `network` module,
   is non-deterministic, and agents cannot trigger a push without the app project's
   server credentials. It does not give ACOS what ACOS needs (scripted, repeatable
   push).
6. Play Integrity "mostly" means microG forwards to Google's DroidGuard on a device;
   in ACOS the verdict would not be a genuine-device attestation. See section 5.
7. Fused location is the clear win: microG's fused provider sits on
   `LocationManager`, which the ACOS `location` module already scripts. So (c) gives
   fused-location handoff without us writing the AIDL.

Cost: spike S8 (2 slices) to decide; adopting it is L. Metrics: 0 when not attached.
Honesty: acceptable only with the spoof flag explicit and the verdict labelled.

### (d) Hybrid (recommended)

(a) always, (b) limited to FCM scripted, (c) as a go/no-go spike for fused location
and richer sign-in. Reasons:

- (a) fixes real crash risks for every app, with no metric cost.
- FCM scripted gives agents the one GMS flow they most need to test (push arrives,
  notification shown, tap) deterministically, without Google servers.
- (c) is the only reuse-ladder route to fused location, but carries the spoofing and
  weight issues, so it earns a spike, not a roadmap commitment.
- No option attaches anything automatically; `gms` stays `off` unless asked.

## 4. Recommendation and decisions for the owner

Build (a) then (b)-FCM; spike (c). Order by value: S1 and S2 first, they also unblock
Custom Tabs, TTS and Billing-style "optional service" flows.

S4 working defaults (lead defaults pending owner confirmation): **A / A / A**.
Decision 1 default A: never spoof Google's signature; `isGooglePlayServicesAvailable`
stays `9`. Decision 2 default A: one optional `gms` module with `fcm` config.
Decision 3 default A: fused location uses the apps' `LocationManager` fallback plus the
existing `location` module; microG is excluded from v0.10.0. The FCM `gms` module is in
v0.10.0 scope for scripted token and data-only push tests.

Decisions (options; working default marked first):

1. **Spoof Google's signature in PMS, opt-in.** A) never (availability stays `9`,
   microG not usable) — **default**; B) only in `scripted`/microG with a verdict
   label; C) default on (rejected: fake success).
2. **Module name and shape.** A) one `gms` module with `fcm` sub-config (one attach,
   one doc row) — **default**; B) separate `gms.fcm`, `gms.location` modules.
3. **Where fused location comes from.** A) leave to apps' `LocationManager` fallback
   plus `location` module — **default**; B) microG after the spike (not in v0.10.0).

## 5. What cannot work, stated honestly

- **Play Integrity / SafetyNet:** the token is a Google-signed attestation of a genuine
  device and a Play-installed app. ACOS is neither. Any answer other than an error is a
  fake pass. Verdict must be `unsupported` with a clear reason (existing
  `REQUIRES_GMS` / `NEEDS_REAL_DEVICE` codes apply); never scripted.
- **Play Billing:** purchases need the Play Store app and Google's backend. With the
  Store absent the library returns `BILLING_UNAVAILABLE`; ACOS should keep that real
  path. No stub that reports purchases.
- **Real FCM delivery:** needs Google's push channel and the app project's credentials.
  ACOS offers scripted delivery of the same intent; verdicts must say `scripted push`.
  The v0.10.0 `gms` module is that labelled test double, not real FCM.

### v0.10.0 `gms` FCM status and limits

- **Profiles and cost.** `off` is the default and creates no synthetic package, UID,
  SEND grant, Messenger node, connection, broadcast hook, process or timer; it adds only
  the module catalog row. `stub` installs the synthetic unsigned package, SEND
  reservation and `AcosFcmService` node, answers every Messenger request with
  top-level `unsupported:true`, and refuses `set_token`/`push`. `scripted` adds the
  configured token reply, `what=2` delivery acks and data-only `push`. Both attached
  profiles report their exact label (`gms:stub(fcm)`/`gms:scripted(fcm)`) and
  `spoofed_signature:false`; `off` has no attached label. The module budget remains
  estimated (1 MiB / 5 ms).
- **Controls.** `status` (read-only; never exposes a token), `set_token {token}`
  (scripted only; non-empty, at most 4096 UTF-8 bytes), `push {data, from?,
  message_id?}` (scripted only; closed schema, 4096-byte data cap, reserved
  `google.*`/`gcm.*` protocol keys rejected, at most 64 pending ack IDs).
- **Permission boundary and no cold start.** The synthetic package owns
  `com.google.android.c2dm.permission.SEND` and is the only holder of that grant.
  `push` sends from that synthetic UID to the primary running package; it queues only
  eligible live receivers (exported and not requiring a permission GMS lacks) and
  counts only transactions actually queued for the push. Private receivers, missing
  grants, stopped processes and targets that fail enqueue contribute zero. `push`
  never starts an app, service or process; a push with no queued target returns
  `matched: 0` and records no pending ack ID.
- **Unconfigured token and error paths.** An omitted `fcm.token` leaves the token
  unset; `what=1` without a configured token, token delete, `gcm.topic` subscribe and
  topic scope return nested `data.error: "SERVICE_NOT_AVAILABLE"`, never a synthetic
  default token. `what=3/4/5` and unknown request types return top-level
  `unsupported:true`.
- **Queued vs acknowledged vs app-observed.** `matched` proves the controller queued
  the RECEIVE transaction for a live receiver. A single-use accepted `what=2` ack
  (top-level `ack:true`, matching queued ID and caller) proves the app receiver sent
  the ack; replay/unknown/wrong-caller IDs get top-level `ack:false`. Only an app-side
  UI or log assertion proves the app observed the payload; a queue count or ack alone
  never proves notification display or `onMessageReceived`.
- **Unsupported.** Legacy `com.google.iid.TOKEN_REQUEST`, `MessengerCompat`, RPCs
  3-5, notification messages and notification click/dismiss/display handling,
  `isGooglePlayServicesAvailable == 0` or Google signature verification, real FIS
  IDs/auth tokens/app IDs and HTTPS to Google, real FCM transport, Play Integrity,
  SafetyNet, Billing, Store/Review/Asset Delivery and other genuine Google services.
  Real `FirebaseMessaging.getToken()` still requires an offline-unavailable FIS
  HTTPS exchange; the framework-only fixture proves the scripted Messenger reply, not
  real SDK registration. The optional S6 local real-SDK oracle is not run by the
  release gate and no dynamic real-SDK claim is made here.
- **In-app updates, asset-pack download:** need the Play Store; keep the real
  `PLAY_STORE_NOT_FOUND` path (already the behaviour). Local asset packs can be
  tested by installing the packs as splits, a separate feature.
- **Anything that checks the Play signature** (Play Core's `PhoneskyVerificationUtils`,
  `isGooglePlayServicesAvailable == 0`): only passes with a spoofed signature.

## 6. Acceptance scenarios

Scenario files go under `scenarios/`, negatives under `scenarios/negative/`, matching
existing module work (`camera-off.yaml`, `keystore-off.yaml`). Fixture
`fixtures/apps/gms-probe` (framework calls only, shown on screen as `name => result`
lines); a prototype exists in this worktree as an uncommitted measurement harness and is
slice S2.

### Option (a), honest-absent

Positive `gms-absent.yaml` (module not attached): asserts every line below.

```
pm.getPackageInfo(gms) / getApplicationInfo / vending / gsf => THROW NameNotFoundException
pm.resolveService(c2dm.REGISTER@gms)        => ok:null
pm.queryIntentServices(...@gms)             => ok:[]
pm.queryBroadcastReceivers(...@gms)         => ok:[]
pm.checkSignatures(own, gms)                => ok:-4       (SIGNATURE_UNKNOWN_PACKAGE)
pm.getInstalledPackages(0)                  => ok:no gms/vending/gsf entry
bindService(gms action) / bindService(explicit gms class) => ok:false
startService(c2dm.REGISTER@gms)             => ok:null
startActivity(market://gms)                 => THROW ActivityNotFoundException
pm.getPackageInfo(own,SIGNING_CERTIFICATES).signingInfo => ok:non-null, 1 signer
```

Plus: verdict carries a `gms_probed` note naming which GMS packages/actions the app
asked about; `acos_status` lists the info prompt.

Negative `negative/gms-absent-wrong.yaml` (`expectation: fail`): same fixture, asserts
`bindService(gms action) => ok:true` and `resolveService => ok:<non-null>`. Must be
`fail`, never `pass` (proves ACOS does not pretend a GMS service exists).

### Option (b), `gms` module FCM, profile `scripted`

Positive `gms-fcm-scripted.yaml` (`services: [{id: gms, profile: scripted, config:
{fcm: {token: "acos-test-token"}}}]`), fixture with a `FirebaseInstanceIdReceiver`-
style receiver and a Messenger/`Rpc`-compatible token client (framework only):

```
service_ctl gms status      => profile scripted, fcm.token set, spoofed_signature false
app token request           => token "acos-test-token" on screen
service_ctl gms push {data: {title: "hi"}} => app shows "push: hi" (RECEIVE broadcast delivered)
isGooglePlayServicesAvailable (local real-lib run only) => 9, unchanged (no spoof)
verdict fidelity/note       => names `gms:scripted(fcm)`
```

Negative `negative/gms-fcm-wrong-payload.yaml`: asserts `push: bye` after sending
`hi`. Must be `fail`. Second negative `gms-fcm-off.yaml` (module not attached):
`token request` fails with the library's own error and `service_ctl gms push` returns
`UNSUPPORTED_ANDROID_API` (module `gms` off), no delivery.

Real-library oracle (local only, not CI): rerun the prototype `gms-libs-probe` with
the module attached; `FirebaseMessaging.getToken()` resolves to the scripted token and
a pushed message reaches `onMessageReceived`. Recorded in
`results/handoff/<TASK>/REPORT.md` with the numbers.

### Option (c) spike (microG), go/no-go

Go only if all hold: microG + FakeStore install with `--extra-apk`; with spoof flag the
real `isGooglePlayServicesAvailable` returns 0; real fused `getLastLocation` returns
the `location` module's scripted fix; added RAM per attached session and cold bind time
are measured and reported; with the flag off nothing changes (probe returns 9).
Negative: with spoof off, the same scenario must report availability `9` (`fail`
against an "expect 0" assertion).

## 7. Slice plan (each at most about 60 minutes of agent work)

Docs touched per slice as needed: `docs/MODULES.md` (generate), `docs/AGENT_GUIDE.md`,
`docs/internals/decisions.md`, `docs/explorer/explorer.html`; check commands in
AGENTS (`cargo test -p acos-mcp --test docs --test guide --test documentation_args`,
`cargo test -p acos-services --test modules_doc`).

| Slice | Content | Files | Done when |
|---|---|---|---|
| S1a | AMS: unresolved `bindService` returns 0, unresolved `startService` returns null `ComponentName`; add `services/core/java/com/android/server/am` to the AOSP sparse checkout to confirm; keep ISE only where AOSP throws | `ams.rs` + unit tests | `bindService(...) => false` in probe; existing service tests green |
| S1b | PMS: `resolveService`, `queryIntentServices`, `queryIntentReceivers` computed from `ManifestDb` (empty/null when nothing matches; service `ResolveInfo` for matches), `getInstalledPackages`, `checkSignatures` | `pms.rs`, `parcelable.rs`, `manifest_resolve.rs` | probe lines for these match section 6; a matching service in a fixture resolves |
| S1c | PMS: `signingInfo` for `GET_SIGNING_CERTIFICATES` from the APK signing block | `pms.rs`, `acos-apk` | probe `signingInfo` non-null; `checkSignatures` consistent |
| S2 | Fixture `gms-probe` + scenarios `gms-absent` and `negative/gms-absent-wrong`; add to `build-apps.sh` | `fixtures/apps/gms-probe`, `scenarios/` | both scenarios give the expected pass/fail |
| S3 | Diagnostics: `gms_probed` counter and info prompt for GMS/vending/gsf package or action probes; verdict note; docs | `pms.rs`, `ams.rs`, `capability_prompts.rs`, `docs/AGENT_GUIDE.md` | prompt visible in `acos_status`; MCP docs tests green |
| S4 | Owner decisions in section 4 recorded as ADR working defaults A/A/A in `docs/internals/decisions.md` (lead defaults pending owner confirmation) | docs | done (v0.10.0) |
| S5a | Static trace of what real firebase-messaging 25 + cloud-messaging 17.2 expect when a synthetic gms package exists (version gates, intents, Messenger replies); recorded in `results/handoff/V0100/REPORT.md` section D | notes only | contract documented (static) |
| S5b | Module `gms` skeleton: profiles `off`/`stub`/`scripted`, synthetic gms package with SEND permission, `status`; `modules_doc` regenerated; detach removes everything | `modules/gms.rs`, `module.rs`, `docs/MODULES.md` | conformance kit green; `off` unchanged |
| S5c | FCM token: serve the token request, `set_token` | `modules/gms.rs` | scenario token line passes |
| S5d | FCM push: `push` op delivers RECEIVE to the app's receiver; scenarios `gms-fcm-scripted`, negatives | `modules/gms.rs`, `scenarios/` | positive pass, both negatives fail |
| S6 | Local real-library oracle run recorded (gms-libs-probe against the module) | `results/handoff/GMS6/REPORT.md` | token + `onMessageReceived` observed |
| S7a | microG spike: install via `--extra-apk`, find what fails (no spoof); deferred, not in v0.10.0 | notes | not scheduled |
| S7b | microG spike: opt-in spoof flag and fused location handoff; measure RAM/boot; deferred, not in v0.10.0 | notes | not scheduled |

Dependencies: S2 needs S1a/S1b; S3 needs S2; S5x need S4; S7 needs S1c.
v0.10.0 scope: the FCM `gms` module (S5b-S5d, delivered as the G1-G4 slices) is
implemented on `release/0.10.0`, including protected broadcast delivery and synthetic
host-owned binds, as scripted test-double behaviour only. S6 is a local real-library
oracle only; S7 microG is excluded.

S1a-S3 as built: `ManifestDb::find_service`/`matching_services`/`matching_receivers` (a
filter without `CATEGORY_DEFAULT` now resolves for a service, an intent with no action,
data or type matches nothing, the first match wins as in `resolveServiceInternal`);
`PmsState` answers `resolveService`, `queryIntentServices`, `queryIntentReceivers`,
`getInstalledPackages`, `checkSignatures` (`ResolveInfo` component union marker 1/2/3,
`FieldOp::ComponentUnion`); `signingInfo` is the `SigningInfo`/`SigningDetails` spec
(DEX-verified `Full`) under `GET_SIGNING_CERTIFICATES`; probes are counted in
`CapabilityPromptState::gms_probes()` and written to `art-frames/gms-probed.json`, which
`acos verify` copies into `verdict.json` (`gms_probed`, plus a `notes` line). Known
limits: package visibility (`<queries>` filtering) is not modelled, the legacy
`PackageInfo.signatures` field is still filled without `GET_SIGNATURES`, `checkUidSignatures`
is still `UNSUPPORTED_ANDROID_API`, past-signing-certificate lineage and `mPublicKeys` are
sent as null, and the receiver `ActivityInfo` is built from the declared component
(name, package, exported) without meta-data or permission.

## 8. Repro (local only)

- `ACOS_APP_ONLY=gms-probe tools/build/build-apps.sh`, then `acos verify` with a
  scenario that launches `dev.acos.fixtures.gmsprobe/.MainActivity` and read
  `logs/logcat.txt` (tag `AcosGmsProbe`).
- `gms-libs-probe` compiles against the owner's Gradle cache jars (play-services-base
  18.5.0, basement 18.5.0, tasks 18.2.0, cloud-messaging 17.2.0, firebase-messaging
  25.0.1, firebase-common 22.0.1, installations 19.0.0, Play review 2.0.2). Those are
  proprietary or third-party binaries: never committed, never redistributed.
- RefApp: `scenarios/refapp-home.yaml` on `.cache/refapp/...f344272-x86_64-release-unsigned.apk`
  passes on main; its logcat carries the `PlayCore` lines quoted above.
