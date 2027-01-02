# V012-RENDER-STUDY: how to run apps that need `Canvas.drawRenderNode`

This is a study. The branch contains this report only. All experiment code was
throw-away code and was removed from the tree.

## Summary

ACOS draws app windows with a software canvas. Stock Android throws
`Software rendering doesn't support drawRenderNode` on such a canvas. Poop Log
1.2.0 and Jargon crash with this error at the first overscroll.

| Option | What works | Speed | Memory for each app | Effort (estimate) | Risk |
|---|---|---|---|---|---|
| **Today** | The app crashes. Compose 1.8 and newer does not crash, but loses blur and shadow without a report. | base | base (33 MB private) | 0 | Known gap |
| **A.** Replay one RenderNode into the software canvas | View apps and Poop Log are correct. **Compose 1.7 layers are wrong:** a test page with 7 layers showed only 2, both at the wrong place. | same as today | +0 | 3–4 days | High: wrong pictures with a `pass` |
| **B.** Real hardware windows (RenderThread and software GL) | All pictures are correct | Start +0.25 s | **+70 to +100 MB** | 5–6 weeks | High: **ACOS reported "settled" while an animation still moved** |
| **C.** B only for the apps that need it | As B | As B, only for these apps | As B, only for these apps | B plus some days | As B. The choice must be made before the window opens. |
| **D1.** Record the whole window, but not each view | Test page is correct. **Poop Log is wrong:** the scroll clip is lost. | same as today | +0 | – | Rejected |
| **D2. Replay the whole window on the CPU with Android's own render code, switched on at the first need** | All tested pictures agree with real hardware: 12 View cases, 7 Compose 1.7 cases, 7 Compose 1.9 cases, Poop Log | Normal frame 3 ms (today 4–6 ms). Stretch frame about 270 ms. | +0 | 1.5–2 weeks | Medium: uses private functions of one exact `libhwui` file |

**Recommendation: D2.** An app that does not need it pays nothing: same picture
byte for byte, same start time, same memory. D2 also returns the blur and the
shadow that ACOS loses today.

Two conditions are not optional:

1. Spinners and `TextureView` need the two small extra patches in "D2 traps".
   Without them, D2 hides the spinner and reports a settled frame. That is a
   false pass.
2. If the `libhwui` build ID is unknown, D2 must stay off and the stock
   exception must stay.

## 1. Who is affected

### Our app lists

The scan covers 310 different APKs from all lists except set 3. Set 3 was not
opened.

| Fact | APKs |
|---|---|
| Contain Compose | 142 |
| Contain a call to `Canvas.drawRenderNode` | 132 |
| Contain a call to `RenderNode.setRenderEffect` (blur, stretch) | 63 |
| Contain `HardwareBufferRenderer` / `HardwareRenderer` | 0 / 1 |

A call in the file does not mean a crash. The Compose version decides:

| Compose version | APKs of the 132 | Result on a software canvas |
|---|---|---|
| 1.6 or older | 4 | Not checked in the bytecode |
| **1.7.x** | **15** | **Can crash** |
| 1.8.x | 6 | No crash. Blur and shadow are lost. |
| 1.9 or newer | 99 | No crash. Blur and shadow are lost. |
| Unknown | 8 | At least 2 have the 1.8 guard |

One APK (`com.ismartcoding.plain_700`) was read only in part, because the DEX
reader failed on one method.

### Which code calls it

- **Compose 1.7, stretch overscroll.** `DrawStretchOverscrollModifier.draw`
  (read in 1.7.6) calls `drawRenderNode` without a test for a hardware canvas.
  Every list that the user pulls past its end can reach it.
- **Compose 1.7, explicit layers** (`rememberGraphicsLayer`, shared elements,
  `animateItem`). `GraphicsLayer.draw` calls it without a test. On a software
  canvas it also applies the layer transform to the canvas first.
- **Compose 1.8.1, 1.9.0, 1.10.0, 1.11.2.** `GraphicsLayer.draw` has a guard.
  It runs the draw block again on the software canvas. That path has no
  RenderEffect and no shadow.

### Real apps

I started 10 apps with Compose 1.7 and made three swipes in each.

| App | Today | With D2 |
|---|---|---|
| Jargon | Crash at the first swipe, in `GraphicsLayerV29.draw` | Pass, list drawn correctly |
| Nudge | Pass | Pass |
| 8 other apps | No crash. The first page does not scroll (`no-draw-after-action`). | Same |

Poop Log fails its long-use task today and passes with D2. So 2 of the 11 apps
tested are proven to crash. The other 8 can crash on a page I did not open.
4 of the 15 apps (Jitsi Meet and three arm apps) were not run.

## 2. How Android draws a RenderNode without a window

