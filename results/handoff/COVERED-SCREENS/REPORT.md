# COVERED-SCREENS (A2) — covered-screen occlusion

## Summary

| Item | Result |
|---|---|
| Branch | `v080/covered-screens` |
| A2 bug | Warm-mounted old RN screen mixed into compact tree / selectors / content settle |
| Fix | Guest marks a node `occluded` only when a later-drawn opaque sibling subtree fully covers it; host excludes occluded nodes from compact tree, selectors and content-settle hash |
| New reply fields | raw tree node `occluded: true`; tree metadata `occluded_hidden`; opt-in `acos_observe_tree {include_occluded:true}` returns occluded nodes flagged |
| New tests | fixture `covered-screens` (opaque cover, translucent + partial sheet, rounded card, clip parent, alpha animation, SurfaceView), RefApp fresh onboarding; 7 positive scenarios + 5 negative twins; unit tests in protocol/verify/serve |
| Regression table | 36/36 pass, including `theme-backstack` (5/5 repeated runs) and `metro-reload` |
| Docs / schemas | `docs/AGENT_GUIDE.md` workflow topic updated; `docs/AGENT_API.md` occlusion/assertion contract added; generated `crates/acos-protocol/schema/ui-tree.json` refreshed |
| Review round | All 10 findings addressed and tested; pushed on `v080/covered-screens` |

## Review round (820696bcf) fixes

| # | Finding | Result |
|---|---|---|
| 1 | `assert_not_visible` / `assert_state visible:false` false pass with stacked matches | Fixed: user-visible non-occluded match checked first; occluded fallback only when no visible match. Passing occluded actual carries `occluded:true` and message says occluded. Unit tests + `negative/covered-screens-stacked-close{,-state}`. |
| 2 | `getOpacity()` trusted for rounded drawables | Fixed: strict allowlist — exact `ColorDrawable` (alpha 255, color alpha 255, no filter), rectangular opaque `GradientDrawable`, rectangular `LayerDrawable`/RN composite whose outline has radius 0 and matches bounds and that has a provably opaque full-bounds layer. Everything else rejected. Fixture mode `rounded-card` + scenario. |
| 3 | Missed clip outline / legacy animations | Fixed: `hasNonRectangularOutlineClip` checks `getClipToOutline()` on the view and ancestors (full-bounds rect outline allowed for DecorView); `getAnimation()!=null` rejected on view and ancestors in both `ownAlphaIsOne` and `coverRectOnScreen`. Fixture modes `clip-parent`, `alpha-animation` + scenarios. |
| 4 | Main-thread O(N²) / allocation cost | Fixed: Method caches for `isChildrenDrawingOrderEnabled`/`getChildDrawingOrder`, bottom-up cover returns, `CoverCache` deleted, `pos==0` propagation skipped, `inherited` passed through when `later` empty, cover subsumption, layout-index boolean array replaces ViewSet scans (no `identityHashCode`). Identity-order cache for default child order. Latency below. |
| 5 | Document v0.8.0 assertion occlusion contract | Fixed: `AGENT_GUIDE.md` workflow topic and `AGENT_API.md` new §9.1.1; passing occluded actual/message include occluded. |
| 6 | Duplicate forwarded-child recursion | Fixed: forwarded children walked once in the trailing layout-order loop. |
| 7 | `SurfaceView` as opaque cover | Fixed: rejected in `hasOpaqueBackground` and ancestor checks. Fixture mode `surface` + scenario. |
| 8 | `sActivityLaunchOrder` thread safety/pruning | Fixed: access synchronized; tokens no longer in live `mActivities` pruned on record. |
| 9 | Virtual child occluded flag when not visible | Fixed: `occluded:true` emitted only when `visible` too. |
| 10 | `occluded_hidden` field description | Fixed: MCP descriptors and docs state it is the raw occluded node count including when `include_occluded:true`. |

### Assertion tests failing on 820696bcf

