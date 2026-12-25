# W-FEEDBACK-CHECKS — Part A items 8–9 and Part B live checks

## Summary

| Item | Result | Evidence |
|---|---|---|
| A8 positional swipe | Works; partial or mixed coordinates refuse `INVALID_ARGUMENT` field `coordinates` | Live `session swipe 900 1241 200 1241` opened Row 1; negative twins refused |
| A9 `same_as_previous` | Works; true on repeated identical screenshot, false on first and after screen change | Live `observe --screenshot`: false / true / false at top level and inside `screenshot` |
| B1 System.out / System.err | Reach logs; `--min-priority V` shows both; default W view hides INFO `System.out` | Live logs showed `I System.out`, `W System.err`, and `I FbLab` lines |
| B2 Tap during fade-out | Expected AOSP behaviour: fading overlay is still visible/clickable and receives the tap; selector tap refuses | Coordinate tap hit full-screen fading overlay and logged `overlay_clicked`; selector tap refused `ELEMENT_OFFSCREEN`; after fade `Under fade` logged `under_clicked` |
| B3 Two swipes on swipe rows | Both rows open; no click or Activity start | Both swipes logged `row1_open` / `row2_open` with `dx=-700`; tree showed `Row 1 opened`, `Row 2 opened` |
| B4 Swipe inside scroll dialog | Dialog scrolls | Logged `dialog_scrolled y=...`; visible lines moved from 1–16 to 14–29 |
| B5 Screenshot during long swipe | Screenshot waits for the swipe to finish | 6 s swipe; screenshot sent at +1.0 s returned at +6.12 s with server `wall_ms: 13`; exact cause below |
| B6 Observe after screen change | No empty or stale tree with `settled: true` in 32 tries | 12 `Change screen` + 10 `Open detail` + 10 earlier runs; tree matched PNG and `frame_seq` matched `screenshot.frame_seq` |

Branch: `v0110/feedback-checks` (base `v0110/integration` `f142821eb`).
Commits: `a6529494d`, `5cd165064`, `1c5c8151b`. Nothing pushed.

## Part A changes

### Item 8 — positional `session swipe X1 Y1 X2 Y2`

`SessionSwipeArgs` now accepts positional `X1 Y1 X2 Y2` beside the existing flag form.
Partial positionals or mixing positionals with flag points return `INVALID_ARGUMENT`
with field `coordinates`. Docs: `docs/AGENT_GUIDE.md`.

Live proof:
- `session swipe 900 1241 200 1241 --session s_cli --json` opened Row 1 (`Row 1 opened`, log `row1_open dx=-700.0`).
- The same positional form opened Row 2 (`Row 2 opened`, log `row2_open dx=-700.0`).
- Negative twins:
  - `session swipe 900 1241 200` -> `INVALID_ARGUMENT`, field `coordinates`.
  - `session swipe 900 1241 200 1241 --to-x 100` -> `INVALID_ARGUMENT`, field `coordinates`.

### Item 9 — `observe --screenshot` `same_as_previous`

The session stores the MD5 of the last screenshot it wrote and compares the existing
frame MD5. The reply sets `result.same_as_previous` and
`result.screenshot.same_as_previous`. No new hash was added. Docs: `docs/MCP.md`.

Live proof on one session:
1. First screenshot: `same_as_previous: false` (top and nested), `md5: 615454bbfc1fc354271b886e2a265daa`, `frame_seq: 110`.
2. Repeated screenshot: `same_as_previous: true` (top and nested), same `md5`, `frame_seq: 111`.
3. After `Change screen`: `same_as_previous: false` (top and nested), `md5: 441bbc22d5705154f29a2558666f0fef`, `frame_seq: 113`.

## Part B live checks

The fixture is `fixtures/apps/feedback-lab` (committed with `build_apk feedback-lab`
in `tools/build/build-apps.sh`). It has a marker write to stdout, stderr and logcat,
a full-screen fading overlay above a button, two horizontal swipe rows, a scrolling
dialog, a screen replacement button, and a second Activity.

### B1 — System.out / System.err

Result: both reach the log. With `session logs --min-priority V --json` the session
showed:
- `I System.out FBLAB_STDOUT onCreate line`
- `W System.err FBLAB_STDERR onCreate line`
- `I FbLab FBLAB_LOGCAT onCreate line`

The default `session logs` view uses priority W and hides the INFO `System.out` line;
`--min-priority V` shows both streams. AOSP `RuntimeInit.redirectLogStreams()`
(`base/core/java/com/android/internal/os/RuntimeInit.java`) maps `System.out` to
`Log.INFO` tag `"System.out"` and `System.err` to `Log.WARN` tag `"System.err"`.
ACOS `LaunchMain.installRuntimeDiagnostics()` does the same. No fix.

### B2 — Tap during a fade-out overlay

