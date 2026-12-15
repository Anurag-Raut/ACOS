# WEBVIEW-SETTINGS — WebSettings support matrix (v0.8.0 PR11)

## Summary

| item | result |
|---|---|
| `WebSettings.setAllowFileAccess(false)` no longer crashes | **PASS** — hardening scenario 12/12 steps, page text and 19.2px text-zoom CSS verified |
| Unsupported value still fails loudly | **PASS** — negative twin `GUEST_EXITED` carrying `UnsupportedOperationException: ... WebSettings.setMixedContentMode(0) cannot be honoured ...` |
| Forwarded settings via existing `view.settings` wire op | **PASS** — 5/5 new broker engine tests + existing WebView suite |
| Store-only polarity + API-34 deprecated/no-op setters | **PASS** — provider source generated, hardening fixture asserts getter values |
| Generator `--check` drift detection | **FIXED** — `ok &= write(...)` |
| Existing WebView scenarios | **PASS** — `webview-probe` 20/20, `webview-fair` 14/14 |
| RefApp card WebView screen | **NOT RE-VERIFIED** — static source still calls `setDomStorageEnabled(false)` (explicitly rejected value); see §6 |

## 1. What changed

- `tools/build/gen-webview-provider.py`: generated `WebSettingsChromium` now
  forwards engine-backed setters, stores polarity-limited/default-matching
  setters, stores the API-34 deprecated/no-op setters, and throws a structured
  `UnsupportedOperationException` naming the setter and value for unhonourable
  values. `--check` now folds the `WebSettingsChromium` write into `ok`.
- `fixtures/apps/webview-provider/src/com/android/webview/chromium/WebViewChromiumCore.java`:
  replays pre-create values of `cacheMode`, `loadsImagesAutomatically`,
  `blockNetworkImage`, `blockNetworkLoads`, `textZoom`, font families and font
  sizes after `view.create` (font families in one `view.settings` call because
  CDP allows one `Page.setFontFamilies` per target); blocks non-asset `file://`
  in `req.intercept`; clear setter/value error from `view.settings` rejections.
- `crates/acos-webview/src/view.rs` + `server.rs`:
  - extended `view.settings` keys: `blockNetworkLoads`, `textZoom`, six font
    families, `defaultFontSize`, `defaultFixedFontSize`;
  - combined `Network.setBlockedURLs` state for image/network loads;
  - `blockNetworkLoads` also enables `Fetch` for `http(s)` and fails main-frame
    requests with `BlockedByClient`;
  - `textZoom` applies `text-size-adjust` per document plus
    `Emulation.setDeviceMetricsOverride` `textLayoutMode: mobile`; positive
    percentages only;
  - font families map provider keys to CDP `standard/fixed/sansSerif/serif/
    cursive/fantasy`, enforced once per target with honest rejection of later
    different values; font sizes apply `Page.setFontSizes` clamped 1..72;
  - `cacheMode` accepts `LOAD_DEFAULT` (-1) and `LOAD_NO_CACHE` (2), toggling
    `Network.setCacheDisabled` both ways;
  - fixed `fail_request` to send valid CDP `Network.ErrorReason` enums;
  - fixed stale `nav.failure` surviving into a retry navigation.
- Fixture/scenarios: new `fixtures/apps/webview-settings-probe` APK source,
  `scenarios/webview-settings.yaml`, `scenarios/negative/webview-settings-reject.yaml`;
  `tools/build/build-apps.sh` builds the new fixture.
- Docs: support matrix added to `docs/AGENT_GUIDE.md`; `view.settings` key list
  updated in `results/handoff/WVB/WIRE.md` (additive keys; wire proto stays 2).

## 2. Full support matrix

### Forwarded to the engine (replayed after `view.create` if set before create)

