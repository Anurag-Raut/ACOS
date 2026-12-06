# MULTIWIN4 — freeform task bounds (`WINDOWING_MODE_FREEFORM = 5`)

Slice 4 of `docs/MULTIWINDOW_PLAN.md`, one PR from `main` `77f50a6d8`.

## What changed

- `acos-wm`: `DisplaySpec::validate_freeform_bounds` (empty, inverted, off-display,
  and smaller than `MIN_FREEFORM_TASK_DP` = 220dp, AOSP
  `default_minimal_size_resizable_task`, are rejected). A freeform `TaskRecord` keeps
  `appBounds == bounds`. `merged_configuration_for_task` sets `smallestScreenWidthDp`
  to `min(screenWidthDp, screenHeightDp)` and works out `orientation` from the task
  aspect, following AOSP `TaskFragment.computeConfigResourceOverrides` for floating
  tasks. Split still inherits the display values.
- `multiwindow` module: new `enter_freeform` and `move_resize` ops with closed argument
  keys. `exit` and `status` now handle freeform. Freeform and split refuse each other.
  `resize` refuses while freeform is active. `detach` restores fullscreen. Activities
  that are not resizable, and aliases that point at them, get
  `UNSUPPORTED_ACTIVITY_NOT_RESIZABLE`.
- Guest `LaunchMain.applyWindow`: `WINDOW 5 …` sets `smallestScreenWidthDp` and
  `orientation` in the override `Configuration`. The relaunch decision adds those
  bits only when the activity's current values change.
- Rotation: the existing `multi_window_active` guard also refuses rotation while
  freeform is active. Only the message text changed.
- Fixture `two-activity`: `MainActivity` now declares
  `smallestScreenSize|screenLayout` and prints `sw=<smallestScreenWidthDp>`. The
  `mw_state` strings in the three split scenarios gained `sw=411`.

## Verification (this branch)

| check | result |
|---|---|
| `cargo test -p acos-wm --lib` | 87 passed |
| `cargo test -p acos-services --lib multiwindow` | 3 passed |
| `cargo test -p acos-services --test multiwindow_module --test modules_doc --test module_kit` | 19 + 2 + 25 passed |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | 1 + 4 + 14 passed |
| `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-protocol --test scenarios --test services_block` | 10 + 3 passed |
| `cargo test -p acos-art --lib` | 266 passed (needs a short `TMPDIR`, because the logd socket path length limit fails under a long worktree path) |
| `scenarios/multiwindow-freeform.yaml` (`--engine art`) | **pass**, 28/28 steps |
| `scenarios/negative/multiwindow-freeform-wrong.yaml` | **fail** as required: step 4 `ASSERTION_FAILED`, got `mw=true isInMW=true dp=229x305 sw=229 mw_cb=1` |
| `scenarios/multiwindow-split.yaml` | pass |
| `scenarios/multiwindow-two-activity.yaml` | pass |
| `scenarios/negative/multiwindow-split-wrong.yaml` | fail as required (`[42,612][1038,1158]`) |

Key numbers on the 1080×2400 / 420 dpi display:

| state | bounds | dp | sw | `mw_state` bounds |
|---|---|---|---|---|
| fullscreen | `[0,0,1080,2400]` | 411×914 | 411 | `[42,612,1038,2295]` |
| freeform | `[120,200,720,1000]` | 229×305 | 229 | `[162,684,678,958]` |
| after `move_resize` | `[240,500,960,1500]` | 274×381 | 274 | `[282,984,918,1458]` |

Real-ART logcat sequence: `onMultiWindowModeChanged inMW=true … dp=229x305`, then
`onConfigurationChanged count=2 … sw=229`, `splitTap taps=1`,
`onConfigurationChanged count=3 … dp=274x381 sw=274`, `splitTap taps=2`,
`onMultiWindowModeChanged inMW=false … dp=411x914`, and
`onConfigurationChanged count=4 … sw=411`.

## Known limits

- `SizeConfigurationBuckets` filtering is not modelled, and neither is a freeform
  `screenLayout` recompute. Both inherit the display values.
- The `main_split` tap counter is cut off in a 600 px window, so the freeform taps
  are checked on the tree and the log (`expect_change: false`), not on pixels.
