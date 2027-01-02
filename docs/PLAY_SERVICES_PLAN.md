# Google Play Services / Firebase compatibility plan

Status: slices S1a-S3 (option (a), honest-absent plus diagnostics) are implemented on
`release/0.10.0` (results: `results/handoff/GMS-ABSENT/REPORT.md`). S4 working defaults
started as **A / A / A** and the owner-approved v0.10.0 expanded scope keeps the default
behavior: never spoof Google's signature by default, one optional `gms` module with `fcm`
config, and fused location via the apps' `LocationManager` fallback plus the existing
`location` module. S5a static contract is recorded in `results/handoff/V0100/REPORT.md`
section D. G1-G4 implement the optional `gms` module (`off` default; `stub`/`scripted`,
`hot`) as a labelled framework test double: synthetic unsigned `com.google.android.gms`
(versionCode `230000000`), package-local SEND grant, host-owned `IMessenger` REGISTER bind
without cold start, configured token replies, delivery acks and data-only RECEIVE push. It
reports `gms:scripted(fcm)` or `gms:stub(fcm)` and `spoofed_signature:false`, never real
Google Play services or FCM. S6 is an optional local real-SDK oracle only, not a release
claim. The v0.10.0 release also ships an explicit, opt-in offline `gms: microg` profile:
the stock microG Services and Companion APK pair is fetched by a pinned script, never
shipped or enabled by default, verified before activation, and labelled
`gms:microg+spoofed-signature` when active. MicroG runs only in Sessions with `network: off`
(an attached `webview` follows the Session network rules and is offline too) and never shares a Session with `gms: scripted`. Evidence for G1-G4 and the
opt-in microG slices is in `results/handoff/V0100/REPORT.md`.
Roadmap item: Tier 2 #5 (`docs/ROADMAP.md`).
Baseline measured 2026-12-01 on `origin/main` 2974cbce7, real ART (`raydo verify --engine art`).

## 1. Summary

- Raydo already answers most "GMS is absent" questions the way Android does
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
  limited to FCM token and scripted push, and add the explicit offline opt-in `gms: microg`
  profile for verified fused location. Never emulate Play Integrity or Billing.

## 2. Entry points: mechanism, library behaviour without GMS, Raydo today

"How common" is a judgement from the library mechanics and RefApp, not a measured
corpus. The only corpus run (`results/compat/K1.md`) is F-Droid style apps, which avoid
GMS by construction, and reported "0 in the launch path"; it does not bound the
production-app share.

| # | Entry point | Mechanism (client lib) | Library behaviour with GMS absent | Raydo today (measured) | Prevalence |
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

Code pointers (pre-S1 baseline): `crates/raydo-services/src/ams.rs` (`resolve_component` returns
`IllegalState`; `bind_service`, `start_service`), `crates/raydo-services/src/pms.rs`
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
  (`capability_prompts.rs`): "app probed Google Play services; Raydo answered absent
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
  Spoofing is opt-in only (decision 1 in section 4) and never default; it is implemented
  only for the explicit offline `gms: microg` profile (section 5).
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

Apache-2.0 (verified at github.com/microg/GmsCore). Installable through
`--extra-apk` (multi-package install, lazy process, cross-process `bindService`
exists in `service_bind.rs`). Its own status wiki lists: Cloud Messaging full, fused
location full (geofencing none), Play Integrity / SafetyNet "mostly" (see caveat
below), asset delivery "mostly", in-app updates none, Google Sign-In partial, Billing
and Credential Manager not listed. microG also needs `com.android.vending`
(companion/FakeStore) for Play Core. v0.10.0 delivers this path as the explicit,
`gms: microg` profile (offline guest sockets) in section 5.

What blocks or complicates it on Raydo:

1. **Signature spoofing.** Google libs verify Google's certificate on
   `com.google.android.gms`; microG is signed differently, so the platform must lie
   about its signature (`FAKE_PACKAGE_SIGNATURE`). microG documents this as a ROM
   feature. Raydo implements this only as opt-in, reply-only emulation for the verified
   active stock pair under the primary UID and signing flags, with the verdict label
   `gms:microg+spoofed-signature`; it is never on by default.
2. `signingInfo` is `null` today (S1c is a prerequisite), and GET_SIGNATURES for other
   packages must be correct. S1c is implemented and stored records stay real.
3. Privileged-app permissions and "system app" install path (location backends,
   `INSTALL_LOCATION_PROVIDER`): Raydo grants only declared location permissions and the
   narrow `UPDATE_APP_OPS_STATS` broker permission to the verified active
   `com.google.android.gms`, and never bypasses the client app's own location grant.
