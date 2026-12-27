# V012-WEB-NETWORK report

## Summary

| Area | Result | Key evidence |
|---|---|---|
| WebView page network rules | Done | Per-Session SOCKS5 proxy, gate policy attach, netd egress helper, WebRTC UDP disabled; `webview_network` tests pass; 92/92 WebView scenarios match expected outcomes |
| Loopback and DNS fidelity follow-up | Done | Direct loopback bypass by default; `proxyBypassList: "<-loopback>"` only for loopback deny rules; proxy DNS failures report `net::ERR_NAME_NOT_RESOLVED` |
| Multi-tag app locale list | Done | Guest uses Android 14 resolution through real framework APIs; host WMS mirrors locale tags from APK/split `resources.arsc`; `app-language`, `app-language-config-changes`, and `appcompat-locale` pass; wrong-permission negative fails `ASSERTION_FAILED` |
| Hidden page `visibilityState` and timers | Reported cause only | No supported CDP command on pinned engine 157.0.8103.78 can hide visibility or stop `setInterval`; documented in `docs/AGENT_GUIDE.md` |
| Required tests | Pass | 3508 passed, 0 failed, 39 ignored across 275 test binaries |
| Doc and layout checks | Pass | `docs`, `guide`, `documentation_args`, `modules_doc`; `check-layout.sh` and `check-private.py` pass |

## 1. WebView page WebSockets, DNS, HTTP(S), and WebRTC

### Cause

Before the change, WebView HTTP(S) requests used the Session network path, but page WebSocket handshakes and browser DNS used the Host network. A page in a Session with `network: off` could still connect to a Host WebSocket server. Chromium context creation also left WebRTC UDP outside the Session rules.

### Change

- Added a per-Session SOCKS5 proxy in the existing WebView broker (`crates/acos-webview/src/proxy.rs`, `netpolicy.rs`, `broker.rs`, `server.rs`, `gate.rs`). It applies the Session mode, deny list, loopback rule, and fail-closed egress rule.
- Passed the Session `NetworkPolicy` from the gate attach handshake to broker session creation. Legacy attach connections without a `network` field stay unrestricted.
- Added per-Session egress helper support in `acos-netd` and `acos-art`, so `network: real` proxy connections dial through the Session network namespace. A missing helper fails closed with `egress_unavailable`.
- Disabled non-proxied WebRTC UDP in the engine and recorded refused UDP association attempts as `webrtc_udp`.
- Preserved direct Host loopback behavior by omitting `proxyBypassList` unless a deny-list rule targets loopback. When loopback is denied, the context sets `proxyBypassList: "<-loopback>"` so the deny rule applies.
- Tracked proxy DNS failures per context and translated `net::ERR_SOCKS_CONNECTION_FAILED` to `net::ERR_NAME_NOT_RESOLVED` only when the proxy recorded a DNS failure for that host. Block, off, and connect failures keep their honest error labels.
- Added unit tests for loopback block-rule detection and proxy DNS failure tracking. Existing integration tests live in `crates/acos-webview/tests/webview_network.rs`.
- Updated `docs/AGENT_GUIDE.md` with the loopback bypass rule, DNS error behavior, and WebView network limits.

### Evidence

- Earlier targeted checks: `webview_network` passed both integration tests, including two Sessions with different rules on one engine and a deny rule for localhost; live reload/Metro forwarding passed; leak-proof check passed.
- Targeted positives after the follow-up fix: `webview-api`, `webview-http-auth`, and `webview-ssl-error` pass.
- Full WebView scenario matrix: 92/92 expected outcomes in 585.0 seconds.
  - 49 positive scenarios: all `pass`.
  - 43 negative scenarios: all non-pass. 42 return `fail` with `ASSERTION_FAILED`; 1 returns `crash` with `APP_CRASHED`, matching `webview-settings-reject`.
- `webview-http-auth` initially failed because the worktree fixture APK was stale: the source stores `ada:ada`, while the old build artifact still used a different password. Rebuilt `fixtures/build/apps/webview-api-probe.apk` with `ACOS_BUILD_ONLY=webview-api-probe tools/build/build-apps.sh`. The rebuilt fixture artifact is build output and is not committed.

### Measured page-load cost

Measured at the Part 1 commit with release programs, baseline (before the proxy) against the Session with network off:

| Metric | Baseline (ms) | Network off proxy (ms) |
|---|---:|---:|
| min | 10.42 | 4.47 |
| median | 15.04 | 15.21 |
| mean | 15.16 | 14.33 |
| max | 18.38 | 15.69 |

