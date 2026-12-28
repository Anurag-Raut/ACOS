# V012-VIDEO-RECORD — record video from a Surface

## Summary

| Item | Status |
|---|---|
| `MediaCodec.createInputSurface()` | Works (`scenarios/media-projection-encoder.yaml`, scenario matrix probe) |
| `MediaCodec.createPersistentInputSurface()` + `setInputSurface` | Works |
| `MediaCodec` byte buffers (`COLOR_FormatYUV420Flexible`) | Works (`BYTEBUF in=8 out=7`) |
| `MediaRecorder` `VideoSource.SURFACE` | Works; H.264 MP4 records from `MediaCodec` Canvas frames and `MediaProjection` |
| Screen capture recording to MP4 | Works; Host `ffprobe`/`ffmpeg` verified |
| Screen + microphone recording to MP4 | Works; H.264 + AAC 440 Hz tone verified |
| Camera2 → `MediaRecorder` `SURFACE` | Works; H.264 MP4 from real camera test-pattern frames |
| `MediaRecorder` `VideoSource.CAMERA` | Open: `UNSUPPORTED_ANDROID_API` (no API-1 `ICameraService.connect`) |
| CameraX `VideoCapture` | Open: `eglCreateWindowSurface` error `0x300d`, `H2BGraphicBufferProducer@2.0 getConsumerUsage: not supported` |
| RecorderX end-to-end | Works for video; records 720x1600 H.264 MP4. Playback audio capture is open, so output is video-only |
| `FLAG_SECURE` masking, virtual display callbacks, missing-sink note, AOSP permission texts | Done and tested |
| Live wallpaper `WallpaperInfo` after set | Done; reports the component, no home-screen wallpaper is drawn |
| Documentation and release notes | Updated in place; `docs/MODULES.md` regenerated |
| Required full Rust test suite | One test failed (`WallpaperInfo` parcelable drift), fixed in `69540dd56`; targeted tests pass. Full suite rerun is open |
| Push | Not done; branch is local |

## Root causes and fixes

1. **`bad_weak_ptr` in `Component::asInputSink` (`07b0bdd9c`).** The Codec2 components run in-process inside the Guest App Process through `libacos_media.so`. The component store returned raw pointers without a `shared_ptr` owner, so `weak_from_this` in `Component::asInputSink` threw. `libacos_media.so` now keeps a shared pointer owner for every component. The log line `Cannot find an IOmxStore service` was only a side message on the same path; it was not the cause.
2. **Input-surface timing and reentrant buffer release (`5f21093e2`).** The media shim normalizes `GraphicBufferSource`/codec output timestamps and moves reentrant `GraphicBufferSource::onInputBufferEmptied` calls to a worker thread. This removes the deadlock/crash on the `MediaCodec` and `MediaRecorder` input-surface paths.
3. **Camera timestamps (`2e7d300f7`).** Camera frames started at a fixed `1e9` ns timestamp, below `StagefrightRecorder` `GraphicBufferSource` `skip-frames-before`, so every camera frame was dropped. Timestamps now use `CLOCK_BOOTTIME` and increase strictly per frame.
4. **MediaProjection review points (`97f1dc4b6`).**
   - Layers with `FLAG_SECURE` composite as opaque black in projection frames.
   - `IVirtualDisplayCallback` receives `onPaused`, `onResumed` and `onStopped`, matching `VirtualDisplayAdapter`.
   - A capture with no frame sink records one `unsupported.jsonl` note.
   - `PermissionEnforcer` `SecurityException` texts match AOSP.
5. **Live wallpaper state (`e3594a348`, `69540dd56`).** `setWallpaperComponent` stores the component, `getWallpaperInfo`/`getWallpaperInfoWithFlags` return `WallpaperInfo` truthfully, and `WallpaperInfo.writeToParcel` uses `writeInt(bool ? 1 : 0)` as in API 34 AOSP. The fixture checks `getWallpaperInfo` after Set.
6. **Binder and compat follow-ups.** `ae7f51d9f` releases foreign node holders on guest unref. `78b914303` accepts custom leaf `View` animation nodes in the compat path.

## Probe results

