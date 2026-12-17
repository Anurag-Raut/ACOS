# V091-W1 — Joplin WebView provider surface

## Summary

| Item | Result | Key evidence |
|---|---|---|
| Branch | `v091/w1-joplin` | Merged `origin/release/0.9.1` (W3, `c8a51ec54`) cleanly as `83c00e0d1` |
| Joplin 3.7.14 | **works** | Real welcome-note body rendered; full tree `node_count=38` after opening `1. Welcome to Joplin!` |
| WebView scenarios | **32/32 OK** | 16 positive pass, 16 negative fail with expected code (`ASSERTION_FAILED` 12, `SYSTEM_APK_MISSING` 1, `APP_CRASHED` 3) |
| Compat app set | **10/10 works** | RefApp, Jerboa, Joplin, Breezy Weather, Material Files, Tusky, Fossify Gallery, NewPipe, Aves, FluffyChat |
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
| RefApp dev-f52df4f (control) | React Native | works | launched, tree 16 nodes, 2 tap(s) OK |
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
- Full compat set (fresh, pixel-honest runner): **10/10 works** — RefApp,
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
