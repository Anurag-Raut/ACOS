# V0.12.0 IME and microphone handoff

## Summary

| Item | Result | Evidence |
|---|---|---|
| A. On-screen keyboard | Done | Phone geometry 883 px portrait / 686 px landscape at 1080x2400, 420 dpi. Insets, adjust modes, dialog, services frame, tree, picture and `acos view` agree. Taps in the keyboard area never reach the app. |
| A. Old toolbar state | Done | `ui set_ime_mode` selects `full`/`phone`/`soft` or `toolbar`/`hardware`. Toolbar is 48 dp. |
| B. Microphone input | Done (Java `AudioRecord` / `IAudioRecord`) | Attaches on first use. Source is silence or a validated WAV. Converts rate, channels and format. Paces in real time. Supports once or loop. Reports source, state and frames read. |
| B. Permission and status | Done | API 34 `RECORD_AUDIO` errors match the emulator. `IPermissionChecker` answers from the runtime permission store. `getActiveRecordingConfigurations` lists live records. |
| B. Open items | Listed below | `MediaRecorder` crashes in the JNI listener during stop. AAudio/OpenSL input stays `UNSUPPORTED_ANDROID_API`. Speech recognizer is not built. |
| Tests | Pass | `acos-services` 1815 passed, `acos-wm` 128 passed, CLI/MCP/protocol 516 passed. All keyboard and sound scenarios match expectation. |
| Workability | Pass | Tier 0: 7/7. Tier 1: 46 items, 28 pass, 18 pinned negative twins fail as pinned, 0 failed. |
| Counter benchmark | No regression | 5 launches each: wall p50 1154 ms before, 1155 ms after. Peak RSS p50 643.5 MiB before, 643.6 MiB after. |
| F-Droid recorders | 1 of 3 works | `com.dimowner.audiorecorder` records and plays the WAV source. The other two hit missing ACOS APIs. |

## Part A: keyboard

- Measured on a stock API 34 emulator at 1080x2400, 420 dpi, `hw.keyboard=no` and `show_ime_with_hard_keyboard=1`:
  - Portrait keyboard height: 883 px.
  - Landscape keyboard height: 686 px.
- Other display sizes and densities derive the height from the same dp values.
- The keyboard rectangle is bottom anchored. It drives these paths:
  - IME insets and insets animation.
  - `adjustResize`, `adjustPan` and `adjustNothing`.
  - Windows and dialogs above the keyboard.
  - The IME window frame that services report.
  - The UI tree, the picture and `acos view`.
- The picture draws a plain keyboard area in the existing drawing style. The drawn keys do not type.
- `text` and `key` remain the typing paths.
- A tap, swipe or long press in the visible keyboard area returns an empty `InjectedGesture`. The app below receives no event.
- A hidden IME source has an empty frame and no visible frame, as on the device.
- `ui set_ime_mode` takes `full` (`phone`, `soft`) or `toolbar` (`hardware`). The toolbar mode is the old hardware-keyboard state.
- New fixture activities live in `fixtures/apps/text-input`:
  - `KeyboardResizeActivity`
  - `KeyboardPanActivity`
  - `KeyboardNothingActivity`
  - `KeyboardModeActivity`
- New scenarios:
  - `scenarios/keyboard-adjust-resize.yaml`
  - `scenarios/keyboard-adjust-pan.yaml`
  - `scenarios/keyboard-adjust-nothing.yaml`
  - `scenarios/keyboard-landscape.yaml`
  - `scenarios/keyboard-toolbar-mode.yaml`
- Each scenario has a negative twin under `scenarios/negative/`.

## Part B: microphone

- Path follows the existing sound output design:
  - In-process `media.playback` module in `crates/acos-services`.
  - First-use attach with `media.playback` `real`. A session that does not record pays no attach cost.
  - AOSP API 34 `IAudioFlinger.createRecord` and `IAudioRecord` wire format.
  - Shared ring buffer with real-time pacing.
  - Java `AudioRecord` reaches the native record path through JNI.
- `set_microphone` selects the source through typed service control:
  - CLI: `acos session ctl --module media.playback --op set_microphone`.
  - MCP: `acos_service_ctl {"module": "media.playback", "op": "set_microphone", ...}`.
  - Scenario: `service_ctl: {module: media.playback, op: set_microphone, ...}`.
