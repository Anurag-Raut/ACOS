# W-STRICT — strict tap time and honest settle values

## Summary

| Item | Result |
| --- | --- |
| Branch / base | `v0110/strict-tap` from `v0110/integration` `ffb85c984e2aa29c5dd5ec1b4e99375a44fb03f1` |
| Code head | `05cb83b03eb463dddf808012d10aa8ab779771f4` (items 1–7); report commit follows it |
| What works | Strict tap result is unchanged (`settled:true`, `pixels_changed:true`), CPU per strict counter tap falls **134 -> 102 ms/tap (-23.9%)**, all 36 live settle/strict/animation scenarios match expectation |
| Wall time | Counter strict tap median **454.0 -> 451.8 ms**, p90 **469.0 -> 461.5 ms**. The ~450 ms is the strict quiet-window proof, not removable waste; this change removes the per-poll capture/hash cost. |
| Named worse medians | Form strict tap median **460.6 -> 463.7 ms (+3.05 ms / +0.66%)**; typing median **121.4 -> 122.9 ms (+1.49 ms / +1.23%)**; both are within noise and p90 improves for both. |
| Not run | Official isolated metrics runner; full workspace test suite; no push or PR |
| Risk | Low: strict quiet-window meaning is unchanged; changes affect error/timeout honesty, cached baseline freshness, and CPU waste only |

## Commits

| Item | Commit | Change |
| --- | --- | --- |
| 1 | `ba56f5fd1` | A failed tree frame check reports `settled:false`, `bound:"timeout"` and `reason` via `mark_frame_blocked`. |
| 2 | `5f9657ab1` | Deadline is checked after slow capture/hash work and on tree strict completion; late success becomes a `deadline` timeout. |
| 3 | `e3dcbcf78` | Strict wait captures/hashes only while the pixel guard is on; the returned frame supplies `pixels_changed`. |
| 4 | `e8cd5fbc7` | Cached pre-action baseline stores its C1 generation `(u64, u128)` and is recaptured when C1 moved on. |
| 5 | `8a0333544` | Strict timeout without a baseline reports `pixels_changed: null` (not `true`); docs updated. |
| 6 | `26deb2783` | FNV hash thread failure falls back to inline hashing (`join_or_compute`); hash is never lost. |
| 7 | `05cb83b03` | Fixed XXH3-128 `frame_hash` vectors from independent `/usr/bin/xxhsum -H2`; `fnv1a_pixels` unchanged. |
| report | this commit | `results/handoff/W-STRICT/REPORT.md` |

## Measurements (paired, same run)

Old release binary was built from base `ffb85c984` (`acos-art` sha256 `a1a204a6…`); new release binary was built from this branch (`acos-art` sha256 `e2720a88…`). Both arms ran in one `art_run` acquisition, with old/new order alternating per rep, 30 measured reps each after one discarded warm-up. Raw record: `$E/paired/paired_strict.json`.

| Metric | Old median | New median | Delta | Old p90 | New p90 | Delta p90 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Strict counter tap | 454.004 ms | 451.769 ms | **-2.235 ms** | 469.049 ms | 461.522 ms | **-7.527 ms** |
| Strict form tap | 460.608 ms | 463.659 ms | **+3.051 ms (worse)** | 470.811 ms | 470.480 ms | -0.331 ms |
| Strict typing | 121.405 ms | 122.899 ms | **+1.494 ms (worse)** | 128.445 ms | 124.552 ms | -3.893 ms |
| Counter CPU per tap | 134.0 ms/tap | 102.0 ms/tap | **-32.0 ms/tap (-23.9%)** | - | - | - |
| Counter CPU % of one core during taps | 29.223% | 22.302% | **-6.921 pp** | - | - | - |

Paired `old - new` deltas: counter median `-0.165 ms`, form median `-4.117 ms` (new slower), typing median `+2.196 ms` (new faster). Other worse numbers: counter max `512.802 -> 521.814 ms`; form tap median is the only form/typing p50 that moves above noise-free zero, while typing p90 and mean (`118.465 -> 115.678 ms`) improve. All 30/30 results per arm were valid (`settled:true`, counter `pixels_changed:true`, form error `Name is required`, typing name `Ada`).

## Live scenarios (36/36 match expectation)

Command per scenario (inside `art_run`, release binaries):

```bash
acos verify scenarios/<scenario>.yaml --json --artifacts "$E/live-run/scenarios/<safe>" --overwrite --engine art
```

Evidence: `$E/live-run/scenarios/`.