- `assert_not_visible_fails_when_a_visible_match_sits_above_an_occluded_one` and `assert_state_visible_false_fails_when_a_visible_match_sits_above_an_occluded_one` (unit tests) fail on the old first-match `locate_including_invisible` logic.
- `passing_not_visible_and_state_on_an_occluded_node_report_occluded` verifies `occluded:true` and message on occluded passes.
- Running the new scenarios against an old `820696bcf` build:
  - `covered-screens-rounded-card`, `covered-screens-clip-parent`, `covered-screens-alpha-animation`, `covered-screens-surface` fail on old with `ELEMENT_OFFSCREEN` (the old code wrongly marked the corner/covered target occluded).
  - `negative/covered-screens-stacked-close` and `negative/covered-screens-stacked-close-state` fail on old as negative scenarios: old assertions pass incorrectly (INTERNAL: expected `ASSERTION_FAILED`).

### Performance approach and latency

- The occlusion walk first runs one pre-order size pass recording each node's subtree slot in a `LayoutIndex`; a `boolean[]` sized to the tree marks occluded nodes by traversal start index during a single draw-order walk. Compact output consumes the boolean array in pre-order. No `ViewSet`, `CoverCache`, `IdentityHashMap` or `System.identityHashCode` remains in the walk.
- Covers are returned bottom-up (no cache), merged/subsumed in `addCover`, and only propagated when `pos > 0`; when no later covers exist the parent's `inherited` list is passed through unchanged.
- `isChildrenDrawingOrderEnabled`/`getChildDrawingOrder` are cached in static fields; the common identity order is returned from a static cache (no per-group `order`/`seen`/`z` allocations).
- Measured with 10 `acos_observe_tree {settle:"fast"}` calls per run, fresh MCP daemon, old vs new binary:

| Target | Nodes | Before median (mean) | After median (mean) |
|---|---:|---:|---:|
| ~2000-node tree (1561 compact) | 1561 | 208.25 ms (208.04) | 211.32 ms (211.18); repeat run 205.52 ms |
| RefApp Settings | 33 | 117.08 ms (113.30) | 112.13 ms (108.71) |

The large-tree difference is within run-to-run variance (repeat medians 205–211 ms); RefApp Settings is ~5–11 ms faster and now reports `occluded_hidden:0` instead of `1`.

## AOSP reference and ACOS extension

- `frameworks/base/core/java/android/view/View.java:11477` `isVisibleToUser(Rect)` checks attachment/window visibility, VISIBLE + alpha/transitionAlpha ancestors, and a non-empty `getGlobalVisibleRect`. It does **not** consider a later-drawn sibling covering the view.
- `frameworks/base/core/java/android/view/AccessibilityInteractionController.java:965` `adjustIsVisibleToUserIfNeeded` only rejects nodes outside an interactive `Region`; it does not inspect sibling draw order or opacity.
- ACOS keeps `visible` (framework geometry/a11y visibility) and `occluded` separate, and goes further only with a strict positive proof: a covering sibling subtree must be later in real draw order (`getChildDrawingOrder` + Z/elevation stable sort), have effective alpha 1 and no running animation through the root chain, have a provably rectangular-opaque background (exact `ColorDrawable` with alpha/color alpha 255 and no filter; rectangular `GradientDrawable` with `OPAQUE` opacity; rectangular `LayerDrawable`/RN composite whose outline radius is 0 and matches bounds and that has a provably opaque full-bounds layer), and after `getGlobalVisibleRect` clipping/transforms plus explicit ancestor `clipChildren`/`clipToPadding`/clip-bounds clipping fully contain the target's visible rect. Transformed covering views (`Matrix` non-identity), `SurfaceView`, and non-rectangular `clipToOutline` makes/ancestors are skipped to avoid false negatives. Transparent wrappers, translucent overlays and partial sheets do not satisfy containment/opacity and never hide the target. React Native's `CompositeBackgroundDrawable` wrapping `BackgroundDrawable` is conservatively not provably opaque, so RefApp's old Home remains visible rather than being hidden (see below).

## Behaviour

