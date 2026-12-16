# V090-W9 — Flutter renders on ART, AIDL display replies, gralloc0 shim

## Summary

| Item | Result | Evidence |
|---|---|---|
| AIDL display parcel replies | Pass — `getDisplayStats` and `getDisplayState` now write the AOSP parcelable presence marker (`1`) and body size (`20` / `28`), including the nested `Size` parcelable (`1` + `12`) | `crates/acos-services/src/compositor_client.rs`; 2 new unit tests + updated `crates/acos-services/tests/display_events.rs` (`11 passed`) |
| Legacy gralloc0 module | Pass — `hw_get_module("gralloc")` returns a `gralloc_module_t` (HAL 1.0) over the existing memfd handle backing store: register/unregister, lock/unlock, lock_ycbcr, async lock/unlock variants, getTransportSize, validateBufferSize; unknown module ids return `-ENOENT` | `crates/acos-art/shim/gralloc_shim.c`; native C + Rust tests (`gralloc_shim_native`: `6 passed`) |
| Flutter semantics discovery | Pass — `A11yState` models active UiAutomation introspection (`with_settings`), so `AccessibilityManager.isEnabled()` is true for standard sessions and Flutter's `AccessibilityBridge` publishes semantics; touch-exploration bits and `Settings.Secure.ACCESSIBILITY_ENABLED` default are unchanged | `crates/acos-services/src/misc.rs` + unit test; real-app trees show Flutter text |
| Real Flutter apps | Pass — Aves and FluffyChat (Matrix) both `works`: launch, fresh non-uniform 1080x2400 frames, tree text, and 2 taps each | `tools/compat/run-app-set.py --only Aves,Fluffy` (scratch evidence `.cache/compat-run/2101603`) |
| Harness tap flow | Fixed — `run-app-set.py` re-observes the tree after the first tap and picks the first fresh clickable target instead of tapping two targets from a stale tree (required once Flutter semantics are clickable) | `tools/compat/run-app-set.py` |
| Regression scenarios | Pass — counter, gaten-home, hw-bitmap-draw (positive + negative twin), pixel/screenshot set, record-counter, webview-probe, `flutter_session` test (see table) | `acos verify --engine art` |
| Docs | `docs/AGENT_GUIDE.md` Flutter route row now documents ART rendering + introspection-gated semantics | doc tests (`acos-mcp` docs/guide/documentation_args, `acos-services` modules_doc) |
| Layout / merge | `check-layout.sh`; merged `origin/release/0.9.0`; branch pushed; no PR; `.cache/target` removed | see final message for SHA |

## Item 1 — AIDL display parcel replies

`SurfaceComposerService` `getDisplayStats()` and `getDisplayState()` returned the
compositor values into the reply Parcel but omitted the libbinder/NDK parcelable
framing that AIDL-generated clients read. A Flutter engine (like stock AOSP
clients) reads a nullable parcelable presence int and body size before the
fields, and `DisplayState`'s `Size` member is itself parcelable, so Flutter
rejected the reply and never got the display geometry it uses for its viewport.

| Reply | Wire layout (after the `no_exception` int) |
|---|---|
| `DisplayStatInfo` | presence `1`, body size `20`, `vsyncTime` int64, `vsyncPeriod` int64 |
| `DisplayState` | presence `1`, body size `28`, `layerStack` int32, `orientation` int32, nested `Size`: presence `1`, body size `12`, `width` int32, `height` int32 |

No other parcelable-return reply was found needing the same framing in
`compositor_client.rs`.

## Item 2 — legacy gralloc0 `hw_get_module("gralloc")` shim

Flutter's Android embedder loads `hw_get_module("gralloc")` from HAL 1.0
`gralloc` consumers. The ART shim now exports a static `gralloc_module_t`
(`tag = 0x544d5748`, `module_api_version = 0x0001`, `hal_api_version = 0`,
id `"gralloc"`) backed by the existing memfd gralloc handle (`do_lock` /
`do_unlock`):

- `registerBuffer` / `unregisterBuffer` validate a handle (fd + ints); invalid
  handles return `-EINVAL`.
- `lock` bounds-checks the rectangle against handle width/height and returns
  the CPU pointer offset for the requested left/top (YUV420 and linear formats).
- `unlock`, `lock_ycbcr`, `lockAsync`, `unlockAsync`, `lockAsync_ycbcr` wrap the
  existing lock/unlock path (async fence fds are closed and reported `-1`).
- `getTransportSize` reports `1` fd + handle ints; `validateBufferSize` checks
  dimensions/format/usage/stride.
- `hw_get_module` returns `-ENOENT (-2)` for any id other than `"gralloc"`.

