# V090-W6 — HARDWARE bitmaps drawn by views while app canvases keep the stock throw

## Summary

| Item | Result | Evidence |
|---|---|---|
| Framework overlay | Pass — reproducible `framework.jar` DEX overlay applied during sysroot extraction (`build-framework-overlay.sh`, idempotent; fresh build + second-run skip verified) | `tools/build/build-framework-overlay.sh`, `tools/build/framework-overlay/*`, `tools/fetch/art-sysroot.sh` |
| HARDWARE bitmap pixel rendering | Pass — `Bitmap.copy(HARDWARE)`, `BitmapFactory(Options.inPreferredConfig=HARDWARE)` and `ImageDecoder` default allocation all render real red/blue pixels in an `ImageView`; a window-path `View.onDraw` with `BitmapShader(HARDWARE)` also draws real red/blue; `new Canvas(bitmap)` and `BitmapShader(HARDWARE)` on an app-owned canvas throw the stock `IllegalArgumentException` | `scenarios/hw-bitmap-draw.yaml`: **pass**, 26 steps |
| Negative twin | Pass (expected fail) — swapped expected colours fail closed with `ASSERTION_FAILED` hash mismatch, no false pass | `scenarios/negative/hw-bitmap-draw-wrong.yaml`: `ASSERTION_FAILED: hash 869ed904… != 32555f5b…` |
| Memory / leak check | Pass — 50 repeated window draws through a `BitmapShader(HARDWARE)` paint: `before_kb=328500 after_kb=328800 delta_kb=300 iterations=50` (limit ±2048 KiB) | logged by fixture tag `AcosHwBitmap`, asserted in positive scenario |
| Regression scenarios | Pass — pixel/screenshot set, counter, record-counter, theme-backstack, and Gaten scenarios (see table below) | scenario runs against patched local sysroot |
| Real app re-test | Fossify Gallery 1.14.3: **works** at launch + 2 taps (`tree 7 nodes, 2 taps OK`), reaches its gallery UI and the real permission dialog; no launch crash | `tools/compat/run-app-set.py --only fossify`, W5-merged binary + patched sysroot |
| Unit/doc checks | Pass — `acos-mcp` docs/guide/documentation_args (1+4+14 tests) and `acos-services` modules_doc (2 tests) | `cargo test --offline` results |
| Layout check | Pass — `tools/verify/check-layout.sh` | run before commit |
| Branch / merge | Merged `origin/release/0.9.0` (incl. W5); no PR opened; `.cache/target` removed at finish | see final message for SHA |

## Why a `framework.jar` overlay

HARDWARE bitmaps in AOSP are backed by `Bitmap.getNativeInstance()` (the native `Bitmap` object) and deliberately rejected on software canvases by `BaseCanvas.throwIfHwBitmapInSwMode()`. Patching native `libhwui` source would require rebuilding AOSP native graphics libraries and keeping a custom binary stack, while the failure is at Java/DEX seams already present in the stock `framework.jar`. The stock guard stays: only the window canvas returned by `ViewRootImpl.drawSoftware` gets `setHwFeaturesInSwModeEnabled(true)`, so `new Canvas(bitmap)`, SurfaceView/TextureView surfaces and `Picture`/`View.draw(new Canvas(bmp))` still throw on ACOS exactly as on a stock phone.

The chosen design is therefore a tiny, reproducible DEX overlay applied by the existing sysroot fetch path (`tools/fetch/art-sysroot.sh`):

1. A helper class `android.graphics.HardwareBitmapOverlay` is compiled with `javac` + `d8` from `tools/build/framework-overlay/src/...` and interned into `framework.jar`'s `classes.dex`.
2. `PatchFramework.java` (SDK-bundled `smali-dexlib2`) rewrites three stock methods without recompiling the framework:

| Seam | Patch | Effect |
|---|---|---|
| `Bitmap.getNativeInstance()` | Call `HardwareBitmapOverlay.softwareCopy(this)`, then read the returned bitmap's private `mNativePtr` | On software draw paths, `Bitmap.Config.HARDWARE` resolves to a cached `ARGB_8888` CPU copy (created via the already-working `bitmap.copy(ARGB_8888, false)` path); non-HARDWARE bitmaps pass through unchanged |
| `Bitmap.recycle()` | Prepend `HardwareBitmapOverlay.onRecycle(this)` | Removes the cached copy and recycles it when the source bitmap is recycled |
| `ViewRootImpl.drawSoftware(Surface, ...)` | Call `canvas.setHwFeaturesInSwModeEnabled(true)` right after `mSurface.lockCanvas(...)`/`setDensity` | Only the window canvas for activities, dialogs, popups and app-added windows accepts HARDWARE bitmaps; `BaseCanvas.throwIfHwBitmapInSwMode()` stays stock so app-owned canvases throw |

The cache is a synchronized `WeakHashMap<Bitmap, Bitmap>` keyed by the source bitmap. This means a bitmap drawn many times pays one copy allocation, recycled bitmaps release their CPU copies, and GC can still collect unreachable entries. Hidden-API restrictions are preserved by dexlib2. The overlay build is host-private and idempotent (`already applied` skip); `art-sysroot.sh` also rebuilds the boot image when `framework.jar` is newer than `boot.art`.

No Rust runtime crates, `libhwui`, JNI, or ABI contracts were changed.

## Acceptance evidence

