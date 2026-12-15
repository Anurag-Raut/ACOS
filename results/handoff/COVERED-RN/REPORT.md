# COVERED-RN — prove React Native screen covers

## Summary

| Item | Result |
|---|---|
| Branch | `v080/covered-rn` (base `origin/release/0.8.0` `40789b5dc`) |
| Fix | Guest accepts a React Native `CompositeBackgroundDrawable` as a rectangular opaque cover only when reflection proves an opaque unrounded `BackgroundDrawable` (or allowlisted `originalBackground`) fills full bounds |
| Files | `crates/acos-art/guest/java/dev/acos/art/LaunchMain.java`, `scenarios/refapp-covered-screens.yaml`, `scenarios/negative/refapp-covered-screens-wrong.yaml`, new `covered-screens-rn-rounded-card` positive/negative scenarios, new `fixtures/apps/rn-covered-card` Metro fixture source |
| RefApp before | 52 visible compact nodes, `occluded_hidden: 0` (old Home visible) |
| RefApp after | 17 visible compact nodes, 159 raw occluded nodes (`occluded_hidden: 159`); old Home hidden |
| Acceptance | All required scenarios, unit tests and `check-layout` pass |

## RefApp node counts

`scenarios/refapp-covered-screens.yaml` on `refapp-dev-f52df4f-x86_64-debug.apk` at the Connect WaniKani step:

| State | Visible compact nodes | Raw occluded nodes |
|---|---:|---:|
| Before | 52 | 0 |
| After | 17 | 159 |

The restored scenario asserts the old Home (`Daily streak`, `Skip Anki setup`, `Skip lookup mode setup`) is not visible; the negative twin asserts `Daily streak` visible and fails with `ELEMENT_OFFSCREEN`.

## Proof implemented in guest

`LaunchMain.java` keeps the existing view-level rules (alpha 1 through root, visible, no animation, identity matrix, no non-rect outline clip, bounds equal view bounds, outline rectangular and equal bounds, full target containment) and adds a strict reflective proof for RN backgrounds:

- `CompositeBackgroundDrawable.background` must be a `BackgroundDrawable`; `backgroundColor` alpha must be `0xFF`, `backgroundPaint` alpha `255`, no shader; `backgroundImageLayers` (when present) must be null/empty.
- Composite `borderRadius`, `BackgroundDrawable.borderRadius` and `computedBorderRadius` (when set) must be null or `hasRoundedBorders() == false`.
- Image layers must be absent: legacy `cssBackground` must be null or provably transparent/opaque (`mColor` alpha 0 or 255 with `mAlpha` 255), and newer RN `CompositeBackgroundDrawable.backgroundImage` (RefApp runtime) must be null or have empty `backgroundImageLayers` and no rounded borders.
- `originalBackground` is used only when it follows the existing allowlist and is the main fill; feedback underlay and shadows do not affect opacity.
- Reflection fields/methods are cached; missing classes, fields, or methods, and any reflection failure, return "not proven" (never hide).
- Both RN layouts are handled: the local 0.81.4 source has `cssBackground` + `BackgroundDrawable.backgroundImageLayers`, while the RefApp APK's RN has `backgroundImage` (`BackgroundImageDrawable`) instead.

## Rounded RN card scenario

Added `fixtures/apps/rn-covered-card` (Metro dev-loop project) where an opaque `borderRadius: 160` RN View covers a corner `Text` node. The scenario runs on the existing `rn-debug.apk` via `dev_server` (no committed binary). The rounded card is not proven as a rectangular cover, so the corner target stays visible:

- `scenarios/covered-screens-rn-rounded-card.yaml` — pass (corner target and rounded card visible).
- `scenarios/negative/covered-screens-rn-rounded-card-wrong.yaml` — fail as expected (`ASSERTION_FAILED` asserting corner target not visible).

## Verification results

| Check | Result |
|---|---|
| `scenarios/refapp-covered-screens.yaml` | pass |
| `scenarios/negative/refapp-covered-screens-wrong.yaml` | fail as expected (`ELEMENT_OFFSCREEN`) |
| `covered-screens.yaml`, `-alpha-animation`, `-clip-parent`, `-overlays`, `-rounded-card`, `-surface` | pass (6/6) |
| `negative/covered-screens-wrong` (`ELEMENT_OFFSCREEN`), `-overlays-wrong`, `-stacked-close`, `-stacked-close-state` (`ASSERTION_FAILED`) | fail as expected (4/4) |
| `covered-screens-rn-rounded-card.yaml` | pass |
| `negative/covered-screens-rn-rounded-card-wrong.yaml` | fail as expected (`ASSERTION_FAILED`) |
| `theme-backstack.yaml`, `counter.yaml`, `text-clear.yaml` | pass (3/3) |
| `cargo test -p acos-cli --bin acos -p acos-protocol` | pass (414 tests) |
| `cargo test -p acos-protocol` | pass with `ACOS_ALLOW_ART_SKIP=1` (135 + scenario parse; standalone scenario test needs pre-existing missing `crash-button.apk` fixture) |
| `cargo test -p acos-art --lib` | pass (281 passed, 1 ignored) |
| `tools/verify/check-layout.sh` | pass (`check-layout: ok`) |

## Not done

- Full 36-scenario regression matrix was not rerun; only the scenarios required by the task were run.
- No PR opened; branch pushed for the lead to merge.