| Path | Result |
|---|---|
| `MediaCodec.createEncoderByType("video/avc")` + `configure` + `createInputSurface` | `INPUT create surface=true` |
| `createPersistentInputSurface` + `setInputSurface` + `start` | `PERSIST created=true`, `setInputSurface ok`, `start ok` |
| Byte buffers `COLOR_FormatYUV420Flexible` | `BYTEBUF in=8 out=7` |
| `MediaRecorder` `VideoSource.SURFACE` | `RECSURF start=ok`; the encoder scenario draws 3 Canvas frames and stops with bytes=3324 |
| `MediaRecorder` `VideoSource.CAMERA` | `RECCAM start failed` (`UNSUPPORTED_ANDROID_API`, API-1 camera connect absent) |
| CameraX `VideoCapture` | Binds and starts `PendingRecording`/`Recording`, then fails at `eglCreateWindowSurface` (`0x300d`, `H2BGraphicBufferProducer getConsumerUsage` unsupported) |
| Camera2 repeating capture into `MediaRecorder.getSurface()` | Works: `RECORD opened id=0`, `RECORD repeating`, `RECORD stop=ok bytes=32010` |

## Host MP4 verification

All files were copied out of the Session and inspected on the Host with `ffprobe -count_frames` and `ffmpeg` frame/audio extraction.

| Recording | Streams | Frames / duration | Size | Content evidence |
|---|---|---|---|---|
| Camera2 → MediaRecorder | H.264 video 640x480, 30000/1001 fps | 90 frames, 3.009478 s | 32,010 bytes | Decoded frames show the camera color-bar pattern matching the expected test colors |
| MediaProjection screen | H.264 video 160x284 | 30 frames, 3.016278 s | 24,573 bytes | Decoded frames are non-black and changing; `#336699` swatch covers 24.24 % |
| MediaProjection screen + mic | H.264 video 160x284 + AAC mono 44.1 kHz | 29 video frames + 124 AAC frames, 2.914600 s | 47,341 bytes | Video as above; decoded audio is the 440 Hz tone (magnitude 3351.7, RMS 2769.3) |
| RecorderX real app | H.264 video 720x1600, 119/12 fps | 326 frames, 32.800500 s | 4,346,233 bytes | Decoded frames 0, 100 and 325 are non-black; frame 0 and 100 differ slightly, frame 0 and 325 differ strongly (RMS ~104) |

## Scenarios

| Scenario | Result | Notes |
|---|---|---|
| `scenarios/media-projection-encoder.yaml` | pass | `ENCODER mediarecorder surface=true`, `stop=ok bytes=3324`; 54 codecs listed |
| `scenarios/media-projection-record.yaml` | pass | `RECORD stop=ok bytes=24573` |
| `scenarios/media-projection-record-mic.yaml` | pass | `RECORDMIC stop=ok bytes=47341`; microphone source released (`active_records: 0`) |
| `scenarios/camera-record.yaml` | pass | `RECORD stop=ok bytes=32010` |
| `scenarios/negative/camera-record-wrong.yaml` | fail as expected | `ASSERTION_FAILED` on expecting `bytes=0` when the file has 32,010 bytes |

## RecorderX end-to-end

- Launched the real `com.zygisk_enc.RecorderX` APK with `core:real`, `system.permissions:real`, `system.media-projection:real` and `media.playback:real`.
- Granted camera, microphone and notification prompts; dismissed the support dialog; tapped Start Recording and accepted the API 34 MediaProjection consent dialog (`Start now`).
- The app created `/Movies/RecorderX/RecorderX_20261228_052052.mp4` in shared storage. Host `ffprobe` reports H.264 720x1600, 326 frames, 32.800500 s, 4,346,233 bytes. Decoded frames are real screen content and change over time.
- Audio fallback: RecorderX calls `AudioRecord.Builder.buildAudioPlaybackRecord`, which calls `IAudioService.registerAudioPolicy`. ACOS returns `IllegalArgumentException: bad request for android.media.IAudioService::registerAudioPolicy: arg 0 ... no parcelable codec for android.media.audiopolicy.AudioPolicyConfig`. The app catches this and records video only. The app log still prints `Recording session started successfully`; the MP4 has one video stream and no audio stream.

## Open limits

