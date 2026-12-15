# RECORD — ACOS v0.8.0 item D4 screen recording

Branch: `v080/record` (merged `origin/release/0.8.0` at `e18b3bc2d`; post-merge tests re-run)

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
| Pre-change release worktree build (`wt-rel`, commit `9bd392e26`), recording not present/off | 2.54 ms | 2.33 ms | 3.17 ms |
| This branch, recording off | 2.73 ms | 2.38 ms | 4.27 ms |
| This branch, recording never started (30 samples) | 2.75 ms | 2.29 ms | 3.44 ms |
| This branch, before/after a start+tap+stop recording in the same session (10 samples each) | 2.58 -> 2.88 ms | 2.43 -> 2.55 ms | 4.46 -> 3.91 ms |
| This branch, second session before/after start+tap+stop (10 samples each) | 2.99 -> 2.66 ms | 2.43 -> 2.39 ms | 3.42 -> 2.75 ms |

The differences are within run-to-run noise (~0.2 ms); no regression from the feature.

## Test results

| Check | Result |
|---|---|
| `cargo test -p acos-cli --bin acos` | 384 passed |
| `cargo test -p acos-verify --lib` | 226 passed |
| `cargo test -p acos-protocol --lib` | 121 passed |
| `cargo test -p acos-protocol --test schemas` | 2 passed |
| `cargo test -p acos-mcp --lib` | 106 passed |
| `cargo test -p acos-cli --bin acos engine::record::tests` (manifest + limits + options + ffmpeg lookup) | 5 passed |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | 1 + 14 + 4 passed (re-run post-merge) |
| `cargo test -p acos-services --test modules_doc` | 2 passed |
| MCP stdio integration `cargo test -p acos-mcp --test record` | 2 passed |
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
