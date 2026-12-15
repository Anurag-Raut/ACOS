# LEAN-REPLIES: small default replies, real wall time, full CLI trees (C1 C2 C4 C5 C6 C8 A7 A8)

Branch: `v080/lean-replies`, based on `origin/release/0.8.0` plus the
`origin/v080/tree-cap` reply shaping it depends on; `origin/release/0.8.0` was
merged again after the work landed.

## Summary

| Item | Status | Change |
|---|---|---|
| C1 launch reply size | fixed | `acos_launch` lists only attached `modules` (`id`/`profile`) plus `modules_off`, `modules_total` and a pointer to `acos_services`. `verbose:true` restores the full catalog. Input/observation replies default to a compact `target`, `settle` and `timing`; `verbose:true` restores every pre-v0.8.0 field. |
| C2 default tap diff | fixed | `changes` defaults to true `counts`, `screen_replaced` and at most 20 entries per list. A whole-screen transition returns counts only. `diff:"full"` (or `diff:true`) returns the complete pre-v0.8.0 diff; `diff:false` omits it. |
| C4 capped inspect | fixed | A capped `inspect` result keeps `package`, `version`, `activities_count`, launcher, ABIs, min/target SDK and size inline, and names `full_result_path` with the complete JSON. |
| C5 capped paths | fixed | A capped reply preserves `captures` and `evidence` (lifted from the verdict when nested) plus `tree_path`/`verdict_path`/`artifacts_dir`/`log_path`/`session_exit_path`. |
| C6 oversized help | fixed | `acos_help {}` is the short skeleton; each topic is bounded to 12 KiB with a full-text `guide_path` when cut; `topic:"all"` writes the complete guide and returns `guide_path`. |
| C8 wall time | fixed | `metrics.wall_ms` is the measured wall time for serve/CLI launches, observations, taps and the other ART verbs. |
| A7 `include_frame` | fixed | `acos_observe {include_frame:false}` omits `frame`/`last_frame_seq`/`frame_seq`. |
| A8 CLI `--full` | fixed | `--full` propagates through CLI reply shaping; a full tree under the cap is returned inline. Tree artifacts use the session/`ACOS_ARTIFACTS_DIR` directory, never `./out/sessions` under the caller's cwd. |

## Reply bytes before / after

MCP text payload (`content[0].text`) measured over stdio on a debug build, real
ART. Before values are from the 0.7.0-shaped branch (same fixtures and flow);
after values are this branch.

| Target / verb | Before | After | Change |
|---|---:|---:|---:|
| counter `acos_launch` | 11,795 | 3,986 | -66.2% |
| counter `acos_observe` | 1,065 | 890 | -16.4% |
| counter `acos_observe_tree` | 3,654 | 3,178 | -13.0% |
| counter `acos_tap` (Increment) | 3,875 | 2,770 | -28.5% |
| RefApp Settings `acos_launch` | 13,608 | 5,019 | -63.1% |
| RefApp Settings `acos_observe` | 1,087 | 912 | -16.1% |
| RefApp Settings `acos_observe_tree` | 11,291 | 10,475 | -7.2% |
| RefApp Settings transition tap (Home -> Settings) | 18,451 | 2,292 | -87.6% |

The after flow also taps Settings -> Appearance: 2,295 bytes, with
`changes.screen_replaced:true` and counts `{added:42, changed:73, removed:89}`.
The counter launch is below the 4 KiB test budget; every RefApp transition tap is
below the 6 KiB budget. `observe_tree` remains dominated by the compact screen
itself (the tree is the answer), not by envelope blocks.

## Tests and evidence

| Check | Result |
|---|---|
| `cargo test -p acos-cli --bin acos` | 373 passed |
| `cargo test -p acos-protocol` (`ACOS_ALLOW_ART_SKIP=1`; 4 fixture-gated skips) | passed |
| `cargo test -p acos-mcp --lib` | 107 passed |
| `cargo test -p acos-mcp --test protocol --test docs --test guide --test documentation_args --test compact_reply --test args` | passed |
| `cargo test -p acos-mcp --test lean_replies refapp_inspect_keeps_its_summary_and_full_result_path` | passed |
| `lean_replies` counter stdio test (real ART, ignored by default) | passed |
| `lean_replies` RefApp Settings stdio test (real ART, ignored by default) | passed |
| C5 capped verify with a capture step (real ART) | capped result kept `captures` and `evidence` |
| CLI `inspect --json` on the RefApp release APK | 1,073 B summary, `full_result_path` exists, `metrics.wall_ms` 2,577 |
| CLI `launch --keep` / `session observe --full` on counter | `metrics.wall_ms` 350/44; full nested tree inline; `tree_path` in the session dir; no caller-cwd files |
| `scenarios/counter.yaml`, `form-validation.yaml`, `a11y-probe.yaml`, `multiwindow-split.yaml` | all `status: pass` |
| `cargo test -p acos-services --test modules_doc` | passed |
| `tools/verify/check-layout.sh` | passed |