- **Positive pass: 23/23** — `p11-activity`, `p11-anim`, `p11-background`, `p11-chain`, `p11-delay1000`, `p11-delay200`, `p11-delay40`, `p11-dialog`, `p11-layout-transition`, `p11-list-smooth`, `p11-rapid-taps`, `p12-progress-anim-off`, `rel3a-content-settle`, `rel3h-unhandled-input`, `rel3h2-expect-handled-false`, `se1-expect-change-tap`, `capture-settle-content`, `touchdisp-posted-side-effect`, `touchdisp-gesture`, `touchdisp-dispatch-probe`, `anim-hw-probe-fast-tap`, `covered-screens-alpha-animation`, `webview-animation`.
- **Expected non-pass: 5/5** — `p11-progress-timeout` (timeout), `rel3a-content-pixel` (fail), `rel3a-content-sticky` (timeout), `anim-hw-probe-strict-timeout` (timeout), `negative/settle-timeout-delivery` (timeout).
- **Expected fail negative twins: 8/8** — `rel3h-unhandled-input-expect-change`, `rel3h2-expect-handled-true`, `negative/se1-expect-change-noop`, `negative/capture-settle-content-pixel`, `negative/capture-settle-content-static-pixel`, `negative/anim-hw-probe-wrong-text`, `negative/webview-animation`, `negative/swipe-noop-expect-change`.

## Proof for each settle change

| Item | Proof in code and tests |
| --- | --- |
| 1 | `mark_frame_blocked` sets `settled:false`, `bound:"timeout"`, `reason` on every tree frame-block; test `launch::window_bind_tests::a_failed_frame_check_is_never_settled_in_fast_observe`; `docs/AGENT_API.md` tree wording updated. |
| 2 | Deadline checks added in `wait_for_event_settled` window-gone/change-draw/window-reshown/unhandled-input branches, input settle loop after capture, and tree strict branch; test `a_strict_result_after_the_deadline_is_a_timeout` asserts timeout reason `deadline`. |
| 3 | Strict wait no longer captures every 10 ms unless `pixel_guard` is on; returned frame fills `bound.timing.pixels_changed`; test `strict_wait_leaves_pixels_changed_to_the_returned_frame`. |
| 4 | `CaptureBaseline = (u64, u128)`, `capture_baseline` and `action_baseline`; cached baseline is reused only when its generation equals `latest_generation`, otherwise captured again; PIP gesture also stores/validates generation; test `a_cached_baseline_is_captured_again_when_c1_moved_on`. |
| 5 | Both strict-event paths now map `previous_hash` (`Option`) so no baseline gives `pixels_changed:null`; strict timeout without baseline reports null; test `a_strict_timeout_without_a_baseline_reports_no_pixel_claim`; verifier `expect_change_failure` and CLI `check_expect_change` already treat missing/null as unmeasured. |
| 6 | `join_or_compute` joins `spawn_scoped` result or computes inline on spawn error; FNV thread named `acos-fnv1a`; test `launch::md5_frame_tests::fnv_hash_survives_a_thread_that_cannot_start` covers error and real scoped thread. |
| 7 | `frame_hash_matches_fixed_xxh3_128_values` pins empty, `acos`, and bytes 0..255 to `xxhsum -H2` values; `fnv1a_pixels` untouched. |

## Tests run

| Command | Result |
| --- | --- |
| `cargo test -j 4 -p acos-art --lib` | 356 passed, 0 failed, 1 ignored |
| Each new targeted test during implementation (7 tests above) | 1 passed, 0 failed each |
| `cargo test -j 4 -p acos-services --test frame_hash` | 8 passed, 0 failed, 1 ignored (benchmark) |
| `cargo test -j 4 -p acos-mcp --test docs --test guide --test documentation_args` | 1 + 4 + 14 = 19 passed, 0 failed |
| `cargo test -j 4 -p acos-verify --lib` | 233 passed, 0 failed |
| Live scenario sweep (above) | 36/36 match expectation |

## Not run

- Official isolated metrics runner and full benchmark matrix (not requested/not allowed here).
- Full workspace `cargo test`; only the focused crates and tests above ran.
- No push and no PR.

## Risks and cost when unused

- Strict quiet-window timing and `settled` meaning are unchanged; the counter wall gain is small because the ~450 ms wait is the required proof.
- New timeout/error paths affect only failed frame checks, post-deadline results, and baseline-less timeouts; they cannot create a pass.
- Cached baseline adds one `(u64, u128)` pair in the serve loop and recaptures when C1 changes; no new process or thread.
- FNV fallback only runs if thread spawn fails; normal path keeps the same worker.
- XXH3 test is test-only. All changes have zero cost on paths that do not use strict settle or frame hashing.
