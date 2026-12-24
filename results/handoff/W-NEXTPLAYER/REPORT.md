# W-NEXTPLAYER: Next Player freezes after opening a video

## Summary

| Item | State | Evidence |
|---|---|---|
| Branch / base | `v0110/next-player` / `32513971bf6a73e0d0697ca30d75aafd0115710e` | `git merge-base` |
| Product head | `5ad9f18a6` (report commit follows) | `git log` |
| Root cause | App-requested rotation to landscape exposed two C1 defects | live trace |
| Defect 1 | C1 display viewport stayed portrait after WMS rotated to 2400x1080 | live probe 9 |
| Defect 2 | Old portrait BLAST carrier stayed composited under the new landscape UI | live probe 9 |
| Media / audio / AMS | Not the cause: no pause, focus loss, noisy broadcast, surface loss, or lifecycle stop | probes 4 to 9 |
| Fix | Sync C1 display geometry after rotation; retire old BLAST carrier and reparent its children | unit + live |
| Scenario | Positive `rotated-frame-viewport` passes; negative twin fails with `ASSERTION_FAILED` | live verify |
| Live proof | 34 s Next Player run: 2400x1080 frame, live video, controls, audio playing, natural end at 30 s | probe 12 |
| Not run | Full workspace test, full scenario matrix, isolated metrics, push | n/a |
| Residual | Detached `SurfaceView...(BLAST)` layer stays root-level after PlayerActivity finish; covered by MainActivity | risk |

## Root cause

Next Player requests landscape when it opens a video. The framework applies the
rotation in place: `relaunch=false`, `handled=0xff3`,
`panel=2400x1080`. Log proof:
`.cache/evidence/p12/launcher.stderr.log:2292`.

Two C1 defects followed:

1. **C1 display viewport stayed portrait.** `WmsState::rotate` changed the WMS
   display, but `SurfaceState.display` and `SurfaceComposerService` kept the
   portrait `1080x2400` descriptor. The compositor viewport and
   `getDisplayState` therefore stayed portrait while the app drew in the
   rotated coordinate space.
2. **A stale BLAST carrier stayed composited.** AOSP
   `ViewRootImpl.updateBlastSurfaceIfNeeded` creates a new `bbq-wrapper` child
   on relayout when `SurfaceControl.isSameSurface` sees a different handle
   object. The old portrait carrier kept its buffer as a sibling under the
   window parent and was drawn under the new landscape UI. Destroying the old
   carrier with `destroy_layer_tree` also killed its live `Bounds` and
   `SurfaceView` children, which was worse.

The app did not pause playback. Probes 4 to 9 ruled out MediaSession,
MediaController, audio focus, `ACTION_AUDIO_BECOMING_NOISY`, lifecycle
overrides, PiP, wake lock, screen state, surface loss, refused binder calls,
and AMS `start_activity`. Probe 12 audio samples stayed `playing` with
`read_errors: 0` until the player naturally released the track near 30 s.

## Fix

- `crates/acos-services/src/surface_client.rs`
  - Add `SurfaceState::display()` and `set_display_geometry`.
  - Compose with the current rotated display viewport.
  - Extract `drop_layer_record` for one layer record, buffer release, stats,
    tombstone, and handle-pool return.
  - Add `is_surface_carrier` and `retire_superseded_surface_siblings`. When a
    newest BLAST carrier is stored, older sibling carriers under the same
    parent reparent their children to the newest carrier. Only the old carrier
    record and its stale buffer/fds are dropped.
- `crates/acos-services/src/compositor_client.rs`
  - `SurfaceComposerService` reads display state from `SurfaceState` instead
    of a boot-time `DisplayDescriptor` copy.
- `crates/acos-art/src/launch.rs`
  - Add `sync_compositor_display` and call it after `wms.rotate` and on
    `restore_rotate_geometry`.
- `crates/acos-services/tests/relayout_layer_release.rs`
  - Add tests for older BLAST retirement, child reparenting, and rotated
    display geometry and `getDisplayState`.

The fix has no app-specific branch. The change is in C1 and the shared ART
rotation path.

