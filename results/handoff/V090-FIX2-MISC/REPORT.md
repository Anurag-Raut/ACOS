# V090 Fix 2B — Misc (branch `v090/fix2-misc`)

Base: `origin/release/0.9.0` @ `4ebaf8fc7`.

## Summary

| Item | Change | Tests |
|---|---|---|
| S1 | `bind_guest_seccomp` mounts the inet blob under the zygote when `spike_net::enabled()`, and uses `primary_internet` otherwise; docs corrected | `crates/acos-art/src/seccomp_bind_tests.rs` (4-cell matrix); `acos-art --lib` |
| S2 | `remove_task` finishes/destroys every live activity via `finish_activity`, queues `DestroyActivityItem`, then removes the task | `crates/acos-services/tests/app_tasks.rs` |
| S3 | `Module::on_off` hook; battery off publishes AOSP no-battery sticky `ACTION_BATTERY_CHANGED` (`present=false`) when host has AM; probe + negative scenario + docs updated | `crates/acos-services/tests/battery_module.rs`; `battery-off-unsupported` / `system-battery-off-wrong` |
| S4 | `run_app` destroys the kept CLI session in a `try/finally` on every return path | `tools/compat/test_run_app_set.py` (7 tests) |
| S5 | `SessionBackend::record_bound_resolution` hook; `point_for` bound-cache fallback records `resolve_kind: bound-cache` + `resolve_ms` | `cargo test -p acos-cli --lib` (421 passed) |
| S6 | `--accept-baseline` refuses `--phases` unless `--allow-partial-baseline`; report header writes `phases` | `tools/bench/test_run_metrics.py`; bench unittest discovery |
| S7 | USB off-node codes 39/44 answer boolean no-exception + int32(0); 43 answers void no-exception | `crates/acos-services/tests/w5_modules_when_off.rs` |
| S8 | Missing system APK for an auto-attached module becomes `Profile::Off` with reason `auto-attach skipped: system APK ... missing ...`; explicit request still refuses `SYSTEM_APK_MISSING`; `attach_session` preserves `spec.auto` | `auto_attach.rs` / `w5_modules_when_off.rs` tests; `missing-system-apk-webview.yaml`; `auto-attach-permissions`/`auto-attach-webview` + negatives |
| S9 | `WebViewChromiumCore.mDisplayZoomControls` default is `true`; explicit `setDisplayZoomControls(true)` still refuses | `webview-settings`, `webview-zoom`, `webview-zoom-controls-reject` |
| S10 | `AGENTS.md` states `core` + 32 attachable modules (verified from `ModuleRegistry::standard()`) | doc check |

## Item detail

### S1 zygote + network real

`crates/acos-art/src/launch.rs` `bind_guest_seccomp` now computes `allow_inet = zygote_app.is_some() ? spike_net::enabled() : primary_internet` and mounts `GUEST_BLOB_INET_HOST` only when true. Offline sessions and sessions without INTERNET keep the deny blob; the decision is per launch from the session's network state, never leaked from another app. Unit matrix in `crates/acos-art/src/seccomp_bind_tests.rs` covers zygote/non-zygote × network/offline. `docs/AGENT_GUIDE.md` and `docs/internals/decisions.md` no longer call the zygote EACCES pre-W8 behaviour.

Manual production-zygote attempt on `scenarios/net-network-real.yaml`:

```
env -u TMPDIR tools/art-runtime/run-exclusive.sh --task fix2-zygote-net-real \
  -- tools/guard/guarded.sh --mem 8G --time 400 -- \
  env ACOS_ART_ZYGOTE=on ACOS_ART_ZYGOTE_BUILD=$PWD/.cache/z3-build \
      ACOS_ART_BOOT_IMAGE=lz4 \
      ACOS_NET_PASTA=/home/Qui/Projects/acos/.cache/pasta-pinned/pasta \
      .cache/target/debug/acos verify --engine art scenarios/net-network-real.yaml
```

Observed: session boots under the zygote, but fails `ASSERTION_FAILED: expected text exactly "HTTP 200", got text "java.net.SocketException"`. Root cause is outside the bind selection: the production keeper started by `PersistentZygote::start` does not inherit `ACOS_ART_SERVICES` (nor a session network profile), so the keeper process's `spike_net::enabled()` is false and the guest still has no real network. Forcing `ACOS_SPIKE_NET=1` in the keeper fails earlier with `ZYGOTE_DEAD ... the relay arm needs a session id: set ACOS_ART_SESSION_ID`. The non-zygote control run of the same scenario with `ACOS_NET_PASTA=/home/Qui/Projects/acos/.cache/pasta-pinned/pasta` passes (`verify: pass`). A real production-zygote network:real run needs per-session network profile propagation into the keeper, which is a zygote architecture change not covered by S1's bind fix.