MCP stdio tests assert: counter launch < 4 KiB, counter tap < 6 KiB, RefApp
transition taps < 6 KiB, `diff:"full"` keeps the complete lists, `diff:false`
omits `changes`, `verbose:true` keeps the full `target.hit.node` and
`settle.meaning`, invalid `verbose`/`diff` values are `INVALID_ARGUMENT`, and
`include_frame:false` omits the frame.

## Migration and docs

- `docs/AGENT_GUIDE.md` has a v0.8.0 migration section in `topic: limits`; the
  help intro/topic wording names `guide_path`.
- `crates/acos-mcp/src/descriptors.rs` documents `verbose`, the new `diff` modes,
  attached-only launch modules and file-backed `topic:"all"`.
- `docs/MCP.md` prose and the generated tool table were updated; the table is
  regenerated from the descriptors.

## Not done / notes

- No PR opened (release owner collects one PR for v0.8.0).
- An oversized explicit `--full`/`full:true` tree still stays paged inline with
  the complete artifact at `tree_path`; that is the tree-cap contract, and the
  artifact now lives in the session directory rather than the caller's cwd.
- `verbose` is published on the tools whose replies keep verbose blocks
  (launch, observe/observe_tree, tap, key, text, swipe); it is not added to the
  `acos_action` wrapper.
- The full `acos-protocol` scenario test skips four fixture-gated scenarios in
  this worktree because `modal-forward.apk` is not part of the shared fixture
  build; the four named regression scenarios all ran and passed.

## Merge update (settle-input + webview-settings + small-fixes)

Merged `origin/release/0.8.0` again (`e18b3bc2d`) into the branch. The
`serve.rs` conflict was resolved by keeping the settle-input `check_expect_change`
call on swipe (inside the branch's `until`/plain-swipe structure), its
`state_changed`/settle-timeout delivery evidence, and the small-fixes `logs`
`matched` field, with the lean `target`/`settle`/`timing` shaping applied on top.
The branch's `long_press` integration now uses the same `DiffMode` parsing as the
other input verbs, so its `changes` reply follows the compact default and
`diff:"full"` opt-in. `docs/MCP.md` was regenerated from the merged descriptors.

Final merged verification:

| Check | Result |
|---|---|
| `cargo test -p acos-cli --bin acos` | 384 passed |
| `cargo test -p acos-mcp --lib` | 107 passed |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | passed |
| `cargo test -p acos-protocol` (`ACOS_ALLOW_ART_SKIP=1`, 12 fixture-gated skips) | passed |
| `cargo test -p acos-mcp --test lean_replies -- --ignored` (real ART, counter + RefApp) | 2 passed |
| `scenarios/counter.yaml` | pass |
| `scenarios/form-validation.yaml` | pass |
| `scenarios/a11y-probe.yaml` | pass |
| `scenarios/long-press.yaml` | pass |
| `scenarios/negative/settle-timeout-delivery.yaml` | timeout / `TIMEOUT` as expected |
| `cargo test -p acos-services --test modules_doc` | passed |
| `tools/verify/check-layout.sh` | ok |

## Review fix round 1 (Neon findings 1-4)

| Finding | Fix |
|---|---|
| Major 1 `screen_replaced` | Counts replacements once: `removed.max(added) + changed` against the larger **visible leaf** count, threshold two thirds. Always includes `focused` in the summary, including `screen_replaced:true`. Added unit tests for a 25% replacement staying `false` with lists and a full leaf swap inside deep containers reporting `true` with focus. |
| Major 2 failure diagnostics | `lean_art_result` skips compaction entirely when `settle.settled == false`, keeping `meaning`, `pending`, `stall_pending_ms`, `stale_samples`, `anim_callbacks` and full delivery/settle evidence. `lean_launch_result` skips compaction when the launch settle is unsettled or the first frame is a placeholder, and `launch_reply` now runs compaction only on the success path after the placeholder-failure check, keeping `first_frame`/`settle`/`evidence`. Tests added for both. |
| Minor 3 stray comments | Removed the three plain `//` comments in `guide.rs` and `reply.rs`. |
| Minor 4 CI byte budget | Added non-ignored `default_launch_observe_and_tap_envelopes_fit_the_byte_budgets` unit test over counter-shaped default launch/observe_tree/tap envelopes (< 4 KiB / < 8 KiB / < 6 KiB). |

Merged `origin/release/0.8.0` again after `v080/acos-files` landed; conflict-free.

Final verification on this head:

| Check | Result |
|---|---|
| `cargo test -p acos-cli --bin acos` | 400 passed (includes new byte-budget and failure-diagnostic tests) |
| `cargo test -p acos-mcp --lib` | passed |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | passed |
| `cargo test -p acos-protocol` (`ACOS_ALLOW_ART_SKIP=1`, 14 fixture-gated skips) | passed |
| `cargo test -p acos-mcp --test lean_replies` (inspect test) | passed |
| `cargo test -p acos-mcp --test lean_replies -- --ignored` (real ART) | 2 passed |
| `cargo test -p acos-services --test modules_doc` | passed |
| `scenarios/counter.yaml`, `form-validation.yaml`, `a11y-probe.yaml`, `long-press.yaml` | pass |
| `scenarios/negative/settle-timeout-delivery.yaml` | timeout / `TIMEOUT` |
| `tools/verify/check-layout.sh` | ok |