| setter | accepted | action |
|---|---|---|
| `setJavaScriptEnabled` | any bool | `view.create` / `Emulation.setScriptExecutionDisabled` |
| `setUserAgentString` | any string | `view.create` / `view.setUserAgent` |
| `setCacheMode` | `LOAD_DEFAULT` (-1), `LOAD_NO_CACHE` (2) | `Network.setCacheDisabled` false/true |
| `setLoadsImagesAutomatically` | any bool | `Network.setBlockedURLs` image patterns |
| `setBlockNetworkImage` | any bool | `Network.setBlockedURLs` image patterns |
| `setBlockNetworkLoads` | any bool | `Network.setBlockedURLs` `http(s)://*` + `Fetch` fail `BlockedByClient` for main frame |
| `setUseWideViewPort` | any bool | `Emulation.setDeviceMetricsOverride` `mobile` |
| `setLoadWithOverviewMode` | any bool | `Emulation.setPageScaleFactor` |
| `setTextZoom` | positive percent | `text-size-adjust` script + `textLayoutMode: mobile` |
| `setStandardFontFamily`, `setFixedFontFamily`, `setSansSerifFontFamily`, `setSerifFontFamily`, `setCursiveFontFamily`, `setFantasyFontFamily` | any string, once per target | `Page.setFontFamilies` (later different value rejected; same value accepted) |
| `setDefaultFontSize`, `setDefaultFixedFontSize` | clamped 1..72 | `Page.setFontSizes` |

### Stored-only (accepted value matches engine behaviour; getter returns stored value)

- `setAllowFileAccess(false)` — non-asset `file://` is denied in provider
  intercept; only `file:///android_asset/` is served.
- `setAllowContentAccess(false)` — `content://` is not served.
- `setAllowFileAccessFromFileURLs(false)`.
- `setAllowUniversalAccessFromFileURLs(false)`.
- `setDomStorageEnabled(true)` — engine DOM storage is enabled.
- `setSupportMultipleWindows(false)`.
- `setJavaScriptCanOpenWindowsAutomatically(false)`.
- `setGeolocationEnabled(false)` — WebView geolocation is not implemented.
- `setSafeBrowsingEnabled(false)` — no Safe Browsing integration.
- `setDisplayZoomControls(false)`, `setSupportZoom(false)`,
  `setBuiltInZoomControls(false)` — no WebView zoom UI/gestures.
- `setDatabaseEnabled(false)` — no WebSQL database storage.
- `setMediaPlaybackRequiresUserGesture(true)` — pinned engine autoplay probe
  returned `NotAllowedError` without a gesture.
- `setMixedContentMode(MIXED_CONTENT_COMPATIBILITY_MODE)` — pinned engine
  default modern mixed-content policy.
- API-34 deprecated/no-op setters accept and store any value:
  `setSavePassword`, `setSaveFormData`, `setLightTouchEnabled`,
  `setEnableSmoothTransition`, `setRenderPriority`, `setPluginState`,
  `setDatabasePath`, `setGeolocationDatabasePath`, `setDefaultZoom`,
  `setNeedInitialFocus`, `setDisabledActionModeMenuItems`,
  `setOffscreenPreRaster`.

### Rejected with `UnsupportedOperationException` naming setter and value

- Opposite polarity of stored-only values: `setAllowFileAccess(true)`,
  `setAllowContentAccess(true)`, `setAllowFileAccessFromFileURLs(true)`,
  `setAllowUniversalAccessFromFileURLs(true)`, `setDomStorageEnabled(false)`,
  `setSupportMultipleWindows(true)`, `setJavaScriptCanOpenWindowsAutomatically(true)`,
  `setGeolocationEnabled(true)`, `setSafeBrowsingEnabled(true)`,
  `setDisplayZoomControls(true)`, `setSupportZoom(true)`,
  `setBuiltInZoomControls(true)`, `setDatabaseEnabled(true)`,
  `setMediaPlaybackRequiresUserGesture(false)`,
  `setMixedContentMode(ALWAYS_ALLOW|NEVER_ALLOW|other)`.
- `setCacheMode` other than `-1` or `2` (`LOAD_CACHE_ELSE_NETWORK`,
  `LOAD_CACHE_ONLY`, etc.).
- `setTextZoom(<= 0)`.
- `setMinimumFontSize`, `setMinimumLogicalFontSize`,
  `setDefaultTextEncodingName`, `setLayoutAlgorithm` (always; no per-view CDP
  equivalent in the pinned engine).
- A second, different font-family change after `Page.setFontFamilies` was
  applied to that WebView (CDP error: “Font families can only be set once”).

`setAllowFileAccess(true)` rationale: targetSdk 34's API default is `false`, and
ACOS serves only `file:///android_asset/` (non-asset `file://` is now explicitly
denied in provider intercept), so enabling filesystem access cannot be honoured;
the false value (the default and the hardening call) is stored. `setAllowContentAccess(true)`
is rejected for the same reason: `content://` has no guest resolver and already
fails.

## 3. Tests and evidence

