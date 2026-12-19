# V091-W1 — Joplin WebView provider surface

## Summary

| Item | Result | Key evidence |
|---|---|---|
| Branch | `v091/w1-joplin` | Merged `origin/release/0.9.1` (W3, `c8a51ec54`) cleanly as `83c00e0d1` |
| Joplin 3.7.14 | **works** | Real welcome-note body rendered; full tree `node_count=38` after opening `1. Welcome to Joplin!` |
| WebView scenarios | **32/32 OK** | 16 positive pass, 16 negative fail with expected code (`ASSERTION_FAILED` 12, `SYSTEM_APK_MISSING` 1, `APP_CRASHED` 3) |
| Compat app set | **10/10 works** | Gaten, Jerboa, Joplin, Breezy Weather, Material Files, Tusky, Fossify Gallery, NewPipe, Aves, FluffyChat |
| acos-webview / protocol / cli tests | **Pass, 0 skips** | `W1-tests`: 63 test runs passed, `SKIP COUNT: 0`, `wv_settings` 8/8 |
| Heavy WebView suite | **15/15 ran_ok, 0 skips** | `W1-heavy`: `ran_ok=15 skip_lines=0 rc=0` |
| MCP docs/guide/args + modules doc | **Pass** | MCP docs 1, documentation_args 4, guide 14; modules_doc 2/2 |
| Layout + provider generator check | **Pass** | `check-layout.sh` ok; `gen-webview-provider.py --check` rc=0 |

## Provider / broker fixes

- Deferred `loadUrl` / `loadData` / `loadDataWithBaseUrl` before layout: queued until `view.create` with load sequencing, so early loads never report `NO_VIEW` or `onReceivedError`. Added positive/negative fixture scenarios `webview-early-load` and `webview-early-load-wrong`.
- Implemented `WebView.getProgress()` from `navigation.started` (0) to `navigation.finished` (100), generated in the provider source.
- Allowed `mixedContentMode` 0 (`ALWAYS_ALLOW`) in the provider/build generator and added the mixed-content mode-0 assertion.
- Broker `server.rs`: ordinary `http(s)` requests paused by Fetch are continued directly unless the guest opts into `interceptAll` or the request is blocked by mixed-content / `blockNetworkLoads`; `file://` and `content://` still go to the provider's `req.intercept`.
- Scoped mixed-content Fetch patterns to non-`Document` resource types. This fixes the existing `wv_settings` cache-hit hang (cached top-level navigation previously timed out at 30 s while Fetch intercepted `Document`); `blockNetworkLoads` still uses the all-resource `http(s)` pattern.
- Post-W3 zoom compatibility fix: React Native WebView (Joplin) calls `setBuiltInZoomControls(true)` immediately followed by `setDisplayZoomControls(false)`. W3 rejected the first call synchronously because `displayZoomControls` defaults to `true`, crashing Joplin. The provider now accepts the transient default-display state and validates at the end of the current main-loop turn; the immediate `setDisplayZoomControls(false)` resolves it, while a view that leaves both switches on still crashes with structured `UnsupportedOperationException`. Explicit `setDisplayZoomControls(true)` with built-in controls on, or `setBuiltInZoomControls(true)` after an explicit `setDisplayZoomControls(true)`, still reject synchronously. W3 positive/negative scenarios continue to pass; `WebViewChromiumCore.java`, generated `WebSettingsChromium.java`, `gen-webview-provider.py`, and the docs matrix were updated.
- Kept the WebView file-serving assertions/polling, traversal negative scenario, scenario waits, and provider probe checks; updated the WebView matrix in `docs/AGENT_GUIDE.md` and trimmed its overview wording so the `acos_help` skeleton stays under the 3 KiB budget.

## Scenario results

All 32 WebView scenario entries from the full post-merge runner were `OK`:

- Positive pass (16): `auto-attach-webview`, `webview-cookies`, `webview-download`, `webview-early-load`, `webview-fair`, `webview-files-deny`, `webview-files-disabled`, `webview-files`, `webview-history`, `webview-pinch-clamp`, `webview-probe`, `webview-settings`, `webview-statics`, `webview-windows-off`, `webview-windows`, `webview-zoom`.
- Negative expected failures (16): `auto-attach-webview-wrong` (`ASSERTION_FAILED`), `missing-system-apk-webview` (`SYSTEM_APK_MISSING`, refused before guest), `webview-cookies-accept-off`, `webview-download-no-listener`, `webview-early-load-wrong`, `webview-files-disabled-served`, `webview-files-fromurls-served`, `webview-files-outside-served`, `webview-files-symlink-served`, `webview-files-traversal-served`, `webview-pinch-clamp-over` (`ASSERTION_FAILED`), `webview-settings-reject` (`APP_CRASHED`), `webview-windows-off-wrong`, `webview-windows-reject-adopt`, `webview-zoom-builtin-reject` (`APP_CRASHED`), `webview-zoom-controls-reject` (`APP_CRASHED`).

## Compat results

| App | Framework | Result | Notes |
|---|---|---|---|
| Gaten dev-f52df4f (control) | React Native | works | launched, tree 16 nodes, 2 tap(s) OK |
| Jerboa 0.0.88 | Jetpack Compose | works | launched, tree 18 nodes, 2 tap(s) OK |
| Joplin 3.7.14 | React Native | works | launched, tree 20 nodes, 2 tap(s) OK |
| Breezy Weather 6.2.2 | Jetpack Compose | works | launched, tree 22 nodes, 2 tap(s) OK |
| Material Files 1.7.5 | Classic XML/Kotlin | works | launched, tree 6 nodes, 2 tap(s) OK |
| Tusky 33.1 | Classic XML/Kotlin | works | launched, tree 6 nodes, 2 tap(s) OK |
| Fossify Gallery 1.14.3 | Classic XML/Kotlin (Glide) | works | launched, tree 7 nodes, 2 tap(s) OK |
| NewPipe 0.29.3 | Classic XML/Kotlin | works | launched, tree 6 nodes, 2 tap(s) OK |
| Aves 1.15.14 | Flutter | works | launched, tree 13 nodes, 2 tap(s) OK |
| FluffyChat 2.11.6 | Flutter | works | launched, tree 7 nodes, 2 tap(s) OK |

## Joplin proof

- Launched `net.cozic.joplin.MainActivity`, observed tree 0 (`node_count=19`), tapped `1. Welcome to Joplin!`, waited, then observed tree 1 and tree 2 (`node_count=38` each).
- Tree text includes `1. Welcome to Joplin!`, `Welcome to Joplin!`, `Joplin is divided into three parts`, and the real note body: `Joplin is a free, open source note taking and to-do application, which helps you write and organise your notes, and synchronise them between your devices...`.
- Screenshot evidence (local, not committed): `.cache/w1-proof/joplin-note.png`, PNG 1080x2400, 169047 bytes, md5 `24ddc2af14cc758fe647416a20870ac1`.

## Commands run

- `ACOS_APP_ONLY="webview-provider" tools/build/build-apps.sh`
- `python3 tools/build/gen-webview-provider.py --check`
- `ACOS_WEBVIEW_TEST=1 ACOS_WEBVIEW_CACHE=$PWD/.cache/webview CARGO_TARGET_DIR=$PWD/.cache/target ACOS_ART_BIN=$PWD/.cache/target/debug/acos-art tools/art-runtime/test-crates.sh W1-tests -p acos-webview -p acos-protocol -p acos-cli`
- `ACOS_WEBVIEW_CACHE=$PWD/.cache/webview CARGO_TARGET_DIR=$PWD/.cache/target ACOS_ART_BIN=$PWD/.cache/target/debug/acos-art tools/art-runtime/test-webview-heavy.sh W1-heavy`
- `CARGO_TARGET_DIR=$PWD/.cache/target tools/art-runtime/test-crates.sh W1-mcp -p acos-mcp --test docs --test guide --test documentation_args`
- `CARGO_TARGET_DIR=$PWD/.cache/target tools/art-runtime/test-crates.sh W1-svc -p acos-services --test modules_doc`
- Full `.cache/w1_run_all.sh` under `tools/art-runtime/run-exclusive.sh --task W1-run --exclusive -- tools/guard/guarded.sh --mem 12G --time 2400 --` (32 scenarios, 10-app compat, Joplin proof) — `RC=0`
- `tools/verify/check-layout.sh`

## Changed files

- `crates/acos-webview/src/server.rs`, `crates/acos-webview/src/view.rs`, `crates/acos-webview/tests/wv_provider.rs`
- `fixtures/apps/webview-provider/src/com/android/webview/chromium/WebSettingsChromium.java`, `WebViewChromium.java`, `WebViewChromiumCore.java`
- `fixtures/apps/webview-settings-probe/src/dev/acos/fixtures/webviewsettings/MainActivity.java`
- `tools/build/gen-webview-provider.py`, `docs/AGENT_GUIDE.md`
- `scenarios/webview-{download,files-deny,files-disabled,files,settings,windows-off,windows}.yaml`
- `scenarios/negative/webview-{download-no-listener,files-disabled-served,files-fromurls-served,files-outside-served,files-symlink-served,settings-reject,windows-off-wrong,windows-reject-adopt}.yaml`
- New: `scenarios/webview-early-load.yaml`, `scenarios/negative/webview-early-load-wrong.yaml`, `scenarios/negative/webview-files-traversal-served.yaml`, `results/handoff/V091-W1/REPORT.md`
- Merge commit `83c00e0d1` brought in `origin/release/0.9.1` (W3); only the W1 files above plus the W3 zoom compatibility follow-up changed on this branch.

## Caveats

- The full workspace test suite was not run; targeted crate suites, heavy WebView suite, scenario/compat/Joplin proof, doc checks and layout check were run.
- Raw proof artifacts and build outputs remain local under `.cache/` and are not committed.

## W1b — WebView pixels (correction to the W1 Joplin proof)

The earlier W1 "Joplin proof" above only checked the accessibility tree. The note
body text was present in the tree while the WebView surface could still be blank
or stale. W1b fixes the pixel path and replaces that claim with by-eye and
numeric pixel evidence.

### Root causes fixed

- Provider `WebViewChromiumCore.setFrame` called `view.setLeft/Top/Right/Bottom`,
  bypassing `View.setFrame`, so `PFLAG_HAS_BOUNDS` was never set and later
  invalidations were dropped. It now calls `mWebViewPrivate.super_setFrame`.
- Broker `View::set_viewport` raced CDP attach (`Page.startScreencast` returned
  `Not attached to an active page`), leaving the target without a screencast
  subscription. `view.rs` now tracks a pending viewport and retries it until
  the page target attaches, starting the screencast once.
- `View::set_visibility` mapped to `Page.setWebLifecycleState` frozen/active; on
  the pinned engine this permanently stalled the compositor after a hide/show
  cycle (Joplin hides then shows its WebView at startup) and every later frame
  was stale or blank. `set_visibility` is now a no-op; the provider already stops
  pulling frames while hidden.

### Pixel assertions and compat honesty

- Added fixture arm `late` in the WebView settings probe: a 900x560 WebView
  added before a delayed (1500 ms) data page load, with red/blue/green painted
  content and `late load ok`.
- Added `scenarios/webview-late-load.yaml` (`assert_region` x=0 y=755 w=900 h=560
  `min_distinct_colors: 3`) and its negative twin
  `scenarios/negative/webview-late-load-wrong.yaml` (`expectation: fail`,
  `expect_error: {code: ASSERTION_FAILED}`, `max_distinct_colors: 1`; fails with
  `391 distinct colours, need <= 1`).
- Added `assert_region` x=0 y=695 w=900 h=560 `min_distinct_colors: 4` to
  `scenarios/webview-probe.yaml`.
- `tools/compat/run-app-set.py` now captures the final screenshot together with
  the tree, decodes the PNG with the stdlib, and marks the app `degraded`
  (`BLANK_WEBVIEW`) when a WebView rect or a visible text-node rect has fewer
  than 2 distinct colours. Unit tests added in
  `tools/compat/test_run_app_set.py`.