Result: expected AOSP behaviour, no false tap on the covered button.
- During the 3 s alpha fade, coordinate tap at `(540, 608)` returned target consumer
  `android.view.View` bounds `[0,275][1080,2337]` (the fading overlay), `handled: true`,
  and logged `overlay_clicked`.
- Selector tap `--text "Under fade"` during the fade failed `ELEMENT_OFFSCREEN`
  (`matches only a node that is not visible to the user`), and delivered no tap.
- After the fade ended, the same selector tap hit `Under fade` and logged `under_clicked`.

AOSP `ViewGroup.dispatchTouchEvent` skips only children where
`child.canReceivePointerEvents()` is false; `View.canReceivePointerEvents()` returns
`(mViewFlags & VISIBILITY_MASK) == VISIBLE || getAnimation() != null`. An alpha fade
keeps the view VISIBLE and clickable until the fixture sets it GONE at the end.
Note: the selector refusal wording says "not visible" even though the node is covered
by a later sibling; the tap is correctly refused.

### B3 — Two horizontal swipes on swipe rows

Result: both rows open, no click or Activity start.
- Row 1 `(900,1241) -> (200,1241)`: `row1_open dx=-700.0`, tree text changed to `Row 1 opened`.
- Row 2 `(900,1477) -> (200,1477)`: `row2_open dx=-700.0`, tree text changed to `Row 2 opened`.
- No `row*_click`, `row*_performClick`, or `detail_opened` log appeared.

### B4 — Swipe inside a scrolling dialog

Result: the dialog scrolls. After tapping `Show scroll dialog`, the dialog showed
`Dialog line 1` through `Dialog line 16`. Swipe `(540,1900) -> (540,700)` inside the
dialog produced `dialog_scrolled y=...` (up to `y=1767`) and the visible tree moved to
`Dialog line 14` through `Dialog line 29`.

### B5 — Screenshot during a long swipe

Result: a screenshot cannot be taken while a long swipe runs; the request waits for the
swipe to finish.
- A 6000 ms swipe started at `t0`; `session observe --screenshot` started at `t0 + 1.0 s`.
- The swipe finished at `t0 + 6.065 s`; the screenshot request returned at `t0 + 6.12 s`
  with server `wall_ms: 13`, captured after the swipe ended.
- Cause: `acos-art` `interactive_serve` has one event loop for stdin commands
  (`crates/acos-art/src/launch.rs`). The swipe handler calls
  `live.input.swipe(...)`; `InputDispatch::publish_swipe`
  (`crates/acos-services/src/input_dispatch.rs`) paces every sample with
  `thread::sleep(scheduled - now)` for the full duration, then waits for settle before
  the loop reads the next command. The screenshot command is queued behind it.
- Fix size: not small. It needs concurrent command handling or a separate capture path
  with defined ordering; reported instead of changed.

### B6 — Observe directly after a screen change

Result: not reproduced. No empty tree and no tree older than the PNG with
`settled: true`.
- Tried 32 times: 12 `Change screen` runs (alternating fast and strict tap settle),
  10 `Open detail` runs (alternating fast and strict), plus 10 earlier runs.
- Each `observe --tree --screenshot` returned `status: pass`, `settle.settled: true`,
  non-empty tree, and `frame.frame_seq == screenshot.frame_seq`.
- For `Change screen`, the PNG corner pixel was `(200,230,255)` and the tree contained
  `Screen B 1`; the previous screen PNG was grey `(240,240,240)` with `feedback-lab ready`.
- For `Open detail`, the tree was `DetailActivity` with `Detail null` and the PNG was
  the Detail background `(240,240,243)`.
- `observe_tree` captures the tree and pixels in one `tree_with_settle_pixels` request
  (`crates/acos-cli/src/engine/serve.rs`), so the reply binds one traversal.

## Tests and checks

| Command | Result |
|---|---|
| `cargo test -j 8 -p acos-cli --bin acos -- session_swipe_omits_duration_when_unset_and_rejects_partial_points observe_screenshot_reports_same_as_previous_from_frame_hash` | 2 passed |
| `cargo test -j 8 -p acos-mcp --test docs --test guide --test documentation_args` | 19 passed (1 + 14 + 4) |
| `cargo test -j 8 -p acos-services --test modules_doc` | 2 passed |
| `ACOS_BUILD_ONLY=feedback-lab tools/build/build-apps.sh` | APK built and signed, 16787 bytes |
| `tools/verify/check-layout.sh` | ok (`check-private: ok`, `check-layout: ok`) |
| `git diff --check` | ok |

## Not run

- No full workspace test suite, no full scenario suite.
- No code change for Part B checks; B5 is a documented limitation and B2's selector
  wording is noted only.

## Cost when unused

- A8 adds no runtime cost.
- A9 adds one `Option<String>` per session and one MD5 string compare per screenshot
  reply; no new thread, process, frame capture or hash.
- Fixture `feedback-lab` is build-only and not part of the product runtime.