- **Playback audio capture:** `IAudioService.registerAudioPolicy` / `AudioPolicyConfig` parcelable is not implemented. RecorderX records video-only. This is not a video blocker.
- **`MediaRecorder.VideoSource.CAMERA`:** answers `UNSUPPORTED_ANDROID_API` because ACOS has no API-1 `ICameraService.connect`. Camera2 apps work by sending camera frames into `MediaRecorder.getSurface()`.
- **CameraX `VideoCapture`:** binds and starts but the EGL window surface fails (`eglCreateWindowSurface` error `0x300d`; `H2BGraphicBufferProducer@2.0 getConsumerUsage: not supported`).
- **Live wallpaper drawing:** Set and `WallpaperInfo` work, but no home-screen wallpaper is drawn behind apps.
- **Single-app screen capture:** still returns `RESULT_CANCELED`; entire-screen capture works.
- **Known baseline test:** `crates/acos-binder-peer/tests/peer.rs::soft_unsupported_note_is_logged_as_an_unsupported_record` was failing on the base branch with a stale drag parcel expectation; it is outside the required package list and was not changed.
- **Full test rerun:** the last full run passed 2,840 tests and failed only `acos-services` `parcelable::codec_field_orders_match_the_framework_dex` on `WallpaperInfo` field encoding. Commit `69540dd56` fixed it; targeted `parcelable` (28 passed), `wallpaper_state` (10), `media_projection_capture` (3), `w35_composite` (5), docs/guide/documentation_args (1/4/14) and `modules_doc` (2) pass. Rerun the full required suite on resume.

## Commits (branch `v0120/video-record`, not pushed)

- `07b0bdd9c` fix(media): initialize shared input-sink ownership for Codec2 components
- `5f21093e2` fix(media): normalize input-surface video timing and defer reentrant buffer release
- `68052e90f` test(media-projection): add video input surface probes
- `97f1dc4b6` fix(media-projection): mask secure layers and deliver virtual display callbacks
- `e3594a348` feat(wallpaper): store live wallpaper component and report WallpaperInfo
- `ae7f51d9f` fix(binder): release foreign node holders on guest unref
- `78b914303` fix(compat): accept custom leaf View animation nodes
- `2e7d300f7` fix(camera): use boottime sensor timestamps
- `f8c109370` test(media-projection): add screen recording probes and scenarios
- `47b176f8f` test(camera): add camera and CameraX video recording probes
- `370391be7` test(wallpaper): verify WallpaperInfo after set
- `ed74eb7c8` docs: document video recording and media projection limits
- `69540dd56` fix(wallpaper): match WallpaperInfo boolean fields to AOSP writeInt

## Tests and builds

Run environment: `source tools/dev/agent-env.sh`, `CARGO_TARGET_DIR=$PWD/.cache/target`, `CARGO_BUILD_JOBS=10`, `ACOS_ALLOW_ART_SKIP=1`, private `ACOS_RUNTIME_DIR` under the worktree; `ACOS_ART_SYSROOT` unset for cargo tests so `acos-cli` root resolution tests stay aligned with the checkout.

| Command | Result |
|---|---|
| `cargo build --release -p acos-cli -p acos-art -p acos-mcp -p acos-netd -p acos-webview` | pass; all five bins present: `acos` 49,121,496 bytes, `acos-art` 25,026,088, `acos-mcp` 34,028,976, `acos-netd` 1,636,144 (unchanged), `acos-webview` 3,019,824 |
| `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-services -p acos-wm -p acos-art -p acos-cli -p acos-mcp` | 182 result blocks: 2,840 passed, 1 failed, 40 ignored, 1 counted skip; failure was `codec_field_orders_match_the_framework_dex` (`WallpaperInfo` 6/12 fields). Fixed after the run |
| Targeted after fix: `cargo test -p acos-services --test parcelable --test wallpaper_state --test media_projection_capture --test w35_composite` | 28 + 10 + 3 + 5 passed, 0 failed |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | 1 + 4 + 14 passed, 0 failed |
| `cargo test -p acos-services --test modules_doc` | 2 passed, 0 failed |
| `tools/verify/check-layout.sh` | Pending on resume after report commit |

Notes: without `ACOS_ALLOW_ART_SKIP=1`, the prereq-gated `sandbox_s8` live hostile test fails by design because `ACOS_S8_LIVE_HOSTILE=1` is unset; this matches other V012 reports. One earlier run had a transient `acos-art` `live_view` slow-reader failure that passed in isolation; the clean full run above passed all `acos-art` tests. `ACOS_ART_SYSROOT` must not be exported during the cargo suite because `acos-cli` has a root-resolution test that expects it unset.

## Cleanup pending on resume

- Remove `.cache/tmp` scratch evidence (MP4s, PNG/WAV extracts, JSON/log captures), `.cache/compat-run/416283`, and the private test runtime directories under `.cache/rt-v012-video*`.
- Destroy or confirm no Session remains for `s_v012_rx`; no `acos serve` process was running at pause.
- Run `tools/verify/check-layout.sh` and the full required test suite on the final head; update this report with exact final counts.