- Guest (`LaunchMain.java`): precomputes per-root occluded booleans indexed by pre-order layout position and writes `"occluded":true` on raw nodes (View nodes and virtual WebView children inherit host occlusion; virtual children emit it only when also `visible`). Raw nodes stay in the full tree. The occlusion walk uses no `IdentityHashMap`/`System.identityHashCode` and (review round) no ViewSet/CoverCache, so probes do not perturb the app's identity-hash sequence.
- Protocol (`ui.rs`): `UiNode.occluded`; selectors skip occluded nodes unless `include_invisible`; `text_lines`, focused-node lookup and hit-testing skip occluded nodes.
- Reply (`reply.rs`, `serve.rs`): compact tree omits occluded nodes by default; `compact_nodes_with(_, true)` includes them flagged; `occluded_hidden` is emitted in tree metadata and preserved through compact shaping; `include_occluded:true` is accepted by `acos_observe_tree` and wired through shaping. No text/bounds dedupe was added.
- Verify (`settle.rs`): `content_signature` hashes only non-occluded nodes (occluded subtrees are spliced out); `assert_not_visible`/`assert_state visible:false` treat occluded nodes as not user-visible.

## Root cause and fix for the `theme-backstack` regression

- Compared the base `0e4050b47` and branch runs step by step: both use strict settle (`strict-event`), all step settle records match, and `theme-backstack` trees contain zero occluded nodes, so content-settle hashing and selector skipping were not the cause.
- The differing artifact was the activity relaunch order in logcat. Passing order is:
  `Main.onDestroy -> Main.onCreate -> Main.restored -> Second.onPause/onStop/onDestroy -> Second.onCreate -> Second.received`.
  Failing order recreated `Second` first, putting `Main.restored` after `Second.onCreate`.
- `applyTheme` iterated `ActivityThread.mActivities.entrySet()`. AOSP `mActivities` is an `ArrayMap` keyed by `Binder` token, so its iteration order is key-hash order. The occlusion walk used `IdentityHashMap` on every probe on the main thread; computing identity hashes for all visited Views advanced ART's main-thread identity-hash sequence, changing the `SecondActivity` token's identity hash and therefore flipping the `ArrayMap` order relative to base. Base itself is order-sensitive (repeated local runs were 4/5 pass, 1/5 fail with the same order assertion), but the branch perturbed the hash sequence and failed 2/2 in the lead's run.
- Fix in `LaunchMain.java`:
  1. Replaced the occlusion walk's `IdentityHashMap`s with linear reference-equality `ViewSet`/`CoverCache`, so probes no longer compute identity hashes on app Views.
  2. Made `applyTheme` iterate live activity records in deterministic launch order (`sActivityLaunchOrder`, recorded when activity tokens are created/adopted), preserving the expected `Main`-before-`Second` relaunch order regardless of `ArrayMap` hash order.
- Verified `theme-backstack.yaml` passes 5/5 repeated runs after the fix, and passes in the full regression table; the scenario was not modified.

## Metro prerequisite

- Linked the shared Metro fixture cache into the worktree: `.cache/rn-0.81.4 -> /home/user/acos/.cache/rn-0.81.4` (same per-worktree symlink pattern as boot/fonts).
- Built `acos-netd` (`cargo build -p acos-netd`) so the network module can launch the relay, then ran `scenarios/metro-reload.yaml`: **pass** (12 steps).

## New fixture and scenario results

Final 12-scenario run on the fixed build (all outcomes as expected):

