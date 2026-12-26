# V012 WebView report

Branch: `v0120/webview`. Status: implementation, tests and docs done; no push and no PR.

## Summary

| Item | Before | After |
|---|---|---|
| 28 WebView apps from `apps-new-100.tsv` | 12 / 28 works | **24 / 28 works** |
| Newly working apps | — | 12 (MoLe, MidnightBeam, NicotinD, LinkDroid, Waistline, RapidSplit, ciphernotes, Bosun, Open Secret Santa, DoliDroid, Ghost, Six Shooter) |
| Remaining app failures | 16 | 4 (2 crash, 2 degraded) |
| WebSettings setter crashes in the 28-app run | 9 apps crashed on unsupported `WebSettings` setters | 0 accepted calls crash; invalid arguments still reject as on Android 14 |
| `WebSettings` parity tests | 0 | 14 broker tests and 5 positive / 5 negative settings scenarios |
| Full WebView scenarios | — | 49 positive pass, 43 negative fail as expected |
| Workability tier 0 | — | 7 / 8 pass; only `check:status` fails (pre-existing `STATUS.md` drift) |
| Workability tier 1 | — | 28 pass, 18 expected negative pins, 1 fail; false passes 0 |

The 100-app unseen baseline was **10 / 23 strict WebView apps**. The 28-app list was rerun for this work; the full 100-app suite was not rerun.

### Settings result table

| Behaviour | Settings / API | Result |
|---|---|---|
| **Real** | `setTextZoom` (> 0) | Applies per document with `text-size-adjust` and mobile text layout. Resets on new navigation. |
| **Real** | `setDefaultTextEncodingName` | Injects `charset` only if the header, BOM and `<meta charset>` omit it. |
| **Real** | `setCacheMode` (`LOAD_DEFAULT`, `LOAD_NO_CACHE`, `LOAD_CACHE_ONLY`) | Mapped to `Network.setCacheDisabled` and Fetch cache handling per view. |
| **Real** | `setMixedContentMode` (0, 1, 2) | `ALWAYS_ALLOW` allows insecure subresources. `NEVER_ALLOW` and `COMPATIBILITY_MODE` block in Fetch per frame origin. Loopback pages behave as in Chromium. |
| **Real** | `setAllowContentAccess` | `content://` loads run through `ContentResolver`. Default is `true`. |
| **Real** | `setAllowFileAccess`, `setAllowFileAccessFromFileURLs` | Per-view `file://` access rules. |
| **Real** | `setAllowUniversalAccessFromFileURLs` | Per-view CORS headers for `file://` documents only. Sibling views stay isolated. |
| **Real** | `setMediaPlaybackRequiresUserGesture` | `false` grants media user activation per view. Sibling views keep their own value. |
| **Real** | `setGeolocationEnabled` | Gates geolocation prompts and grants through the existing location path. |
| **Real** | `setDomStorageEnabled`, `setJavaScriptEnabled`, `setLoadsImagesAutomatically`, `setBlockNetworkImage`, `setBlockNetworkLoads`, `setUseWideViewPort`, `setLoadWithOverviewMode`, `setJavaScriptCanOpenWindowsAutomatically`, `setSupportMultipleWindows`, `setUserAgentString` | Per-view engine settings. Default values match Chromium `AwSettings` on API 34. |
| **Real** | `setDefaultFontSize`, `setDefaultFixedFontSize`, first font-family change | Clamped 1..72, applied per view. |
| **Real** | `CookieManager` file-scheme hooks (`allowFileSchemeCookiesImpl`, `setAcceptFileSchemeCookiesImpl`) and Support Library `getStatics` boundary | Added for apps that call the file-scheme cookie hooks and the Support Library statics boundary. |
| **No effect on Android 14** | `setDatabaseEnabled` | WebSQL is removed. Getter returns `false`. |
| **No effect on Android 14** | `setSafeBrowsingEnabled` | No Safe Browsing service on ACOS. Value stored and returned. Manifest default is `true`. |
| **No effect on Android 14** | `setOffscreenPreRaster` | Value stored and returned. |
| **No effect on Android 14** | `setLayoutAlgorithm(NORMAL, SINGLE_COLUMN, NARROW_COLUMNS)` | Chromium 157 `AwSettings` only checks the value for `TEXT_AUTOSIZING`. These three modes have no visible effect on Android 14. Value stored and returned. |
| **No effect on Android 14** | Deprecated setters (`setSavePassword`, `setSaveFormData`, `setLightTouchEnabled`, `setEnableSmoothTransition`, `setRenderPriority`, `setPluginState`, `setDatabasePath`, `setGeolocationDatabasePath`, `setDefaultZoom`) | Value stored, getter returns it, no engine action. |
| **Limited** | `setMinimumFontSize`, `setMinimumLogicalFontSize` | Value stored (clamped 1..72). Engine does not enforce a minimum font size. |
| **Limited** | `setNeedInitialFocus` | Value stored. Engine does not move initial focus. |
| **Limited** | `setDisabledActionModeMenuItems` (non-zero) | Value stored. Engine has no action-mode menu. |
| **Limited** | `setTextZoom` (<= 0) | Value stored. Engine does not apply a non-positive zoom. |
| **Limited** | `setCacheMode(LOAD_CACHE_ELSE_NETWORK)` | Value stored. Engine serves fresh cache entries but does not serve expired entries without revalidation. |
| **Limited** | `setBuiltInZoomControls(true)` with `setDisplayZoomControls(true)` | Values stored. Engine does not render on-screen zoom buttons. |
| **Limited** | `setLayoutAlgorithm(TEXT_AUTOSIZING)` | Value stored. Engine does not enable text autosizing. |
| **Limited** | Second different font-family change | Value stored after the first `Page.setFontFamilies` call. Engine does not apply the later family change. |
| **Limited** | `CookieManager.setAcceptCookie(false)` after a service or shared worker started | Throws unstructured refusal; the engine cannot strip cookies from those requests. |

