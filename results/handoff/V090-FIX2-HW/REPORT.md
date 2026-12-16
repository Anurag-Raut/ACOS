# V090-FIX2-HW — HARDWARE bitmap window canvas only

## Summary

| Item | Result | Evidence |
|---|---|---|
| Overlay guard | Pass — `BaseCanvas.throwIfHwBitmapInSwMode` stays stock; only `ViewRootImpl.drawSoftware` enables `setHwFeaturesInSwModeEnabled(true)` on the window canvas after `mSurface.lockCanvas`/`setDensity` | `tools/build/framework-overlay/PatchFramework.java`, `tools/build/build-framework-overlay.sh` (multi-dex: patches `classes.dex` + `classes4.dex`) |
| Window HARDWARE draw | Pass — `ImageView` copy/decode/decoder paths and window-path `BitmapShader(HARDWARE)` render real red/blue pixels | `scenarios/hw-bitmap-draw.yaml`: **pass** (26 steps) on private patched sysroot |
| App-owned canvas stock throw | Pass — `new Canvas(bitmap).drawBitmap(hw)` and `BitmapShader(hw)` on app canvas both throw `IllegalArgumentException: Software rendering doesn't support hardware bitmaps` | fixture logs `appcanvas iae ...`, `shader iae ...`; asserted in positive scenario |
| Leak check on window path | Pass — `ShaderView.onDraw` with `BitmapShader(HARDWARE)` invalidated 50 times: `before_kb=328500 after_kb=328800 delta_kb=300 iterations=50` (limit ±2048 KiB) | fixture tag `AcosHwBitmap`, asserted in positive scenario |
| Negative twin | Pass (expected fail) — swapped window colours fail closed with `ASSERTION_FAILED` | `scenarios/negative/hw-bitmap-draw-wrong.yaml`: `ASSERTION_FAILED: hash 869ed904... != 32555f5b...` |
| Unpatched control | Fail as expected — stock backup jar in private copy crashes on window draw (`APP_CRASHED ... BaseCanvas.throwIfHwBitmapInSwMode(BaseCanvas.java:726)` at `drawBitmap`) | private `.cache/art-control`, never shared sysroot |
| Regressions | Pass — `counter`, `gaten-home`, `covered-screens`, `anim-hw-probe-fast-tap`, `camera-probe` all `verify: pass` on patched sysroot | private `.cache/art-fix2` |
| Gaten home screenshot | Same as before — `gaten-home` capture sha256 `35ab731c...03e579` identical to old-overlay private baseline; analytics `86d7958b...dd72a5` identical | both runs on private sysroots |
| Real-app compat | Matches required baseline row for row: Gaten/Jerboa/Material Files/Tusky/Fossify/NewPipe/Aves/FluffyChat = works; Breezy = launched; Joplin = degraded | `tools/compat/run-app-set.py` on private patched sysroot (table below) |
| Docs | Updated `docs/AGENT_GUIDE.md`, `docs/internals/decisions.md`, `docs/internals/overview.md`, `docs/explorer/explorer.html`; corrected `results/handoff/V090-W6/REPORT.md` | stock rule stated (window canvas yes, app canvas throws) |
| Layout / tests | `tools/verify/check-layout.sh`, overlay unit test, MCP doc/guide/args tests, services modules_doc | see final message |

## Mechanism choice

Used option **(a)**: patch `ViewRootImpl.drawSoftware` in `PatchFramework.java` so it calls `canvas.setHwFeaturesInSwModeEnabled(true)` right after `mSurface.lockCanvas(...)` and `setDensity`. `ViewRootImpl` lives in `classes4.dex` in stock `framework.jar`, so `build-framework-overlay.sh` now patches every dex that defines a target class (`classes.dex` for `Bitmap`, `classes4.dex` for `ViewRootImpl`) and leaves others byte-identical. This is the single seam through which all window surfaces (activities, dialogs, popups, app-added windows) pass; SurfaceView/TextureView surfaces, `new Canvas(bitmap)`, `Picture` and `View.draw(new Canvas(bmp))` never hit it, so they keep the stock throw. No reflection-listing loop in `LaunchMain` that could miss windows.

The `Bitmap.getNativeInstance()` cached `ARGB_8888` software copy and `Bitmap.recycle()` eviction patches stay because the window path still needs them to draw real pixels instead of blank. Removed the `BaseCanvas.throwIfHwBitmapInSwMode` no-op patch entirely.

## Private sysroot protocol