| Scenario | Result | Before compact | After compact | occluded_hidden |
|---|---|---:|---:|---:|
| `covered-screens.yaml` | pass | 5 | 2 | 4 |
| `negative/covered-screens-wrong.yaml` | fail as expected (`ELEMENT_OFFSCREEN`) | - | - | - |
| `covered-screens-overlays.yaml` | pass | 5 | 5 | 0 |
| `negative/covered-screens-overlays-wrong.yaml` | fail as expected (`ASSERTION_FAILED`) | - | - | - |
| `covered-screens-rounded-card.yaml` | pass (old: failed `ELEMENT_OFFSCREEN`) | - | - | - |
| `covered-screens-clip-parent.yaml` | pass (old: failed `ELEMENT_OFFSCREEN`) | - | - | - |
| `covered-screens-alpha-animation.yaml` | pass (old: failed `ELEMENT_OFFSCREEN`) | - | - | - |
| `covered-screens-surface.yaml` | pass (old: failed `ELEMENT_OFFSCREEN`) | - | - | - |
| `negative/covered-screens-stacked-close.yaml` | fail as expected (`ASSERTION_FAILED`; old wrongly passed) | - | - | - |
| `negative/covered-screens-stacked-close-state.yaml` | fail as expected (`ASSERTION_FAILED`; old wrongly passed) | - | - | - |
| `refapp-covered-screens.yaml` | pass (conservative: old Home visible) | 52 | 52 | 0 (old: 17 / 159) |
| `negative/refapp-covered-screens-wrong.yaml` | fail as expected (`ASSERTION_FAILED`) | - | - | - |

RefApp honest outcome under the strict drawable allowlist: `CompositeBackgroundDrawable` wraps RN `BackgroundDrawable`, whose `getOpacity()` is opaque but which is not provably rectangular-opaque per the review rule (it may carry border radius); the composite is therefore rejected. On the `Connect WaniKani` step the old Home remains visible: final compact visible nodes 52 (text/content_desc-bearing nodes included; matches the old 52 before count), `occluded_hidden:0`. The scenario asserts both the current step and old Home (`Daily streak`) visible; the negative asserts `assert_not_visible Daily streak` fails `ASSERTION_FAILED`. This is accepted conservative behavior; the old screen is no longer claimed hidden.

MCP check on the native fixture (`mode=covered`): default compact returned `node_count:2` (`Opaque cover`, `Covered Screens`) with `occluded_hidden:4`; `include_occluded:true` returned `node_count:5` with `Base screen`, `Covered target`, `Partial target` flagged `occluded:true`.

## Regression table (compact visible text/content_desc nodes)

Counts are from the scenario tree artifacts: **before** = visible text nodes ignoring `occluded`; **after** = visible non-occluded text nodes. `max` is over all tree artifacts of the run; `final` is the last artifact.