Each **Limited** row writes one logcat `W` warning and one Session `unsupported.jsonl` record per view and method. The record has `kind: "webview_limitation"`. A limitation never makes a scenario pass.

Invalid arguments keep Android 14 behaviour: `setLayoutAlgorithm(null)` throws `IllegalArgumentException`; `setBlockNetworkLoads(false)` without `INTERNET` throws `SecurityException`.

### Open list

| Item | Status | Cause / next step |
|---|---|---|
| Assistral 3.2.8 | Degraded `BLANK_WEBVIEW` | Cloudflare/HeadlessChrome detection (`No available adapters.`). The page is blank on the host engine. Needs headless/WebGL adapter compatibility outside the WebView module. |
| ChordReader 2 2.4.2 | Degraded `OBSERVATION_UNSETTLED` | Deadline at about 1720–2048 MiB peak RSS. Unsupported `IBatteryStats.noteResetVideo` and `IAudioService.playerEvent` calls. Memory/audio service issue outside WebView. |
| Classical Music Tagger 1.11 | Crash `APP_CRASHED` | `NullPointerException` in `ContentResolver.getPersistedUriPermissions`; `IUriGrantsManager.getUriPermissions` receiver is null. Service module issue. |
| Stack Tower 3D 1.0.0 | Crash `APP_CRASHED` | `UnsatisfiedLinkError` in `com.google.android.gles_jni.EGLImpl._nativeClassInit`. GLES/native issue. |
| `check:status` workability item | Fail | `STATUS.md` names HEAD `f9306c362`, which was already behind before this branch. Left unchanged to avoid an unrelated status claim. |
| `WebView.findAddress` | Returns `null` | Used by 39 APKs. Not implemented; returns null instead of refusing. |
| `WebView.setWebContentsDebuggingEnabled` | Accepted no-op | Used by 17 APKs. No DevTools endpoint exists in the guest. |
| `TracingController`, `TracingConfig` | Throws structured refusal | Used by 10 APKs. No tracing implementation. |
| `ProxyController`, `ProxyConfig` | Refused / feature false | Used by 8 APKs. `SupportLib.getProxyController` is missing and `ProxyController` is unavailable. |
| `WebViewRenderProcess.terminate`, `setWebViewRenderProcessClient`, `onRenderProcessGone` | Partial | Used by 10 APKs. `terminate()` returns `false`; client is stored but never called because there is one shared host engine process. |
| `WebView.createPrintDocumentAdapter` | Throws structured refusal | Used by 9 APKs. Printing is not implemented. |
| `onReceivedClientCertRequest`, `ClientCertRequest` | Callback never fires | Used by 6 / 7–10 APKs. No client-certificate flow. |
| `WebStorage.getOrigins` | Throws structured refusal | Used by 2 APKs. Usage, quota and delete calls work. |
| `ServiceWorkerClient.shouldInterceptRequest` | Not called | Used by 1 APK. Service worker controller exists (14 APKs use it), but request interception is not wired. |
| `WebSettings.setForceDark` / `getForceDark` | Android 14 framework behaviour | Used by 13 / 10 APKs. Target-34 `AwSettings` has no force-dark control; this is not an ACOS refusal. |
| Other long-tail APIs | Not implemented | Printing, translation, tracing, client certificates, `WebViewRenderProcess`, `WebStorage.getOrigins`, and listed broker limits stay documented in `docs/AGENT_GUIDE.md`. |