### Corrected Joplin proof (final fixed build)

- Local screenshot `.cache/w1b/joplin-final.png` (1080x2400, md5
  `4cf128580547292093fb994adb1ac3d1`) was inspected by eye: the full
  "Welcome to Joplin!" note is painted (heading, body text, markdown links,
  device image, "Joplin is divided into three parts").
- Whole image: non-white `1031681 / 2592000` pixels, `49370` distinct colours.
- Note body rect y=390..2400: non-white `740821 / 2170800` pixels, `49177`
  distinct colours.
- Body text rect `[42,587][1038,968]`: non-white `127104 / 379476` pixels,
  `1833` distinct colours.
- Tree simultaneously contains `Welcome to Joplin!` and
  `Joplin is a free, open source note`.

### W1b verification results

- WebView scenarios: **32/32 expected outcomes** — 16 positive pass; 16 negative
  fail with expected code (`ASSERTION_FAILED` 12, `APP_CRASHED` 3,
  `SYSTEM_APK_MISSING` 1). New `webview-late-load` passes and
  `webview-late-load-wrong` fails with `ASSERTION_FAILED`; `webview-probe` passes
  with its pixel `assert_region`.
- `cargo test -p acos-webview` with `ACOS_WEBVIEW_TEST=1`: pass, 0 failed.
- `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-cli`: pass.
- `cargo test -p acos-mcp --test docs --test guide --test documentation_args`:
  pass.
- `python3 -m unittest tools/compat/test_run_app_set.py`: 12/12 OK.
- Full compat set (fresh, pixel-honest runner): **10/10 works** — Gaten,
  Jerboa, Joplin, Breezy Weather, Material Files, Tusky, Fossify Gallery, NewPipe,
  Aves, FluffyChat.
- `tools/verify/check-layout.sh`: pass.
- W1b changed files: `crates/acos-webview/src/view.rs`,
  `fixtures/apps/webview-provider/src/com/android/webview/chromium/WebViewChromiumCore.java`,
  `fixtures/apps/webview-settings-probe/.../MainActivity.java`,
  `scenarios/webview-probe.yaml`, new `scenarios/webview-late-load.yaml`,
  `scenarios/negative/webview-late-load-wrong.yaml`,
  `tools/compat/run-app-set.py`, `tools/compat/test_run_app_set.py`, and this
  report section.

## Review fix B

Branch `v091/fix-b` from `origin/release/0.9.1` (`b4577c649`).

| Item | Result | Evidence |
|---|---|---|
| 1 viewport race/bounded retries | Fixed | pending cleared under apply lock; retries capped at 8 then structured `FRAME_FAILED`; unit tests |
| 2 `file://` isolation | Fixed | global flag removed; broker gates all resource types and fails closed; asset/res honest; fetch shim; heavy test |
| 3 `closeWindow` scoping | Fixed | closes only calling session's popups; two-session heavy test |
| 4 cookie controls scope + Network enabling | Verified/fixed | `Network.setCookieControls` is per target/context, not browser-global, when `Network.enable` ran; `Network.enable` only on setting change; two-session test |
| 5 cookie parsing/generation | Fixed | HTTP-date `Expires`, `Max-Age` wins, expired `hasCookies`, IPv6 port strip, `NO_VIEW` on stale generation; unit + heavy tests |
| 6 mixed content | Fixed | loopback IPv4/IPv6/localhost trustworthy; rules use requesting frame URL; `Document` covered while restricting doc exists; heavy loopback test |
| 7 adoption cleanup | Fixed | rollback pending popup, detach on error, atomic replace, no premature `closed`; heavy popup tests |
| 8 visibility honesty | Fixed | no-op retained; reply reports `engineApplied:false`, `engineVisibility:"unchanged"`; docs limitation |
| 9 popup restore | Fixed | false→true restores `window.open` on current document; heavy test |
| WebView suite | **90 passed, 0 failed, 0 ignored** | 18 suites with `ACOS_WEBVIEW_TEST=1` |
| WebView scenarios | **31/31 OK** | 16 positive pass; 15 negative expected (`ASSERTION_FAILED` 12, `APP_CRASHED` 3) |
| Joplin repro | **pass** | tree `node_count=38`; screenshot 1080x2400, md5 `4cf128580547292093fb994adb1ac3d1`; note body/full page checked by eye |
| CLI tests | **574 passed, 0 failed** | `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-cli`, 38 suites, 30 pre-existing ignored |
| MCP docs/guide/args + modules doc | **pass** | docs 1, documentation_args 4, guide 14; modules_doc 2/2 |
| Layout | **pass** | `tools/verify/check-layout.sh` ok |

### Implementation notes

- **Viewport (1):** `ViewportState` holds current viewport + apply lock; `apply_pending_viewport_state` swaps `pending=false` under the lock before reading, `set`/`mark_pending` re-arm, transient errors retry up to `MAX_VIEWPORT_RETRIES = 8` then return `FRAME_FAILED`; `fair.rs` carries `Attempt::Failed { code, message }`.
- **`file://` (2):** removed `--allow-file-access-from-files` from `sandbox.rs`. Broker pre-denies `android_res`, non-asset files when `allowFileAccess=false`, non-main/non-Script file subresources when `allowFileAccessFromFileURLs=false`, and asset subresources unless explicitly `Some(true)`; post-checks fulfill headers similarly; any non-fulfill `file://`/`content://` answer fails closed with `ERR_ACCESS_DENIED` (never `continue_request`). `android_asset` main docs and `Script` follow stock; `android_res` is refused honestly with `ERR_ACCESS_DENIED`. Since the pinned engine's native `fetch()` on a `file://` page requires the removed global flag, a new-document shim transports file-scheme `fetch()` over XHR; the same broker policy intercepts every request. The legacy provider path infers normal-file access from `access-control-allow-origin: *` and denies asset subresources unless explicit `true`. Heavy test covers iframe/img/fetch/XHR denial, `allowFileAccess=false`, fail-closed `file:///etc/hosts`, `android_res`, and allowed file fetch/XHR.
- **`closeWindow` (3):** `view.closeWindow` checks the target belongs to the calling session's popups map, else `NO_VIEW`; two-session test confirms refusal and owner adoption still works.
- **Cookies (4/5):** measured on the real engine that `Network.setCookieControls` is per target/context isolated when `Network.enable` has been called on that target; without `Network.enable` it has no effect and `Network.disable` clears it. Broker calls `Network.enable` once per view only when a network/cookie setting changes and sets cookie controls only on change. Added RFC 1123/850/asctime HTTP-date parser, `Max-Age` precedence over `Expires`, expiry filtering in `hasCookies`, bracketed IPv6 port stripping/domain normalization, and structured `NO_VIEW` on engine-generation mismatch.
- **Mixed content (6):** `is_trustworthy_url` parses IPv4/IPv6 loopback and `localhost`/`.localhost`; restriction applies only when the requesting frame URL is `https://`/`wss://`; `frameNavigated`/`frameDetached` maintain per-frame URLs and dynamically enable mixed Fetch patterns (including `Document`) only while a restricting document exists; top-level navigation is never a mixed-content block. Existing heavy test name `mixed_content_mode_blocks_insecure_subresources` kept (so opt-out list stays valid) and now asserts loopback HTTP page loads LAN HTTP image/script in modes 0/1/2/default.
- **Adoption/visibility/popups (7–9):** `create_view_from_target` rolls back pending popup, detaches child session on init error, inserts new view atomically and closes old via `old.close()` without pre-setting `closed`, updating `open_views` only on success. `view.setVisibility` remains a no-op and returns `requestedVisible`, `requestedWindowVisible`, `engineApplied:false`, `engineVisibility:"unchanged"`; docs state `document.visibilityState` never changes and timers are not throttled. Popup unblock restores saved `window.open` via `Runtime.evaluate` on the current document and re-blocks correctly.

### Provider wire-contract coordination (Fix C)