Median added cost is about 0.17 ms, about 1%.

### Open gaps

- The proxy resolves names with the Host resolver before the Session egress helper dials the resolved address.
- Non-proxied WebRTC UDP is disabled rather than routed through the Session egress helper.
- Loopback URLs use Chromium's default direct bypass unless a deny-list rule targets loopback.

## 2. Multi-tag app locale list

### Cause

The guest locale resolution did not mirror Android 14 multi-tag matching, especially with AppCompat `setApplicationLocales` and layout direction. The host window manager also did not mirror the resource locale tags selected from APK and split `resources.arsc` data. One packed three-letter locale decode path used the wrong byte order.

### Change

- Guest resolution now uses the app's real `AssetManager.getNonSystemLocales()` and `getLocales()` and the stock hidden `LocaleList.getFirstMatchWithEnglishSupported` through reflection.
- Host WMS mirrors resolution using resource locale tags extracted from APK and split `resources.arsc`.
- Guest locale acknowledgement includes `layout_direction`.
- Fixed packed three-letter locale decoding to AOSP order.
- Added the AppCompat fixture source, pinned 1.7.0 dependencies and closure under `DEPS.md`, fetch script, and no-Gradle build script.
- Added scenarios `app-language-config-changes` and `appcompat-locale`, and extended `app-language`.

### Evidence

- Fresh release scenario runs:
  - `app-language.yaml`: `pass`.
  - `app-language-config-changes.yaml`: `pass`.
  - `appcompat-locale.yaml`: `pass`.
  - Negative `app-language-permission-wrong.yaml`: `fail` with `ASSERTION_FAILED`.
- WMS locale matching unit tests pass in the required test run.

### Open gaps

- A single matched resource tag keeps stock Android 14 behavior.
- The AppCompat fixture omits `AppLocalesMetadataHolderService` metadata because the provider's `autoStoreLocales=true` path wiped persisted framework locales on restart. Persisted locale storage uses framework locales.

## 3. Hidden page `visibilityState` and timers

### Cause

The pinned `chrome-headless-shell` 157.0.8103.78 has no safe CDP command that sets `document.visibilityState` to `hidden` for a live page. Direct probes showed:

- `Page.setWebLifecycleState` accepts only `frozen` and `active`. `frozen` leaves `visibilityState` as `visible`, fires no `visibilitychange`, and does not stop `setInterval`.
- Focus and target commands leave `document.visibilityState` as `visible`.
- The engine is started with `--disable-background-timer-throttling`, so background timer throttling is also disabled.

### Change

- Kept the unsupported limit honest. Updated `docs/AGENT_GUIDE.md` in commit `ed3394e5b` to record the exact cause and the absence of a supported command.

### Evidence

- Standalone CDP probes against the pinned engine tested lifecycle, focus, and target commands and measured visibility state, events, and `setInterval` behavior.
- The limitation is visible in the existing WebView API documentation.

### Open gaps

- Hidden document visibility and timer throttling remain unsupported on this pinned engine. Implementing them would require a different engine build or a supported engine primitive.

## Verification

### Required test command

Run without `ACOS_ART_SYSROOT` with `ACOS_ALLOW_ART_SKIP=1` and a view test directory:

```bash
cargo test -p acos-webview -p acos-services -p acos-art -p acos-cli -p acos-mcp -p acos-netd
```

Result: 3508 passed, 0 failed, 39 ignored across 275 test binaries.

| Crate | Passed | Ignored |
|---|---:|---:|
| `acos-art` | 477 | 1 |
| `acos-cli` | 648 | 33 |
| `acos-mcp` | 204 | 2 |
| `acos-netd` | 28 | 0 |
| `acos-services` | 1890 | 3 |
| `acos-webview` | 261 | 0 |
| Total | 3508 | 39 |

### Doc and contract checks

```bash
cargo test -p acos-mcp --test docs --test guide --test documentation_args
cargo test -p acos-services --test modules_doc
```

Result: `docs` 1, `guide` 14, `documentation_args` 4, `modules_doc` 2 passed.

### Layout

`tools/verify/check-layout.sh` passed, including `check-private: ok` and `check-layout: ok`.

## Commits

- `a7ffc62a1` `feat(webview): apply Session network rules to page connections`
- `91c16d7f4` `feat(locale): resolve multi-tag app locales like Android 14`
- `ed3394e5b` `docs(webview): record why hidden page visibility stays unsupported`
- `889b5dd2c` `fix(webview): keep loopback direct unless denied and report DNS failures`