- `SkiaCanvas::drawRenderNode` for software is a fatal error in `libhwui`. The
  Java check in `Canvas.drawRenderNode` throws before that.
- `HardwareRenderer` with an `ImageReader` uses the RenderThread and a GPU
  context. This is option B.
- Newer AOSP has a CPU pipeline (`SkiaCpuPipeline`), which layoutlib uses. The
  API 34 `libhwui` in our sysroot does not have it.
- The shared part is present: `RenderNode::prepareTree`,
  `SkiaPipeline::renderLayers` and `SkiaPipeline::renderFrameImpl`. They draw a
  RenderNode tree into any Skia canvas. D2 calls these functions.

The file (build ID `428825c8c10bbbc19334086c16db5553`) exports 158 symbols, and
none of them is for RenderNode. Its `.gnu_debugdata` section holds 21,593
symbols, which give the internal addresses. D2 needs no change to the binary.
It needs nine internal functions and about ten field offsets.

## 3. Experiments

"HW" is option B on software GL. It is the reference picture. The numbers are
the part of all pixels with a difference above 32 of 255.

### 3.1 Correctness

**View test page with 12 cases:** plain, alpha, rotation with scale, outline
clip, elevation shadow, blur, multiply blend, nested node, colour filter layer,
3D rotation, clip, alpha without overlap.

| | First frame | After tap 2 | After tap 3 |
|---|---|---|---|
| D2 against HW | 0.014 % | 0.012 % | 0.012 % |

The remaining differences are at anti-aliased edges. The tap changes only node
properties, so this also proves redraw after a node-only change. The HW picture
after tap 1 is not a valid reference (see 3.3).

**Compose layer test page with 7 layers:** plain, translation, alpha, rotation,
scale, blur, shadow. The test uses the real Compose libraries.

| | Compose 1.7.8 | Compose 1.9.0 |
|---|---|---|
| Today | Crash | Blur and shadow missing |
| A | **Only 2 of 7 layers seen, both at the wrong place** (upper 81 % of the screen checked) | Blur and shadow missing |
| D2 | 7 of 7 agree with HW (checked by eye) | 7 of 7. 0.000 % above 32 against HW. |

This rules out A. Compose 1.7 moves the canvas, and then the node moves the
picture again. ACOS cannot tell this case from a correct call.

**Poop Log, 9 frames:**

| | Worst frame against HW |
|---|---|
| A | 0.72 % |
| D1 | 0.72 %, and steps 5–6 have text over the title bar |
| D2, on from the first frame | 0.012 % |
| D2, switched on at the first need | 0.74 % before the switch, 0.03 % after |

The 0.72 % is in the frame after a tap on a card and after "Save". It is there
in all software drawing, so it is probably an elevation shadow or a ripple. I
did not find the exact cause.

### 3.2 Speed and memory

Six fresh starts of a small View app for each row. Other agents used the
computer at the same time.

| | Start (ms), median | Private memory (MB) | First frame |
|---|---|---|---|
| Unmodified `framework.jar` | 213 | 33–34 | `14c1e361`, 6 of 6 |
| **D2 present, not needed** | **201** | **32–33** | **`14c1e361`, 6 of 6** |
| D2 on from the first frame | 185 | 28–34 | `baafa184`, 6 of 6 |
| B (HW) | 442 | 103–131 | `11647e4e`, 6 of 6 |

The first two rows are equal inside the noise, and the pictures are equal byte
for byte. The difference between rows 1 to 3 in start time is noise too.

Draw time of the main window in Jargon while it scrolls:

| | Median | 90 % |
|---|---|---|
| A (software drawing) | 4.0 ms | 6.0 ms |
| D2 after the switch | 3.1 ms | 4.3 ms |
| D2 on from the first frame | 2.9 ms | 4.7 ms |

**Slow case:** a frame with the stretch shader takes 264–301 ms, because the
CPU runs the shader for the full list. One overscroll has 3 or 4 such frames.
The settle wait handled this in Jargon and Poop Log.

### 3.3 Settle and determinism

- D2 keeps the strict settle rule unchanged, because all drawing stays on the
  UI thread. Taps settle in about 0.5 s, as today.
- D2 pictures are equal byte for byte in 6 of 6 starts and between the two
  switch modes for the three taps of the View page.
- **B is not safe today.** After tap 1 it reported `settled: true` and
  `pixels_changed: false` while a ripple still moved (2 of 2 runs). It also
  reported a running spinner as settled. Today's software path returns an
  honest `TIMEOUT` for the same spinner. The RenderThread moves these
  animations, and the settle check cannot see them.

The old note that hardware windows abort without a physical display is out of
date. The display answers added in v0.12 fixed that.