### S2 finishAndRemoveTask

`crates/acos-services/src/atms.rs` `remove_task` now iterates live activities of the task, calls `finish_activity(token, 0, None)` (the `finishActivity` path that delivers the guest destroy transaction and removes the window), queues `DestroyActivityItem { finished: true }`, and only then removes the task record. `tests/app_tasks.rs` verifies the destroy reaches the guest and the task disappears.

### S3 battery off

`Module` gained an `on_off` hook called when a module is turned off. `modules/battery.rs` uses it to publish the AOSP sticky `ACTION_BATTERY_CHANGED` intent for a missing battery (`EXTRA_PRESENT=false`, health-HAL default extras, no-battery status) when the host provides AM. `battery-off-probe` fixture reads `int/long/status/sticky/present`; `scenarios/battery-off-unsupported.yaml` asserts the sticky intent exists with `present=false`; `scenarios/negative/system-battery-off-wrong.yaml` asserts `present=true` and fails as expected. `docs/AGENT_GUIDE.md`, `docs/internals/decisions.md` (ADR-0029 line) and battery report prose updated.

### S4 compat session leak

`tools/compat/run-app-set.py` wraps the kept CLI session in `try/finally` so `s_cli` is destroyed on every return path, including the early `return bad` after `initial_outcome`. Unit test added to `tools/compat/test_run_app_set.py`.

### S5 bound-cache evidence

Added `record_bound_resolution(resolve_ms)` to `SessionBackend` (default no-op), implemented for `ArtSession`, `DeferredArtSession` and the engine mocks. In `EngineBackend::point_for`, the `NO_FRESH_TREE -> bound_tree()` fallback now records the bound-cache resolve (kind + elapsed ms) so step evidence carries `resolve_kind: bound-cache`/`resolve_ms` as documented. Engine mock tests cover strict/fast fallback recording and content mode not recording.

### S6 metrics partial baseline

`tools/bench/run-metrics.py` now rejects `--accept-baseline` together with `--phases` unless `--allow-partial-baseline` is passed, and writes the `--phases` value into the report header. `tools/bench/test_run_metrics.py` covers refusal, opt-in, and header field.

### S7 USB wire shape

`crates/acos-services/src/modules/tail_stubs.rs`: on the USB off node, codes 39 (`isModeChangeSupported`) and 44 (`registerForDisplayPortEvents`) now write no-exception + int32(0); code 43 (`setUsbDeviceConnectionHandler`) writes void no-exception. Wire shape checked against API 34 `IUsbManager.aidl`. `tests/w5_modules_when_off.rs` updated and passing.

### S8 auto-attach missing system APK

`modules/auto_attach.rs` now builds auto specs with `auto_attach_specs_with` + `skip_if_system_apk_missing`: an auto-attached module whose system APK is missing becomes `Profile::Off` and its `auto` report carries `"{reason}; auto-attach skipped: system APK {app} for {module} is missing at {path} ({staging})"`. `ModuleRegistry::attach_session` always preserves `spec.auto`, including off specs, so the reason reaches the launch reply. Explicit webview requests still refuse with `SYSTEM_APK_MISSING`. Unit tests in `auto_attach.rs` and `tests/w5_modules_when_off.rs`; new negative scenario `scenarios/negative/missing-system-apk-webview.yaml` (verify reports `unsupported` with `SYSTEM_APK_MISSING`, same shape as existing `scenarios/missing-system-apk.yaml`); positive `auto-attach-permissions` / `auto-attach-webview` and their negatives pass. Prose in `module.rs` regenerated into `docs/MODULES.md`; `AGENT_GUIDE.md`/`decisions.md` updated.

### S9 WebView zoom controls default

`fixtures/apps/webview-provider/src/com/android/webview/chromium/WebViewChromiumCore.java` sets `mDisplayZoomControls = true` (stock `WebSettings.java:374` default). Built-in zoom controls are on, so explicit `setDisplayZoomControls(true)` still throws as before. Provider and `webview-settings-probe` rebuilt.

### S10 module count

`AGENTS.md` corrected to `core` + 32 attachable modules.

## Test runs

| Command | Result |
|---|---|
| `cargo test -p acos-art --lib -- --test-threads=1` | 287 passed, 0 failed, 1 ignored |
| `cargo test -p acos-services --lib --tests` | all binaries pass (`--test w5_modules_when_off`: 8 passed) |
| `cargo test -p acos-cli --test cr1fix_finish_in_oncreate` | 1 passed |
| `cargo test -p acos-cli` | lib 421 passed, 6 + 13 passed; 3 pre-existing `sandbox_s8` failures (see note) |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | 1 + 4 + 14 passed |
| `cargo test -p acos-services --test modules_doc` | 2 passed |
| `python3 -m unittest discover tools/bench` | pass |
| `python3 -m unittest tools/compat/test_run_app_set.py` | 7 tests OK |
| `tools/verify/check-layout.sh` | ok |
| `cargo run -p acos-services --example gen-modules-docs > docs/MODULES.md` | regenerated |

