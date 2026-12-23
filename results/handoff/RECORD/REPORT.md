# RECORD — ACOS v0.8.0 item D4 screen recording

Branch: `v080/record` (merged `origin/release/0.8.0` at `0e4050b47`; post-merge tests re-run)

## Summary

| Item | Result |
|---|---|
| MCP tool `acos_record {session_id?, action: start\|stop\|status, max_fps?, scale?, format?, max_duration_ms?, max_frames?, max_bytes?}` | Implemented |
| CLI `acos session record start\|stop\|status` | Implemented |
| Scenario step `record: {action: start\|stop\|status, ...}` | Implemented |
| Output | Timestamped PNG frames + `manifest.json` under `<session artifacts>/recordings/<session>/<recording_id>/`; optional pure-Rust APNG; optional ffmpeg-backed variable-frame-rate MP4 |
| Honest stats | `frames`, `dropped`, `duration_ms`, actual `fps`, `variable_frame_rate: true`, `stop_reason`, paths |
| Limits | `max_duration_ms` (default 120000), `max_frames` (default 3600), `max_bytes` (default 256 MiB); automatic stop reports reason |
| Refusals | Second concurrent `start` -> `INVALID_ARGUMENT`; `format: mp4` without ffmpeg on PATH -> `UNSUPPORTED_BACKEND` naming `ffmpeg`; frames and APNG still work |
| `acos_capabilities` | Reports `recording`/`capture` available, formats (`frames`, `apng`, `mp4` when ffmpeg is present), and ffmpeg path/detail |
| Docs | `docs/AGENT_GUIDE.md`, `docs/AGENT_API.md`, `docs/MCP.md` (tool table regenerated) |
| Existing frame/settle path | Untouched; recording is an off-path live-view stream consumer |

## Implementation notes

- The recorder connects to the session's existing `stream_socket` (`crates/acos-art/src/live_view.rs` producer), subscribes with `frames: true, events: false, format: "png"`, and writes PNG frames itself. It adds no work to the settle/frame path and does not modify `live_view.rs`.
- `manifest.json` carries top-level `recording_id`, `session_id`, `duration_ms`, `fps`, `variable_frame_rate`, `dropped`, `stop_reason`, `paths`, and a `frames[]` array ordered by time; each entry has `file`, `frame_seq`, `monotonic_ms`, `wall_ms`, `width`, `height`, `secure`.
- `dropped` is the sum of C1 `frame_seq` gaps between consecutive recorded frames. Duplicate re-emitted seq values are ignored (never counted as new frames); no frames are duplicated or padded.
- APNG is encoded in pure Rust (`crc32fast` only; no new image crate) with `acTL`/`fcTL`/`fdAT` chunks and per-frame delays derived from the manifest timestamps.
- MP4 is encoded only when an executable `ffmpeg` is found on `PATH`; the concat list uses per-frame manifest durations and `ffmpeg` runs with `-fps_mode vfr`, H.264 + `yuv420p`. Missing ffmpeg is refused at `start` (and again at stop if it disappears) with `UNSUPPORTED_BACKEND` naming `ffmpeg`.
- One recording per session. Session close/destroy/reset stops and joins the recorder thread (`SessionRecorder::stop_on_close` in `ArtSession::shutdown`).

## Idle-cost invariant

No recording means no live-view subscriber and no recorder thread; the existing producer's zero-cost rule is unchanged.

Existing producer test:

- `cargo test -p acos-art --lib live_view::tests::no_subscriber_means_no_source_call_and_no_encode` -> pass.

Fast observe latency (`acos_observe_tree {settle:"fast", max_nodes:5}` on counter, 30 samples, one warmed observe first):

| Build / state | p50 | min | max |
|---|---:|---:|---:|
| Pre-change release worktree build (`wt-rel`, commit `d415ca16b`), recording not present/off | 2.54 ms | 2.33 ms | 3.17 ms |
| This branch, recording off | 2.73 ms | 2.38 ms | 4.27 ms |
| This branch, recording never started (30 samples) | 2.75 ms | 2.29 ms | 3.44 ms |
| This branch, before/after a start+tap+stop recording in the same session (10 samples each) | 2.58 -> 2.88 ms | 2.43 -> 2.55 ms | 4.46 -> 3.91 ms |
| This branch, second session before/after start+tap+stop (10 samples each) | 2.99 -> 2.66 ms | 2.43 -> 2.39 ms | 3.42 -> 2.75 ms |

The differences are within run-to-run noise (~0.2 ms); no regression from the feature.

## Test results