### 3.4 D2 traps found by experiment

| Trap | Effect | Fix, proven in the experiment |
|---|---|---|
| `View.canHaveDisplayList()` needs a ThreadedRenderer | **Black window, and ACOS still reported `pass`** | Return true for a replay window |
| `AnimatedVectorDrawable` moves its animation to the RenderThread | **Spinner invisible and frame reported as settled** | Force the UI-thread animator. ACOS then gives the honest `TIMEOUT` again. |
| `TextureView` waits for a GPU layer | Content missing and no texture callback | Use the ACOS software `TextureViewOverlay` in replay windows too |
| The switch frame uses the old dirty area | Most of the list missing | Mark all views dirty, draw, then request one more full frame |
| Temporary parent node for each call | Content disappears after the first change | Keep one root for each window |

The first two traps show that a pixel check is necessary. The verdict alone was
wrong.

## 4. Can ACOS know in time?

Yes. It does not have to guess before the start.

1. `Canvas.drawRenderNode` on the window canvas, or a non-null
   `RenderNode.setRenderEffect`, sets a mark.
2. The software pass ends. Nothing was sent to the compositor yet.
3. If the mark is set, ACOS clears the canvas, marks all views dirty and draws
   the window again with D2, in the same frame.
4. The window stays in D2 until it closes.

The blur trigger was tested with Compose 1.9.0. The first frame was then equal
byte for byte to D2 from the start, and the lost shadow came back too.

Shadow alone is not a good trigger, because almost every View app sets an
elevation. A Compose 1.8+ app with a shadow and no blur keeps today's
behaviour. That gap must be reported, not hidden.

A DEX scan at install time is possible for option C, but 132 of 310 apps would
match. Only a small part of them needs it.

## 5. Plan for D2 (one PR)

| File | Change |
|---|---|
| `tools/build/framework-overlay/src/android/graphics/RenderNodeOverlay.java` (new) | Trigger, switch, window roots, record and replay |
| `tools/build/framework-overlay/PatchFramework.java` | Patch `Canvas.drawRenderNode`, `RenderNode.setRenderEffect`, `View.canHaveDisplayList`, `ViewRootImpl.drawSoftware`, `AnimatedVectorDrawable`, `TextureView` |
| `tools/build/build-framework-overlay.sh` | Overlay version v4 |
| `crates/acos-art/shim/render_shim.c` | Native replay. Check the build ID and find the functions by symbol. If one check fails, keep the stock exception. |
| `crates/acos-art/guest/java/dev/acos/art/RenderNat.java`, `LaunchMain.java` | Register the native method. Remove the outdated RenderThread notes. |
| Session status and launch result | Say that a window uses the replay path. Give a limit entry when the path is off or cannot draw something right. |
| `docs/internals/decisions.md`, `docs/AGENT_GUIDE.md`, `docs/LATER.md`, `docs/explorer/explorer.html` | New decision, new limits |

**Tests:**

- A fixture app with the 12 View cases, spinner, `TextureView`, dialog and
  popup. Check the pixels, not only the verdict.
- A Compose fixture with 1.7.8 and 1.9.0 layers. Check the position of each
  layer, the blur and the shadow.
- Negative tests: an unknown build ID keeps the stock exception. A visible
  spinner never settles.
- A no-cost test: an app without a trigger gives the same frame bytes as today.
- Poop Log and Jargon with overscroll.
- A long run with many windows that open and close, to find native leaks.

An app-owned `new Canvas(bitmap)` must keep the stock exception, as on a phone.

## 6. Limits and what is not proven

- **Private layout.** The addresses and offsets are for one `libhwui` file. An
  image update needs a new check. This is the largest maintenance cost.
- **Other RenderThread animations.** The end of a circular reveal arrived, but
  I did not compare the frames in the middle. App code that uses
  `RenderNodeAnimator` in another way was not tested. In the product, an
  animator that has no UI-thread path must block the settle.
- **Not tested:** `GraphicsLayer.toImageBitmap`, WebView and Flutter windows in
  replay mode, popups, force dark, arm apps, views with a drawing cache.
- **Leaks and teardown.** No long run was made. A RenderNode is freed on the
  finalizer thread, so roots need an explicit teardown when the window closes.
- **Effort values** are estimates, not measurements.
- **Reference.** HW is hwui on software GL, not a phone. No phone or emulator
  was compared.
- The full ACOS test suite was not run, because no product code changed.

## 7. Side findings

- If the runtime folder has mode 0755, the daemon refuses to start. The CLI
  hides that message and waits 10 seconds for a process that already ended.
- `current.json` in the boot image cache is not updated on a cache hit, so
  `acos prewarm` can name another image than the one in use.