| check | result |
|---|---|
| `python3 tools/build/gen-webview-provider.py --check` | pass |
| `tools/build/build-apps.sh` with `ACOS_APP_ONLY="webview-provider webview-settings-probe"` | pass (APKs built, provider dexed/signed) |
| `cargo test -p acos-webview` with `ACOS_WEBVIEW_TEST=1` | **all pass** — 37 lib, broker_build 7, broker_scope 1, engine/gate/fair suites, `wv8_viewport` 2, new `wv_settings` 5 |
| `scenarios/webview-settings.yaml` (ART, webview real) | **pass** — 12/12 steps; getters exact, page rendered `19.2px|acos settings page` |
| `scenarios/negative/webview-settings-reject.yaml` (ART, webview real) | negative control **accepted**: `GUEST_EXITED` pinned; notes say `negative control failed exactly as declared (GUEST_EXITED / None)`; guest crash carries `UnsupportedOperationException: ... WebSettings.setMixedContentMode(0) cannot be honoured ...` |
| `scenarios/webview-probe.yaml` | **pass** — 20/20 steps |
| `scenarios/webview-fair.yaml` | **pass** — 14/14 steps |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | pass |
| `cargo test -p acos-services --test modules_doc` | pass (2/2) |
| `tools/verify/check-layout.sh` | pass (`check-layout: ok`) |

Note: `acos verify` reports an uncaught post-launch guest exception as
`GUEST_EXITED` (`error.details.session_exit.guest_crash` holds the
`LOOPER_THREW` exception/message); the negative scenario pins that exact code
rather than widening it to `APP_CRASHED`.

## 4. Measurements from broker probes

- Pinned engine `157.0.8103.78`: `Page.setFontFamilies` succeeds once per target
  and rejects a second call with `Font families can only be set once`;
  `Page.setFontSizes` can be called repeatedly.
- `Page.setFontFamilies` + `Page.setFontSizes` verified via canvas/span widths
  and computed font sizes (`24px`/`13px`, then `18px`/`11px`).
- `textZoom=120` produced computed `19.2px` from a 16px page both immediately
  and after navigation; reset to 100 restored `16px`.
- `Network.setBlockedURLs` did **not** block main-frame navigation in the pinned
  engine (only subresources); `Fetch.failRequest` with valid
  `BlockedByClient` does, so `blockNetworkLoads` uses both.
- `setMediaPlaybackRequiresUserGesture(false)` cannot be honoured per view (no
  CDP control; browser-level `--autoplay-policy` would affect all sessions), so
  `true` (matching the observed `NotAllowedError` without a gesture) is stored
  and `false` is rejected.

## 5. Files changed

- `tools/build/gen-webview-provider.py`
- `tools/build/build-apps.sh`
- `fixtures/apps/webview-provider/src/com/android/webview/chromium/WebSettingsChromium.java` (regenerated)
- `fixtures/apps/webview-provider/src/com/android/webview/chromium/WebViewChromiumCore.java`
- `fixtures/apps/webview-settings-probe/{AndroidManifest.xml,res/values/*,src/...}` (new fixture source)
- `crates/acos-webview/src/view.rs`
- `crates/acos-webview/src/server.rs`
- `crates/acos-webview/tests/wv_settings.rs` (new)
- `scenarios/webview-settings.yaml` (new)
- `scenarios/negative/webview-settings-reject.yaml` (new)
- `docs/AGENT_GUIDE.md`
- `results/handoff/WVB/WIRE.md`
- `results/handoff/WEBVIEW-SETTINGS/REPORT.md`

## 6. Not done / limitations

- **RefApp card WebView screen was not driven end to end** (verdict F1 noted the
  card/radical screen needs connected RefApp data and could not be reopened). Its
  `RefAppCardWebView.kt` also calls `settings.domStorageEnabled = false`, which is
  the explicitly rejected `setDomStorageEnabled(false)` value in this PR, so the
  card setup would pass `setAllowFileAccess(false)` and then still fail loudly at
  `setDomStorageEnabled(false)`. Accepting `domStorageEnabled=false` would need
  a real per-view DOM-storage off switch in the pinned engine; none exists in
  CDP, so it remains a structured refusal.
- `setDefaultTextEncodingName`, `setMinimumFontSize`,
  `setMinimumLogicalFontSize`, `setLayoutAlgorithm` remain structured refusals
  (no per-view CDP control in the pinned engine). `loadData`/asset pages with a
  `<meta charset=utf-8>` render correctly; the engine's own no-charset default
  remains Chromium's `windows-1252`.
