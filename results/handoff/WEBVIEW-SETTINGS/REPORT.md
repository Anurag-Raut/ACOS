# WEBVIEW-SETTINGS — WebSettings support matrix (v0.8.0 PR11, round 1 fixes)

## Summary

| item | result |
|---|---|
| 1 `file://localhost/...` bypass | **FIXED** — Fetch pattern is `file://*`; broker test covers `file:///etc/hosts` and `file://localhost/etc/hosts` |
| 2 `cacheMode` coercion | **FIXED** — non-integer/null returns `BAD_REQUEST "cacheMode must be an integer"`; test covers null/string/float/bool |
| 3 generated `//` comments | **FIXED** — `WebSettingsChromium.java` regenerated without comments; `--check` passes |
| 4 contradictory getters / `setLayoutAlgorithm` | **FIXED** — getters return `windows-1252`, minimum font sizes `0`, `NORMAL`; `setLayoutAlgorithm(NORMAL)` accepted, others rejected |
| 5 `setNeedInitialFocus` / `setOffscreenPreRaster` / docs grouping | **FIXED** — accept `true`/`false` respectively, reject opposite polarity; docs/REPORT grouping corrected |
| 6 REFAPP BLOCKER: `setDomStorageEnabled(false)` | **FIXED** — per-view `domStorageEnabled` key, script/removal, provider replay, tests, fixture pair |
| 7 `getDefaultFixedFontSize()` | **FIXED** — returns `13` (engine default); fixture/scenario assert defaults |
| 8 `blockNetworkLoads` inline fail | **FIXED** — RequestPaused http(s) fails in the match arm before `MAX_INTERCEPTS`/thread spawn |
| 9 negative race + two-session isolation | **FIXED** — negative triggers via button tap; message asserted in positive fixture; two-session test passes |
| 10 `font_families_applied` timing | **FIXED** — committed immediately after `Page.setFontFamilies` succeeds |
| 11 generator guard / unread field | **FIXED** — empty `getter_key` guarded; `mGeolocationEnabled` removed |
| RefApp card WebView | **NOT REACHABLE ON ACOS** — fresh APK needs AnkiDroid provider (extra APK providers not delivered by ACOS) or WaniKani token (Keystore/network); see §6 |

## 1. Changed files

- `tools/build/gen-webview-provider.py` (+ regenerated
  `fixtures/apps/webview-provider/src/com/android/webview/chromium/WebSettingsChromium.java`)
- `fixtures/apps/webview-provider/src/com/android/webview/chromium/WebViewChromiumCore.java`
- `fixtures/apps/webview-settings-probe/...`
- `crates/acos-webview/src/view.rs`, `crates/acos-webview/src/server.rs`
- `crates/acos-webview/tests/common/mod.rs`, `crates/acos-webview/tests/wv_settings.rs`
- `scenarios/webview-settings.yaml`, `scenarios/negative/webview-settings-reject.yaml`
- `docs/AGENT_GUIDE.md`, `results/handoff/WVB/WIRE.md`, this report

## 2. Support matrix

### Forwarded to the engine (replayed after `view.create` if set before create)

| setter | accepted | action |
|---|---|---|
| `setJavaScriptEnabled` | any bool | `view.create` / `Emulation.setScriptExecutionDisabled` |
| `setUserAgentString` | any string | `view.create` / `view.setUserAgent` |
| `setCacheMode` | integer `LOAD_DEFAULT` (-1), `LOAD_NO_CACHE` (2) | `Network.setCacheDisabled` false/true; non-integer/null → `BAD_REQUEST` |
| `setLoadsImagesAutomatically` | any bool | `Network.setBlockedURLs` image patterns |
| `setBlockNetworkImage` | any bool | `Network.setBlockedURLs` image patterns |
| `setBlockNetworkLoads` | any bool | `Network.setBlockedURLs` `http(s)://*` + `Fetch` fail `BlockedByClient` inline on the pump for main-frame `http(s)` |
| `setDomStorageEnabled` | any bool | `Page.addScriptToEvaluateOnNewDocument` (`runImmediately:true`) overrides `localStorage`/`sessionStorage` getters to `null`; `true` removes script (next navigation) |
| `setUseWideViewPort` | any bool | `Emulation.setDeviceMetricsOverride` `mobile` |
| `setLoadWithOverviewMode` | any bool | `Emulation.setPageScaleFactor` |
| `setTextZoom` | positive percent | `text-size-adjust` script + `textLayoutMode: mobile` |
| six font family setters | any string, once per target | `Page.setFontFamilies` (later different value rejected; same accepted) |
| `setDefaultFontSize`, `setDefaultFixedFontSize` | clamped 1..72 | `Page.setFontSizes` |

### Stored-only (accepted value matches engine behaviour; opposite throws)

`setAllowFileAccess(false)` (all non-asset `file://`, including `file://localhost/...`,
denied in provider intercept; only `file:///android_asset/` served),
`setAllowContentAccess(false)`, `setAllowFileAccessFromFileURLs(false)`,
`setAllowUniversalAccessFromFileURLs(false)`, `setSupportMultipleWindows(false)`,
`setJavaScriptCanOpenWindowsAutomatically(false)`, `setGeolocationEnabled(false)`,
`setSafeBrowsingEnabled(false)`, `setDisplayZoomControls(false)`, `setSupportZoom(false)`,
`setBuiltInZoomControls(false)`, `setDatabaseEnabled(false)`,
`setMediaPlaybackRequiresUserGesture(true)`, `setMixedContentMode(MIXED_CONTENT_COMPATIBILITY_MODE)`,
`setLayoutAlgorithm(NORMAL)`, `setNeedInitialFocus(true)`, `setOffscreenPreRaster(false)`.
`setDisabledActionModeMenuItems` accepts any value (no action-mode menu exists).

