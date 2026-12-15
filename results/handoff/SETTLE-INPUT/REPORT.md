# SETTLE-INPUT — settle and input parity (v0.8.0 PR6)

Branch: `v080/settle-input` (merged up to `origin/release/0.8.0` `0d3176fd5`).

## Summary

| Item | Status | Fix / test |
|---|---|---|
| B3 settle parity | done | `acos_text`/`acos_swipe`/`acos_key` schemas publish `settle` + `settle_timeout_ms`; scenario `capture` accepts and applies `settle` (`strict`/`content`, `fast` rejected) + `settle_timeout_ms`; CLI `session tap\|text\|swipe\|key\|long-press --settle`; unknown live mode is `INVALID_ARGUMENT`, YAML is `INVALID_SCENARIO`. |
| D1 strict timeout evidence | done | `TIMEOUT` stays non-pass; top-level `details.handled/state_changed/first_change_ms/acks` plus `details.delivery`; hint says the input landed and suggests re-observing or `settle: "content"`. Live-channel test `swipe_strict_settle_timeout_is_not_a_pass_on_the_live_channel`. |
| E4 long_press | done | `Down` → hold `duration_ms` (default 600 ms) → `Up` on the live input path, by selector or x/y; MCP `acos_action`, scenario `long_press`, CLI `session long-press`; `touch-probe` fixture has an `OnLongClickListener`; 100 ms hold does not fire. |
| B7 state_changed honesty | done | Content mode compares `content_signature` only (excludes animated bounds/pixels); strict compares pixel md5 + full tree signature; fast uses guest tree-change verdict; missing baseline never claims a change; recovery path recomputes; window-removal evidence is OR-preserved; `request_tree_params` clears stale `bound_settle` on strict. |
| Review 1 major 1 | fixed | `serve.rs` settle-timeout gate includes `acos_swipe`; tests `swipe_strict_settle_timeout_is_not_a_pass` (call_art) and `swipe_strict_settle_timeout_is_not_a_pass_on_the_live_channel`. |
| Review 1 major 2 | fixed | `InputHost::long_press` drops the `InputDispatch` lock during the hold and re-locks for `UP`; vanished channel returns cleanly (`down` only); tests `long_press_releases_the_dispatch_lock_during_the_hold`, `long_press_returns_when_the_channel_vanishes_during_the_hold`. |
| Review 1 major 3 | fixed | `ActionRequest` carries `settle`, `settle_timeout_ms`, `diff`, `expect_change`; MCP `acos_action` schema adds `session_id`; `tests/art_default.rs` checks all properties and forwards `long_press` with `settle: "content"`. |
| Review 1 major 4 | fixed | `serve::swipe` calls `check_expect_change` for both gesture forms; `acos_swipe` schema publishes `expect_change`; tests `swipe_expect_change_fails_when_the_frame_did_not_change`, MCP `acos_swipe expect_change noop ASSERTION_FAILED`, scenario `negative/swipe-noop-expect-change.yaml`. |
| Review 1 major 5 | fixed | Content comparison, removal OR, recovery recomputation, baseline-none false; unit + fake-session tests `animating_noop_content_swipe_is_not_a_state_change`, `content_settle_removal_evidence_survives_recomputation`, `content_recovery_recomputes_visual_change_after_content_settle`, `state_changed_semantics_by_mode_and_missing_baseline`. |
| Review 1 major 6 | fixed | CLI `session swipe --fling` leaves `duration_ms` unset unless `--duration-ms` is given (range 1..=30000); unit test `session_swipe_omits_duration_when_unset_and_rejects_partial_points`. |
| Review 1 minor 7 | fixed | `AGENT_API.md`, `ERROR_CODES.md`, `MCP.md` document `state_changed` per mode, `acos_swipe` timeout + evidence keys, and `until` settle rules. |
| Review 1 minor 8 | fixed | `CaptureStep` and `LongPressStep` have `#[serde(deny_unknown_fields)]`; scenario parser test rejects unknown fields. |
| Review 1 minor 9 | fixed | Partial `--from-*`/`--to-*` rejected by CLI; serve `long_press` rejects `duration_ms > 30000` (no clamp) and selector+x/y together; `Action::LongPress` validates both; tests in serve/scenario/session. |
| Review 1 minor 10 | fixed | Long-press `UP.event_time` is stamped from the monotonic clock after the sleep (`max(now, down+hold)`) and the unit test asserts `> down+hold`. |
| Review 1 minor 11 | fixed | New live-channel swipe timeout, MCP action settle, long-press 100 ms (no long-click) scenario, static-screen content-capture pixel refusal scenario, strict-request `bound_settle` clear test. |

## Implementation notes