4. Size, RAM, boot: measured in the isolated container runner (section 5). A GMS-class
   process is far heavier than any module (the stock Services APK alone is about
   108.5 MB; active microG adds startup and memory costs). It is a separate lazy process,
   so it costs nothing when unused, but every Session that attaches it pays a process.
5. FCM through microG talks to Google's real MCS servers with a real device check-in
   (registers a synthetic device identity with Google). The networked path needs the
   `network` module, is non-deterministic, and agents cannot trigger a push without the
   app project's server credentials. The v0.10.0 `gms: microg` profile keeps guest
   sockets offline (`network: off`) and does not offer networked FCM or Play Store behavior.
6. Play Integrity "mostly" means microG forwards to Google's DroidGuard on a device;
   in Raydo the verdict would not be a genuine-device attestation. See section 5.
7. Fused location is the clear win: microG's fused provider sits on
   `LocationManager`, which the Raydo `location` module already scripts. So (c) gives
   fused-location handoff without us writing the AIDL.

Cost: delivered as the opt-in `gms: microg` slices (MG0-MG8). Metrics: 0 when not
attached; exact measured costs are in section 5.
Honesty: acceptable only with the spoof flag explicit and the verdict labelled.

### (d) Hybrid (recommended)

(a) always, (b) limited to FCM scripted, and (c) as the explicit offline `gms: microg`
profile for fused location. Reasons:

- (a) fixes real crash risks for every app, with no metric cost.
- FCM scripted gives agents the one GMS flow they most need to test (push arrives,
  notification shown, tap) deterministically, without Google servers.
- (c) gives the reuse-ladder route to fused location. It remains opt-in, without guest sockets, and
  labelled because of the signature-emulation and weight costs.
- No option attaches anything automatically; `gms` stays `off` unless asked.

## 4. Recommendation and decisions for the owner

Build (a) then (b)-FCM; the owner-approved v0.10.0 expanded scope delivers (c) as an
explicit opt-in offline `gms: microg` profile. Order by value: S1 and S2 first, they also
unblock Custom Tabs, TTS and Billing-style "optional service" flows.

S4 working defaults started as **A / A / A**, and default behavior stays A/A: never spoof
Google's signature by default (`isGooglePlayServicesAvailable` stays `9`), one optional `gms`
module with `fcm` config, and fused location through the apps' `LocationManager` fallback
plus the existing `location` module. The expanded scope adds one explicit exception: the
opt-in `gms: microg` profile (guest sockets offline) described in section 5. The FCM `gms` module is in
v0.10.0 scope for scripted token and data-only push tests.

Decisions (options; effective default marked first):

1. **Spoof Google's signature in PMS, opt-in.** A) never (availability stays `9`, default for
   every ordinary or `scripted` Session) — **default**; B) only for the explicit offline
   `gms: microg` profile with a verified stock pair, reply-only to the primary UID under
   signing flags, and the verdict label `gms:microg+spoofed-signature`; C) default on
   (rejected: fake success). Option B is implemented for `gms: microg` only.
2. **Module name and shape.** A) one `gms` module with `fcm` sub-config (one attach, one doc
   row) — **default**; B) separate `gms.fcm`, `gms.location` modules. The `microg` profile
   takes no config and is mutually exclusive with other `gms` profiles in a Session.
3. **Where fused location comes from.** A) leave to apps' `LocationManager` fallback plus
   `location` module — **default**; B) explicit opt-in `gms: microg` profile after identity
   verification, with guest sockets offline, on top of the scripted `location` module.

## 5. What cannot work, stated honestly

- **Play Integrity / SafetyNet:** the token is a Google-signed attestation of a genuine
  device and a Play-installed app. Raydo is neither. Any answer other than an error is a
  fake pass. Verdict must be `unsupported` with a clear reason (existing
  `REQUIRES_GMS` / `NEEDS_REAL_DEVICE` codes apply); never scripted.
- **Play Billing:** purchases need the Play Store app and Google's backend. With the
  Store absent the library returns `BILLING_UNAVAILABLE`; Raydo should keep that real
  path. No stub that reports purchases.
- **Real FCM delivery:** needs Google's push channel and the app project's credentials.
  Raydo offers scripted delivery of the same intent; verdicts must say `scripted push`.
  The v0.10.0 `gms` module is that labelled test double, not real FCM.