## Apps before / after

| App | Before | After | Note |
|---|---|---|---|
| Memo Game (Privacy Friendly) | works | works | — |
| MoLe | degraded `BLANK_WEBVIEW` | **works** | Painted UI and text now pass |
| ChordReader 2 | degraded `GUEST_EXITED` | degraded `OBSERVATION_UNSETTLED` | 2048 MiB peak RSS; service/audio calls unsupported |
| Alligator Bytes | works | works | — |
| MidnightBeam | degraded `BLANK_WEBVIEW` | **works** | Fixed loopback HTTP path; page loads |
| NicotinD | crash `APP_CRASHED` | **works** | `setGeolocationEnabled` no longer throws |
| Motion-UI | works | works | — |
| Sudoku (Privacy Friendly) | works | works | — |
| bicyweather | works | works | — |
| LinkDroid for Linkwarden | crash `APP_CRASHED` | **works** | `setGeolocationEnabled` no longer throws |
| Waistline | crash `APP_CRASHED` | **works** | Per-view universal file access works |
| MultiVNC | works | works | — |
| Finance Manager (PFA) | works | works | — |
| RapidSplit | crash `APP_CRASHED` | **works** | Settings parity |
| ciphernotes | crash `APP_CRASHED` | **works** | `setDatabaseEnabled` accepted as Android 14 no-op |
| Classical Music Tagger | crash `APP_CRASHED` | crash `APP_CRASHED` | `IUriGrantsManager.getUriPermissions` receiver null |
| Bosun | crash `APP_CRASHED` | **works** | `setGeolocationEnabled` no longer throws |
| Assistral | crash `APP_CRASHED` | degraded `BLANK_WEBVIEW` | Cloudflare/HeadlessChrome adapter failure |
| FediPhoto-Lineage | works | works | — |
| Siteswap Generator | works | works | — |
| Open Secret Santa | crash `APP_CRASHED` | **works** | `setGeolocationEnabled` no longer throws |
| Handy Reading | works | works | — |
| DoliDroid | degraded `BLANK_WEBVIEW` | **works** | Paint check passes after page load and text fix |
| Stack Tower 3D | crash `APP_CRASHED` | crash `APP_CRASHED` | Missing `EGLImpl._nativeClassInit` |
| ruNNNpe bridge | works | works | — |
| TrovePass | works | works | — |
| Ghost — Onion Search | crash `APP_CRASHED` | **works** | Geolocation prompt and location path work |
| Six Shooter | crash `APP_CRASHED` | **works** | Settings parity |

Counts: before 12 works, 12 crashes, 4 degraded; after 24 works, 2 crashes, 2 degraded. The 28-app baseline table and the 100-app baseline are in the V012 new-apps report.

## What changed

1. **WebSettings parity and per-view isolation.**
   - The provider accepts every setter that the API 34 emulator accepts.
   - Defaults match Chromium `AwSettings`: UTF-8 encoding, 8 px minimum font sizes, 16 px default font, 13 px fixed font, `NARROW_COLUMNS`, DOM storage off, content access on, file access off, media gesture required, `MIXED_CONTENT_NEVER_ALLOW`, Safe Browsing manifest default true.
   - The broker stores settings per view. Two views and two Sessions keep separate values for file access, universal access, mixed content, cache mode, text zoom and autoplay.
   - The engine applies real values through CDP, Fetch interception and injected document styles.
   - Unsupported visible behaviour records one `webview_limitation` per view and method in the Session `unsupported.jsonl` file and one logcat warning.