- **Fixture:** `fixtures/apps/hw-bitmap-probe/` (`dev.acos.fixtures.hwbitmapprobe`) with buttons for copy, `BitmapFactory` decode, `ImageDecoder`, app-owned canvas IAE checks (`drawBitmap` and `BitmapShader`), a window-path `ShaderView` using `BitmapShader(HARDWARE)`, and a 50-frame invalidation leak check. Built via `tools/build/build-apps.sh` (added to fixture list; merged union also retains `anim-hw-probe`).
- **Positive scenario:** `scenarios/hw-bitmap-draw.yaml` — all three HARDWARE allocation paths log `config=HARDWARE 64x64`; region hashes at `(100,500,100,100)` and `(780,500,100,100)` match red `869ed904c16375f570ddac4b544936b94dca27dda7f31eaaab814c09606a2e34` and blue `32555f5b80e6905a85aa6dd9e5f8676b10efc619bd47939547ed78f7c1375b53`; app-owned canvas draws log `appcanvas iae Software rendering doesn't support hardware bitmaps` and `shader iae Software rendering doesn't support hardware bitmaps`; the window shader logs `window-shader ok` and renders the same red/blue regions; leak logs `leak ok ... delta_kb=300 iterations=50`.
- **Negative twin:** `scenarios/negative/hw-bitmap-draw-wrong.yaml` — `expectation: fail`, `expect_error: {code: ASSERTION_FAILED}`; observed `ASSERTION_FAILED` on the red hash vs expected blue hash, proving wrong pixels cannot pass.
- **Precision/limits:** window draws use an `ARGB_8888` (sRGB/8-bit) copy, which is the compatible CPU representation accepted for this workstream; HDR/wide-gamut HARDWARE bitmap precision is not preserved. The leak test verifies cache reuse and per-draw RSS stability for 50 repeated window shader draws of one bitmap; it does not measure repeated create/recycle allocation churn of base HARDWARE bitmaps (pre-existing behavior outside this overlay). `Bitmap` config remains `HARDWARE` in app logs/APIs.

## Regression runs

All runs used `.cache/target/debug/acos verify --engine art` under `run-exclusive.sh` + `guarded.sh` with `ACOS_ART_SYSROOT=<worktree>/.cache/art-w6/sysroot` (local patched copy; shared sysroot untouched).

| Scenario | Result |
|---|---|
| `scenarios/hw-bitmap-draw.yaml` | Pass (26 steps) |
| `scenarios/negative/hw-bitmap-draw-wrong.yaml` | Expected `ASSERTION_FAILED` |
| `scenarios/a11y-overlay-screenshot.yaml` | Pass |
| `scenarios/a11y-screenshot-wrap.yaml` | Pass |
| `scenarios/rel3a-content-pixel.yaml` | Expected non-pass (`ASSERTION_FAILED: content_settle_pixel`; negative twin) |
| `scenarios/w54-dialog-pixels.yaml` | Pass |
| `scenarios/counter.yaml` | Pass |
| `scenarios/record-counter.yaml` | Pass |
| `scenarios/theme-backstack.yaml` | Pass |
| Gaten scenarios (`scenarios/gaten-*.yaml`) | 13/14 completed and passed at report time (`backstack`, `bubble`, `bubble-overlay`, `content-welcome`, `covered-screens`, `home`, `kanji`, `lesson`, `recognition`, `search`, `settings`, `support`, `tabs`); `gaten-word-lookup` was still queued behind the host ART lock |

`rel3a-content-pixel` is deliberately a non-pass scenario (it asserts that a pixel claim on a content-settled animating screen fails closed), so its `ASSERTION_FAILED` with reason `content_settle_pixel` is the expected outcome, not a regression.

## Fossify Gallery re-test

The release branch had moved ahead (W5 auto-attach/no-hardware modules) and was merged into this branch before the re-test. Using the merged debug CLI and the patched local sysroot:

```text
python3 tools/compat/run-app-set.py --acos .cache/target/debug/acos \
  --apk-dir /home/Qui/Projects/acos/.cache/compat-apks --only fossify --timeout 120
| Fossify Gallery 1.14.3 | Classic XML/Kotlin (Glide) | works | - | launched, tree 7 nodes, 2 tap(s) OK |
```

Observed launch reaches `org.fossify.gallery.activities.MainActivity` with the gallery UI (`Search folders`, empty-media message); the permission dialog (`Allow org.fossify.gallery to access?`) is produced by the real permission-controller path and taps succeed. No media files were seeded into the test library, so Glide's thumbnail decode of real photos was not directly exercised here; the same `BitmapFactory`/`ImageDecoder` HARDWARE path is covered by the fixture scenario above. No new launch/UI failure was found in this bounded re-test.

## Files changed

- `tools/build/build-framework-overlay.sh`
- `tools/build/framework-overlay/PatchFramework.java`
- `tools/build/framework-overlay/src/android/graphics/HardwareBitmapOverlay.java`
- `tools/fetch/art-sysroot.sh`
- `tools/build/build-apps.sh`
- `fixtures/apps/hw-bitmap-probe/` (manifest, layout, strings, `MainActivity.java`)
- `scenarios/hw-bitmap-draw.yaml`
- `scenarios/negative/hw-bitmap-draw-wrong.yaml`
- `docs/internals/overview.md`, `docs/internals/decisions.md`, `docs/explorer/explorer.html`
- `results/handoff/V090-W6/REPORT.md`

No binaries, APKs, frames, logs, or run output are committed; `.cache/target` and local run artifacts were cleaned before commit.