### v0.10.0 `gms` FCM status and limits

- **Profiles and cost.** `off` is the default and creates no synthetic package, UID,
  SEND grant, Messenger node, connection, broadcast hook, process or timer; it adds only
  the module catalog row. `stub` installs the synthetic unsigned package, SEND
  reservation and `RaydoFcmService` node, answers every Messenger request with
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
  `isGooglePlayServicesAvailable == 0`): only passes with a spoofed signature. The
  explicit offline `gms: microg` profile provides that reply scoped to the verified active
  pair and labels it `gms:microg+spoofed-signature`; ordinary and `scripted` Sessions keep
  `spoofed_signature:false`.

### v0.10.0 opt-in `gms: microg` contract and limits

- **Pinned opt-in fetch, never shipped or default.** `tools/gms/fetch-microg.sh` downloads
  and verifies the stock pair for release `v0.3.18.252432` into the private microG cache:
  - microG Services: `com.google.android.gms-252432036.apk`, package
    `com.google.android.gms`, versionCode `252432036`, versionName `0.3.18.252432`,
    SHA-256 `1094fa60ace2367ac52bd08d1bd4f33fa8144ba930e355121b28234b8ebbf382`.
  - microG Companion: `com.android.vending-84022636.apk`, package `com.android.vending`,
    versionCode `84022636`, versionName `0.3.18.40226`, SHA-256
    `3f1bde2f72bca746fbb53b61a32c2a85fcb026f886ee96d6fe9a05de9a6c6d5b`.
  - Both APKs must carry exactly one signer certificate with SHA-256
    `9bd06727e62796c0130eb6dab39b73157451582cbd138e86c468acc395d14165`.
  The script verifies the signer, package, version and SHA-256 before it publishes any file
  to the cache. The APKs are never committed to the repository and never enabled by default.
  No default Session reads the microG cache or stages these packages; unused profiles leave
  the cache untouched.
- **Offline and exclusive profile rules.** `gms: microg` requires `network: off`. Raydo
  rejects `gms: microg` while `network` is attached and rejects `network` while
  `gms: microg` is attached, in both directions and in either launch or live attach
  (`attach`/`attach_live`), before APK inspection or permission mutation. It also rejects
  multiple `gms: microg` entries, `gms: microg` mixed with any other `gms` profile in either
  order, and any `microg` config or FCM token. Rejection happens before staging or state
  changes. The rule covers guest sockets only: an attached `webview` still uses the Host
  network, so an app can reach the Internet through a WebView.
- **Verified identity before activation.** Raydo inspects both staged APKs before host
  mutation: exact package pair, version floor, full v2 signature verification against the
  pinned release signer, and approved `fake-signature` metadata resolved from resources.
  Activation requires both verified packages to be installed with matching installed UID,
  file SHA-256 and single stored signer certificate digest. Missing, untrusted, rolled-back,
  substituted or forged package records fail closed. A single pending package never
  activates or spoofs. Detach removes both extra packages and restores prior permission
  state.
- **Narrow, labelled signature emulation.** When verified active, `getPackageInfo` and
  `getInstalledPackages` return the approved fake certificate only for
  `com.google.android.gms` and `com.android.vending`, only to the nonzero primary package
  UID, and only when a signing flag (`GET_SIGNATURES` or `GET_SIGNING_CERTIFICATES`) is set.
  Replies clone the package record and patch only the reply copy. Stored PMS records, package
  tables and `checkSignatures` stay real. Every verdict row for the active module carries
  `fidelity_label: gms:microg+spoofed-signature` (status reports `spoofed_signature:true`
  for this profile only), including failed operations. Ordinary and `scripted` Sessions
  never spoof and carry no microG label.
- **Narrow verified broker grant.** Raydo grants `android.permission.UPDATE_APP_OPS_STATS`
  only to the verified active `com.google.android.gms` package and only when its manifest
  declares that permission. `com.android.vending` never receives it. The grant is cleared on
  deactivation and detach; a prior grant is restored. The grant lets verified microG perform
  cross-UID AppOps proxy attribution for fused location, and it never bypasses the client
  app's own location permission. AppOps models the API-34 operation table, direct
  note/start/finish, and one-hop proxy attribution with caller UID/PID checks; mode
  mutation, watchers, history and callbacks stay `UNSUPPORTED_ANDROID_API`.