- Shared `/home/Qui/Projects/acos/.cache/art/sysroot` was never modified; its `framework.jar` inode stayed `21515217` (not replaced).
- Created `.cache/art-fix2` via `cp -al`, then `tools/build/build-framework-overlay.sh --in /home/Qui/Projects/acos/.cache/v090/framework.jar.pre-w6-backup --out .cache/art-fix2/system/framework/framework.jar`. Patched jar got a new inode (`29242042`), confirming the hardlinked original was untouched.
- Created `.cache/art-control` with the stock pre-W6 backup jar for the unpatched control; `hw-bitmap-draw` failed with `APP_CRASHED` as required.
- All scenario runs used `ACOS_ART_SYSROOT` pointing at the private copies.

## Fixture changes

`fixtures/apps/hw-bitmap-probe`:
- `runShader` now checks both app-owned canvas paths: `new Canvas(out).drawBitmap(hw, ...)` and `new Canvas(out).drawRect(..., paintWithBitmapShader(hw))`; both must throw the stock IAE (`appcanvas iae ...`, `shader iae ...`).
- Window shader check runs in a `ShaderView` whose `onDraw` draws a rect with a `BitmapShader(HARDWARE)` paint; it scales the 64×64 bitmap to the view and renders red/blue on the window canvas (`window-shader ok`).
- `runLeak` moves to the same window `ShaderView`: warms up, measures RSS, invalidates 50 animation frames, then checks RSS delta (`leak ok ... iterations=50`).

## Gaten screenshot comparison

Patched private sysroot vs old-overlay private baseline (`art-old` copied from shared old overlay):
- `frames/11-gaten-home.png`: both `35ab731c2d5dc74ee7af69bd8501b9b1daf2ffbc6f74248c9e24490ed603e579`
- `frames/15-gaten-analytics.png`: both `86d7958b09aa1198d1d08ae78e02c66528fe84d7daef0efddc937b614add72a5`

## Regression scenarios

All run with `.cache/target/debug/acos verify --engine art` under `run-exclusive.sh` + `guarded.sh` and `ACOS_ART_SYSROOT=$PWD/.cache/art-fix2`:

| Scenario | Verdict |
|---|---|
| `scenarios/hw-bitmap-draw.yaml` | pass (26 steps) |
| `scenarios/negative/hw-bitmap-draw-wrong.yaml` | expected fail `ASSERTION_FAILED` |
| `scenarios/counter.yaml` | pass (24 steps) |
| `scenarios/covered-screens.yaml` | pass (4 steps) |
| `scenarios/anim-hw-probe-fast-tap.yaml` | pass (6 steps) |
| `scenarios/camera-probe.yaml` | pass (16 steps) |
| `scenarios/gaten-home.yaml` | pass (14 steps) |
| `scenarios/hw-bitmap-draw.yaml` on stock control | `APP_CRASHED` (expected fail) |

## Real-app compatibility

Command: `ACOS_ART_SYSROOT=$PWD/.cache/art-fix2 python3 tools/compat/run-app-set.py --acos .cache/target/debug/acos --apk-dir /home/Qui/Projects/acos/.cache/compat-apks`

| App | Framework | Result | First failure code | Cause |
|---|---|---|---|---|
| Gaten dev-f52df4f (control) | React Native | works | - | launched, tree 16 nodes, 2 tap(s) OK |
| Jerboa 0.0.88 | Jetpack Compose | works | - | launched, tree 18 nodes, 2 tap(s) OK |
| Joplin 3.7.14 | React Native | degraded | INTERNAL | no guest probe sample newer than floor 31 / frame store within 750 ms |
| Breezy Weather 6.2.2 | Jetpack Compose | launched | - | no tappable targets |
| Material Files 1.7.5 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Tusky 33.1 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Fossify Gallery 1.14.3 | Classic XML/Kotlin (Glide) | works | - | launched, tree 7 nodes, 2 tap(s) OK |
| NewPipe 0.29.3 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Aves 1.15.14 | Flutter | works | - | launched, tree 13 nodes, 2 tap(s) OK |
| FluffyChat 2.11.6 | Flutter | works | - | launched, tree 6 nodes, 2 tap(s) OK |

No row regressed relative to the required baseline. No app needed a HARDWARE-bitmap-on-own-canvas exception.

## Files changed

- `tools/build/framework-overlay/PatchFramework.java`
- `tools/build/build-framework-overlay.sh`
- `fixtures/apps/hw-bitmap-probe/src/dev/acos/fixtures/hwbitmapprobe/MainActivity.java`
- `scenarios/hw-bitmap-draw.yaml`
- `scenarios/negative/hw-bitmap-draw-wrong.yaml`
- `docs/AGENT_GUIDE.md`
- `docs/internals/decisions.md`
- `docs/internals/overview.md`
- `docs/explorer/explorer.html`
- `results/handoff/V090-W6/REPORT.md`
- `results/handoff/V090-FIX2-HW/REPORT.md`

No binaries, APKs, frames, logs, or run output are committed.