- Source validation:
  - Default source is silence.
  - `wav` requires a readable file.
  - WAV accepts PCM 8/16/24/32-bit or float 32-bit, 1 to 8 channels, 8 to 192 kHz, up to 64 MiB and 16M samples.
  - Bad path, bad format or oversize input returns a clear rejection.
- Sample conversion matches the requested sample rate, channel count and PCM format.
- The source plays once then silence by default. `loop: true` repeats it.
- Status reports `microphone.source`, `recording`, `active_records`, `frames_read`, `frames_produced` and `records`.
- `AudioManager.getActiveRecordingConfigurations` returns live recording configurations.
- `RECORD_AUDIO` follows API 34:
  - Without the permission, `AudioRecord.Builder` throws `UnsupportedOperationException: Cannot create AudioRecord`.
  - The direct constructor leaves state 0.
  - `startRecording()` throws `IllegalStateException: startRecording() called on an uninitialized AudioRecord.`
- `IPermissionChecker` is a new raw Binder service. It answers from the shared runtime permission store and uses the calling UID.
- `AudioRecord.getMinBufferSize` uses API 34 results:
  - 16 kHz mono PCM16: 1024.
  - 44.1 kHz stereo PCM16: 5632.
  - 48 kHz mono PCM16: 3072.
  - 48 kHz stereo PCM16: 6144.
- The module never opens the Host microphone.
- New fixture: `fixtures/apps/audio-record-probe`.
  - Records sound, measures RMS, peak and frequency, and shows the result.
  - Test WAV files are generated by `tools/build/gen-media-fixtures.sh`. No binary WAV is in git.
- New scenarios:
  - Positive: `audio-record-silence`, `audio-record-tone`, `audio-record-conversion`, `audio-record-loop`, `audio-record-permission-refused`, `audio-record-file-playback`, `audio-record-min-buffer`, `audio-record-min-buffer-playback`.
  - Negative: `audio-record-tone-wrong`, `audio-record-loop-wrong`, `audio-record-permission-wrong`, `audio-record-min-buffer-wrong`.
- Live WAV measurements:
  - `sample.wav` 16 kHz mono: RMS 2895, peak 4094, 440 Hz.
  - `sample.wav` 44.1 kHz stereo: RMS 2896, peak 4095, 440 Hz.
  - `stereo.wav`: RMS 2045, peak 2895.
  - `short.wav` with loop: RMS 2895, peak 4094. Without loop: RMS 2047, peak 4094.
  - Silence: RMS 0, peak 0, frequency 0.

## Changed expectations

| File | Old expectation | New expectation | Reason |
|---|---|---|---|
| `scenarios/ime-visibility-and-dialog.yaml` and negative twin | IME bottom 126; dialog bottom 2274 | IME bottom 820; dialog bottom 1517 | The phone keyboard is 883 px high. The app-visible inset is 820 px below the 63 px navigation inset. The dialog top is 1517. |
| `crates/acos-wm/tests/codec_golden.rs` | Hidden IME source had a visible frame at y=2274. Visible IME bottom was 126. | Hidden IME source has an empty frame and no visible frame. Visible bottom is 883. Example frame top is 1517. | The emulator reports a hidden IME source this way. Visible geometry uses the measured phone height. |
| `crates/acos-wm/benches/wm_bench.rs` | Bench IME layer height 126 | Bench IME layer height 883 | Bench uses the default phone keyboard layer. |
| `scenarios/audio-record-min-buffer.yaml`, `audio-record-min-buffer-playback.yaml` and negative twin | `getMinBufferSize(16000, mono, PCM16) = -2` | `= 1024` | Measured API 34 emulator answer is 1024. The old value came from the missing native record path. |
| `crates/acos-services/tests/media_playback_first_use.rs` | `createRecord` returned `UnsupportedAndroidApi`. | A malformed `createRecord` request returns status -8 with error -22. `createEffect` still returns `UnsupportedAndroidApi`. | Record is now a real service with validated requests. |

No check was weakened to pass.

## Tests and verification

