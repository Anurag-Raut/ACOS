# SETTLE-INPUT — settle and input parity (v0.8.0 PR6)

Branch: `v080/settle-input` (based on `origin/release/0.8.0`).

## Summary

| Item | Result | What changed |
|---|---|---|
| B3 settle parity | PASS | `acos_text`, `acos_swipe`, `acos_key` schemas accept `settle` + `settle_timeout_ms`; scenario `capture` accepts and applies `settle`/`settle_timeout_ms`; CLI `acos session tap\|text\|swipe\|key\|long-press --settle`; unknown modes are `INVALID_ARGUMENT` (YAML: `INVALID_SCENARIO`). |
| D1 strict settle timeout | PASS | Strict timeout after a delivered input stays `TIMEOUT`; error now carries `handled`, `state_changed`, `first_change_ms`, `acks` (also under `details.delivery`) and a hint saying the input landed and suggesting `acos_observe_tree` / `settle: "content"`. |
| E4 long_press | PASS | Real `Down` → hold `duration_ms` (default 600 ms) → `Up` on the live input channel, with target by selector or x/y; MCP `acos_action {kind:"long_press"}`, scenario `long_press`, CLI `acos session long-press`; fixture `touch-probe` gained an `OnLongClickListener` (`longclick` → `longclick_status`). |
| B7 no-op swipe | PASS | `state_changed` is compared from the pre/post frame+tree identity for strict and content inputs (content settle recomputes after the bound frame; guest fast verdict only applies in fast mode). No-op swipe reports `state_changed: false`. |
| Tests / scenarios | PASS | Unit tests, MCP stdio checks (19/19), new positive + negative scenarios, and regression scenarios all pass (see table). |

## Implementation notes

- `InputDispatch::inject_long_press` / `InputHost::long_press` publish `ACTION_DOWN`, sleep for the hold duration, then `ACTION_UP` at the same point with matching timestamps; `acos-art` dispatches `long_press` through the same live input path as `tap`/`swipe`, including split-focus handoff and settle/ack evidence.
- Scenario `capture` uses an `ObservationScope(Content)` when `settle: content` is requested and `ArtSession::capture` allows the explicitly requested content-bound frame; that frame still records `pixel_evidence: false` and never backs `assert_region`/`assert_screenshot` (`content_settle_pixel`). `settle: fast` on `capture` is rejected at validation.
- CLI `session swipe` and `session long-press` were added alongside `--settle` on existing `session tap/text/key`. Long-press forwards to the daemon's `acos_action` with `kind:"long_press"`; selector fields and `duration_ms` are preserved.
- `settle_timeout_envelope` keeps `status: timeout`, `error.code: TIMEOUT`, and now exposes `details.delivery` plus top-level `handled`, `state_changed`, `first_change_ms`, `acks`.
- `ArtSession::input_command_inner` excludes cookie-cutter guest fast `state_changed` from content settle and recomputes the before/after frame+tree comparison at the final bound frame.

## Verification run

| Check | Result |
|---|---|
| `cargo test -p acos-protocol --lib` | 108 passed |
| `cargo test -p acos-services --lib` | 441 passed |
| `cargo test -p acos-services --test modules_doc` | 2 passed |
| `cargo test -p acos-verify --lib` | 226 passed |
| `cargo test -p acos-cli --bin acos` | 349 passed |
| `cargo test -p acos-art --lib` | 271 passed, 1 ignored |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | 19 passed |
| `cargo test -p acos-mcp` (with `ACOS_ALLOW_ART_SKIP=1`; Flutter prereq absent in this worktree) | all runnable passed |
| `tools/verify/check-layout.sh` | ok |
| MCP stdio real-ART checks (`acos_text`/`acos_swipe` settle content + unknown mode, `acos_action` long_press, longclick status) | 19/19 passed |

### New scenarios

| Scenario | Expected | Actual |
|---|---|---|
| `scenarios/long-press.yaml` | pass | pass |
| `scenarios/negative/long-press-wrong-target.yaml` | fail / `ASSERTION_FAILED` | fail / `ASSERTION_FAILED` |
| `scenarios/capture-settle-content.yaml` | pass | pass (capture step settle mode `content`) |
| `scenarios/negative/capture-settle-content-pixel.yaml` | fail / `ASSERTION_FAILED` / `content_settle_pixel` | fail as expected |
| `scenarios/swipe-noop.yaml` | pass | pass |
| `scenarios/negative/swipe-noop-expect-change.yaml` | fail / `ASSERTION_FAILED` / `expect_change` | fail as expected |
| `scenarios/negative/settle-timeout-delivery.yaml` | non_pass / `TIMEOUT` | timeout as expected |

### Regression scenarios

| Scenario | Result |
|---|---|
| `scenarios/counter.yaml` | pass |
| `scenarios/form-validation.yaml` | pass |
| `scenarios/touchdisp-gesture.yaml` | pass |
| `scenarios/w15-list-scroll.yaml` | pass |
| `scenarios/rel3s-refapp-scroll.yaml` | pass |
| `scenarios/hello-views.yaml` | pass |
| `scenarios/a11y-overlay-drag.yaml` | pass |

## Notes / limitations

- `capture {settle: fast}` is rejected at scenario validation because a fast frame is navigation-only and cannot back pixels; `capture {settle: content}` is honored explicitly and records `pixel_evidence: false`.
- Flutter integration tests that need `.cache/flutter-1/lib-x86_64/libflutter.so` were skipped/counted via `ACOS_ALLOW_ART_SKIP=1` in this worktree; no Flutter code was changed.
- `docs/MCP.md` generated tool table was regenerated unchanged; `docs/AGENT_GUIDE.md`, `docs/AGENT_API.md` and MCP descriptors were updated for the new behavior.
- No PR opened (per brief); branch pushed for the lead to merge into `release/0.8.0`.