- **Failure modes and controls proved.** Missing package pair and untrusted/staged-invalid
  pair fail closed (`isGooglePlayServicesAvailable` returns `9` / `SERVICE_INVALID`, no fused
  bind or location delivery, no microG verdict label). Active microG with no client location
  grant returns `SecurityException`; a Session location permission `none` or a disabled
  location setting returns `last=null` and no updates. The positive fused control passed
  `34/34` steps; split controls passed: `absent` `22/22`, `untrusted` `22/22`, `denied`
  `21/21`, `session-denied` `19/19`, `disabled` `21/21`, `changed-a` `34/34`. The wrong-point
  negative failed with `ASSERTION_FAILED` at step `8`. A concurrent two-Session pair driver
  passed with `ok=true`, `overlap=true`, `34/34` steps per Session, and no cross-delivery,
  label leak, egress, check-in or retry. The ordinary Session (`location-probe`) passed
  `12/12` with zero label occurrences. Scripted FCM scenarios remain unchanged:
  `total=8 passed=3 pinned_failed=5 failed=0 skipped=0 unsupported=0 false_pass=0
  expectation_mismatch=0`.
- **Exact measured costs (MG8, isolated container tier, binaries built from `98d19d1b1`, not the
  final v0.10.0 runtime).** `12/12` container batches passed
  with `300/300` valid samples (`30` reps = `30` Sessions / `120` warm updates per active arm
  at `c=1`; `30` reps = `150` pooled Sessions / `600` pooled warm updates per active arm at
  `c=5`), `0` failures, `off_work=0` (the reported `egress_attempts=0` and `retries=0` are
  workload constants, not measurements):
  - `reference` vs `scripted-fcm`: no failed gate and no measured regression on the evaluated
    scripted-FCM latency and idle-CPU metrics within run spread. `c=1` (`N=30`/`120`) launch
    `372.77` vs `371.99` ms, warm callback `18.00` vs `18.00` ms, 60 s idle CPU `13` vs `13`
    ticks. `c=5` (`N=150`/`600` pooled) launch `382.53` vs `378.50` ms, warm callback
    `18.00` vs `18.00` ms, warm op `44.64` vs `46.22` ms.
  - `microg-installed-unused`: `gms:off`, zero off-work; pooled install cost `792.43` ms
    (`c=1`, `N=30`) / `1167.46` ms (`c=5`, `N=150`); 60 s idle CPU `7` (`c=1`) / `19` (`c=5`)
    ticks.
  - `microg-active`: pooled cold first fix `2558.58` ms (`c=1`, `N=30`) / `3126.18` ms
    (`c=5`, `N=150`), cold tap-to-callback `48.03` ms (`c=1`) / `171.17` ms (`c=5`); warm
    dispatch-to-callback `2.00` ms median / `3.00` ms p95 across `120` (`c=1`) and `600`
    (`c=5`) pooled updates; 60 s idle CPU `7` (`c=1`) / `23` (`c=5`) ticks; idle PSS `141.1`
    (`c=1`) / `309.7` (`c=5`) MiB.
  - **Limitations:** there is no Play Store or networked GMS.
    `wakeups` is `null` in the container sampler because the counter is unavailable, and
    voluntary context switches are reported instead. Callback timings use ms-resolution
    logcat stamps. The 60 s idle phase is measured on batch 1 rep 5 per concurrency.
- **Separate first-use service disclosures.** The first-use auto-attach of `media.session`
  and `security.keystore` is independent of microG and of `gms`. Neither service attaches
  `gms`; neither requires microG. Both are proven in their own isolated container batches
  (MA: `4/4` batches, `100/100` valid samples, `off_work=0`). An omitted `media.session`
  stays `off` with zero session state and attaches `scripted` once on the first valid
  `ISessionManager.createSession` transaction (`auto: first media.session transaction`); an
  omitted `security.keystore` stays `off` with zero vault work and attaches `real` once on
  the first authenticated `raydo.keystore` transaction (`auto: first security.keystore
  transaction`). Explicit specs (including `off`), inherited `RAYDO_ART_KEYSTORE`, manual
  attach and detach always win. Unused arms report `media.session:off` /
  `security.keystore:off`, `off_work=0`, zero active events, and zero vault
  directories/files/bytes. Omitted first-use matches explicit-attached latency, CPU and PSS
  within run spread. Explicit-off refusal latency is kept separate from active first-call
  latency: media `462.79` ms median (`c=1`) and `454.50` ms (`c=5`); keystore `315.19` ms
  (`c=1`) and `331.76` ms (`c=5`). Both explicit-off negative twin scenarios fail with the
  expected `ASSERTION_FAILED`. Exact arm tables and parity numbers are in
  `docs/AGENT_GUIDE.md` and `results/handoff/V0100/REPORT.md` (MA).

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
asked about; `raydo_status` lists the info prompt.