## Scenario

`scenarios/rotated-frame-viewport.yaml` launches `counter.apk`, rotates to
landscape, asserts the landscape Increment bounds, and asserts the SHA-256 of
the left `1080x1080` region of the `2400x1080` frame
(`0624aff5...79dee`). A portrait `1080x2400` frame gives a different crop and
hash.

`scenarios/negative/rotated-frame-viewport-wrong.yaml` asserts the full
portrait region `[0,0,1080,2400]` after the same rotation. It must fail with
`ASSERTION_FAILED` because the frame is `2400x1080`.

## Live proof

Private slice `v0110-nextplayer`, release binaries built from this branch,
34 s run with `dev.anilbeesetti.nextplayer_78.apk`:

- Rotation marker:
  `ACOSLAUNCH MARK rotate rotation=1 relaunch=false via=handleActivityConfigurationChanged handled=0xff3 activity=...PlayerActivity panel=2400x1080`.
- Composite trace: `ACOSC1 composite 2400x1080 origin=(0,0)` with live
  `SurfaceView...PlayerActivity](BLAST)` layer 15 and landscape
  `bbq-wrapper` layer 21 (`launcher.stderr.log:2557`).
- Screenshots: `s2.png` (player controls), `s5.png` and `s10.png` (live video),
  all `2400x1080`. After PlayerActivity finish, `s30.png` and `s33.png` show the
  MainActivity file list and match the earlier list frame.
- Audio samples: 69,759 frames at 1 s, 606,349 at 10 s, 1,362,608 at 25 s, all
  `playing`; `released` at 1,440,768 frames near 28 s, `read_errors: 0`.
- No ignored transactions, composite refusals, panic, or fatal log.

Scenario runs on the ART engine:

- Positive: `status: pass`, exit 0, frame 4 is `2400x1080`.
- Negative: `status: fail`, `ASSERTION_FAILED`, exit 1.

## Tests run

| Command | Result |
|---|---|
| `cargo test -j 8 -p acos-services --test relayout_layer_release` | 6 passed, 0 failed |
| `cargo test -j 8 -p acos-mcp --test docs --test guide --test documentation_args` | 1 + 14 + 4 passed, 0 failed |
| `cargo test -j 8 -p acos-services --test modules_doc` | 2 passed, 0 failed |
| `acos verify scenarios/rotated-frame-viewport.yaml --engine art` | pass |
| `acos verify scenarios/negative/rotated-frame-viewport-wrong.yaml --engine art` | expected `ASSERTION_FAILED` |
| `tools/verify/check-layout.sh` | clean |
| `git diff --check` | clean |

## Not run

- No full workspace test and no full scenario matrix.
- No isolated metrics runner.
- The positive scenario was not run against a rebuilt pre-fix binary. The unit
  test covers the old portrait viewport, and the negative twin covers the
  expected portrait-region failure.
- No push and no PR.

## Remaining and risks

- After PlayerActivity finishes, its detached `SurfaceView...(BLAST)` layer 15
  remains root-level with `parent=None` and a retained 256x256 video buffer
  (`launcher.stderr.log:13532`). MainActivity layer 25 covers it and the final
  frames match the list. This is pre-existing non-window reparent-null detach
  behavior, outside this fix.
- Retirement runs only when a newer sibling carrier stores a buffer. It scans
  sibling carriers under one parent, so cost grows with the number of stale
  carrier siblings, not the whole session.
- The scenario hash is tied to the counter fixture rendering for the API 34
  reference profile, like other hash assertions in `scenarios/`.
- No new process, thread, or guest class. When no rotation or BLAST relayout
  occurs, the paths do almost no work. No shared sysroot change.

## Files changed

- `crates/acos-art/src/launch.rs`
- `crates/acos-services/src/compositor_client.rs`
- `crates/acos-services/src/surface_client.rs`
- `crates/acos-services/tests/relayout_layer_release.rs`
- `scenarios/rotated-frame-viewport.yaml`
- `scenarios/negative/rotated-frame-viewport-wrong.yaml`
- `results/handoff/W-NEXTPLAYER/REPORT.md`