2. **Loopback HTTP from guest apps.**
   - The provider opt-in flag `loopbackIntercepts: true` pauses loopback `http` requests for that view.
   - The provider fetches guest loopback URLs with a raw HTTP/1.1 `Socket` in the guest network namespace. `HttpURLConnection` failed on Android cleartext policy.
   - If the guest cannot reach the URL, the provider returns `{"action":"continue"}` and the host engine fetches it directly.
   - `nav.shouldOverride` remains asynchronous outside that opt-in path.

3. **Main-frame navigation and `shouldOverride`.**
   - Server-created views use Fetch interception for main-frame document requests.
   - A denied `shouldOverride` fails the request with `ERR_ABORTED`, emits `navigation.failed`, and does not commit or add history.
   - Explicit app loads skip `shouldOverride`.
   - `view.history` back and forward stop pausing main documents for that navigation. This fixes a Chromium hang where a paused `Page.navigateToHistoryEntry` commits but never fires load or evaluates JavaScript.

4. **Cookie hooks, Support Library statics and interception limit.**
   - Added file-scheme CookieManager hooks.
   - Added Support Library `getStatics`.
   - Raised `MAX_INTERCEPTS`.

5. **Test fixes and docs.**
   - Extended `webview-settings-probe` and added positive / negative parity scenarios.
   - Fixed the `cookie_policy` restart-watcher race: wait for the `engine.restarted` event after a restart.
   - Updated `docs/AGENT_GUIDE.md` in place for defaults, real settings, no-effect settings, limitations, loopback fetch and navigation pauses.
   - Updated compat verification for rich page text and painted native controls around WebView.

## DEX scan

The scan covered 150 local APKs (`compat-apks` and `compat-apks-new`) and found 1,870 public `android.webkit` / `androidx.webkit` method lines. Counts are APKs that reference each method.

Implemented items used by at least 2 APKs:

| API | APKs | Result |
|---|---|---|
| `WebSettings` setters | 2–26 each | Implemented, stored or limitation as in the settings table |
| `WebSettings.setAllowContentAccess` | 26 | Real |
| `WebSettings.setMediaPlaybackRequiresUserGesture` | 25 | Real, per view |
| `WebSettings.setBuiltInZoomControls` / `setDisplayZoomControls` | 26 / 24 | Real storage; on-screen buttons are a limitation |
| `WebSettings.setTextZoom` | 18 | Real; <= 0 is a limitation |
| `WebSettings.setCacheMode` | 18 | Real; `LOAD_CACHE_ELSE_NETWORK` is a limitation |
| `WebSettings.setAllowUniversalAccessFromFileURLs` | 17 | Real, per-view CORS for `file://` documents |
| `WebSettings.setGeolocationEnabled` | 16 | Real |
| `WebSettings.setSafeBrowsingEnabled` | 15 | Android 14 no-op |
| `WebSettings.setDatabaseEnabled` | 13 | Android 14 no-op |
| `WebSettings.setMixedContentMode` | 13 | Real |
| `WebSettings.setDisabledActionModeMenuItems` | 11 | Limitation when non-zero |
| `WebSettings.setOffscreenPreRaster` | 10 | Android 14 no-op |
| `WebSettings.setLayoutAlgorithm` | 7 | No effect for deprecated modes; limitation for `TEXT_AUTOSIZING` |
| `WebSettings.setMinimumFontSize` / `setMinimumLogicalFontSize` | 7 / 2 | Limitation |
| `WebSettings.setDefaultTextEncodingName` | 4 | Real |
| `WebSettings.setNeedInitialFocus` | 2 | Limitation |
| `CookieManager.setAcceptFileSchemeCookies` hooks | 4 | Implemented |
| Support Library `getStatics` | 11 | Implemented |
| `ServiceWorkerController` | 14 | Existing support |

Refused or ignored items above 1 APK are in the open list. The full raw rank output stayed local and was not committed.

## Tests and measurements