Note on `cargo test -p acos-cli`: `tests/sandbox_s8.rs` has three failures unrelated to this branch: `hostile_live_run_is_gated_and_recorded_separately` is prerequisite-gated (`ACOS_S8_LIVE_HOSTILE=1` not set), and `delivered_input_with_no_pixel_change_is_not_stale` / `untrusted_tree_assertion_fails_closed_but_tap_navigation_is_allowed` fail because the fake session script returns a tree without `probe_seq`, rejected by existing `fresh_input_tree` (`input_resolution_unproven`) on the base commit; none of these code paths were changed here.

## Acceptance scenarios

All via `tools/art-runtime/run-exclusive.sh --task <id> -- tools/guard/guarded.sh --mem 8G --time 400 -- .cache/target/debug/acos verify --engine art <scenario.yaml>`.

| Scenario | Expected | Observed |
|---|---|---|
| `a11y-probe` | pass | pass |
| `counter` | pass | pass |
| `tap-duplicate-bounds` | pass | pass |
| `net-loopback-offline` | pass | pass |
| `net-no-internet-offline` | pass | pass |
| `hw-biometric-off` | pass | pass |
| `negative/hw-biometric-off-wrong` | fail `ASSERTION_FAILED` | fail `ASSERTION_FAILED` |
| `auto-attach-permissions` | pass | pass |
| `negative/auto-attach-permissions-wrong` | fail `ASSERTION_FAILED` | fail `ASSERTION_FAILED` |
| `auto-attach-webview` | pass | pass |
| `negative/auto-attach-webview-wrong` | fail `ASSERTION_FAILED` | fail `ASSERTION_FAILED` |
| `auto-attach-explicit-off` | pass | pass |
| `gaten-home` | pass | pass |
| `battery-off-unsupported` | pass | pass |
| `negative/battery-off-unsupported-wrong` | fail `ASSERTION_FAILED` | fail `ASSERTION_FAILED` |
| `negative/system-battery-off-wrong` | fail `ASSERTION_FAILED` | fail `ASSERTION_FAILED` |
| `webview-settings` | pass | pass |
| `webview-zoom` | pass | pass |
| `negative/webview-zoom-controls-reject` | fail `APP_CRASHED` | crash `APP_CRASHED` |
| `negative/missing-system-apk-webview` | fail `SYSTEM_APK_MISSING` | unsupported `SYSTEM_APK_MISSING` (same as `missing-system-apk`) |
| `net-network-real` (non-zygote control) | pass | pass with `ACOS_NET_PASTA` |
| `net-network-real` (production zygote) | pass | fail `java.net.SocketException` (keeper network limitation above) |

## Compat report

Command: `python3 tools/compat/run-app-set.py --acos .cache/target/debug/acos --apk-dir /home/Qui/Projects/acos/.cache/compat-apks`

| App | Framework | Result | First failure code | Cause |
|---|---|---|---|---|
| Gaten dev-f52df4f (control) | React Native | works | - | launched, tree 16 nodes, 2 tap(s) OK |
| Jerboa 0.0.88 | Jetpack Compose | works | - | launched, tree 18 nodes, 2 tap(s) OK |
| Joplin 3.7.14 | React Native | degraded | APP_CRASHED | `java.lang.UnsupportedOperationException: ACOS WebView provider: unsupported method ...` (guest exit 1) |
| Breezy Weather 6.2.2 | Jetpack Compose | launched | - | no tappable targets |
| Material Files 1.7.5 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Tusky 33.1 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Fossify Gallery 1.14.3 | Classic XML/Kotlin (Glide) | works | - | launched, tree 7 nodes, 2 tap(s) OK |
| NewPipe 0.29.3 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Aves 1.15.14 | Flutter | works | - | launched, tree 13 nodes, 2 tap(s) OK |
| FluffyChat 2.11.6 | Flutter | works | - | launched, tree 6 nodes, 2 tap(s) OK |

## Not done / limitations

- Production Host-Zygote + `network: real` still fails because the keeper has no session network profile/`ACOS_ART_SERVICES`; S1's bind selection and the 4-case unit matrix are complete, and the non-zygote `net-network-real` control passes.
- `cargo test -p acos-cli` retains the three pre-existing `sandbox_s8` failures noted above.
- Joplin in compat now reports `degraded/APP_CRASHED` on an unsupported WebView provider method (host-dependent provider fixture), rather than the prior `degraded/INTERNAL` timeout.