| Check | Result |
|---|---|
| `cargo test -p acos-services --lib media_playback` | 58 passed |
| `cargo test -p acos-services --test media_playback_first_use` | 8 passed |
| `cargo test -p acos-services --lib modules::permissions` | 4 passed |
| `cargo test -p acos-services` | 147 suites: 1815 passed, 0 failed, 3 ignored |
| `cargo test -p acos-wm` | 9 suites: 128 passed, 0 failed |
| `cargo test -p acos-mcp -p acos-protocol -p acos-cli` | 13 suites: 516 passed, 0 failed, 12 ignored |
| `cargo test -p acos-art` | 4 suites: 389 passed, 1 failed, 1 ignored |
| AGENTS rule 5 doc tests | Pass: `acos-mcp` docs, guide and documentation_args; `acos-services` modules_doc |
| Keyboard and IME scenarios | 7 positives pass. 6 negative twins fail with `ASSERTION_FAILED`. |
| Sound and microphone scenarios | 9 positives pass. 5 negative twins fail with `ASSERTION_FAILED`. |
| `tools/verify/workability.sh --tier 0 --profile release` | 7/7 checks pass |
| `tools/verify/workability.sh --tier 1 --profile release` | 46 items: 28 pass, 18 pinned negative twins fail as pinned, 0 failed |
| `tools/verify/check-layout.sh` | Pass |

`acos-art` note: the one failure is `the_scratch_root_leaves_room_for_the_run_sockets`. The checkout path is too long for `sun_path` in this worktree. The other 8 cleanup tests pass with a short `ACOS_CLEANUP_TEST_DIR`. This failure is unrelated to the changed code.

The full `acos-art` run also needs the warm ART data and the dex corpus. `acos-cli` instrumentation tests need the `testlab` APKs. These are local test fixtures, not code fixes.

## Counter fixture speed and memory

Method: release `acos launch fixtures/build/apps/counter.apk --json`, 5 interleaved fresh processes per arm, separate warm boot cache per binary. One warmup launch per arm is excluded.

| Metric (5 launches, p50) | Before (`f6f53e667`) | After (`v0120/ime-mic`) | Delta |
|---|---:|---:|---:|
| Launch wall time | 1154 ms | 1155 ms | +1 ms (+0.1%) |
| Peak RSS | 643.5 MiB | 643.6 MiB | +0.1 MiB (+0.02%) |

Raw wall samples in ms:
- Before: 1129, 1161, 1154, 1149, 1161. Mean 1150.8.
- After: 1139, 1172, 1162, 1155, 1148. Mean 1155.2.

The change is inside host noise.

## F-Droid recorder apps

| App | Result | Detail |
|---|---|---|
| `com.dimowner.audiorecorder` | Pass | Permission grant works. It records 3 s with `sample.wav` selected. It writes a 526 kB WAV with 440 Hz waveform. `set_microphone sample.wav` shows `recording=true` and `active_records=1`. |
| `org.fossify.voicerecorder` | Blocked | It crashes at startup or permission result on missing `IUriGrantsManager.getUriPermissions` (NPE). It is not a microphone pass. |
| `com.zygisk_enc.RecorderX` | Blocked | It launches and accepts the permission grant. Screen recording crashes on missing `MediaProjectionPermissionActivity`. It is not a microphone pass. |

## Open list

- `MediaRecorder` with microphone source:
  - Permission check passes. The stock `c2.android.amrnb.encoder` starts.
  - `JNIMediaRecorderListener::notify` crashes with SIGSEGV during stop because of a null `jclass`.
  - The app sees 0 recorded samples. `MediaRecorder` remains unsupported.
  - The fixture button for MediaRecorder is exploratory and is not a committed scenario.
- AAudio input: `media.aaudio` has no service. It returns `UNSUPPORTED_ANDROID_API`.
- OpenSL ES input and other native AAudio input paths are not implemented separately.
- Speech recognition is not built. It stays on this open list.
- F-Droid blockers:
  - `IUriGrantsManager.getUriPermissions` service is missing.
  - `MediaProjectionPermissionActivity` is missing.
- No real Host microphone is opened in any path.

## Commits

| Commit | Subject |
|---|---|
| `ace7102ab` | feat: use phone keyboard geometry and block IME touches |
| `804710fcc` | test: cover keyboard adjust modes, landscape and toolbar mode |
| `b3b347112` | docs: describe phone keyboard and IME mode control |
| `c8aa84e69` | feat: serve microphone input from silence or a WAV source |
| `a8edc171b` | feat: answer IPermissionChecker from the runtime permission store |
| `73888519d` | docs: describe microphone source controls and limits |
| `d112b49e3` | docs: set status HEAD to the current work branch |

Report and tests are local and not pushed. No PR was created.