| Check | Result |
|---|---|
| `cargo test -p acos-cli --bin acos` | 405 passed |
| `cargo test -p acos-verify --lib` | 228 passed |
| `cargo test -p acos-protocol --lib` | 125 passed |
| `cargo test -p acos-protocol --test schemas` | 2 passed |
| `cargo test -p acos-mcp --lib` | 106 passed |
| `cargo test -p acos-cli --bin acos engine::record::tests` (manifest + caps + concat + stderr drain + cancel + APNG size/tmp + dropped + start-wait + stop-drain + ffmpeg lookup) | 13 passed |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | 1 + 14 + 4 passed (re-run post-merge) |
| `cargo test -p acos-services --test modules_doc` | 2 passed |
| MCP stdio integration `cargo test -p acos-mcp --test record` | 3 passed |
| Positive scenario `scenarios/record-counter.yaml` | pass (11 steps; 7 frames recorded; re-run post-merge) |
| Negative scenario `scenarios/negative/record-double-start.yaml` | non-pass as declared: `INVALID_ARGUMENT` (second start refused) |
| Regression `scenarios/counter.yaml` | pass |
| Regression `scenarios/form-validation.yaml` | pass |
| Regression `scenarios/hello-views.yaml` | pass |
| Regression `scenarios/a11y-overlay-drag.yaml` | pass |
| Regression `scenarios/tree-cap.yaml` | pass |
| CLI smoke: `acos launch --keep`, `acos session observe --tree`, `record start/status/stop` (APNG), `record start/stop` (frames), `destroy` | pass |

### MCP stdio test coverage (`crates/acos-mcp/tests/record.rs`)

- Launches counter, starts recording, checks a second `start` returns `INVALID_ARGUMENT`.
- Taps Increment three times with `expect_change: true`; asserts `frames >= 4` and at least 4 distinct PNG images (initial + one per visible state change).
- Asserts `manifest.json` fields and strict ordering of `frame_seq`, non-decreasing `monotonic_ms`/`wall_ms`, file count equals `frames`, and frame files are PNGs.
- Asserts `mp4` exists and starts with an `ftyp` box when ffmpeg is present; asserts APNG output with `acTL`/`fcTL` chunks.
- Asserts `max_frames: 1` auto-stops with `stop_reason: "max_frames"`.
- Negative test with a PATH shadow directory that omits `ffmpeg`: `acos_capabilities.recording.mp4.available` is false, `format: mp4` start returns `UNSUPPORTED_BACKEND` with `details.capability == "ffmpeg"`, and `format: frames` still records.


## Review round 1 fixes

| Review item | Fix | Test that proves it |
|---|---|---|
| 1. Resource limits had no upper caps | `MAX_DURATION_MS_CAP = 120000`, `MAX_FRAMES_CAP = 3600`, `MAX_BYTES_CAP = 256 MiB`; defaults alias the caps; `parse_record_options` rejects over-cap with `INVALID_ARGUMENT`; `acos_record` schema publishes matching `maximum`; scenario validation rejects over-cap values | `record_options_defaults_and_ranges`; MCP `record` test checks schema maxima and over-cap MCP calls return `INVALID_ARGUMENT` naming the field |
| 2. MP4 stderr pipe could block ffmpeg | `encode_mp4_at` drains stderr concurrently on a reader thread, keeping a bounded 64 KiB tail for errors | `encode_mp4_drains_large_stderr_and_passes_relative_output` (fake ffmpeg writes ~1.2 MiB to stderr and still completes) |
| 3. MP4 encode ignored cancellation; destroy could wait 120 s | Added separate `cancel` flag to recorder shared state; `stop_on_close` sets it; `encode_mp4_at` polls it, kills/reaps ffmpeg, removes `concat.txt` and partial output, and returns promptly | `encode_mp4_cancel_kills_ffmpeg_and_removes_partial_outputs`; MCP `mcp_record_destroy_during_mp4_encode_is_fast` (fake ffmpeg sleeps; `acos_destroy` returns < 3 s, partial files removed, child gone) |
| 4. Concat list dropped final frame hold | `concat_list` repeats the last `file` line once with no duration | `concat_list_repeats_last_file_for_one_frame`; MCP one-frame `max_frames: 1` recording with real ffmpeg produces a valid `ftyp` MP4 and ffprobe duration > 0 |
| 5. MP4 output used absolute path and `-safe 0` | Output arg is relative filename (`recording.mp4`) with `current_dir` = recording dir; `-safe 0` removed | Same `encode_mp4_drains_large_stderr_and_passes_relative_output` checks captured argv last arg and absence of `-safe` |
| 6. APNG mixed frame sizes / leftover `.tmp` | Different IHDR size returns a structured `RENDER_IO` error naming both sizes and noting PNG frames/manifest were kept; temp file removed on any error | `encode_apng_rejects_size_change_and_keeps_frames`; `encode_apng_removes_tmp_on_write_failure` |
| 7. `dropped` counted rejected frame; docs nits | Gap accounting moved after frame acceptance/write; manifest carries `dropped_note`; docs explain drops after last received frame are not observable; `docs/MCP.md` has a `### Screen recording (acos_record)` subsection | `dropped_does_not_count_a_frame_rejected_on_max_bytes` (synthetic producer: seq 5 recorded, seq 8 rejected on `max_bytes` -> `dropped: 0`); doc tests pass |