Negative `negative/gms-absent-wrong.yaml` (`expectation: fail`): same fixture, asserts
`bindService(gms action) => ok:true` and `resolveService => ok:<non-null>`. Must be
`fail`, never `pass` (proves Raydo does not pretend a GMS service exists).

### Option (b), `gms` module FCM, profile `scripted`

Positive `gms-fcm-scripted.yaml` (`services: [{id: gms, profile: scripted, config:
{fcm: {token: "raydo-test-token"}}}]`), fixture with a `FirebaseInstanceIdReceiver`-
style receiver and a Messenger/`Rpc`-compatible token client (framework only):

```
service_ctl gms status      => profile scripted, fcm.token set, spoofed_signature false
app token request           => token "raydo-test-token" on screen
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

### Option (c) opt-in `gms: microg` profile verification

The opt-in profile is verified by named Rust behavior tests (`microg_identity`,
`microg_signature_scope`, `gms_module`, AppOps direct/proxy tests) and by local
fused-location verification controls. Required behavior: the stock pair installs only
when explicitly requested in an offline Session; with the verified profile active, real
`isGooglePlayServicesAvailable` returns `0` and fused `getLastLocation` returns the
`location` module's scripted fix; absent or untrusted pairs fail closed with availability
`9` and no microG verdict label; denied, session-denied and disabled location controls
fail honestly. Costs and limitations are measured in the isolated container tier (section
5). Ordinary and `scripted` Sessions never spoof a signature and carry no microG label.

## 7. Slice plan (each at most about 60 minutes of agent work)

Docs touched per slice as needed: `docs/MODULES.md` (generate), `docs/AGENT_GUIDE.md`,
`docs/internals/decisions.md`, `docs/explorer/explorer.html`; check commands in
AGENTS (`cargo test -p raydo-mcp --test docs --test guide --test documentation_args`,
`cargo test -p raydo-services --test modules_doc`).

| Slice | Content | Files | Done when |
|---|---|---|---|
| S1a | AMS: unresolved `bindService` returns 0, unresolved `startService` returns null `ComponentName`; add `services/core/java/com/android/server/am` to the AOSP sparse checkout to confirm; keep ISE only where AOSP throws | `ams.rs` + unit tests | `bindService(...) => false` in probe; existing service tests green |
| S1b | PMS: `resolveService`, `queryIntentServices`, `queryIntentReceivers` computed from `ManifestDb` (empty/null when nothing matches; service `ResolveInfo` for matches), `getInstalledPackages`, `checkSignatures` | `pms.rs`, `parcelable.rs`, `manifest_resolve.rs` | probe lines for these match section 6; a matching service in a fixture resolves |
| S1c | PMS: `signingInfo` for `GET_SIGNING_CERTIFICATES` from the APK signing block | `pms.rs`, `raydo-apk` | probe `signingInfo` non-null; `checkSignatures` consistent |
| S2 | Fixture `gms-probe` + scenarios `gms-absent` and `negative/gms-absent-wrong`; add to `build-apps.sh` | `fixtures/apps/gms-probe`, `scenarios/` | both scenarios give the expected pass/fail |
| S3 | Diagnostics: `gms_probed` counter and info prompt for GMS/vending/gsf package or action probes; verdict note; docs | `pms.rs`, `ams.rs`, `capability_prompts.rs`, `docs/AGENT_GUIDE.md` | prompt visible in `raydo_status`; MCP docs tests green |
| S4 | Owner decisions in section 4 recorded as ADR working defaults A/A/A in `docs/internals/decisions.md`; owner-approved expanded scope adds the explicit offline `gms: microg` profile | docs | done (v0.10.0); default behavior stays A/A |
| S5a | Static trace of what real firebase-messaging 25 + cloud-messaging 17.2 expect when a synthetic gms package exists (version gates, intents, Messenger replies); recorded in `results/handoff/V0100/REPORT.md` section D | notes only | contract documented (static) |
| S5b | Module `gms` skeleton: profiles `off`/`stub`/`scripted`, synthetic gms package with SEND permission, `status`; `modules_doc` regenerated; detach removes everything | `modules/gms.rs`, `module.rs`, `docs/MODULES.md` | conformance kit green; `off` unchanged |
| S5c | FCM token: serve the token request, `set_token` | `modules/gms.rs` | scenario token line passes |
| S5d | FCM push: `push` op delivers RECEIVE to the app's receiver; scenarios `gms-fcm-scripted`, negatives | `modules/gms.rs`, `scenarios/` | positive pass, both negatives fail |
| S6 | Local real-library oracle run recorded (gms-libs-probe against the module) | `results/handoff/GMS6/REPORT.md` | token + `onMessageReceived` observed |
| S7a | microG opt-in: pinned fetch script, exclusive `microg` profile parsing/staging, identity and APK signature verification, regenerated module docs | `tools/gms/fetch-microg.sh`, `modules/gms.rs`, `pms.rs`, `permissions.rs`, `module.rs`, `docs/MODULES.md` | delivered as MG0/MG0B/MG5 (v0.10.0) |
| S7b | microG activation and scope: labelled reply-only signature emulation, narrow `UPDATE_APP_OPS_STATS` broker grant, WorkSource/fused updates, failure/isolation controls, isolated GMS matrix | `modules/gms.rs`, `pms.rs`, `permissions.rs`, `parcelable.rs`, `module.rs`, `tests/` | delivered as MG1/MG6/MG7/MG7N/MG8 (v0.10.0) |

Dependencies: S2 needs S1a/S1b; S3 needs S2; S5x need S4; S7 needs S1c.
v0.10.0 scope: the FCM `gms` module (S5b-S5d, delivered as the G1-G4 slices) is
implemented on `release/0.10.0`, including protected broadcast delivery and synthetic
host-owned binds, as scripted test-double behaviour only. The opt-in offline
`gms: microg` profile is delivered as MG0-MG8: pinned fetch, offline exclusive Sessions,
verified stock pair, reply-only labelled signature emulation, narrow
`UPDATE_APP_OPS_STATS` broker grant, honest failure controls and isolated measurements.
Default Sessions and `scripted` FCM keep `spoofed_signature:false` and no microG label.
S6 is a local real-library oracle only.

S1a-S3 as built: `ManifestDb::find_service`/`matching_services`/`matching_receivers` (a
filter without `CATEGORY_DEFAULT` now resolves for a service, an intent with no action,
data or type matches nothing, the first match wins as in `resolveServiceInternal`);
`PmsState` answers `resolveService`, `queryIntentServices`, `queryIntentReceivers`,
`getInstalledPackages`, `checkSignatures` (`ResolveInfo` component union marker 1/2/3,
`FieldOp::ComponentUnion`); `signingInfo` is the `SigningInfo`/`SigningDetails` spec
(DEX-verified `Full`) under `GET_SIGNING_CERTIFICATES`; probes are counted in
`CapabilityPromptState::gms_probes()` and written to `art-frames/gms-probed.json`, which
`raydo verify` copies into `verdict.json` (`gms_probed`, plus a `notes` line). Known
limits: package visibility (`<queries>` filtering) is not modelled, the legacy
`PackageInfo.signatures` field is still filled without `GET_SIGNATURES`, `checkUidSignatures`
is still `UNSUPPORTED_ANDROID_API`, past-signing-certificate lineage and `mPublicKeys` are
sent as null, and the receiver `ActivityInfo` is built from the declared component
(name, package, exported) without meta-data or permission.

## 8. Repro (local only)

- `RAYDO_APP_ONLY=gms-probe tools/build/build-apps.sh`, then `raydo verify` with a
  scenario that launches `dev.acos.fixtures.gmsprobe/.MainActivity` and read
  `logs/logcat.txt` (tag `RaydoGmsProbe`).
- `tools/gms/fetch-microg.sh` downloads and verifies the pinned microG pair into the
  private microG cache. It requires `ANDROID_HOME` or `ANDROID_SDK_ROOT` with
  `apksigner` and `aapt2`. The stock APKs never enter Git. Attach `gms: microg` only in an
  offline Session (`network: off`); an ordinary Session never reads the cache.
- `gms-libs-probe` compiles against the owner's Gradle cache jars (play-services-base
  18.5.0, basement 18.5.0, tasks 18.2.0, cloud-messaging 17.2.0, firebase-messaging
  25.0.1, firebase-common 22.0.1, installations 19.0.0, Play review 2.0.2). Those are
  proprietary or third-party binaries: never committed, never redistributed.
- RefApp: `scenarios/private/refapp-home.yaml` on `.cache/refapp/pinned-release.apk`
  passes on main; its logcat carries the `PlayCore` lines quoted above.