| Scenario | Status | max before → after | final before → after | max occluded nodes | Visible nodes changed? |
|---|---|---:|---:|---:|---|
| `back-layers.yaml` | pass | 8 → 8 | 0 → 0 | 0 | no |
| `back-layers-ime.yaml` | pass | 8 → 8 | 0 → 0 | 0 | no |
| `layer0-overlay-stack.yaml` | pass | 6 → 6 | 6 → 6 | 0 | no |
| `a11y-probe.yaml` | pass | 14 → 14 | 14 → 14 | 0 | no |
| `a11y-overlay-basic.yaml` | pass | 10 → 10 | 10 → 10 | 0 | no |
| `a11y-overlay-bad-token.yaml` | pass | 7 → 7 | 7 → 7 | 0 | no |
| `a11y-overlay-callback-too-large.yaml` | pass | 42 → 42 | 42 → 42 | 0 | no |
| `a11y-overlay-drag.yaml` | pass | 10 → 10 | 10 → 10 | 0 | no |
| `a11y-overlay-events.yaml` | pass | 12 → 12 | 10 → 10 | 0 | no |
| `a11y-overlay-filtered.yaml` | pass | 12 → 12 | 2 → 2 | 0 | no |
| `a11y-overlay-foreign-read.yaml` | pass | 10 → 10 | 10 → 10 | 0 | no |
| `a11y-overlay-large-tree.yaml` | pass | 52 → 52 | 42 → 42 | 0 | no |
| `a11y-overlay-screenshot.yaml` | pass | 12 → 12 | 2 → 2 | 0 | no |
| `a11y-overlay-second-service.yaml` | pass | n/a (no tree artifact) | n/a | n/a | no |
| `a11y-overlay-service-death.yaml` | pass | 12 → 12 | 10 → 10 | 0 | no |
| `a11y-overlay-too-large.yaml` | pass | 7 → 7 | 7 → 7 | 0 | no |
| `a11y-overlay-unbind.yaml` | pass | 12 → 12 | 10 → 10 | 0 | no |
| `multiwindow-split.yaml` | pass | 6 → 6 | 6 → 6 | 0 | no |
| `mproc3-two-process.yaml` | pass | 7 → 7 | 6 → 6 | 0 | no |
| `counter.yaml` | pass | 4 → 4 | 0 → 0 | 0 | no |
| `form-validation.yaml` | pass | 7 → 7 | 7 → 7 | 0 | no |
| `refapp-support.yaml` | pass | 40 → 40 | 31 → 31 | 3 (empty `b5.g` wrapper) | no |
| `modal-forward.yaml` | pass | 6 → 6 | 4 → 4 | 0 | no |
| `theme-backstack.yaml` | pass | 3 → 3 | 2 → 2 | 0 | no |
| `p11-dialog.yaml` | pass | 27 → 27 | 24 → 24 | 0 | no |
| `w15-dialog-menu.yaml` | pass | 5 → 5 | 5 → 5 | 0 | no |
| `w15-dialogs-menus.yaml` | pass | 7 → 7 | 7 → 7 | 0 | no |
| `w27-dialog-window.yaml` | pass | 9 → 9 | 5 → 5 | 0 | no |
| `w54-dialog-pixels.yaml` | pass | 7 → 7 | 7 → 7 | 0 | no |
| `refapp-bubble-overlay.yaml` | pass | 35 → 35 | 21 → 21 | 3 (empty `b5.g` wrapper) | no |
| `refapp-home.yaml` | pass | 35 → 35 | 27 → 27 | 3 (empty `b5.g` wrapper) | no |
| `refapp-tabs.yaml` | pass | 35 → 35 | 35 → 35 | 3 (empty `b5.g` wrapper) | no |
| `refapp-settings.yaml` | pass | 35 → 35 | 31 → 31 | 3 (empty `b5.g` wrapper) | no |
| `refapp-backstack.yaml` | pass | 35 → 35 | 27 → 27 | 3 (empty `b5.g` wrapper) | no |
| `metro-reload.yaml` | pass | 8 → 8 | 5 → 5 | 0 | no |
| `theme-multiwindow-split.yaml` | pass | 6 → 6 | 6 → 6 | 0 | no |

Explanations:

- No regression scenario changed any compact visible text/content_desc node. The RefApp RN scenarios carry 1–3 occluded nodes in some frames, all empty wrapper views (`class b5.g`, full-screen, no text/content_desc), so their visible compact counts are unchanged. `refapp-support` similarly has a single hidden empty `b5.g` wrapper on most frames.
- `back-layers`/`back-layers-ime`/`counter` final count is 0 because the scenario ends after the task finishes and the tree is empty; peak counts are unchanged.
- `theme-backstack` now passes deterministically with the activity-order fix above; 5/5 repeated runs passed before the full regression rerun.
- `metro-reload` passes after linking `.cache/rn-0.81.4` and building `acos-netd`.

## Verification run

- `cargo test -p acos-protocol -p acos-verify` (including updated `ui-tree.json` schema and scenario parse test) — pass.
- `cargo test -p acos-cli --bin acos` — pass (380 tests).
- `cargo test -p acos-mcp --lib` — pass (106 tests).
- `cargo test -p acos-art --lib` — pass (279 passed, 1 ignored).
- `cargo test -p acos-mcp --test docs --test guide --test documentation_args` — pass.
- `tools/verify/check-layout.sh` — pass.
- New scenarios + negative twins above, MCP `include_occluded` check, `theme-backstack` 5/5 repeated, and full 36-scenario regression table — pass as expected.
- Review round rerun: `cargo test -p acos-protocol -p acos-verify` (including new assertion unit tests) pass; `cargo test -p acos-art --lib` 279 passed, 1 ignored; `cargo test -p acos-cli --bin acos` 380 passed; `cargo test -p acos-mcp --test docs --test guide --test documentation_args` pass; `tools/verify/check-layout.sh` pass; all 12 covered-screen scenarios above pass/fail as expected; all 36 regression scenarios pass, including `theme-backstack`, `metro-reload` and all RefApp RN scenarios.