- `InputDispatch::begin_long_press` publishes `DOWN` and returns a pending frame; `InputHost::long_press` releases the state mutex, sleeps, re-locks and publishes `UP` (or returns the down-only gesture if the channel vanished). `UP.event_time` is taken from `monotonic_nanos()` after the hold.
- `ArtSession::state_changed(mode, baseline, current)` keeps `InputBaseline{md5, tree_signature, content_signature}` and `CachedFrame.content_signature`; content settle, recovery, and guest-fast paths use their own semantics and preserve `removed_window_handled` with `|=`.
- Scenario `capture` with `settle: content` binds a content frame explicitly (`pixel_evidence: false`); `assert_region`/`assert_screenshot` still refuse it with `content_settle_pixel` even on a static screen. `request_tree_params` clears `bound_settle` on strict traversal.
- `settle_timeout_envelope` keeps `status: timeout`/`TIMEOUT` and exposes `details.delivery` plus `details.handled`, `details.state_changed`, `details.first_change_ms`, `details.acks`.
- Fresh Gaten check: `.cache/gaten-check.yaml` run on `/home/Qui/Projects/acos/.cache/gaten/gaten-dev-f52df4f-x86_64-debug.apk` (`sha 649bbc2a10ef`): content launch, content swipe over welcome, content tap to onboarding, and content capture all passed (7 steps).

## Verification run (final)

| Check | Result |
|---|---|
| `cargo test -p acos-protocol` | pass (including schema freshness and all scenarios validation) |
| `cargo test -p acos-services --lib` | 443 passed |
| `cargo test -p acos-services --test modules_doc` | 2 passed |
| `cargo test -p acos-verify --lib` | 226 passed |
| `cargo test -p acos-cli --bin acos` | 379 passed |
| `cargo test -p acos-cli --test v060_input_settle` | 9 passed, 3 ignored (live tests) |
| `cargo test -p acos-art --lib` | 279 passed, 1 ignored |
| `cargo test -p acos-mcp` with `ACOS_ALLOW_ART_SKIP=1` (missing Flutter prereq in worktree) | all runnable passed |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | pass (table regenerated) |
| `tools/verify/check-layout.sh` | ok |
| MCP stdio real-ART checks (`text`/`swipe` settle content + unknown mode, `swipe expect_change`, `acos_action long_press settle content` with top-level `session_id`/`diff`/`expect_change`, longclick status) | 20/20 passed |

### New / changed scenarios

| Scenario | Expected | Actual |
|---|---|---|
| `scenarios/long-press.yaml` | pass | pass |
| `scenarios/long-press-too-short.yaml` (100 ms must not fire OnLongClick) | pass | pass |
| `scenarios/negative/long-press-wrong-target.yaml` | fail / `ASSERTION_FAILED` | fail as expected |
| `scenarios/capture-settle-content.yaml` | pass | pass (`capture` settle mode `content`) |
| `scenarios/negative/capture-settle-content-pixel.yaml` | fail / `ASSERTION_FAILED` / `content_settle_pixel` | fail as expected |
| `scenarios/negative/capture-settle-content-static-pixel.yaml` | fail / `ASSERTION_FAILED` / `content_settle_pixel` | fail as expected |
| `scenarios/swipe-noop.yaml` | pass | pass |
| `scenarios/negative/swipe-noop-expect-change.yaml` | fail / `ASSERTION_FAILED` / `expect_change` | fail as expected |
| `scenarios/negative/settle-timeout-delivery.yaml` | non_pass / `TIMEOUT` | timeout as expected |
| `.cache/gaten-check.yaml` (fresh `gaten-dev-f52df4f-x86_64-debug.apk`) | pass | pass (7 steps) |

### Regression scenarios

| Scenario | Result |
|---|---|
| `scenarios/counter.yaml` | pass |
| `scenarios/form-validation.yaml` | pass |
| `scenarios/touchdisp-gesture.yaml` | pass |
| `scenarios/w15-list-scroll.yaml` | pass |
| `scenarios/rel3s-gaten-scroll.yaml` | pass |
| `scenarios/hello-views.yaml` | pass |
| `scenarios/a11y-overlay-drag.yaml` | pass |
| `scenarios/crash-button.yaml` | crash as expected (`APP_CRASHED`, `ACOS_TEST_CRASH_BOOM`) |
| `scenarios/theme-dark-light.yaml` | pass |
| `scenarios/reset-scope.yaml` | pass |

## Notes / limitations

- `capture {settle: fast}` is rejected at validation; `capture {settle: content}` is honored explicitly and never provides pixel evidence.
- Flutter integration tests needing `.cache/flutter-1/lib-x86_64/libflutter.so` were skipped/counted with `ACOS_ALLOW_ART_SKIP=1`; no Flutter code changed.
- No PR opened (per brief); branch pushed for the lead to merge into `release/0.8.0`.
