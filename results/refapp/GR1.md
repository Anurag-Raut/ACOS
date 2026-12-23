# GR1 — RefApp (RN 0.86.3 / Fabric / Hermes) on ACOS real-ART

Implementer/debugger task. Worktree `/home/user/.paseo/worktrees/3oxa6xao/gr1`, branch
`refapp-gr1-rn-art` (off `main` `c8d0a8c`). RefApp APK (release, x86_64, unsigned, `dev` `f344272`):
`/home/user/acos/.cache/refapp/refapp-dev-f344272-x86_64-release-unsigned.apk`
(sha256 `e04c7ffc…`, never modified — all runs use it read-only).

**One-line verdict: RefApp boots its own `MainApplication`/`ReactHost`/Hermes/Fabric on real Google
ART, renders its first screen, and answers tree + screenshot + tap — the "RN never reaches ART"
wall in G1 was a *routing* decision in ACOS, not a capability gap in the ART engine.**

## 0. What changed (the wall G1 could not pass)

G1 (§3 ranks 1–2) concluded that RN APKs "never reach real ART" and that reaching RefApp needs a
rewritten RN driver. That was true of the *route*, not of the engine: `crates/acos-mcp`'s RN
backend sends every RN APK to `RnSession` (the frozen Rust VM + a hand-written `BridgeProbe.java`
driver), and `serve` refused `engine: "art"` for anything with an `rn`/`flutter`/`native` flag
(`crates/acos-cli/src/engine/serve.rs`). The ART engine itself already boots an arbitrary APK's own
launcher Activity, installs the APK's 23 x86_64 `.so` files (`launch: native libs installed=23
dir=… guest=/data/app-lib/x86_64`), and composites real HWUI surfaces — which is exactly what RefApp
needs.

Fix (commit 1): `acos launch --engine art` now routes an RN APK to the ART launcher:

* `crates/acos-cli/src/launch.rs` — new `--engine {art,rust-vm}` flag. With `art` the RN/Flutter
  *product-path* detection is not applied (`rn`/`flutter` stay false), the Rust loader's `--native`
  is refused with a structured `INVALID_ARGUMENT`, and the launch goes through `acos serve` (the
  ART guest is its own process) carrying `"engine": "art"` verbatim.
* `crates/acos-cli/src/engine/serve.rs` — `engine: "art"` is authoritative: the `rn`/`flutter`
  hints no longer refuse the launch (they are legacy-route selectors, and ART runs the APK's own
  Activity), while `native: true` (the Rust loader) still refuses with a structured
  `UNSUPPORTED_BACKEND`. An unknown engine value is still `UNSUPPORTED_BACKEND`/`INVALID_ARGUMENT`,
  never a fallback.
* Non-RN routing is unchanged: without `--engine`, an RN APK still takes the native-child/RN route
  and a plain app still takes the daemon default.

Result (`results/refapp/evidence/GR1/launch-art.json`):

```
acos launch refapp-dev-f344272-…-unsigned.apk --engine art --json
status pass  engine "art"  engine_frozen false  launched true
stage_reached "first_frame"  stages [process ok, activity_resumed ok, first_frame ok]
total_ms 764
```

The honest-error side of G1 rank 5 is satisfied by construction: `--engine art` never reaches
`rn_backend`/`RnSession`, so no reply can be labelled `rust-vm, frozen`; a failure on the ART path
is an `art_error`/`BackendError` from the ART session (structured `GUEST_EXITED`/`STAGE_BLOCKED`).

## 1. Walls hit, in order (hypothesis ledger)

| # | observation | hypothesis | experiment | result |
|---|---|---|---|---|
| W1 | G1: RN APK + `serve --engine art` → `UNSUPPORTED_RN_DRIVER`, engine label `rust-vm, frozen` | routing, not engine capability | read `serve.rs::call_launch` + `session_backend.rs::call_run` | **confirmed**: `rn: true` forces the legacy route and `engine: art` was refused outright |
| W2 | after routing fix, does the APK's native closure load under ART? | the ART guest uses stock bionic linker + `PathClassLoader` native library dirs | `acos-art launch` stderr | **confirmed**: `launch: native libs installed=23 dir=… guest=/data/app-lib/x86_64`; `libhermesvm`, `libfbjni`, `libappmodules`, `libonnxruntime` all load |
| W3 | first screen | RN 0.86 Fabric mounts real `android.view.View`s, so the normal guest view probe sees them | `tree` on the live guest | **confirmed**: 100+ node tree, `com.refapp:id/action_bar_root`, `FitWindowsLinearLayout`, `SvgView` nodes, text `Set up RefApp`, Japanese text `なるほど、合点がいった。` |
| W4 | first frame | C1 buffer captures work for a native-closure app | `screenshot` | **confirmed**: 1080×2209 PNG, `capture_source: acos-c1-buffer`, `buffer_generation 83` (rendering continuously) |
| W5 | `tap "Set up RefApp"` → `NO_FRESH_FRAME` after 21.5 s, but the next screenshot shows the transition began | the tap landed; the settle detector never sees a "quiet" frame because the transition is a long continuous animation (Reanimated spring + artwork drift) | tap, then screenshot at +2 s | **confirmed the tap works** (`02-after-setup.png` shows the welcome screen animating out, a large glyph and circle entering). The 21.5 s is a *settle* budget, not a stuck app — see §4 |
| W6 | onboarding tree is offset: the pager container's `bounds_on_screen` is `[270,128][1350,2337]` while the window is `[0,128][1080,2337]`; welcome artwork is at `[58,…][1022,…]` | the onboarding pager is translated by +270 px (off-screen pages), so it is not the visible layer; the *real* defect is the wordmark drawing, §5 | bounds of every node vs the captured PNG | **open** — see §5 (visual verification) |
| W7 | guest teardown after `close` does not finish within 120 s on this app (host-side `acos-art` process stays) | GL1's separate teardown/2-minute-shutdown bug | observed twice | **not mine** (owned by GL1); noted, not touched |

## 2. Evidence

`results/refapp/evidence/GR1/`:

| file | what it is |
|---|---|
| `launch-art.json` | `acos launch --engine art` envelope: `first_frame`, `engine: "art"`, 764 ms |
| `refapp-art-00-welcome.png` | very first captured frame (frame 1, 1080×2209 → 405×828 here) |
| `refapp-art-01-welcome-settled.png` | same screen 2 s later (buffers still advancing) |
| `refapp-art-02-after-setup.png` | 2 s after `tap "Set up RefApp"`: the welcome screen is animating out |
| `tree-first-screen.json` | the live view tree of the first screen (trimmed to text/desc + bounds) |
| `svg-probe.json` | the svg-viewbox probe's numbers on ACOS + the HW-acceleration experiment |
| `visual/welcome/{device,acos,diff,side-by-side}.png`, `metrics.json`, `elements.json` | phone-matched welcome comparison (SSIM 0.8485) and the per-element table |
| `visual/{page1,page2,page3,home,analytics}/device.png` | the device's reference screens ACOS has not reached yet |

Timings (host wall clock, `run-exclusive.sh` + `guarded.sh --mem 8G`): `acos-art launch` ready line
**714 ms** after spawn; `acos verify --engine art` launch step **1559 ms**; `acos launch --engine art`
through the daemon **764 ms** total; first `screenshot` ~25 ms; `tree` ~150 ms.

## 3. What still fails / next wall

* **Settle after a tap on an animated screen**: `tap` returns `NO_FRESH_FRAME` although the tap
  landed (`state_changed` is not reported and the frame hash does change afterwards). Next: use a
  shorter `ACOSLAUNCH_FRAME_WAIT_SECS`/`ACOS_ART_SETTLE_MS` and assert on the *post-tap* frame, or
  document that an animated transition needs `capture: fresh` rather than the tap's own frame.
* **Onboarding → home**: the app's real first screen at `f344272` is the *Welcome* screen
  (RefApp wordmark, "See a word you don't know", "Set up RefApp"); the home screen described in G1 §2
  is behind three Skip pages (`OnboardingFlow.tsx`). Navigation through the flow is the next step.
* **Teardown** (W7) is GL1's.

## 4. Visual verification vs the owner's Moto G35
(filled in below once the reference captures exist)

## 5. Visual verification against the owner's Moto G35 (2026-11-12)

Reference conditions, hashes and the full metrics table: `results/refapp/GR1-visual-metrics.md`.
Reference build: `com.refapp.acosref`, arm64-v8a release, built from the **same source commit**
`f344272` in the approved copy; its `assets/index.android.bundle` sha256 is **identical** to the
x86_64 APK's (`3c5428ea…`). The phone's `com.refapp` was never launched, changed or removed; the
`.acosref` package is the only thing installed, and it is uninstalled at the end.

### 5.1 Conditions (bottom-up, layer 1: display metrics)

Before this run ACOS's ART launch path could not be given a display at all: `acos-art launch`
(the interactive path the engine spawns) had no geometry options and the guest hardcoded
`1080x2400@420`, status bar 128 px, nav bar 63 px. Against the phone (`1080x2400@400`, status
108 px, gesture nav) every dp was 5% off and the window 191 px short — a *configuration* mismatch,
so no pixel comparison would have been meaningful. Fixed (commit 3, §2 of the metrics file):
`acos-art launch --width/--panel-height/--density/--status-inset/--nav-inset` → `LaunchOpts` →
`ACOSLAUNCH_*` → `LaunchMain`'s `Configuration` (dp derived from px/density) and `DisplayInfo`,
plus `ACOS_DISPLAY_OVERRIDE` for the WMS shim. Defaults unchanged, so the API-34 emulator
baselines (T03 etc.) keep their numbers; the ready line now reports the density the guest really
booted at instead of a constant 420.

With `ACOS_ART_{WIDTH,PANEL_HEIGHT,DENSITY,STATUS_INSET,NAV_INSET}=1080,2400,400,108,0` the guest
boots `1080x2292 @ 400 dpi` (window = display minus the status bar), the app's
`Resources.getDisplayMetrics()` reports `density=2.5`, and the device's app area
(`screencap` cropped at y=108) and the ACOS frame are both 1080×2292, so they compare **1:1 with
no rescaling**.

### 5.2 Welcome screen: device vs ACOS

`visual/welcome/{device,acos,diff,side-by-side}.png`, `visual/welcome/{metrics,elements}.json`.

| metric | value |
|---|---|
| SSIM (grayscale, 8×8 windows) | **0.8485** |
| pixels differing at all | 38.95 % |
| pixels differing by >16/255 | 14.56 % |
| mean abs channel diff | 18.8 |

Per element (frame px at 2.5 density; display y = frame y + 108):

| element | device | ACOS | delta | verdict |
|---|---|---|---|---|
| primary button rect | 55..1024 × 1950..2151 (969×201 px = 387.6×80.4 dp) | 55..1024 × 2010..2211 (**same size**) | **+60 px (24 dp) lower** | layout/insets |
| caption band ("See what it means") | 1854..1897 | 1916..1967 | +62 px | same cause |
| wordmark ink | 57..309 × 74..134 → **252×60 px (100.8×24.0 dp)** | 61..692 × 98..250 → **631×152 px** | **2.5× too large**, overflows its 270×116 px box | **renderer** |
| tagline | fits on one line under the mark, y≈180 | overlapped by the mark's ink | — | consequence of the above |

Both remaining discrepancies have a *single* root cause each, and neither is the app's:

**(A) Wordmark 2.5× too large → renderer layer: the launch guest has no per-view canvas.**
`fixtures/apps/svg-viewbox` reproduces react-native-svg's own arithmetic (viewBox×density,
`canvas.getWidth()`, `PathParser`'s density-scaled path) with plain framework APIs and prints its
inputs. On ACOS (`evidence/GR1/svg-probe.json`):

```
view=270x116  canvas=1080x2292  density=2.5  canvasIsViewPx=false
scale=0.23567921  ink=9,982,1070,1240  inkInsideView=false  canvasMatrix=1.0,0.0,1.0,309.0
```

`Canvas.getWidth()/getHeight()` inside `View.onDraw` are the **window's** size, not the view's.
On hardware-accelerated Android (`View.draw` → the view's own `RenderNode`) they are the view's
size (270×116), the viewBox scale would be `270/(1833×2.5) = 0.0589` and the ink would be
≈245×60 px inside the box. RNSVG feeds those numbers straight into `ViewBox.getTransform`, so the
mark is drawn `0.2357/0.0589 = 4.0×` too large (2.5× after the ancestor clip that produced the
measured 152 px of visible ink). The boxes are **identical on both systems** (270×116 px at the
same position within 7 px), so this is not layout, not metrics, not a font: it is native drawing.

Cause on the ACOS side: the guest deliberately clears `FLAG_HARDWARE_ACCELERATED`
(`LaunchMain.buildAppInfo`, "the surface-less ACOS window draws through the software ViewRootImpl
path", P4b §4). The drawing route is a single window-sized software canvas, so there are no
per-view RenderNodes. The experiment that pins it: requesting the flag
(`ACOSLAUNCH_APP_FLAGS=0x02000000`) makes the guest exit status 1 before its first live frame —
there is no HWUI path to fall back on today. **Fix needed (not done, out of budget): give the
launch guest the real HWUI path** — `FLAG_HARDWARE_ACCELERATED`, a RenderThread/RenderNode per
View, `beginRecording(width,height)` per view and replay into the compositor's buffer. That is the
same work item as "stock HWUI/Skia on the C1 path" in `docs/ENGINEERING_POLICY.md`, and the
regression test for it is committed: `scenarios/svg-viewbox.yaml` asserts
`canvasIsViewPx=true`/`inkInsideView=true` and is **red** on the engine today (it is not in the
mandatory gate list for that reason).

**(B) Footer 60 px (24 dp) too low → insets layer: the ACOS window is carved, the phone's is
edge-to-edge.**
The device's app window is `frame=[0,0][1080,2400]` (`EDGE_TO_EDGE_ENFORCED`, targetSdk 36) with
status-bar inset 108 and a 24 dp gesture-bar bottom inset; the app *applies* those insets itself.
ACOS hands the app a window that is already **carved** (`DecorView [0,108][1080,2400]`) and reports
zero insets, so any bottom-anchored element sits 24 dp lower. Evidence: the button's *size* is
identical to the pixel (387.6×80.4 dp on both) and only its y differs by exactly 60 px = 24 dp;
`--nav-inset 60` changes nothing because the frame is carved instead of inset (`visual/welcome/
elements.json`). Fix direction: `acos-wm` should model a full-display app window and *report*
`statusBars`/`navigationBars` insets (108 / 60 px here) the way WMS does, instead of shrinking the
frame; that also removes the 108 px difference in `Configuration.screenHeightDp` (842 vs 960) that
`useWindowDimensions().height` consumers see.

### 5.3 Screens reachable on ACOS today

ACOS reaches the **welcome screen** only. The follow-on screens were captured on the device as the
target (`visual/page1…page3`, `home`, `analytics`), and ACOS's corresponding captures show the
welcome screen still in place: **the `tap` on "Set up RefApp" is delivered and handled but the
onboarding flow does not advance** (§4 W5 + §6). So no home/Analytics comparison is possible yet,
and none is claimed.

### 5.4 Tap coordinates vs the visual element

The tree's `bounds_on_screen` for the primary button on ACOS (`417,2232..2285` for the label
inside a `58,2210..1022,2310` pressable) matches the pixels that were drawn, and
`tap` at the label's centre is accepted by the input channel (`gesture.acks[0].handled=true`,
`latency_us ≈ 15 100`). Coordinate mapping is therefore consistent; the failure to advance is not
a coordinate error (the same tap at the same display coordinates drives the device build).

## 6. Hypothesis ledger, second half (visual verification)

| observation | hypothesis | prediction | experiment | result | verdict |
|---|---|---|---|---|---|
| all taps on the welcome screen are `NO_FRESH_FRAME` and the screen never leaves the welcome timeline | the settle rule, not the tap, is failing | a screenshot right after the tap shows motion; the input ack says handled | `tap` reply `gesture.acks[0].handled=true`, `latency_us 15 100`; next frame differs | **confirmed**: the tap is delivered and handled; the settle detector cannot bind a "quiet" frame while Reanimated animates |
| the welcome flow still does not advance after 3 attempts (default and phone-matched geometry) | the JS press handler never runs (so the settle is a symptom, not the cause) | the app's `onboardingStep` write is absent and no retry UI appears | each tap re-triggers the same screen; the caption timeline keeps running; no error surface in the tree | **open** — next wall (§7) |
| SVG ink 2.5× too large and clipped at the top of the frame | react-native-svg scales by density twice (RN's `PixelRatio` wrong) or the layout box is wrong | the box is wrong ⇒ layout; the box is right ⇒ drawing | tree: wordmark `SvgView` box `[58,60][328,176]` = 270×116 px (expected 271×116); probe: `canvas=1080x2292` for `view=270x116` | **rejected the layout/metrics branch, confirmed the drawing branch**: the canvas is the window, so `canvas.getWidth()` is not the view's |
| ACOS footer 60 px lower than the device with an identical button size | a bottom inset the device reports and ACOS does not | a nav inset change moves it | `--nav-inset 60` run: button unchanged (`visual/welcome/elements.json` last column) | **confirmed** the inset is missing, **rejected** the "nav inset value" fix: ACOS carves the window (`DecorView [0,108][1080,2400]`) instead of reporting insets, so the value cannot reach the app |
| requesting `FLAG_HARDWARE_ACCELERATED` should restore per-view canvases if HWUI exists | the guest has no HWUI path | either per-view canvases or a failed boot | `ACOSLAUNCH_APP_FLAGS=0x02000000` on the probe | **confirmed the absence**: guest exits status 1 before its first live frame |

## 7. What still fails, in order (next wall first)

1. **Onboarding press does not advance (functional wall).** The tap is delivered, handled, and
   changes the frame, but `WelcomeScreen`'s "Set up RefApp" never leaves the page and no retry
   surface appears, so `RefAppAppInfo.setOnboardingStep` (a TurboModule call that writes a
   `SharedPreferences` int) is the first suspect, then RN's JS responder path for the press. Until
   this works, Home/Analytics cannot be driven on ACOS — this is the wall between "RefApp renders"
   and "the owner's flow verifies".
2. **Per-view canvas / HWUI (visual wall).** §5.2 (A). One fix removes the wordmark overflow and
   every SVG/canvas-drawing library's mis-scale; the regression test is
   `scenarios/svg-viewbox.yaml` (red).
3. **Window model: carved vs inset (visual wall).** §5.2 (B). Full-display app window + reported
   insets (108 px status, 24 dp gesture bar) also removes the 118 dp difference in
   `Configuration.screenHeightDp` (842 vs 960) that `useWindowDimensions().height` consumers see.
4. **Settle on animated screens (harness).** `tap` on a continuously animating app reports
   `NO_FRESH_FRAME` after the frame-wait budget even though the tap landed; a `tap` that asserts a
   *post-tap* frame (as `capture: fresh` does) is the shape that works. Not a RefApp defect.
5. **Guest teardown** is GL1's (observed again here: `acos-art launch` does not exit within 120 s
   after `close` on this app; the host kills it). Not touched.

## 8. Limits of this run

* The phone was used read-only except for installing/removing `com.refapp.acosref`; the owner's
  `com.refapp` was never launched, and its accessibility service stayed as it was. Note:
  `tools/build-apps.sh` has an unconditional device smoke test — one run of it attempted
  `adb install` of `dev.acos.fixtures.helloviews` while the phone was attached; it failed on a
  signature mismatch and the script aborted on the first failure, so **nothing was installed or
  upgraded**, and the script was not run again with the phone attached.
* WCAG/accessibility and text-input flows were not exercised on ACOS (no home screen yet).
* `uiautomator dump` is unavailable to this task: another agent's session holds the
  UiAutomation connection (`UiAutomationService … already registered!`, agent-device reports the
  device "claimed by session … /tmp/enhanced-download-pr"). Per-element bounds therefore come
  from the ACOS tree and from measuring the device PNGs directly; both are recorded.
* SSIM is a global 8×8-window mean over grayscale, computed here (no scikit-image on the host);
  it is a summary, not a verdict — the per-element table is the evidence.
* Latencies were measured while several other agents were running ART jobs on the same host
  (`run-exclusive.sh` queue waits of 1–10 min are excluded from the numbers quoted above).

## 9. Validation run (this worktree, at the GR1 head)

`cargo test --release -p acos-cli -p acos-art -p acos-services --offline` → **rc=0**, 64 test
binaries green, including `w50_serve_art::an_unknown_session_is_not_routed_to_the_frozen_rust_vm`
(the worktree-only failure needs a 108-byte socket path; this run used a short path and passed).

`acos verify --engine art` gates (`results/refapp/GR1-gates.txt`):

| scenario | rc | status |
|---|---|---|
| `scenarios/v2-art-counter.yaml` | 0 | pass |
| `scenarios/w22-counter-reset.yaml` | 0 | pass |
| `scenarios/w54-dialog-pixels.yaml` | 0 | pass |
| `scenarios/w42-back-frame.yaml` | 0 | pass |
| `scenarios/w15-dialog-menu.yaml` | 0 | pass |
| `scenarios/suite/T03-render-good.yaml` | 0 | pass (byte-exact pixel baseline still matches: the geometry plumbing left the defaults alone) |
| `scenarios/suite/T03-render-wrong.yaml` | 1 | fail — the expected failure |
| `scenarios/svg-viewbox.yaml` (new, red by design) | 1 | fail: `canvasIsViewPx=false`, `canvas=1080x2209` for a `270x116` view |

`scenarios/refapp-home.yaml` (new) is the owner-flow definition of done; it passes its first two
steps (first frame + welcome texts) and stops at the onboarding tap (§7 item 1).
