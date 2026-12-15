# COVERED-SCREENS (A2) — covered-screen occlusion

## Summary

| Item | Result |
|---|---|
| Branch | `v080/covered-screens` |
| A2 bug | Warm-mounted old RN screen mixed into compact tree / selectors / content settle |
| Fix | Guest marks a node `occluded` only when a later-drawn opaque sibling subtree fully covers it; host excludes occluded nodes from compact tree, selectors and content-settle hash |
| New reply fields | raw tree node `occluded: true`; tree metadata `occluded_hidden`; opt-in `acos_observe_tree {include_occluded:true}` returns occluded nodes flagged |
| New tests | fixture `covered-screens` (opaque cover, translucent + partial sheet), RefApp fresh onboarding; 3 positive scenarios + 3 negative twins; unit tests in protocol/verify/serve |
| Regression table | 36/36 pass, including `theme-backstack` (5/5 repeated runs) and `metro-reload` |
| Docs / schemas | `docs/AGENT_GUIDE.md` workflow topic updated; generated `crates/acos-protocol/schema/ui-tree.json` refreshed |

## AOSP reference and ACOS extension

- `frameworks/base/core/java/android/view/View.java:11477` `isVisibleToUser(Rect)` checks attachment/window visibility, VISIBLE + alpha/transitionAlpha ancestors, and a non-empty `getGlobalVisibleRect`. It does **not** consider a later-drawn sibling covering the view.
- `frameworks/base/core/java/android/view/AccessibilityInteractionController.java:965` `adjustIsVisibleToUserIfNeeded` only rejects nodes outside an interactive `Region`; it does not inspect sibling draw order or opacity.
- ACOS keeps `visible` (framework geometry/a11y visibility) and `occluded` separate, and goes further only with a strict positive proof: a covering sibling subtree must be later in real draw order (`getChildDrawingOrder` + Z/elevation stable sort), have effective alpha 1 through the root chain, have an opaque background (`Drawable.getOpacity() == PixelFormat.OPAQUE`, drawable alpha 255, and ColorDrawable color alpha 255), and after `getGlobalVisibleRect` clipping/transforms plus explicit ancestor `clipChildren`/`clipToPadding`/clip-bounds clipping fully contain the target's visible rect. Transformed covering views (`Matrix` non-identity) and `clipToOutline` covers are skipped to avoid false negatives. Transparent wrappers, translucent overlays and partial sheets do not satisfy containment/opacity and never hide the target.

## Behaviour

- Guest (`LaunchMain.java`): precomputes per-root occluded views and writes `"occluded":true` on raw nodes (View nodes and virtual WebView children inherit host occlusion). Raw nodes stay in the full tree. The occlusion state uses reference-equality `ViewSet`/`CoverCache` containers (no `IdentityHashMap`/`System.identityHashCode`) so probes do not perturb the app's identity-hash sequence.
- Protocol (`ui.rs`): `UiNode.occluded`; selectors skip occluded nodes unless `include_invisible`; `text_lines`, focused-node lookup and hit-testing skip occluded nodes.
- Reply (`reply.rs`, `serve.rs`): compact tree omits occluded nodes by default; `compact_nodes_with(_, true)` includes them flagged; `occluded_hidden` is emitted in tree metadata and preserved through compact shaping; `include_occluded:true` is accepted by `acos_observe_tree` and wired through shaping. No text/bounds dedupe was added.
- Verify (`settle.rs`): `content_signature` hashes only non-occluded nodes (occluded subtrees are spliced out); `assert_not_visible`/`assert_state visible:false` treat occluded nodes as not user-visible.

## Root cause and fix for the `theme-backstack` regression

- Compared the base `e18b3bc2d` and branch runs step by step: both use strict settle (`strict-event`), all step settle records match, and `theme-backstack` trees contain zero occluded nodes, so content-settle hashing and selector skipping were not the cause.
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

| Scenario | Result | Before compact | After compact | occluded_hidden |
|---|---|---:|---:|---:|
| `covered-screens.yaml` | pass | 5 | 2 | 4 |
| `negative/covered-screens-wrong.yaml` | fail as expected (`ELEMENT_OFFSCREEN`) | - | - | - |
| `covered-screens-overlays.yaml` | pass | 5 | 5 | 0 |
| `negative/covered-screens-overlays-wrong.yaml` | fail as expected (`ASSERTION_FAILED`) | - | - | - |
| `refapp-covered-screens.yaml` | pass | 52 | 17 | 159 |
| `negative/refapp-covered-screens-wrong.yaml` | fail as expected (`ELEMENT_OFFSCREEN`) | - | - | - |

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