Post-fix rerun: CLI 390, verify 226, protocol 121 + schemas 2, MCP lib 106, MCP record 3, docs/guide/documentation_args 1/14/4, modules_doc 2, check-layout ok; scenarios record-counter pass, record-double-start expected `INVALID_ARGUMENT`, counter/a11y-overlay-drag/tree-cap pass.


## Review round 2 fixes

Root cause of the scenario zero-frame observation: the recorder returned from `start` before the live-view producer had delivered/encoded its first frame (the first attach frame takes ~140-150 ms to composite/encode here), and on `stop` the job loop checked the stop flag at the top and exited immediately without draining frames already queued or pending in the producer's latest slot. On a run where the scenario steps between start and stop were shorter than that initial capture (owner's manifest: 51 ms), the recorder could therefore finalise with `frames: []`. The scenario still passed because `record stop` treated a reply with 0 frames like any other reply and the stop `expect` only checked a JSON subset, not frame/duration bounds.

Fixes:

- `SessionRecorder::start` now waits (bounded 5 s) for the first captured frame before returning, reports that frame in the start reply, and fails with a structured timeout if the live-view stream delivers no frame.
- `SessionRecorder::stop` now drains queued/pending frames (up to 300 ms, 120 ms idle; immediate on session close/cancel) before finalising, so frames produced by the preceding scenario steps are included; duration covers the whole start-to-stop interval including drain.
- Scenario `record: stop` reports `frames`/`duration_ms`/`stop_reason` in the step evidence, fails with `ASSERTION_FAILED` on 0 frames, and supports `expect.min_frames` / `expect.min_duration_ms` as lower bounds alongside the JSON subset.
- `scenarios/record-counter.yaml` now asserts `min_frames: 4` and `min_duration_ms: 1000`.
- Added `scenarios/negative/record-impossible-frames.yaml` asserting `min_frames: 99`; it captures real frames and fails with `ASSERTION_FAILED: record stop: frames 7 < min_frames 99`.
- Unit tests: `start_waits_for_first_frame_before_returning`, `stop_drains_frames_that_arrive_after_stop_request`; executor tests `zero_frame_record_stop_never_passes_silently`, `record_stop_min_frames_and_duration_are_lower_bounds`.

Observed manifest summaries after the fix:

- Scenario `scenarios/record-counter.yaml` (3 taps, frames format, max_fps 10):
  `{"recording_id":"rec-1797322125702-1","session_id":"verify-1564565","frame_count":7,"dropped":0,"duration_ms":1753,"fps":3.993,"variable_frame_rate":true,"stop_reason":"stopped","width":540,"height":1200}`
  frames in manifest: 7 (seq 2..8, monotonic 0..~1600 ms).
- MCP path (manual MCP stdio run, 3 taps, mp4 format, 3 subscribers? no: one recording): `{"recording_id":"rec-1797321977088-1","session_id":"rec_test","frame_count":16,"dropped":29,"duration_ms":2881,"fps":5.554,"variable_frame_rate":true,"stop_reason":"stopped","width":540,"height":1200}` and mp4 exists (7364 bytes). The `s_record` manifest with 1 frame and `stop_reason: "max_frames"` in the integration test is the deliberate `max_frames: 1` auto-stop sub-test, not the 3-tap recording.
- Negative twin `scenarios/negative/record-impossible-frames.yaml`: manifest frame_count 7, duration 1754 ms; step fails exactly `ASSERTION_FAILED` with `record stop: frames 7 < min_frames 99`.

Post-round-2 rerun (after merging `origin/release/0.8.0` at `e31d40529`): CLI 405, verify 228, protocol 125 + schemas 2, MCP lib 106, MCP record 3, docs/guide/documentation_args 1/14/4, modules_doc 2, check-layout ok; scenarios record-counter pass, record-impossible-frames expected ASSERTION_FAILED, record-double-start expected INVALID_ARGUMENT, counter/a11y-overlay-drag/tree-cap pass.
