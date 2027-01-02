# V012 live web: React Native testID, address hash, WebView live reload

## Summary

| Item | Result | Evidence |
|---|---|---|
| React Native `testID` | Done | Guest reads the `react_test_id` view tag (resolved by name from the app's resources), or a view id resource name that is not an Android `pkg:id/name` id. Live view DOM uses `data-testid`; Annotate reports it and inherits the nearest ancestor's `testID`. Normal observe has no `test_id`. |
| Cost rule | Done | `test_id` is read only when the live view tree request sets `text_boxes: true`; normal `acos observe` and MCP tree reads omit it. |
| Compose paragraph/link boxes | Not done | Not simple: ACOS has no Compose-specific reading code (only generic `AccessibilityNodeProvider` traversal), `GetTextLayoutResult` is not wired, and the repository has no Compose source or fixture. Stopped within the 30 minute limit. |
| View page follows `#s=<session>` | Done | `hashchange` opens or switches to the named session (polls up to 5 s when not listed yet); an empty or removed hash closes the open session. |
| WebView live reload (CSS/JS over WebSocket) | Done | CSS and JS updates reach the page without a reload (`boot=1`); the live stream picture updates. |
| Save to picture, 10 runs | Done | CSS 5 runs: min 287.9 / median 296.0 / max 301.5 ms. JS 5 runs: min 298.7 / median 303.2 / max 314.7 ms. All 10: min 287.9 / median 299.75 / max 314.7 ms. |
| Stale live picture root cause | Fixed | Idle DOM/CSS/JS changes never invalidated WebView rendering. An injected MutationObserver reports a `damage` WebAPI event; the broker sends `render.invalidated`. |
| Host-port isolation | Fixed | With `network: real` and the host port closed, loopback HTTP fails with `net::ERR_CONNECTION_REFUSED` instead of falling back to the Host engine network. With the `network` module off, the old engine fallback stays. |
| WebSocket host network | Limit | The WebSocket handshake still uses the engine Host network; CDP `Network.setBlockedURLs` and `Fetch` do not intercept it. HTTP page/CSS/JS loopback goes through the guest host-port path. |
| Automatic test | Pass | New ignored heavy test with an in-process HTTP+WebSocket server, positive and negative runs: 1 passed in 6.73 s. |
| Real headless Chromium check | Pass | testID DOM, Annotate testID, hashchange open/switch/close. |

## 1. React Native testID

- Guest: `LaunchMain.java` resolves `react_test_id` by name from the app's resources, reads `View.getTag(reactId)`, and falls back to `AccessibilityNodeInfo.getViewIdResourceName()` only when the name does not contain `:id/`. It emits `test_id` only when a value exists.
- Protocol: `UiNode.test_id` (`crates/acos-protocol/src/ui.rs`) is skipped when empty; `acos-cli` parses it and emits it only when non-empty.
- Page: `data-testid` is `test_id || resource_id`; `aria-label` and Annotate summaries show `testid=...`. `flattenTreeNodes` tracks `annot_test_id` from the nearest ancestor with `test_id`; `snapshotNode` and Annotate use it. The mirror DOM uses the node's own `test_id` or `resource_id`.
- Cost: the guest reads `test_id` only when `textLayouts` is set, which the live view hub requests with `text_boxes: true`. Normal `acos observe --session s_rn --tree --full --json` had no `test_id` (checked on the final build).

Real headless Chromium check on `rn-hello.apk`:

- `/api/tree/s_rn` returned `hello-root`, `hello-text`, `hello-button`, `count-text`.
- DOM `data-testid` had all four; non-RN views kept their Android resource ids.
- Annotate picked the child `ReactTextView` and reported `test_id: "hello-button"` inherited from its `ReactViewGroup` parent; the target summary was `ReactTextView · testid=hello-button · "TAP ME" · [474,1252,607,1303]`.

## 2. Compose paragraphs and links

Not implemented. The present Compose reading path is only the generic `AccessibilityNodeProvider` traversal in `enumerateProviderTree`; there is no Compose-specific semantics reader and no `GetTextLayoutResult` action call. Adding it needs new semantics-action plumbing, a Compose fixture outside the repository's build, and new tests. That is not a small change, so the task stopped at the 30 minute limit. Compose texts keep no paragraph or link boxes.

## 3. View page follows the address hash

`followAddressHash()` runs on load and on `hashchange`. It opens or switches to the session named by `#s=<session>`, polls every 250 ms for up to 5 s when the session is not listed yet, and closes the open session when the hash is empty or removed.

Real headless Chromium check:

- `#s=s_rn` opened `s_rn`.
- `#s=s_alt` switched to `s_alt` (`dev.acos.fixtures.counter`).
- `#s=s_rn` switched back.
- Empty hash closed the session (`current: false`, `hidden: true`).

## 4. WebView live reload

### Root causes and fixes

1. **Stale live picture.** A WebView page that changed DOM, CSS or JS from a WebSocket did not post a new guest frame, so the compositor and live stream kept the old picture. An earlier `Page.screencastFrame -> RenderInvalidated` attempt did not work and was reverted. Fix: `DAMAGE_SHIM_SOURCE` in `crates/acos-webview/src/view/page.rs` installs a MutationObserver on `document` (subtree, childList, attributes, characterData) plus `load` and `resize`, throttled to 16 ms, and calls `window.__acos_webapi` with `{kind: "damage"}`. `server.rs` handles `"damage"` with `nudge_render`, which sends `render.invalidated`; the provider invalidates and pulls a new frame.
2. **Loopback isolation leak.** With `network: real` and the host port closed, the provider's `fetchLoopback` connect failure returned `action: continue`, so the engine fetched the loopback URL from the Host network. Fix: `guestHasNetwork()` reads `/proc/net/dev` for any non-`lo` interface (`NetworkInterface.getNetworkInterfaces()` failed in the guest because AF_NETLINK is blocked). If the guest has a network, the provider returns `net::ERR_CONNECTION_REFUSED`; if the `network` module is off (only `lo`), it keeps the old `action: continue` fallback so offline WebView scenarios still work.

### Real dev server check

A Node HTTP+WebSocket dev server listened on `127.0.0.1:39127`; the port was opened with `acos-netd hostport add 39127`. The `webview-probe` app ran with `network: real`, `webview: real`, `arm=live-reload`, and `url=http://127.0.0.1:39127/`.

- Positive: page, CSS and JS loaded through the guest host-port path (`status=200`). CSS and JS updates arrived over the WebSocket without a reload (`boot=1`). The live stream picture changed for both CSS and JS. After the final run, `acos observe --tree` showed `JS version 7`, and the server reported `css_version=5`, `js_version=5`.
- Negative: with the host port closed, the page failed with `net::ERR_CONNECTION_REFUSED`, the tree had no page text, and the server saw no new page or WebSocket request.

### Save to picture, 10 runs

Measured on the final binaries and provider, live stream at `max_fps: 30`, `scale: 0.5`, alternating CSS and JS saves:

| Run | Mode | Save to picture (ms) |
|---|---|---|
| 1 | CSS | 287.9 |
| 2 | JS | 300.8 |
| 3 | CSS | 292.7 |
| 4 | JS | 298.7 |
| 5 | CSS | 296.0 |
| 6 | JS | 314.7 |
| 7 | CSS | 301.5 |
| 8 | JS | 303.8 |
| 9 | CSS | 298.7 |
| 10 | JS | 303.2 |

CSS: min 287.9, median 296.0, max 301.5 ms. JS: min 298.7, median 303.2, max 314.7 ms. All 10: min 287.9, median 299.75, max 314.7 ms.

### Automatic test

`crates/acos-cli/tests/webview_live_reload.rs` is an ignored heavy test. It starts a small in-process HTTP+WebSocket server on `127.0.0.1` (standard library only, using `acos_dex::hash::sha1` and `acos_webview::view::base64_encode`), an isolated `acos-netd` supervisor, and a private `acos-webview` broker. It runs a positive scenario (page loads once, one WebSocket, CSS and JS updates applied) and a negative scenario (host port closed, page fails with `net::ERR_CONNECTION_REFUSED`, no page or WebSocket request). It passed in 6.73 s.

## Tests

| Check | Result |
|---|---|
| `cargo test -j 8 -p acos-cli --no-fail-fast` | 43 suites: 641 passed, 4 failed, 33 ignored. Failures are external prerequisites: 3 instrumentation tests need testlab APKs (`tools/build/build-instrumented-tests.sh`); 1 `sandbox_s8` hostile live run needs `ACOS_S8_LIVE_HOSTILE=1`. |
| `cargo test -j 8 -p acos-mcp --no-fail-fast` | 22 suites: 203 passed, 1 failed, 2 ignored. The failure needs `fixtures/build/apps/flutter-hello.apk`. |
| `cargo test -j 8 -p acos-webview --no-fail-fast` with `ACOS_WEBVIEW_TEST=1` | 21 suites: 250 passed, 0 failed, 0 ignored, 6 filtered. |
| `cargo test -j 8 -p acos-art --no-fail-fast -- --test-threads=1` | 22 suites: 464 passed, 3 failed, 1 ignored. The 3 failures needed the hot-reload fixture APKs. After `ACOS_APP_ONLY=hot-reload tools/build/build-apps.sh`, `--lib` rerun: 389 passed, 0 failed, 1 ignored (total 467 passed, 0 failed, 1 ignored). |
| `cargo test -j 8 -p acos-cli --test webview_live_reload -- --ignored --nocapture --test-threads=1` | 1 passed, 0 failed, finished in 6.73 s. |
| Doc checks: `acos-mcp` `docs` 1, `documentation_args` 4, `guide` 14; `acos-services` `modules_doc` 2 | All passed. |
| `tools/verify/check-layout.sh` | Pass. |
| `python3 tools/verify/check-private.py` | Pass. |

New tests:

- `view::page::tests::hashchange_opens_the_named_session_and_closes_on_empty_hash`
- `view::page::tests::mirror_dom_exposes_react_test_id_and_annotate_reports_it`
- `view::page::tests::annotate_pick_inherits_nearest_test_id_from_an_ancestor`
- `engine::tests::ui_tree_parses_react_test_id_only_when_present`
- `crates/acos-cli/tests/webview_live_reload.rs::webview_live_reload_and_hostport_isolation` (ignored heavy)

## Limits

- Compose paragraph and link boxes are not implemented (see section 2).
- The WebSocket handshake from a WebView still uses the engine Host network. Only HTTP page/CSS/JS loopback requests go through the guest host-port path when `network: real`.
- With the `network` module off, a failed guest loopback connect still falls back to the engine network, as before.
- The live view `testID` fallback accepts a view id resource name only when it does not contain `:id/`; normal Android resource ids stay `resource_id`.

## Commits

Branch `v0120/live-web`, base `4b98b14c2`.

- `df0139452` feat(view): show React Native testID and follow address hash
- `8f2d4eae9` fix(webview): nudge render on page DOM changes
- `61379f6a2` fix(webview): refuse loopback loads when guest network is real
- `762f4c842` test(webview): cover live reload and hostport isolation
- `a467cb849` docs: document testID, hashchange and WebView live reload
- Final report commit: this file.
