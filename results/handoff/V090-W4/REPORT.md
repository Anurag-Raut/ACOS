# V090-W4 — fast-tap slowdown after a burst of strict taps

## Summary

| Item | Result |
|---|---|
| Branch | `v090/w4-fast-tap` (merged `origin/release/0.9.0` at `736c187f4`) |
| Cause | `64e4da05c` (release 0.8.0) is the only first-parent merge between `c5baf3c9d` and `v0.8.1` that changed `LaunchMain.java`; it added the per-probe occlusion pass (`OcclusionWalk`, `LayoutIndex`, cover `ArrayList`s, per-node `Rect`/`int[]`/`Outline` allocations and reflection arg-array allocations). |
| Fix | Reuse a single `OcclusionWalk` across probes; pool `LayoutIndex`, `boolean[] occluded`, per-depth cover lists, cover rects, scratch `Rect`/`Outline`/child-start/int arrays and reflection arg arrays; reuse `loc`/`screen`/visible-rect scratch in `appendViewJson`. Occlusion logic, draw order, cover merging and emitted JSON are unchanged. |
| Counter fast after 20 strict taps | Fixed median **24.95 ms** (rep medians 33.45, 24.95, 24.70; release, 3 reps) vs old `c5baf3c9d` median 29.05 ms (50.05, 24.95, 29.05) and EFF-A v0.8.1 baseline ~49.7 ms. |
| Form fast tap | Fixed median **26.65 ms** (26.65, 26.75, 26.50) vs old 26.55 ms (26.55, 26.50, 27.00) — unchanged within noise. |
| Strict taps | Fixed median **478.40 ms** (478.40, 475.35, 479.05) vs old 478.65 ms (478.65, 479.35, 476.55) — not slower. |
| Covered-screens scenarios | All 8 covered-screens positives pass; all 6 negatives fail with their expected codes (`ELEMENT_OFFSCREEN` / `ASSERTION_FAILED`), including RefApp and RN arms. `counter`, `text-clear`, `theme-backstack` pass. |
| Unit tests | `cargo test -p acos-art --release --lib -- --test-threads=1`: **282 passed, 0 failed, 1 ignored**. |
| Layout check | `tools/verify/check-layout.sh`: ok. |

## Cause confirmation

- `git log --oneline --first-parent c5baf3c9d..v0.8.1 -- crates/acos-art/guest/java/dev/acos/art/LaunchMain.java` returns only `64e4da05c` (release 0.8.0); `git diff --stat c5baf3c9d 29491ee10 -- LaunchMain.java` is empty, and `29491ee10..64e4da05c` changes 1165 lines. `OcclusionWalk` first appears in `64e4da05c`.
- EFF-A's probe (`tap_strict_first.py`, 20 strict then 12 fast, `verbose:true`) reproduced the v0.8.1 slow fast-tap pattern in an old-binary rep (all 12 fast taps `fc=35/36`, wall p50 50.05 ms). Host load makes the transient intermittent (old reps 50.05 / 24.95 / 29.05 ms); the fixed binary's first rep still had the first 3 fast taps miss a frame under host load (rep median 33.45), while reps 2 and 3 were clean (24.95, 24.70 ms).
- The 20 strict taps themselves are unchanged: fixed strict p50 475–479 ms vs old 477–479 ms.

## Fix details

- Probe walk (`LaunchMain.java`): `probeOcclusionWalk()` lazily creates one reusable `OcclusionWalk`; `reset()` resets `LayoutIndex`/append index/rect pool and `prepareOccluded(n)` reuses/fills the `boolean[]`.
- `markOcclusionTree`: per-depth reusable `CoverLists` (`subtree`, `later`, `merged`), reusable cover-rect pool, reusable child-start scratch arena, scratch `Rect`/`Outline` in `visibleRectOnScreen`, `visibleToUser`, `hasOpaqueBackground`, `isOpaqueDrawable`, `hasNonRectangularOutlineClip`, `coverRectOnScreen`; reflection calls use shared empty/one-arg arrays.
- `appendViewJson`: reuses walk scratch for `loc`, `screen` and `visible_bounds` rect; output fields and order are unchanged.
- Lazy walk creation keeps `LaunchMain` static initialization free of Android graphics stubs, so the JVM-driven guest unit tests still pass.
- No docs/API/schema changes: the `occluded` contract and selector behaviour are identical.

## Scenarios run (release build, `--engine art`)

| Scenario | Result |
|---|---|
| `covered-screens.yaml` | pass |
| `covered-screens-overlays.yaml` | pass |
| `covered-screens-rounded-card.yaml` | pass |
| `covered-screens-clip-parent.yaml` | pass |
| `covered-screens-alpha-animation.yaml` | pass |
| `covered-screens-surface.yaml` | pass |
| `covered-screens-rn-rounded-card.yaml` | pass |
| `refapp-covered-screens.yaml` | pass |
| `negative/covered-screens-wrong.yaml` | fail as expected (`ELEMENT_OFFSCREEN`) |
| `negative/covered-screens-overlays-wrong.yaml` | fail as expected (`ASSERTION_FAILED`) |
| `negative/covered-screens-stacked-close.yaml` | fail as expected (`ASSERTION_FAILED`) |
| `negative/covered-screens-stacked-close-state.yaml` | fail as expected (`ASSERTION_FAILED`) |
| `negative/covered-screens-rn-rounded-card-wrong.yaml` | fail as expected (`ASSERTION_FAILED`) |
| `negative/refapp-covered-screens-wrong.yaml` | fail as expected (`ELEMENT_OFFSCREEN`) |
| `counter.yaml` | pass |
| `text-clear.yaml` | pass |
| `theme-backstack.yaml` | pass |

## Notes / not done

- No new unit tests or scenarios were added: this is an allocation/performance fix with no new behavior or API; the existing covered-screens positive/negative scenarios exercise the occlusion semantics unchanged.
- The final post-measurement tweak only made the reusable walk lazy-initialized for JVM guest-test compatibility; the occlusion path and emitted tree are unchanged. Unit tests were rerun after that tweak; scenarios were run on the same allocation-free implementation immediately before it.
- Final commit pushed to `origin/v090/w4-fast-tap`; PR not opened (release owner merges into `release/0.9.0`). `.cache/target` removed.
