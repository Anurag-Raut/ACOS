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