No Rust runtime crate or ABI changed; all logic stays in `gralloc_shim.c`.

## Item 3 — Flutter semantics exposure

Flutter's `AccessibilityBridge` only creates its semantics provider when
`AccessibilityManager.isEnabled()` is true. On ART that reads
`A11yState::flags()` through the accessibility manager; previously bit 0 came
only from `Settings.Secure.ACCESSIBILITY_ENABLED` (default `"0"`), so even a
stock client with UiAutomation registered (which makes `isEnabled()` true on
Android) saw accessibility disabled and Flutter published no semantics.

`A11yState` now carries `introspection: bool` (false in `new()`, true in
`with_settings()` used by standard sessions), and `flags()` sets bit 0 when
`enabled || introspection`. Touch-exploration flags and the
`Settings.Secure.ACCESSIBILITY_ENABLED` default remain unchanged. The existing
`LaunchMain` probe already enumerates providers, so no launch harness change
was needed.

## Real-app evidence

Command (under `run-exclusive.sh --task V090-W9` and
`guarded.sh --mem 12G --time 1000`):

```bash
python3 tools/compat/run-app-set.py --acos .cache/target/debug/acos \
  --only Aves,Fluffy \
  --apk-dir /home/Qui/Projects/acos/.cache/compat-apks \
  --timeout 180 --keep-scratch
```

| App | Result | Tree / taps | Screenshot frame |
|---|---|---|---|
| Aves | `works` | 13 nodes; `Welcome to Aves`, `Terms of Service`, `Disclaimer`, `Privacy Policy`, ...; 2 taps OK | 1080x2400 PNG ~521-519 KB, ~550-579 colors (non-uniform) |
| FluffyChat | `works` | 6 nodes; `FluffyChat`, `Show menu`, `Secure [matrix] Communication`, `Create new account`, `Sign in`; after tap: `Back`, `Create new account`, Matrix server field, `Continue`; 2 taps OK | 1080x2400 PNG ~169 KB, ~333 colors (non-uniform) |

Scratch directory `.cache/compat-run/2101603` holds the per-session tree JSON
and layer PNGs (`s_cli-*/tree/*.json`, `acos-c1-layer*.png`). It is ignored
build/run output and was not committed.

## Regression runs

All scenario runs used `.cache/target/debug/acos verify --engine art` under
`run-exclusive.sh` + `guarded.sh` with the locally built binary and
`ACOS_ART_SYSROOT=$PWD/.cache/art-w9/sysroot` where noted.

| Check | Result |
|---|---|
| `scenarios/counter.yaml` | Pass |
| `scenarios/record-counter.yaml` | Pass |
| `scenarios/gaten-home.yaml` | Pass |
| `scenarios/webview-probe.yaml` | Pass (with local `.cache/webview` symlink) |
| `scenarios/hw-bitmap-draw.yaml` | Pass (private W6-patched sysroot) |
| `scenarios/negative/hw-bitmap-draw-wrong.yaml` | Expected fail `ASSERTION_FAILED` (no false pass) |
| `scenarios/a11y-overlay-screenshot.yaml` | Pass |
| `scenarios/a11y-screenshot-wrap.yaml` | Pass |
| `scenarios/w54-dialog-pixels.yaml` | Pass |
| `scenarios/capture-settle-content.yaml` | Pass |
| `scenarios/rel3a-content-pixel.yaml` | Expected non-pass (`ASSERTION_FAILED: content_settle_pixel`) |
| `cargo test -p acos-services --test display_events` | 11 passed |
| `cargo test -p acos-art --test gralloc_shim_native` | 6 passed |
| `cargo test -p acos-mcp --test flutter_session` | 1 passed |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | 1 + 4 + 14 passed |
| `cargo test -p acos-services --test modules_doc` | 2 passed |
| `tools/verify/check-layout.sh` | Pass |

## Caveats / what is not claimed

- No tracked Flutter scenario exists under `scenarios/` and none was invented
  for this task; Flutter coverage is unit tests (`display_events`,
  `gralloc_shim_native`, `flutter_session`) plus the real-app Aves/FluffyChat
  run above. A negative twin is not applicable to those app runs.
- Semantic text in the tree depends on the app's Flutter widgets exposing
  semantics (and on the new introspection enablement); widgets the app does
  not mark semantic remain absent from the tree.
- `Settings.Secure.ACCESSIBILITY_ENABLED` still defaults to `"0"`; the
  manager reports enabled for standard sessions through the UiAutomation
  introspection model, matching stock Android's registered-service path.
- HARDWARE-bitmap `hw-bitmap-draw` acceptance uses the W6 private patched
  sysroot (not the shared sysroot), as in W6.