- `view.settings` already accepts optional booleans `allowFileAccess` and `allowFileAccessFromFileURLs`; no new wire op/schema change is required. Provider `ensureCreated()` should send both via `applySetting` (or the settings batch) and `setAllowFileAccess` / `setAllowFileAccessFromFileURLs` should call `applySetting` when `mCreated`, so the broker enforces exact per-view policy including asset subresources. Current provider does not send them, so broker uses the documented legacy fallback.
- Heavy test names in new `crates/acos-webview/tests/wv_fix_b.rs` need adding to `tools/verify/test-prereq-optouts.txt` by the lead (outside this brief's file set): `cookie_controls_are_isolated_per_session`, `file_iframe_img_and_android_res_are_refused_and_continue_fails_closed`, `close_window_refuses_another_sessions_popup_target`, `cookie_ops_after_engine_restart_return_no_view`, `popup_toggle_restores_window_open_and_visibility_reply_is_honest`, `loopback_http_page_is_not_mixed_content_blocked`.

### Commands run

- Isolated env: `ACOS_SESSION_SOCKET=/run/user/1000/acos/fixb-session.sock ACOS_WEBVIEW_BROKER_SOCKET=/run/user/1000/acos-wv/fixb.sock ACOS_WEBVIEW_BIN=$PWD/.cache/target/debug/acos-webview ACOS_WEBVIEW_PROVIDER_APK=$PWD/fixtures/build/apps/webview-provider.apk ACOS_ART_BIN=$PWD/.cache/target/debug/acos-art ACOS_HOME=$PWD`.
- `ACOS_WEBVIEW_TEST=1 ACOS_WEBVIEW_CACHE=$PWD/.cache/webview cargo test -p acos-webview` — 18 suites, 90 passed, 0 failed, 0 ignored; `wv_fix_b` 6/6, `wv_provider` 7/7, `wv_settings` 8/8.
- `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-cli` — 38 suites, 574 passed, 0 failed, 30 ignored.
- Scenarios via `tools/art-runtime/run-exclusive.sh --task fixb-scen-{pos,neg} -- tools/guard/guarded.sh --mem 12G --time 580 -- python3 ...`: each scenario ran `acos verify <yaml> --engine art --artifacts .cache/fixb-scenarios/<name> --overwrite --json`. Positives 16/16 pass; negatives 15/15 expected failures (`ASSERTION_FAILED` 12, `APP_CRASHED` 3).
- Joplin repro under `run-exclusive.sh --task fixb-joplin -- tools/guard/guarded.sh --mem 12G --time 580 -- bash /tmp/opencode/run_joplin.sh` (adapted from `/home/Qui/Projects/acos/.cache/wt-rel91/.cache/joplin-lead/run.sh`, artifacts in `.cache/fixb-joplin/`): launch/tap/observe all `ok=true`, tree `node_count=38` with `Welcome to Joplin!` and body; `.cache/fixb-joplin/b.png` inspected by eye (full note heading, body, links, device image).
- `cargo test -p acos-mcp --test docs --test guide --test documentation_args` — docs 1, documentation_args 4, guide 14, all pass.
- `cargo test -p acos-services --test modules_doc` — 2/2 pass.
- `tools/verify/check-layout.sh` — ok.

### Changed files

- `crates/acos-webview/src/view.rs`, `server.rs`, `broker.rs`, `sandbox.rs`, `fair.rs`
- `crates/acos-webview/tests/wv_fix_b.rs` (new, 6 heavy tests), `tests/wv_provider.rs`
- `docs/AGENT_GUIDE.md`, `docs/internals/decisions.md`
- `results/handoff/V091-W1/REPORT.md`
- Raw scenario/Joplin artifacts and `.cache/target` remain local, not committed.

## Review fix C

Branch `v091/fix-c` from `origin/release/0.9.1` (`b4577c649`). All checks below ran with the isolated broker env (`ACOS_SESSION_SOCKET=/run/user/1000/acos/fix-c-session.sock`, `ACOS_WEBVIEW_BROKER_SOCKET=/run/user/1000/acos-wv/fix-c.sock`, debug `acos-webview`/`acos-art`, provider APK `fixtures/build/apps/webview-provider.apk`, `ACOS_HOME=$PWD`) and the own broker PID `1188311` (killed when done).

| Item | Change | Evidence |
|---|---|---|
| 1 | `setSupportMultipleWindows(false)` loads `window.open(url)` / `target=_blank` in the same WebView via `shouldOverrideUrlLoading` + `loadUrl`; `onCreateWindow` not called | `webview-windows-off` pass; negative `windows-off-wrong` fails `ASSERTION_FAILED` ("onCreateWindow call=1" not present; same view text + `overrides=1`) |
| 2 | Zoom setters never throw (store values); single refusal point `requireHonourableZoom()` in `loadUrl`/`loadData`/`loadDataWithBaseURL`/`reload` throws synchronous `UnsupportedOperationException` when `builtIn && display`; provider computes/sends effective zoom state (display then builtIn) and forces broker `supportMultipleWindows=true` | `webview-zoom` pass; both negative twins fail expected `APP_CRASHED` via `loadUrl` -> `requireHonourableZoom`; Joplin works |
| 3 | Implemented `copyBackForwardList()` with new `AcosWebBackForwardList`/`AcosWebHistoryItem` from engine `view.history` entries | `webview-history` pass (size/index/current identity/null bounds) |
| 4 | Pinch fixture samples scale 10x/1s, reports `scale`, `max`, `increased`, `clamped`; positive requires 1.50..2.00 + `increased=true clamped=true`, negative requires `clamped=false` | positive 5/5 pass; negative fails `ASSERTION_FAILED` (`scale=2.00 max=2.00 increased=true clamped=true`) |
| 5 | Documented `setAllowFileAccess` default (false for all targetSdk) and external/shared/OBB/outside-private-root refusals vs stock, plus `android_res` refusal and whole-file read limits | `docs/AGENT_GUIDE.md` WebView table |
| 6 | No provider-injected `window.open` override exists; provider never sends broker `supportMultipleWindows=false` (always `true` at create), so broker's `POPUP_BLOCK_SOURCE` is not injected | code inspection; Fix B note below |

### Fix B handoff notes

- **Wire `supportMultipleWindows`:** provider always sends `supportMultipleWindows=true` in `view.create` and does not re-send on `setSupportMultipleWindows`; provider gates the resulting `newWindow` event (non-gesture closes target; `false` closes target, calls `shouldOverrideUrlLoading(source, url)`, else `loadUrl(url)`; `true` calls `onCreateWindow`). No broker wire change was needed. Raw broker wire `supportMultipleWindows=false` still injects `POPUP_BLOCK_SOURCE` in `crates/acos-webview/src/view.rs`; if direct wire `false` should behave like stock (emit `newWindow` instead of blocking `window.open`), broker should stop injecting that script and let target discovery emit the event. Since no override is provider-injected, item 6 needs no provider restore.
- **Zoom default mismatch:** `EngineSettings::default().display_zoom_controls` in `crates/acos-webview/src/view.rs` is `false` while stock/provider default is `true`. The provider now fixes the effective state provider-side by explicitly sending `displayZoomControls` then `builtInZoomControls` at create and on valid changes; for direct wire calls Fix B should change the broker default to `true`.

### Commands and results

- Fixture build: `source tools/dev/agent-env.sh; export CARGO_TARGET_DIR=$PWD/.cache/target; unset TMPDIR; ACOS_APP_ONLY="webview-provider webview-probe webview-settings-probe" bash tools/build/build-apps.sh` -> provider 57747 B, webview-probe 21016 B, webview-settings-probe 24979 B.
- Generator check: `python3 tools/build/gen-webview-provider.py --check` -> pass (no output).
- All WebView scenarios (16 positive + 15 negative):
  - 16/16 positive passed; 15/15 negative failed with expected code (12 `ASSERTION_FAILED`, 3 `APP_CRASHED`).
  - `scenarios/webview-fair.yaml` timed out once on `tap: strict settle timed out (traversal)` during the sweep; reran twice, both `pass` (14 steps each).
  - Targeted fixed scenarios: `webview-windows-off` pass (11 steps), `negative/webview-windows-off-wrong` fail `ASSERTION_FAILED`; `webview-windows` pass (11 steps); `webview-history` pass (5 steps); `webview-zoom` pass (9 steps); `negative/webview-zoom-builtin-reject` and `negative/webview-zoom-controls-reject` crash `APP_CRASHED` in `WebViewChromiumCore.requireHonourableZoom` via `WebViewChromium.loadUrl`; `webview-pinch-clamp` pass 5/5 runs (6 steps each); `negative/webview-pinch-clamp-over` fail `ASSERTION_FAILED` with `pinch result scale=2.00 max=2.00 increased=true clamped=true`.
  - All runs via `tools/art-runtime/run-exclusive.sh --task fix-c -- tools/guard/guarded.sh --mem 12G --time 580 -- .cache/target/debug/acos verify <scenario> --artifacts /tmp/opencode/fix-c-... --overwrite`.
- `ACOS_WEBVIEW_TEST=1 cargo test -p acos-webview` with isolated broker: pass, 0 failed (76 tests across binaries: lib 39, broker_build 1 + 6 env-filtered, broker 7, broker_scope 1, engine_bare 1, engine_gate 1, engine_session_end 1, engine_thread_independence 1, fair_pulls 2, gate_cost 1, gate_engine 1, gate_lazy 3, wv8_viewport 2, wv_provider 7, wv_settings 8).
- Joplin repro (`.cache/fix-c-joplin/run.sh`, launch `net.cozic.joplin_2097823.apk`, tap `1. Welcome to Joplin!`, tap `No` on dialog, observe after 8 s): screenshot `.cache/fix-c-joplin/b.png` 1080x2400 inspected by eye shows `Welcome!`, `5. Joplin Privacy Policy`, heading `Joplin Privacy Policy`, body `The Joplin applications ...` and the feature table. Non-white pixels: whole image `1127923 / 2592000`; body area y=390..2400 `836414 / 2170800`; body text rect `[42,587][992,968]` `116768 / 361950`. Tree contains the same body text and `NoteBodyViewer.html` file load; guest log shows no zoom/window error.
- Doc tests: `cargo test -p acos-mcp --test docs --test guide --test documentation_args` -> docs 1, documentation_args 4, guide 14 all pass; `cargo test -p acos-services --test modules_doc` -> 2 pass.
- `tools/verify/check-layout.sh` -> `check-layout: ok`.

### Changed files

- `fixtures/apps/webview-provider/src/com/android/webview/chromium/WebViewChromiumCore.java`, `WebSettingsChromium.java` (generated), `WebViewChromium.java` (generated), new `AcosWebBackForwardList.java`
- `tools/build/gen-webview-provider.py`
- `fixtures/apps/webview-settings-probe/src/dev/acos/fixtures/webviewsettings/MainActivity.java`
- `fixtures/apps/webview-probe/src/dev/acos/fixtures/webview/MainActivity.java`
- `scenarios/webview-{windows-off,zoom,history,pinch-clamp}.yaml`
- `scenarios/negative/webview-{windows-off-wrong,zoom-builtin-reject,zoom-controls-reject,pinch-clamp-over}.yaml`
- `docs/AGENT_GUIDE.md`, `docs/internals/decisions.md`, and this report.

## Review fix round 2 (E)

Branch `v091/fix2-e` from `origin/release/0.9.1` (`bb7a90f9f`). All findings verified against the code; all 9 items fixed. Isolated broker env: `ACOS_SESSION_SOCKET=/run/user/1000/acos/fix2-e-session.sock`, `ACOS_WEBVIEW_BROKER_SOCKET=/run/user/1000/acos-wv/fix2-e.sock`, `ACOS_WEBVIEW_BIN=$PWD/.cache/target/debug/acos-webview`, `ACOS_WEBVIEW_PROVIDER_APK=$PWD/fixtures/build/apps/webview-provider.apk`, `ACOS_ART_BIN=$PWD/.cache/target/debug/acos-art`, `ACOS_HOME=$PWD`, `ACOS_FONT_DIR=/home/Qui/Projects/acos/.cache/boot/android-34/fonts`; own broker PID `1648421` killed when done.

| Item | Result | Evidence |
|---|---|---|
| 1 NB1 file subresources | Fixed | `file_request_denied_by_policy`/`file_response_denied_by_policy` gate only script reads (`XHR`/`Fetch`/`EventSource`/`Ping`/`Other`); passive embeds, scripts and iframe documents load when the file is allowed; `android_asset` embeds always load; asset script reads require `fromFileURLs=true`; non-asset `allowFileAccess=false` still denies. `wv_fix_b::file_iframe_img_load_and_script_reads_are_denied` and unit tests flipped. New `webview-assets` scenario (CSS + SVG + WOFF font + iframe + asset fetch denial + 2 pixel hash asserts) passes; negative twin `webview-assets-fetch-served` fails expected `ASSERTION_FAILED`. Provider asset `ACAO: *` now only when `mAllowFileAccessFromFileURLs`; broker strips fulfilled-file `ACAO: *` otherwise. |
| 2 NB2 popup escape | Fixed | `Target.setAutoAttach {autoAttach:true, waitForDebuggerOnStart:true, flatten:true}`; popup auto-attach arms `Fetch.enable *` and stores opener settings before `Runtime.runIfWaitingForDebugger`. Closed popups are killed with their request paused (never read/requested); adopted popups get a blank internal document, install Page/Runtime/DOM/Accessibility/Log + scripts (including file-fetch shim), then navigate the original URL under the view's policy; foreign file popups are failed closed. `wv_fix_b::file_popup_cannot_read_host_file_when_adopted_or_closed` passes (no host content in adopted or closed popup, `req.intercept` sees `/etc/hosts`). |
| 3 NS2 no double load | Fixed | `wv_provider::closed_popup_does_not_hit_one_shot_url_before_same_view_load` passes: hidden popup makes 0 hit, same-view load hits `/one` exactly once; `webview-windows-off` passes (`overrides=1`, no `onCreateWindow`). |
| 4 B-NEW-3 zoom crash | Fixed | `ensureCreated()` guards the conflicting pair; `webview-zoom` includes `zoom layout between setters=ok` and passes; negative `webview-zoom-builtin-reject` / `webview-zoom-controls-reject` still fail `APP_CRASHED` at load. |
| 5 S-NEW-2 zoom docs/default | Fixed | `EngineSettings::default().display_zoom_controls=true`; provider `goBack`/`goForward` call `requireHonourableZoom()`; `AGENT_GUIDE` documents post-load/in-page caveat and default. |
| 6 S-NEW-1 mixed content | Fixed | `load_url`/`load_data` arm mixed Fetch patterns synchronously for https/wss destination/base; `sandbox.rs` disables `AutoupgradeMixedContent,LocalNetworkAccessChecks`; `wv_provider::mixed_content_blocks_insecure_subresources_of_https_document` verifies mode 1 blocks image+script, mode 2 allows image and blocks script on `loadDataWithBaseURL("https://example.test/", ...)`. Loopback HTTP test keeps passing. |
| 7 S-NEW-4 fetch shim | Fixed | Shim captures native `XMLHttpRequest`/`URL` in closure, drops enumerable `window.__acos_file_fetch`, preserves `Request.body`; `wv_fix_b::file_fetch_shim_uses_native_xhr_and_keeps_request_body` passes. |
| 8 S-NEW-5/NS1 docs | Fixed | Provider visibility Javadoc corrected; `AGENT_GUIDE`/`decisions.md` rows updated for file policy, provider vs raw-wire `supportMultipleWindows=false`, popup pause/Fetch policy, zoom default and missing period. |
| 9 NITs | Fixed | `open_views` only on `old.is_none()`; `unix_from_utc` year 0..=9999 + clamp negative to 0; popup `windowOpen` ordering fallback keeps user gesture (fixed 2 s wait); dead `fair.rs` `Running.view` removed; socket identity includes ctime/ctime_nsec; viewport retry keeps pending and adds 100 ms backoff. |

### Commands and results

- Build: `source tools/dev/agent-env.sh; export CARGO_TARGET_DIR=$PWD/.cache/target; unset TMPDIR; cargo build -p acos-art -p acos-cli -p acos-webview` (ok).
- Fixture/generator: `ACOS_APP_ONLY=webview-probe tools/build/build-apps.sh` (webview-probe 25301 B, provider 57747 B, settings-probe 24979 B); `python3 tools/build/gen-webview-provider.py --check` -> exit 0.
- `ACOS_WEBVIEW_TEST=1 cargo test -p acos-webview -- --test-threads=1` under `tools/art-runtime/run-exclusive.sh --task fix2e-wv-tests -- tools/guard/guarded.sh --mem 12G --time 580 -- ...`: all targets pass, 94 passed, 0 failed, 0 ignored (wv_fix_b 8/8, wv_provider 9/9, wv_settings 8/8; lib 47).
- `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-cli`: 38 suites, 574 passed, 0 failed, 30 ignored.
- Scenarios via `tools/art-runtime/run-exclusive.sh --task fix2e-scen-{pos,neg} -- tools/guard/guarded.sh --mem 12G --time 580 -- bash /tmp/opencode/run-fix2e-scen.sh {pos,neg}` (each `acos verify <yaml> --engine art --artifacts ... --overwrite --json`): 17/17 positive passed (including `webview-assets`, `webview-files`, `webview-windows`, `webview-windows-off`); 16/16 negatives failed with expected code (13 `ASSERTION_FAILED`, 3 `APP_CRASHED`).
- Joplin repro (script adapted from `/home/Qui/Projects/acos/.cache/wt-rel91/.cache/joplin-lead/run.sh`; artifacts `.cache/fix2-e-joplin/`), run under `run-exclusive.sh --task fix2e-joplin -- tools/guard/guarded.sh --mem 12G --time 580 -- bash /tmp/opencode/run_joplin_fix2e.sh`: launch/tap1/tap2/observe/destroy all `ok=true` (launch 3372 ms, tap1 1286 ms, tap2 1054 ms, shot-a frame_seq 45 868120 B, shot-b frame_seq 61 1219414 B). Checked `a.png` and `b.png` by eye: `a.png` shows the Welcome note with geolocation dialog (“Save geolocation?” No/Yes); `b.png` after tapping “No” shows rendered Welcome note text, Markdown links, and the Joplin devices illustration; non-white pixels `2107806/2592000` (a) and `892217/2592000` (b).
- Doc tests: `cargo test -p acos-mcp --test docs --test guide --test documentation_args` -> docs 1, documentation_args 4, guide 14, all pass; `cargo test -p acos-services --test modules_doc` -> 2/2 pass.
- `tools/verify/check-layout.sh` -> `check-layout: ok`.

### Changed files

- `crates/acos-webview/src/view.rs`, `broker.rs`, `server.rs`, `sandbox.rs`, `fair.rs`
- `crates/acos-webview/tests/wv_fix_b.rs`, `tests/wv_provider.rs`
- `fixtures/apps/webview-probe/assets/{test.html,frame.html,visual.css,visual.svg}`, `scenarios/webview-assets.yaml`, `scenarios/webview-zoom.yaml`, `scenarios/negative/webview-assets-fetch-served.yaml`
- `fixtures/apps/webview-provider/src/com/android/webview/chromium/WebViewChromiumCore.java`
- `fixtures/apps/webview-settings-probe/src/dev/acos/fixtures/webviewsettings/MainActivity.java`
- `docs/AGENT_GUIDE.md`, `docs/internals/decisions.md`, `results/handoff/V091-W1/REPORT.md`

## Review fix round 4 (G)

Branch `v091/fix4-g` from `origin/release/0.9.1` (`ddb42d88e`). Isolated broker env: `ACOS_SESSION_SOCKET=/run/user/1000/acos/fix4-g-session.sock`, `ACOS_WEBVIEW_BROKER_SOCKET=/run/user/1000/acos-wv/fix4-g.sock`, `ACOS_WEBVIEW_BIN=$PWD/.cache/target/debug/acos-webview`, `ACOS_WEBVIEW_PROVIDER_APK=$PWD/fixtures/build/apps/webview-provider.apk`, `ACOS_ART_BIN=$PWD/.cache/target/debug/acos-art`, `ACOS_HOME=$PWD`, `ACOS_FONT_DIR=/home/Qui/Projects/acos/.cache/boot/android-34/fonts`; own broker PID `313021` killed when done.

| Finding | Result | Evidence |
|---|---|---|
| B3 destroyed popup | Fixed | Broker `Target.targetDestroyed` and `view.closeWindow` call `opener/view.cancel_popup(target_id)`; cancellation drains queued `__acos_popup__`, drops pending/ready/resolved entries, marks the target cancelled, and the pump suppresses `newWindow` for cancelled targets. Provider `ensureCreated` catches adopted `NO_VIEW` `TransportException`, calls `resetCancelledAdoption()` to clear `mCreated`/state, and returns without throwing. New `webview-closed-popup` scenario passes; negative `webview-closed-popup-crashed` fails `ASSERTION_FAILED`; `wv_fix_b::adopting_closed_popup_target_returns_no_view` and `close_window_refuses_another_sessions_popup_target` pass. |
| S2 popup gesture pairing | Fixed | `PopupCorrelator` uses bounded queues (`MAX_POPUP_QUEUE=16`, `MAX_POPUP_RETAINED=64`), 500 ms matching timeout with stale-open expiry/retention, URL-first matching then FIFO heads after each arrival, drops incompatible older targets and stale opens, and keeps resolved/cancelled queues bounded. Unit tests cover interleaved four-event order, URL-first matching, orphan/late-open expiry, incompatible/cancel paths. |
| S3 JS interfaces | Fixed | Interfaces are installed via one `Page.addScriptToEvaluateOnNewDocument` script (`sync_javascript_interfaces_script`); `view.create` accepts optional `javascriptInterfaces: {name: [methods]}` and provider sends its map at create. Adopted popup registers child interfaces before first navigation. Docs narrowed: blank/`about:blank` popups are not held before the guest decision (holding them paused deadlocked the opener's synchronous `window.open()`); concrete popups pause at the first Document request, which is answered with `302 Location: about:blank` and then re-navigated (POST body/referer still not replayed). `wv_fix_b::adopted_popup_has_javascript_interfaces_before_first_inline_script` passes in ~0.24 s. |
| B5 provider file reads | Fixed | File interception anchors to canonical `ctx.getDataDir()`, opens once with `Os.open(O_RDONLY\|O_CLOEXEC)`, checks `fstat` regular file, resolves the opened fd via `ParcelFileDescriptor.dup(fd)` + `Os.readlink("/proc/self/fd/N")`, verifies containment, and reads the same fd via `Os.read`. `ENOENT`/`ENOTDIR` -> `ERR_FILE_NOT_FOUND`; other errors/escapes -> `ERR_ACCESS_DENIED`; non-regular -> `ERR_FILE_NOT_FOUND`. New `webview-file-swap` scenario passes (`fileswap result="swap done inside=67 denied=93 outside=0"`); negative `webview-file-swap-outside-served` fails `ASSERTION_FAILED`. |
| B6 Session binding | Fixed | `hello` rejects a non-empty mismatched `session` with `BAD_REQUEST` and always uses the gate-assigned `self.session_id`; repeated hello with same/empty session still works. `wv_fix_b::hello_rejects_mismatched_session_and_does_not_rebind` passes; `engine_gate` suite passes. |
| B7 initial URL | Fixed | `view.create` always creates an `about:blank` target; broker `create_view` no longer takes a URL. Server applies settings/interfaces, spawns the pump, then asynchronously loads non-empty non-`about:blank` initial URLs through normal policy/path; setup errors destroy the view. `wv_fix_b::create_initial_url_routes_through_file_policy` and `adopted_popup_applies_child_settings_before_first_navigation` pass. |
| WebView NITs | Fixed | `EngineSettings` made `pub`, `View::create_from_target` made `pub(crate)`; dead popup debug waits/timing paths removed. `sCores` was **not** removed: it remains the provider's per-view core map for event/request routing, registration and rollback. |

### Commands and results

- Build: `source tools/dev/agent-env.sh; export CARGO_TARGET_DIR=$PWD/.cache/target; unset TMPDIR; cargo build -p acos-cli -p acos-art -p acos-webview`; fixture APKs rebuilt for provider and settings-probe; `python3 tools/build/gen-webview-provider.py --check` -> exit 0.
- `ACOS_WEBVIEW_TEST=1 cargo test -p acos-webview` under isolated broker env: all targets pass, 0 failed (`lib` 53, `broker_build` 1 + 6 filtered, `broker` 7, `broker_scope` 1, `engine_bare` 1, `engine_gate` 1, `engine_session_end` 1, `engine_thread_independence` 1, `fair_pulls` 2, `gate_cost` 1, `gate_engine` 1, `gate_lazy` 3, `wv8_viewport` 2, `wv_fix_b` 14, `wv_provider` 9, `wv_settings` 9).
- `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-cli`: 38 suites, 0 failed (421 in the first suite; remaining suites pass with existing ignores).
- Scenarios via `tools/art-runtime/run-exclusive.sh --task fix4g-{newpos,neg1,neg2,pos1,pos2} -- tools/guard/guarded.sh --mem 12G --time 580 -- bash /tmp/opencode/run_fix4g_scen.sh {pos,neg}` (each `acos verify <yaml> --engine art --artifacts ... --overwrite --json`): 19/19 positives passed (10 + 9 batches, including `webview-closed-popup` and `webview-file-swap`); 18/18 negatives failed with expected code (15 `ASSERTION_FAILED`, 3 `APP_CRASHED`, including both new negative twins).
- Joplin repro (`.cache/fix4-g-joplin/`, `/tmp/opencode/run_joplin_fix4g.sh`, `net.cozic.joplin_2097823.apk`, tap `1. Welcome to Joplin!`, tap `No`, observe after 8 s, under `run-exclusive.sh --task fix4g-joplin -- tools/guard/guarded.sh --mem 12G --time 580 -- ...`): launch/tap1/tap2/observe/logs/destroy all `ok=true` (launch 2425 ms, tap1 1247 ms, tap2 1052 ms). `shot-a` frame_seq 43, 868120 B, md5 `6027d4e9b005f856a5ad4f1a1829fdea`; `shot-b` frame_seq 59, 1217688 B, md5 `4cf128580547292093fb994adb1ac3d1`; tree-a 38 nodes, tree-b 31 nodes (`Welcome to Joplin!`, `Joplin is divided into three parts`). Checked `a.png` (Welcome note with geolocation dialog) and `b.png` (full Welcome note body, Markdown links, illustration) by eye. Non-white pixels: `a` whole `2107878/2592000`, body rect y=390..2400 `1686678/2170800`; `b` whole `896960/2592000`, body `606483/2170800`.
- Doc tests: `cargo test -p acos-mcp --test docs --test guide --test documentation_args` -> docs 1, guide 14, documentation_args 4, all pass; `cargo test -p acos-services --test modules_doc` -> 2/2 pass.
- `tools/verify/check-layout.sh` -> `check-layout: ok`.
- `git diff --check` clean; no `//` comments or debug prints in edited files.

### Changed files

- `crates/acos-webview/src/view.rs`, `broker.rs`, `server.rs`, `tests/wv_fix_b.rs`
- `fixtures/apps/webview-provider/src/com/android/webview/chromium/WebViewChromiumCore.java`
- `fixtures/apps/webview-settings-probe/src/dev/acos/fixtures/webviewsettings/MainActivity.java`
- `scenarios/webview-closed-popup.yaml`, `scenarios/webview-file-swap.yaml`, `scenarios/negative/webview-closed-popup-crashed.yaml`, `scenarios/negative/webview-file-swap-outside-served.yaml`
- `docs/AGENT_GUIDE.md`, `results/handoff/V091-W1/REPORT.md`

## Review fix round 5 (I)

Branch `v091/fix5-i` from `origin/release/0.9.1` (`238784281`). Isolated broker env: `ACOS_SESSION_SOCKET=/run/user/1000/acos/fix5-i-session.sock`, `ACOS_WEBVIEW_BROKER_SOCKET=/run/user/1000/acos-wv/fix5-i.sock`, `ACOS_WEBVIEW_BIN=$PWD/.cache/target/debug/acos-webview`, `ACOS_WEBVIEW_PROVIDER_APK=$PWD/fixtures/build/apps/webview-provider.apk`, `ACOS_ART_BIN=$PWD/.cache/target/debug/acos-art`, `ACOS_HOME=$PWD`, `ACOS_FONT_DIR=/home/Qui/Projects/acos/.cache/boot/android-34/fonts`, `ACOS_WEBVIEW_CACHE=$PWD/.cache/webview`; own broker PID `498591` killed when done.

| Finding | Result | Evidence |
|---|---|---|
| F3 `webview-files` probe | Fixed | Probe WebView enables JS/file access/from-file-URLs and loads an inside control (`files inside control=loaded`, then main page `control=ok`), then the symlink (refused as `symlink error=net::ERR_ACCESS_DENIED`) and a really missing file (`missing error=net::ERR_FAILED`; broker maps provider `ERR_FILE_NOT_FOUND` through `fail_request` to its distinct wire error). Main page also fetches an `Os.mkfifo` FIFO (`fifo=denied`). Negative twin expects `symlink error=net::ERR_FAILED` and fails `ASSERTION_FAILED`. |
| G1 popup destruction during setup | Fixed | `Session` records cancelled targets (`cancelled_targets`, 64-entry bounded queue); `Target.targetDestroyed` marks every destroyed target cancelled and cancels the opener. `create_view_from_target` checks cancellation before/after attach, before/after the Document wait (polled in 25 ms slices so close cuts the 1 s wait short), before/after deferred creation and after insertion; `Error::is_target_loss` maps CDP session/target-loss errors to `NO_VIEW` while unrelated errors stay errors. New heavy test `wv_fix_b::closing_popup_during_document_wait_returns_no_view` passes (~1 s cutoff, returns `NO_VIEW`); existing `adopting_closed_popup_target_returns_no_view` still passes. |
| G2 `webview-closed-popup` | Fixed | Fixture JS closes `window.__w` and reports `window.__w.closed` (`closed`/`still-open`/`none`/`err`); fixture logs `closedpopup opener close=...` and only schedules adoption after `closed`, otherwise logs `closedpopup close FAILED`. Positive scenario asserts `closedpopup opener close=closed` plus `assert_log` tag `ACOSWvProvider` pattern `^view\.create cancelled adoption view=` (observed `view.create cancelled adoption view=2`); negative twin expects `closedpopup close FAILED` and fails `ASSERTION_FAILED`. |
| G3 reduced (mutable root rejected) | Fixed (reduced) | Provider `Os.open` now uses `O_RDONLY\\|O_CLOEXEC\\|O_NONBLOCK` before `fstat`/read so a FIFO cannot stall the provider (`fifo=denied` in `webview-files`). `docs/AGENT_GUIDE.md` discloses that the trusted root is recomputed from the mutable data-directory path and explains the guest-internal redirect limit. Full mutable-root re-anchor rejected per lead triage. |
| G4 `webview-file-swap` | Fixed | Fixture validates inside/outside/link readable controls (`fileswap setup link=ok read=ok outside-read=ok`), fails setup on flipper errors, tracks both directions (`mSwapInside`/`mSwapOutside`/`mSwapErrors`), and JS classifies every outcome (`inside/denied/outside/unknown/total=160/outcomes`). Positive observes `fileswap result="swap done inside=67 denied=93 outside=0 unknown=0 total=160 outcomes=160 swapIn=10531 swapOut=10531 flipperErrors=0"`; positive and negative use anchored exact regexes (`outside=0` vs `outside=[1-9][0-9]*`, exact counts, both swap directions nonzero, `flipperErrors=0`). |
| G5 public Rust signatures | Not changed | Rejected by lead triage (internal 0.x crate, no external callers). |
| G6 / N5-2 popup gesture pairing | Fixed | `PopupCorrelator` waits a concrete popup for a matching open until its 500 ms deadline; incompatible concrete opens are dropped only when older; ambiguous multi-open URL matches withhold the gesture; expired concrete URLs are consumed one-shot by a same-URL retry (keeping its gesture); expired blank markers are consumed one-shot so a late open is dropped on the next blank pairing; `cancel` records pending/ready URL expiry so a cancelled popup's late open is retired. Paused Document URL is latched as the deferred view URL and is no longer replaced by replaying `opened_url`. Unit tests cover concrete wait, delayed incompatible target, cancellation, blank expiry, same-URL retry, ambiguous gesture, and eviction. |
| G7 / N5-3 popup eviction | Fixed | Correlator queues evicted oldest pending target ids and emits `ViewEvent::PopupEvicted`; the server pump handles it outside the correlator lock via `Broker::evict_popup(session, opener, target_id)` (removes from `session.popups`, cancels opener, closes target). Unit test `popup_overflow_emits_eviction_for_oldest_target` passes; a 17-popup raw-wire attempt did not overflow because normal `window.open` produced matching `Page.windowOpen` events for every target. |
| G8 / N5-4 / N5-6 navigation ordering | Fixed | Per-view `NavOrder` tickets + condvar serialize `load_url`/`load_data`; initial navigation ticket is reserved synchronously before the pump/worker starts; broker removed the `opened_url` replay fallback when the Document pause is missed; initial worker spawn failure returns a structured `INTERNAL` error and destroys the view, and worker load failures emit `navigation.failed` with `code`/`message`. New heavy tests `explicit_load_after_create_wins_over_initial_url` and `initial_load_failure_reports_structured_error` pass. |
| G9 JS bridge frame identity | Fixed | `Runtime.bindingCalled.executionContextId` is carried through `ViewEvent::BindingCalled` into `resolve_js_call`, which evaluates the reply in that context (`Runtime.evaluate` with `contextId`). New heavy test `javascript_bridge_replies_return_to_calling_frame` passes with overlapping call ids and correct `main-ok`/`iframe-ok` results in both frames. |
| G10 report correction | Fixed | Corrected the round-4 "WebView NITs" row: `sCores` was **not** removed; it remains the provider's per-view core map for routing, registration and rollback. |

### Commands and results

- Build: `source tools/dev/agent-env.sh; export CARGO_TARGET_DIR=$PWD/.cache/target; unset TMPDIR; cargo build -p acos-cli -p acos-art -p acos-webview` -> success; `ACOS_APP_ONLY="webview-provider webview-settings-probe" tools/build/build-apps.sh` -> both APKs rebuilt; `python3 tools/build/gen-webview-provider.py --check` -> exit 0.
- `ACOS_WEBVIEW_TEST=1 cargo test -p acos-webview -- --test-threads=1` under isolated broker env and `run-exclusive.sh --task fix5i-wv-tests -- tools/guard/guarded.sh --mem 12G --time 580 -- ...`: all targets pass, 0 failed (`lib` 58 at that run, plus new `popup_ambiguous_open_withholds_gesture` -> `cargo test -p acos-webview --lib` 59/59; `broker_build` 1 + 6 filtered, `broker` 7, `broker_scope` 1, `engine_bare` 1, `engine_gate` 1, `engine_session_end` 1, `engine_thread_independence` 1, `fair_pulls` 2, `gate_cost` 1, `gate_engine` 1, `gate_lazy` 3, `wv8_viewport` 2, `wv_fix_b` 18, `wv_provider` 9, `wv_settings` 9). New heavy tests in `wv_fix_b`: `javascript_bridge_replies_return_to_calling_frame`, `closing_popup_during_document_wait_returns_no_view`, `explicit_load_after_create_wins_over_initial_url`, `initial_load_failure_reports_structured_error`.
- `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-cli`: 38 suites, 0 failed (421 in the first suite; remaining suites pass with existing ignores).
- Scenarios via `tools/art-runtime/run-exclusive.sh --task fix5i-{pos1,pos2,neg1,neg2} -- tools/guard/guarded.sh --mem 12G --time 580 -- bash /tmp/opencode/run_fix5i_scen.sh {pos,neg}` (each `acos verify <yaml> --engine art --artifacts .cache/fix5-i-artifacts/run-<mode>-<name> --overwrite --json`): 19/19 positives passed; 19/19 negatives failed with expected code (16 `ASSERTION_FAILED`, 3 `APP_CRASHED`). Positive evidence: `webview-files` logs `files inside control=loaded`, `file results="xhr=companion data symlink=denied outside=denied traversal=denied fifo=denied fetch=companion data control=ok"`, `symlink error=net::ERR_ACCESS_DENIED`, `missing error=net::ERR_FAILED`; `webview-file-swap` logs `fileswap setup link=ok read=ok outside-read=ok` and `fileswap result="swap done inside=67 denied=93 outside=0 unknown=0 total=160 outcomes=160 swapIn=10531 swapOut=10531 flipperErrors=0"`; `webview-closed-popup` logs `closedpopup opener close=closed`, `closedpopup adopting`, `closedpopup survived`, and broker/fixture log `view.create cancelled adoption view=2`. Negative failure messages confirm the intended assertions (e.g. `webview-files-symlink-missing` expects `symlink error=net::ERR_FAILED` while actual is `ERR_ACCESS_DENIED`; `webview-file-swap-outside-served` requires `outside>0` while actual is `outside=0`).
- Joplin repro (`.cache/fix5-i-joplin/`, `/tmp/opencode/run_joplin_fix5i.sh`, `net.cozic.joplin_2097823.apk`, tap `1. Welcome to Joplin!`, tap `No`, observe after 8 s, under `run-exclusive.sh --task fix5i-joplin -- tools/guard/guarded.sh --mem 12G --time 580 -- ...`): launch/tap1/tap2/observe/logs/destroy all `ok=true` (launch `boot_ms=1371`, `wall_ms=3384`; tap1 `wall_ms=1222`; tap2 `wall_ms=1076`). `shot-a` frame_seq 45, 891262 B, md5 `e0637b1b792fe6082c99ebe8f86903c9`; `shot-b` frame_seq 61, 1217688 B, md5 `4cf128580547292093fb994adb1ac3d1`; tree-a 38 nodes, tree-b 31 nodes (`Welcome to Joplin!`, `Joplin is divided into three parts`). Checked `a.png` (Welcome note with Save geolocation? dialog) and `b.png` (full Welcome note body, Markdown links, device illustration) by eye. Non-white pixels (`RGB != (255,255,255)`): `a` whole `2109197/2592000`, body rect y=390..2400 `1687997/2170800`; `b` whole `1031681/2592000`, body `740821/2170800`.
- Doc tests: `cargo test -p acos-mcp --test docs --test guide --test documentation_args` -> docs 1, guide 14, documentation_args 4, all pass; `cargo test -p acos-services --test modules_doc` -> 2/2 pass.
- `tools/verify/check-layout.sh` -> `check-layout: ok`; `git diff --check` clean; no `//` comments or debug prints in edited code.

### Changed files

- `crates/acos-webview/src/view.rs`, `broker.rs`, `server.rs`, `error.rs`, `tests/wv_fix_b.rs`, `tests/common/mod.rs`
- `fixtures/apps/webview-provider/src/com/android/webview/chromium/WebViewChromiumCore.java`
- `fixtures/apps/webview-settings-probe/src/dev/acos/fixtures/webviewsettings/MainActivity.java`
- `scenarios/webview-closed-popup.yaml`, `scenarios/webview-file-swap.yaml`, `scenarios/webview-files.yaml`, `scenarios/negative/webview-closed-popup-crashed.yaml`, `scenarios/negative/webview-file-swap-outside-served.yaml`, `scenarios/negative/webview-files-symlink-missing.yaml`
- `docs/AGENT_GUIDE.md`, `results/handoff/V091-W1/REPORT.md`

## Review fix round 6 (K)

Branch `v091/fix6-k` from `origin/release/0.9.1` (`950dd7741`). Isolated broker env: `ACOS_SESSION_SOCKET=/run/user/1000/acos/fix6-k-session.sock`, `ACOS_WEBVIEW_BROKER_SOCKET=/run/user/1000/acos-wv/fix6-k.sock`, `ACOS_WEBVIEW_BIN=$PWD/.cache/target/debug/acos-webview`, `ACOS_WEBVIEW_PROVIDER_APK=$PWD/fixtures/build/apps/webview-provider.apk`, `ACOS_ART_BIN=$PWD/.cache/target/debug/acos-art`, `ACOS_HOME=$PWD`, `ACOS_WEBVIEW_CACHE=$PWD/.cache/webview`. Optional N6-8 `ERR_FILE_NOT_FOUND` mapping skipped: CDP `Fetch.failRequest` `ErrorReason` has no `FileNotFound`; the provider still emits `net::ERR_FILE_NOT_FOUND` and the broker maps unknown reasons to `Failed`/`net::ERR_FAILED`, which the existing negative scenario expects.

| Finding | Result | Evidence |
|---|---|---|
| I1 late adoption crash | Fixed | Server propagates `release_deferred_pause` failures and checks cancellation after release and before/after initial navigation; target loss or cancellation returns `NO_VIEW`. Provider wraps the whole adopted `view.create` path (create, settings replay, interface registration) with `isCancelledAdoption`, resets without throwing into the app, and skips duplicate settings replay because the server applies them once. New heavy test `closing_popup_during_adoption_with_no_cache_never_returns_internal` closes the popup during gated release with child `cacheMode=2`; 6 iterations observe `NO_VIEW` or successful adoption, never `INTERNAL`, and saw at least one `NO_VIEW`. |
| I2 setup-error classification | Fixed | `classify_adoption_error` runs before cleanup: `BAD_REQUEST`/`UNSUPPORTED` are preserved even if cleanup destroys the target; target loss or cancellation maps to `NO_VIEW`; an unrelated engine refusal with the target still present stays `INTERNAL`. `Broker::target_exists` confirms ambiguous target loss via `Target.getTargetInfo`. Unit test `adoption_errors_classify_before_cleanup_and_keep_validation` and heavy test `adoption_setup_validation_errors_keep_their_codes` pass. |
| I3 / N5-2 / N6-4 popup gesture, opener, expiry, known URL | Fixed | `PopupCorrelator` is opener-aware: a popup pairs only with an open from the same opener within the 500 ms window, never an unrelated opener; competing targets/opens mark every member of the group ambiguous (full URL group and blank fallback group), ambiguous pairing withholds gesture and emits URL `""`. Expired/cancelled blank popups clear their claim immediately (no `blank_expired` transfer); concrete expired URLs keep a one-shot `after_expired` guard so a later open cannot take the next real click's gesture/URL. Resolved claims carry `(target_id, opened_url, opener)`. Broker tags `__acos_popup__` with the opener target, `Broker::popup_document_url` peeks the child's paused Document URL via `EventQueue::peek`, and the server replaces the `newWindow` URL before provider decision (`newWindow` event for file popup asserts `file:///etc/hosts`). Unit tests cover opener isolation, ambiguous targets/opens/blanks, expired/cancelled blank non-taint, same-URL retry, and late opens. |
| I4 eviction close worker and failure retention | Fixed | `Broker::evict_popup` removes the popup from the session, cancels the opener, and spawns a `wv-evict` worker off the pump with `retry_close_target` (3 attempts, 150 ms delay; target loss counts as closed). Persistent failures are retained bounded to 16 entries and exposed as `engineStatus.evictionFailures`. Unit tests `eviction_close_retries_and_reports_failed_targets` and `eviction_worker_is_off_pump_and_retains_failures` pass. |
| I5 navigation ticket held through load wait | Fixed | Navigation tickets now order only `Page.navigate` dispatch/start (wait for `Page.frameStartedNavigating` or an early reply); `finish_navigation` awaits the command reply and `wait_load` outside the ticket, and superseded `ERR_ABORTED`/cancelled load errors do not poison the winner's failure state. `explicit_load_starts_promptly_behind_stalled_initial_page` passes in 0.14 s (previously blocked 30 s) and `explicit_load_after_create_wins_over_initial_url` keeps initial-before-explicit intercept order. |
| I6 cancellation test timing | Fixed | `closing_popup_during_document_wait_returns_no_view` now waits for broker log `adoption waiting target=<id>` before starting its timer, then requires `NO_VIEW` in under 400 ms rather than a full Document timeout; passes in ~0.16 s. |

### Commands and results

- Build: `cargo build -p acos-webview -p acos-cli -p acos-art`; `ACOS_APP_ONLY=webview-provider tools/build/build-apps.sh` -> `webview-provider.apk` 61843 bytes; `webview-settings-probe.apk` 33171 bytes; `python3 tools/build/gen-webview-provider.py --check` -> exit 0.
- Full WebView suite: `ACOS_WEBVIEW_TEST=1 cargo test -p acos-webview -- --test-threads=1` under `run-exclusive.sh --task fix6-k -- tools/guard/guarded.sh --mem 12G --time 580 -- ...` with isolated env -> exit 0, all targets pass: `lib` 70, `broker_build` 1 (+6 filtered), `broker_scope` 1, `engine_bare` 1, `engine_gate` 1, `engine_session_end` 1, `engine_thread_independence` 1, `fair_pulls` 2, `gate_cost` 1, `gate_engine` 1, `gate_lazy` 3, `wv8_viewport` 2, `wv_fix_b` 21, `wv_provider` 9, `wv_settings` 9; 0 failed.
- `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-cli` -> 38 suites, 574 passed, 0 failed, 30 ignored.
- Scenarios (`.cache/fix6-k/run_scen.sh {pos,neg}` via debug `acos verify ... --engine art` under exclusive guard with isolated env): 19/19 `scenarios/webview*.yaml` positives exit 0; 19/19 `scenarios/negative/webview*.yaml` fail with expected codes (16 `ASSERTION_FAILED`, 3 `APP_CRASHED`: settings-reject, zoom-builtin-reject, zoom-controls-reject).
- Joplin repro (`.cache/fix6-k-joplin/`, launch `net.cozic.joplin_2097823.apk`, tap `1. Welcome to Joplin!`, tap `No`, observe after 8 s, isolated broker env): launch/tap1/tap2/shot-a/tree-a/shot-b/logs/destroy all `ok=true`. `shot-a` frame_seq 53, 891262 B, md5 `e0637b1b792fe6082c99ebe8f86903c9`; `shot-b` frame_seq 70, 1219414 B, md5 `751d00a1dcf08996e170c1da8da59dab`; tree-a 38 nodes contains `Welcome to Joplin!` and `Joplin is a free...`; logs have no `ERR_ACCESS_DENIED` or `TransportException`. Checked `a.png` (Welcome note with Save geolocation? dialog) and `b.png` (full Welcome note body, Markdown links, device illustration) by eye. Non-white pixels (`RGB != (255,255,255)`): `a` whole `2109197/2592000` (81.37%), body rect y=390..2400 `1687997/2170800` (77.76%); `b` whole `1037081/2592000` (40.01%), body `746173/2170800` (34.37%).
- Doc tests: `cargo test -p acos-mcp --test docs --test guide --test documentation_args` -> docs 1, guide 14, documentation_args 4 pass; `cargo test -p acos-services --test modules_doc` -> 2 pass.
- `tools/verify/check-layout.sh` -> `check-layout: ok`; `git diff --check` clean; no added comment lines or debug prints in edited files.

### Changed files

- `crates/acos-webview/src/view.rs`, `broker.rs`, `server.rs`, `cdp.rs`, `tests/wv_fix_b.rs`
- `fixtures/apps/webview-provider/src/com/android/webview/chromium/WebViewChromiumCore.java`
- `fixtures/apps/webview-settings-probe/src/dev/acos/fixtures/webviewsettings/MainActivity.java`
- `docs/AGENT_GUIDE.md`, `results/handoff/V091-W1/REPORT.md`

## Review fix round 7 (L)

Branch `v091/fix7-l` from `origin/release/0.9.1` (`63e445662`). Isolated broker env: `ACOS_SESSION_SOCKET=/run/user/1000/acos/fix7-l-session.sock`, `ACOS_WEBVIEW_BROKER_SOCKET=/run/user/1000/acos-wv/fix7-l.sock`, `ACOS_WEBVIEW_BIN=$PWD/.cache/target/debug/acos-webview`, `ACOS_WEBVIEW_PROVIDER_APK=$PWD/fixtures/build/apps/webview-provider.apk`, `ACOS_ART_BIN=$PWD/.cache/target/debug/acos-art`, `ACOS_HOME=$PWD`, `ACOS_WEBVIEW_CACHE=$PWD/.cache/webview`.

| Finding | Result | Fix and evidence |
|---|---|---|
| N7-1 superseded load reports `navigation.failed` | Fixed | `finish_navigation` returns `LoadOutcome::Loaded` or `LoadOutcome::Aborted` for `ERR_ABORTED`; `spawn_initial_navigation` drops `Ok(_)` silently while explicit `load_url`/`load_data` still map `Aborted` to `NAVIGATION_FAILED`. `Page.loadingFailed` now ignores canceled / `ERR_ABORTED` events without recording a failure. Extended `explicit_load_starts_promptly_behind_stalled_initial_page` in `wv_fix_b.rs` to assert no `navigation.failed` for the superseded initial URL; full WebView suite passes. |
| N7-2 non-WebView provider nodes marked `virtual` | Fixed | `LaunchMain.appendVirtualNodeJson` appends `"virtual":true` only when `host instanceof android.webkit.WebView`. Added `ProbeProviderView` (custom `AccessibilityNodeProvider`) to `fixtures/apps/webview-probe` and extended `crates/acos-cli/tests/webview_virtual_tree.rs` to require `non-WebView provider node` with no `virtual` key; test passes. |
| N7-3 eviction can spawn an engine / spawn failure unrecorded | Fixed | `Broker::live_browser` never spawns, `close_target_without_spawn` treats no live browser or `CdpError::PipeClosed` as closed, `retry_close_target` treats `PipeClosed` as closed, and `spawn_eviction_worker` now records an `EvictionFailure` with `error: "spawn eviction worker: {e}"` when thread spawn fails. `evict_popup` uses no-spawn close. Unit tests `eviction_close_does_not_spawn_an_engine` and the `PipeClosed` branch of `eviction_close_retries_and_reports_failed_targets` pass. |
| N7-5 navigation timeout budget resets between stages | Fixed | `begin_navigation` computes one `deadline = t0 + nav_timeout` and `finish_navigation` uses its remaining budget for both `reply.wait` and `wait_load`. Corrected the `docs/AGENT_GUIDE.md` `getProgress` row to say the superseded-load behavior applies to the initial popup / `view.create` URL, while two app `loadUrl`/`loadData` calls stay serialised as in stock WebView. |
| N7-6 adopted `view.create` `NO_VIEW` cleanup can leak/remove wrong map entry | Fixed | `WebViewChromiumCore.ensureCreated` tracks `serverCreated`; adopted path uses `sendVisibilityOrThrow()`; on adoption `NO_VIEW` after a successful create it best-effort destroys the server view (`view.destroy`) before `sCores.remove` and `resetCancelledAdoption`; non-`NO_VIEW` failures remove `sCores` only when the server never created the view. `sendVisibility()` wraps `sendVisibilityOrThrow()` and logs. No deterministic standalone regression test was added for the adopted-create `NO_VIEW` race beyond `gen-webview-provider.py --check`, the 19 positive/negative WebView scenarios and the 10-app compat set. |

### Commands and results

- Build: `source tools/dev/agent-env.sh; export CARGO_TARGET_DIR=$PWD/.cache/target; unset TMPDIR; cargo build -p acos-cli -p acos-webview -p acos-art` -> success; `ACOS_APP_ONLY="webview-probe webview-provider" tools/build/build-apps.sh` -> fixtures rebuilt; `python3 tools/build/gen-webview-provider.py --check` -> exit 0.
- Full WebView suite under isolated broker env and `tools/art-runtime/run-exclusive.sh --task fix7-l -- tools/guard/guarded.sh --mem 12G --time 580 -- ...`: `ACOS_WEBVIEW_TEST=1 cargo test -p acos-webview -- --test-threads=1` -> exit 0, 0 failed (`lib` 71; `broker_build` 1 + 6 filtered; `broker_scope` 1; `engine_bare` 1; `engine_gate` 1; `engine_session_end` 1; `engine_thread_independence` 1; `fair_pulls` 2; `gate_cost` 1; `gate_engine` 1; `gate_lazy` 3; `wv8_viewport` 2; `wv_fix_b` 21; `wv_provider` 9; `wv_settings` 9).
- `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-cli` under isolated broker env and exclusive guard -> exit 0, 38 suites, 0 failed (423 in the first suite). Ignored heavy test `webview_page_nodes_carry_virtual_and_native_views_do_not` passes after the fixture/`LaunchMain` change.
- `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-protocol` -> 176 passed, 0 failed; one scenario-prerequisite test is skipped because the partial fixture rebuild lacks `fixtures/build/apps/camerax-probe.apk` (the plain run fails only that unrelated prerequisite test).
- WebView scenarios via `tools/art-runtime/run-exclusive.sh --task fix7-l-scen-final -- tools/guard/guarded.sh --mem 12G --time 580 -- bash .cache/fix7-l/run_webview_scens.sh {pos,neg}` under isolated broker env: 19/19 positives PASS; 19/19 negatives fail with the expected code (16 `ASSERTION_FAILED`, 3 `APP_CRASHED`: `webview-settings-reject`, `webview-zoom-builtin-reject`, `webview-zoom-controls-reject`).
- 10-app compat set via `python3 tools/compat/run-app-set.py --acos .cache/target/debug/acos --apk-dir /home/Qui/Projects/acos/.cache/compat-apks --keep-scratch` under isolated broker env and exclusive guard -> 10/10 works (Gaten control, Jerboa, Joplin, Breezy Weather, Material Files, Tusky, Fossify Gallery, NewPipe, Aves, FluffyChat). Scratch `.cache/compat-run/1507368`: Jerboa session `s_cli-b6e16b75cd980226` (tree 18 nodes) has 0 `virtual` keys; Breezy/Flutter sessions also 0; Joplin session `s_cli-a2344f26c1ddfdef` has 540 `virtual` keys.
- Joplin repro (`.cache/fix7-l/joplin-final/`, `net.cozic.joplin_2097823.apk`, tap `1. Welcome to Joplin!`, tap `No`, observe after 8 s, isolated broker env under exclusive guard): launch/tap1/tap2/shot-a/shot-b/logs/destroy all `ok=true`; `shot-a` frame_seq 45, 891262 B, md5 `e0637b1b792fe6082c99ebe8f86903c9`; `shot-b` frame_seq 61, 1219414 B, md5 `751d00a1dcf08996e170c1da8da59dab`; logs have 0 each of `ERR_ACCESS_DENIED`, `TransportException`, `Error loading page`. Checked `a.png` (Welcome note with Save geolocation? dialog) and `b.png` (full Welcome body, Markdown links, device illustration) by eye. Non-white pixels (`RGB != (255,255,255)`): `a` whole `2109197/2592000` (81.37%), body y=390..2400 `1687997/2170800` (77.76%); `b` whole `1037081/2592000` (40.01%), body `746173/2170800` (34.37%).
- `python3 -I tools/compat/test_run_app_set.py` -> 67 tests OK.
- Doc tests: `cargo test -p acos-mcp --test docs --test guide --test documentation_args` -> docs 1, guide 14, documentation_args 4, all pass; `cargo test -p acos-services --test modules_doc` -> 2/2 pass.
- `tools/verify/check-layout.sh` -> `check-layout: ok`; `git diff --check` clean; no added comment lines or debug prints in edited code.

### Changed files

- `crates/acos-webview/src/view.rs`, `broker.rs`, `server.rs`, `tests/wv_fix_b.rs`
- `crates/acos-art/guest/java/dev/acos/art/LaunchMain.java`
- `crates/acos-cli/tests/webview_virtual_tree.rs`
- `fixtures/apps/webview-probe/src/dev/acos/fixtures/webview/MainActivity.java`
- `fixtures/apps/webview-provider/src/com/android/webview/chromium/WebViewChromiumCore.java`
- `docs/AGENT_GUIDE.md`, `results/handoff/V091-W1/REPORT.md`

## Review fix round 8 (N)

Branch `v091/fix8-n` from `origin/release/0.9.1` (`8ab3508ad`). Isolated broker env: `ACOS_SESSION_SOCKET=/run/user/1000/acos/fix8-n-session.sock`, `ACOS_WEBVIEW_BROKER_SOCKET=/run/user/1000/acos-wv/fix8-n.sock`, `ACOS_WEBVIEW_BIN=$PWD/.cache/target/debug/acos-webview`, `ACOS_WEBVIEW_PROVIDER_APK=$PWD/fixtures/build/apps/webview-provider.apk`, `ACOS_ART_BIN=$PWD/.cache/target/debug/acos-art`, `ACOS_HOME=$PWD`, `ACOS_FONT_DIR=/home/Qui/Projects/acos/.cache/boot/android-34/fonts`, `ACOS_WEBVIEW_CACHE=$PWD/.cache/webview`.

| Finding | Result | Fix and evidence |
|---|---|---|
| A7-3 navigation completion/failure attributed to the wrong navigation | Fixed | Added a per-loader `NavState` table in `view.rs` keyed by CDP `loaderId`, association via `current_main_loader` from `Page.frameStartedNavigating`/`Page.frameNavigated`/`Page.lifecycleEvent`/`Page.loadEventFired`, and enabled `Page.setLifecycleEventsEnabled` in both Page session setup lists. Waiter retirement removes the waiter without retiring its loader so a same-loader Chromium error page can still finish; superseded waiters retire silently with `LoadOutcome::Aborted`; loader failures stay attached to their own loader. Unit tests `superseded_navigation_wait_returns_only_its_own_result` and `navigation_failure_stays_with_its_own_waiter` pass. |
| A7-4 late blank-target gesture open takes the next target / next gesture | Fixed | Blank-target cancel or expiry with no own open now records `blank_uncertain_until` for 500 ms. While live, an arriving gesture open is skipped during pairing and the next blank-target gesture grant is forced false. Unit tests `popup_blank_cancel_late_open_does_not_take_next_target`, `popup_blank_expiry_late_open_does_not_take_next_target`, `popup_blank_uncertain_withholds_next_gesture`, `popup_cancelled_blank_withholds_next_gesture`, and `popup_expired_blank_withholds_next_gesture` pass. Optional S17 handling was not taken. |
| A7-5 timed-out `PendingReply` leaves sender registered | Fixed | `PendingReply` now owns a shared pending map and `Drop` unregisters its sender; `wait` timeout removes the entry, while nonterminal `wait_shared` polling retains it until drop. Unit tests `timed_out_pending_reply_unregisters_its_sender` and `shared_poll_timeout_keeps_sender_until_drop` pass. |
| A7-6 eviction worker spawn failure attempts / unbounded eviction threads | Fixed | Worker creation failure records `attempts: 0`; added `EvictionPool` with `MAX_EVICTION_WORKERS = 4` (`/// Bounds concurrent eviction workers to 4; overflow jobs wait in a FIFO queue.`), and `evict_popup` submits through the pool. Unit tests `eviction_spawn_failure_records_zero_attempts` and `eviction_pool_bounds_concurrent_workers_and_drains_queue` pass. |

### Commands and results

- Build: `source tools/dev/agent-env.sh; export CARGO_TARGET_DIR=$PWD/.cache/target; unset TMPDIR; cargo build -p acos-cli -p acos-webview -p acos-art` -> success.
- Full WebView suite under isolated broker env and `tools/art-runtime/run-exclusive.sh --task fix8-n-suite -- tools/guard/guarded.sh --mem 12G --time 580 -- ...`: `ACOS_WEBVIEW_TEST=1 cargo test -p acos-webview -- --test-threads=1` -> exit 0, 0 failed (`lib` 80; `broker_build` 1 + 6 filtered; `broker_scope` 1; `engine_bare` 1; `engine_gate` 1; `engine_session_end` 1; `engine_thread_independence` 1; `fair_pulls` 2; `gate_cost` 1; `gate_engine` 1; `gate_lazy` 3; `wv8_viewport` 2; `wv_fix_b` 21; `wv_provider` 9; `wv_settings` 9).
- `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-cli` under isolated broker env and exclusive guard -> exit 0, 39 suites, 578 passed, 0 failed, 31 ignored (first suite 423 passed).
- `python3 tools/build/gen-webview-provider.py --check` -> exit 0 (provider unchanged).
- WebView scenarios via `bash .cache/fix8-n/run_scens.sh {pos,neg}` under isolated broker env and exclusive guard: 19/19 `scenarios/webview*.yaml` positives PASS (`SUMMARY mode=pos total=19 failed=0`); 19/19 `scenarios/negative/webview*.yaml` fail with expected codes (16 `ASSERTION_FAILED`; 3 `APP_CRASHED` with `status=crash`: `webview-settings-reject`, `webview-zoom-builtin-reject`, `webview-zoom-controls-reject`; `SUMMARY mode=neg total=19 failed=0`).
- Joplin repro (`.cache/fix8-n/joplin/`, launch `net.cozic.joplin_2097823.apk`, tap `1. Welcome to Joplin!`, tap `No`, observe after 8 s, isolated broker env under exclusive guard): launch/tap1/shot-a/tree-a/tap2/shot-b/logs/destroy all `ok=true`. `shot-a` frame_seq 47, 868120 B, md5 `6027d4e9b005f856a5ad4f1a1829fdea`; `shot-b` frame_seq 63, 1219414 B, md5 `751d00a1dcf08996e170c1da8da59dab`; tree has `Welcome to Joplin!` and `Joplin is a free...`; logs have 0 each of `ERR_ACCESS_DENIED`, `TransportException`, `Error loading page`. Checked `a.png` (Welcome note behind the Save geolocation? dialog) and `b.png` (full Welcome body, Markdown links, device illustration) by eye. Non-white pixels (`RGB != (255,255,255)`): `a` whole `2109197/2592000` (81.37%), body rect y=390..2400 `1687997/2170800` (77.76%); `b` whole `1037081/2592000` (40.01%), body `746173/2170800` (34.37%).
- Doc tests (with `CARGO_TARGET_DIR=$PWD/.cache/target`): `cargo test -p acos-mcp --test docs --test guide --test documentation_args` -> docs 1, guide 14, documentation_args 4 pass; `cargo test -p acos-services --test modules_doc` -> 2 pass.
- `tools/verify/check-layout.sh` -> `check-layout: ok`; `git diff --check` clean; no added comment lines or debug prints in edited code (only the existing eviction failure log line moved into the worker helper and one `///` bound doc comment).

### Changed files

- `crates/acos-webview/src/view.rs`, `cdp.rs`, `broker.rs`
- `results/handoff/V091-W1/REPORT.md`

## Review fix round 9 (Q)

Branch `v091/fix9-q` from `origin/release/0.9.1` (`712bdcf01`). Isolated broker env: `ACOS_SESSION_SOCKET=/run/user/1000/acos/fix9-q-session.sock`, `ACOS_WEBVIEW_BROKER_SOCKET=/run/user/1000/acos-wv/fix9-q.sock`, `ACOS_WEBVIEW_BIN=$PWD/.cache/target/debug/acos-webview`, `ACOS_WEBVIEW_PROVIDER_APK=$PWD/fixtures/build/apps/webview-provider.apk`, `ACOS_ART_BIN=$PWD/.cache/target/debug/acos-art`, `ACOS_HOME=$PWD`, `ACOS_FONT_DIR=/home/Qui/Projects/acos/.cache/boot/android-34/fonts`, `ACOS_WEBVIEW_CACHE=$PWD/.cache/webview`.

| Finding | Result | Fix and evidence |
|---|---|---|
| A8-5 loader table and URL payloads retained indefinitely | Fixed | `view.rs` keeps only loaders with a live waiter/provisional binding, the current main loader, and a bounded 8-entry history; subframe starts are ignored; payloads are cleared once no waiter/current navigation needs them; registration no longer scans every loader. Unit test `loader_table_stays_bounded_with_large_urls_and_subframes` runs 128 completed 32 KiB data-URL main navigations with a subframe start each and asserts bounded table size, no subframe entries, and bounded retained URL bytes. |
| A8-4 missing IDs, same-document, supersession and loader-specific completion | Fixed | Added explicit `Page.navigatedWithinDocument` completion for the issuing waiter; `Page.navigate` replies now bind a provisional committed loader or close future binding; registration/release/reply/commit paths supersede or retire correctly, including stale commits from errored navigations; supersession is checked before timeout/error in `wait_load`, reply errors, and error text; completion URL/title come from each loader record (title read from `document.title` only for the current main loader and stored per loader). New NavState tests cover all four Astra table rows: `explicit_navigation_reply_after_completion_returns_its_final_url`, `same_document_fragment_reuses_last_loader_without_reply_id`, `no_id_reply_binds_committed_loader_completed_before_reply`, `no_id_reply_binds_loader_committed_after_reply_without_start`, `no_id_reply_closes_binding_against_later_start`, `replacement_without_waiter_supersedes_and_keeps_own_completion_url`, `released_waiter_loader_ignores_late_commit`, `completion_uses_loader_record_not_global_navigation_state`, `superseded_waiter_retires_before_failure_or_timeout`; existing navigation/popup tests updated. |
| A8-6 late open survives the uncertainty deadline | Fixed | `PendingOpen` records `uncertain` at arrival inside the blank uncertainty window for its whole queue lifetime; blank targets discard uncertain opens so neither URL nor gesture can pair. Added exact order tests `popup_uncertain_open_expiry_order_does_not_take_next_target` (0/450/510/520 ms) and `popup_uncertain_open_reverse_order_does_not_take_next_target` (50/60/70 ms); affected conservative-hold tests updated to expect unmatched expiry. |
| A8-7 spawn-failure test bypasses production eviction pool | Fixed | `EvictionPool` now owns the spawner; production uses the thread spawner and tests inject a first-spawn failure through `EvictionPool::with_spawner`. Deleted test-only `spawn_eviction_worker_inner`/`spawn_eviction_worker`; rewrote eviction tests to submit through the pool. `eviction_spawn_failure_records_zero_attempts` records zero attempts for the failed target and verifies a later job drains (`active == 0`). |

### Commands and results

- Build: `source tools/dev/agent-env.sh; export CARGO_TARGET_DIR=$PWD/.cache/target; unset TMPDIR; cargo build -p acos-cli -p acos-webview -p acos-art` -> success.
- Full WebView suite under isolated broker env and `tools/art-runtime/run-exclusive.sh --task fix9-q-suite3 -- tools/guard/guarded.sh --mem 12G --time 580 -- ...`: `ACOS_WEBVIEW_TEST=1 cargo test -p acos-webview -- --test-threads=1` -> exit 0, 153 passed, 0 failed (`lib` 92; `broker_build` 1 + 7 filtered = 8; `broker_scope` 1; `engine_bare` 1; `engine_gate` 1; `engine_session_end` 1; `engine_thread_independence` 1; `fair_pulls` 2; `gate_cost` 1; `gate_engine` 1; `gate_lazy` 3; `wv8_viewport` 2; `wv_fix_b` 21; `wv_provider` 9; `wv_settings` 9).
- WebView scenarios via `bash .cache/fix9-q/run_scens.sh {pos,neg}` under isolated broker env and `tools/art-runtime/run-exclusive.sh` + `tools/guard/guarded.sh --mem 12G --time 580`: positives 19/19 `PASS` (`SUMMARY mode=pos total=19 failed=0`); negatives 19/19 as expected (`SUMMARY mode=neg total=19 failed=0`: 16 `ASSERTION_FAILED`, 3 `APP_CRASHED` with `status=crash`: `webview-settings-reject`, `webview-zoom-builtin-reject`, `webview-zoom-controls-reject`).
- Joplin repro (`.cache/fix9-q/joplin/`, `net.cozic.joplin_2097823.apk`, tap `1. Welcome to Joplin!`, tap `No`, isolated broker env under exclusive guard): launch/tap1/shot-a/tap2/shot-b/logs/destroy all `ok=true`. `a.png` 889828 B md5 `590fcd470d8e46ebe46cc24aae844a50`; `b.png` 1059423 B md5 `eab04e1b754413a61e91a27ab650163e`; logs contain 0 each of `ERR_ACCESS_DENIED`, `TransportException`, `Error loading page`; non-white pixels (`RGB != (255,255,255)`): `a` whole `2109197/2592000` (81.37%), `b` whole `1127923/2592000` (43.52%); checked `b.png` by eye: Joplin shows the `Welcome!` note and Privacy Policy note body.
- Doc tests: `cargo test -p acos-mcp --test docs --test guide --test documentation_args` -> docs 1, guide 14, documentation_args 4, all pass; `cargo test -p acos-services --test modules_doc` -> 2/2 pass.
- `tools/verify/check-layout.sh` -> `check-layout: ok`; `git diff --check` clean.

### Changed files

- `crates/acos-webview/src/view.rs`, `crates/acos-webview/src/broker.rs`
- `results/handoff/V091-W1/REPORT.md`

Skipped items: none. Completion `title` is still read from `document.title` for the current main loader at completion and stored in that loader's record; late completions for other loaders use only their own stored record.

## Review fix round 10 (S)

Branch `v091/fix10-s` from `origin/release/0.9.1` (`cc765e0b2`). File set: `crates/acos-webview/**` only.

| Finding | Result | Fix and evidence |
|---|---|---|
| A9-2 same-document events completed wrong loads and replaced terminal results | Fixed | `Waiter` records `requested_url` at registration. Same-document events never touch loaders or failures; they complete a waiter only when its own navigation is same-document (no cross-document start bound and no cross-document request, or `frameStartedNavigating` reported `navigationType: sameDocument`) and the event URL matches its requested URL/current document ignoring fragment. Result is stored on the waiter, first matching result wins, and cross-document loads stay pending until their own completion. Tests cover stale `#old` before B commits, B's own `#early` during load, two events before a no-ID reply, failure preservation, and terminal-result precedence. |
| A9-3 closed no-ID waiter claimed unrelated later commit/error | Fixed | `commit_main` only claims a closed unbound waiter when the commit URL equals `requested_url`; unrelated commits retire at timeout instead of returning Loaded or Failed. Tests cover unrelated commit complete and fail replays; same-URL no-ID binding remains covered. |
| A9-4 terminal records kept large backing allocations | Fixed | `prune_loaders` releases terminal URL/finished/failure/title allocations with `String::new()`/`None`, retaining only the current document loader title for same-document fragments. The 128-load test now asserts total string capacity stays under 64 KiB in addition to bounded lengths/counts. |
| A9-5 discarded uncertain open left old blank target eligible for next click | Fixed | `PendingPopup` marks targets created inside the blank uncertainty window; when an uncertain open is discarded those targets move to held ambiguous state, emit no URL/no gesture at expiry, and never pair with a later open. Later clicks pair only with targets created afterward. Exact 0/100/110/520/530/1100 ms table test asserts B never gets C and C gets C with gesture true. |
| N9-1 same-document events completed pending cross-document loads early and suppressed real load completion (lead scope addition) | Fixed | Main-frame `Page.navigatedWithinDocument` now always emits the stock-like same-document `NavigationFinished` without setting/clearing/un-retiring loader state. Cross-document loaders keep `loader_needs_completion` true and their real load still completes with the real title. Same-document start type is tracked separately. Known titles are preserved (no empty-title overwrite). Added PA, PB, PC and PG probes; PB/PC no longer finish another navigation's waiter and PA/PG preserve real load completion. |
| N9-3 synthetic `__same_document_*` loader | Fixed | Removed synthetic loader creation; same-document waiter results live on the waiter and never become `current_main_loader`. PG probe and no-reply replay assert no synthetic loader exists. |

### Commands and results

- Build: `source tools/dev/agent-env.sh; export CARGO_TARGET_DIR=$PWD/.cache/target; unset TMPDIR; cargo build -p acos-cli -p acos-webview -p acos-art` -> success.
- Full WebView suite under isolated broker env and `tools/art-runtime/run-exclusive.sh --task fix10-s-suite3 -- tools/guard/guarded.sh --mem 12G --time 580 -- ...`: `ACOS_WEBVIEW_TEST=1 cargo test --offline -p acos-webview -- --test-threads=1` -> exit 0, **165 passed, 0 failed, 0 ignored** (`lib` 104; `broker_build`/`broker_scope` 8; `engine_bare`/`engine_gate`/`engine_session_end`/`engine_thread_independence` 4; `fair_pulls` 2; `gate_cost` 1; `gate_engine` 1; `gate_lazy` 3; `wv8_viewport` 2; `wv_fix_b` 21; `wv_provider` 9; `wv_settings` 9; plus empty main 0).
- WebView scenarios under isolated broker env and `tools/art-runtime/run-exclusive.sh` + `tools/guard/guarded.sh --mem 12G --time 580`: positives **19/19 PASS** (`SUMMARY mode=pos total=19 failed=0`); negatives **19/19 expected** (`SUMMARY mode=neg total=19 failed=0`: 16 `ASSERTION_FAILED`, 3 `APP_CRASHED`).
- Joplin repro (APK `net.cozic.joplin_2097823.apk`, isolated broker env, exclusive guard): launch/tap1/shot-a/tap2/shot-b/destroy all `ok=true`; tree shows opened note `5. Joplin Privacy Policy` with real body text (`Joplin applications...`), `a.png` 867594 B, `b.png` 1057346 B with 1120531/2592000 non-white pixels (43.23%).
- Doc checks: `cargo test --offline -p acos-mcp --test docs --test guide --test documentation_args` -> docs 1, guide 14, documentation_args 4; `cargo test --offline -p acos-services --test modules_doc` -> 2/2.
- `tools/verify/check-layout.sh` -> `check-layout: ok`; `git diff --check` clean.

### Changed files

- `crates/acos-webview/src/view.rs`
- `results/handoff/V091-W1/REPORT.md`

Skipped items: none.

## Lead decision after review round 10: navigation tracking reverted (2026-12-19)

Rounds 8 to 10 (fix8-n A7-3/A7-4, fix9-q A8-4 to A8-6, fix10-s A9-2 to A9-5) grew `crates/acos-webview/src/view.rs` by about 1,700 lines to tie navigation results to CDP loader IDs and to track popup uncertainty windows. Each round's review found new regressions in that state machine, and round 10 found two blockers against v0.9.0 behaviour (a same-document event completing a cross-document waiter, and an SPA route rewound at load completion). The items it addressed were SHOULD-FIX only.

Decision: `view.rs` is restored to its state at `8ab3508ad`, which Opus review 7 passed and Astra review 7 rated SHOULD-FIX only for WebView. The independent round 8 and 9 fixes in `cdp.rs` (A7-5, pending replies unregister on timeout) and `broker.rs` (A7-6 bounded eviction pool, A8-7 production-pool failure test) stay. A7-3 (overlapping explicit navigations can take each other's result) and A7-4 (a late open after a cancelled blank target can grant another target a gesture) remain known limitations for a later release, to be solved with one design rather than incremental patches.

- `cargo test -p acos-webview --lib`: 75 passed, 0 failed.