API-34 `@Deprecated` setters accepting any value: `setSavePassword`, `setSaveFormData`,
`setLightTouchEnabled`, `setEnableSmoothTransition`, `setRenderPriority`,
`setPluginState`, `setDatabasePath`, `setGeolocationDatabasePath`, `setDefaultZoom`.

### Rejected values (`UnsupportedOperationException` naming setter and value)

Opposite polarity of the stored-only list above (`setAllowFileAccess(true)`,
`setAllowContentAccess(true)`, ... `setNeedInitialFocus(false)`,
`setOffscreenPreRaster(true)`, `setMixedContentMode(ALWAYS_ALLOW|NEVER_ALLOW|other)`),
`setCacheMode` other than -1 or 2, `setTextZoom(<= 0)`, `setMinimumFontSize`,
`setMinimumLogicalFontSize`, `setDefaultTextEncodingName` (always),
`setLayoutAlgorithm` other than `NORMAL`, and a second different font-family change after
`Page.setFontFamilies` was applied to that WebView.

Engine getter defaults: `getDefaultTextEncodingName() == "windows-1252"`,
`getMinimumFontSize() == 0`, `getMinimumLogicalFontSize() == 0`,
`getLayoutAlgorithm() == NORMAL`, `getDefaultFixedFontSize() == 13`,
`getDomStorageEnabled()` defaults to `true` (provider default; AOSP API default is false),
replaying `false` after `view.create` only when explicitly set.

### `domStorageEnabled` caveats

- Disabling takes effect immediately on the current document and all new documents/iframes
  via `Page.addScriptToEvaluateOnNewDocument {runImmediately:true}`; the script defines
  non-configurable `localStorage`/`sessionStorage` getters returning `null`.
- `delete window.localStorage` cannot restore storage.
- Per view: a second WebView in the same session keeps working storage.
- Re-enabling removes the script; it takes effect on the next navigation.
- Cross-window `storage` events from another same-origin WebView are not suppressed.

## 3. Tests and evidence

| check | result |
|---|---|
| `python3 tools/build/gen-webview-provider.py --check` | pass |
| `ACOS_APP_ONLY="webview-provider webview-settings-probe" tools/build/build-apps.sh` | pass |
| `cargo test -p acos-webview --test wv_settings` (`ACOS_WEBVIEW_TEST=1`) | **8/8 pass** — including file URL bypass, cacheMode integer, dom storage per-view/iframe/delete/re-enable, two-session blockNetworkLoads isolation |
| `cargo test -p acos-webview` (`ACOS_WEBVIEW_TEST=1`) | all suites pass (lib, broker_build, broker_scope, engine/gate/fair, wv8_viewport 2, wv_settings 8) |
| `scenarios/webview-settings.yaml` | **pass** — 17/17 steps; RefApp pair `setAllowFileAccess(false)`+`setDomStorageEnabled(false)`, page renders `19.2px\|acos settings page\|storage=null`, defaults/getters/messages exact |
| `scenarios/negative/webview-settings-reject.yaml` | negative control accepted: button tap triggers `APP_CRASHED` with `WebSettings.setMixedContentMode(0) cannot be honoured` (asserted in positive fixture message check too) |
| `scenarios/webview-probe.yaml` | pass — 20/20 steps |
| `scenarios/webview-fair.yaml` | pass — 14/14 steps |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | pass |
| `cargo test -p acos-services --test modules_doc` | pass (2/2) |
| `tools/verify/check-layout.sh` | pass |

## 4. RefApp card WebView verification (fresh `refapp-dev-f52df4f-x86_64-debug.apk`)

Not reachable on ACOS with the data available:
- The card view renders only from `ReviewScreen` (`CardHtml`/`SentenceCardImage`), the
  WaniKani reference radical (`WaniKaniPanel`/`RadicalDrawing`), or a WaniKani review/lesson.
- `ReviewScreen`'s Anki path needs `com.ichi2.anki`'s `com.ichi2.anki.flashcards` provider.
  With the AnkiDroid APK installed as an `extra_apk`, RefApp sees AnkiDroid as installed but
  `resolveContentProvider`/`getContentProvider` returns null (`E/ActivityThread: Failed to
  find provider info for com.ichi2.anki.flashcards`) because ACOS currently delivers
  providers only for the primary package (not extra APKs), so the Anki review path stops at
  "Couldn't read AnkiDroid."
- The WaniKani paths need a token stored through RefApp's Android Keystore encryption and a
  WaniKani account/subject cache; neither can be seeded offline (no token/network and no
  app-data file transfer tool).
- The fixture scenario `webview-settings-probe` exercises the exact RefApp native settings
  pair (`setAllowFileAccess(false)` + `setDomStorageEnabled(false)`) and renders its page
  without crashing; the RefApp card screen itself remains unverified for the data/seeding
  reasons above.

## 5. Notes

- `scenarios/webview-settings-reject.yaml` now taps a button ("run rejected setter") after
  `reject armed` so the crash proves the bad setter threw, not WebView creation.
  The positive fixture also catches rejected setters and asserts their exact messages.
- `tools/verify/check-layout.sh` and generated files remain clean.