| Check | Result |
|---|---|
| `ACOS_WEBVIEW_TEST=1 cargo test -p acos-webview -- --test-threads=2` | **249 passed, 0 failed, 0 ignored** across 19 test targets plus doc-tests. Includes 14 `wv_settings` tests, 5 `cookie_policy` tests and provider/broker tests. |
| `cookie_policy` restart-watcher race stress | 5 / 5 runs passed; 5 tests per run. |
| Docs tests after final edit: `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | 1 + 4 + 14 = **19 passed, 0 failed** |
| `cargo test -p acos-services --test modules_doc` | **2 passed, 0 failed** |
| `tools/verify/check-layout.sh` | `check-private: ok`, `check-layout: ok` |
| `python3 tools/build/gen-webview-provider.py --check` | Exit 0. Provider APK rebuilt locally from source. |
| Positive `scenarios/webview-*.yaml` | **49 / 49 pass** |
| Negative twins | **43 / 43 fail as expected**: 42 `ASSERTION_FAILED`, 1 `APP_CRASHED` (`neg-webview-settings-reject`) |
| Settings groups | Positive and negative pairs: `webview-settings` / `settings-reject` (invalid argument), `settings-encoding`, `settings-cache-only`, `settings-universal`, `settings-autoplay` |
| Settings probes after provider rebuild | Positive `webview-settings` pass; negative `webview-settings-reject` crashed with `IllegalArgumentException: Unsupported value: null` as expected |
| `webview-fair` | **5 / 5 pass** (about 8–10 s each). Each log shows `fair: tap -> page click 3 ms`. |
| `engine_gate` memory gate | Pass. Fixed engine **113.4 MiB PSS** and 8 processes (282.6 MiB RSS). One context **187.9 MiB PSS**, three contexts **198.3 MiB PSS**, **+5.2 MiB per extra context**. Gate limit is 60 MiB. Frames p50 2.51 ms, p95 42.24 ms. |
| Memory before (Wvb report) | Fixed engine 130.3 MiB PSS, 8 processes. One context 211.2 MiB PSS, three contexts 218.9 MiB PSS, +3.9 MiB per extra context. |
| Workability tier 0 | **7 / 8 pass**, 1 fail (`check:status`), false passes **0**. Layout, protocol tests, build, MCP docs tests, services doc tests, scenario app audit and silent skips pass. |
| Workability tier 1 | **28 pass, 18 expected negative pins, 1 fail (`check:status`)**, false passes **0**. All 18 positive pillar scenarios pass. All 18 negative twins fail with expected codes. `mcp:full` and `smoke:system-apps` pass. |

Tier 0 and tier 1 ran on the release build at `a0d91a042`. After that commit, only the `TEXT_AUTOSIZING` limitation warning, its docs entry, and this report changed. The docs tests with MCP scans ran again after that edit. The settings positive and negative probes ran again with the rebuilt provider APK.

The `check:status` failure is pre-existing: `STATUS.md` names HEAD `f9306c362`, which was already behind before this branch. All other workability items pass.

## Commits

- `894cc78a0` feat(webview): honour WebSettings parity, per-view isolation, and limitation reporting
- `0206a6dd6` fix(webview): implement file-scheme CookieManager hooks, SupportLib getStatics, and raise MAX_INTERCEPTS
- `24e2d2341` test(webview): extend webview-settings-probe and add positive/negative parity scenarios
- `e792e2ec3` fix(webview): route guest loopback HTTP requests through provider
- `22a5d0f09` docs: describe WebSettings parity and limitation reporting
- `0a8d5bad2` test(compat): accept rich page text and painted native controls around WebView
- `82a014206` fix(webview): make loopback intercepts opt-in and keep shouldOverride async
- `a3cb10e67` fix(webview): fetch guest loopback HTTP with a raw socket
- `a0d91a042` fix(webview): pause main documents until shouldOverride answers
- `0ec616bc0` fix(webview): report TEXT_AUTOSIZING layout limitation
- This report is committed separately.

## Main files

| Area | Files |
|---|---|
| Broker / engine | `crates/acos-webview/src/view.rs`, `crates/acos-webview/src/server.rs`, `crates/acos-webview/src/view/page.rs`, `crates/acos-webview/src/gate.rs` |
| Provider | `fixtures/apps/webview-provider/src/com/android/webview/chromium/WebViewChromiumCore.java`, `WebSettingsChromium.java`, `AcosCookieManager.java`, `SupportLibBoundary.java` |
| Tests | `crates/acos-webview/tests/wv_settings.rs`, `crates/acos-webview/tests/cookie_policy.rs`, `fixtures/apps/webview-settings-probe/...`, `scenarios/webview-settings*.yaml`, `scenarios/negative/webview-settings*.yaml` |
| Docs | `docs/AGENT_GUIDE.md` |
| Compat check | `tools/compat/run-app-set.py`, `tools/compat/run-emulator-set.py`, `tools/compat/test_run_app_set.py` |
