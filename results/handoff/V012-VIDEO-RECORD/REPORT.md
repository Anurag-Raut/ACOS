# V012-VIDEO-RECORD — record video from a Surface (v0.12.0)

Branch: `v0120/video-record` (worktree `wt-v012-apps`). No push and no PR.

## Summary

| Review item | Result | Evidence |
|---|---|---|
| 1. Agent screenshots keep `FLAG_SECURE` pixels | **Done** | `89bbd585c`; `w35_composite` tests both direct and inherited secure layers; `scenarios/media-projection-secure.yaml` passes: projection frame `px=#ff000000`, agent capture region hash `06f2842c9b55...` |
| 2. MP4 checks decode frames and sound | **Done** | `d6816d144`; fixtures decode with `MediaExtractor` + `MediaCodec`; scenarios assert metadata, 3–5 known pixels, content change and 440 Hz tone; negative asserts a wrong first colour, not `bytes=0` |
| 3. CameraX `VideoCapture` | **Works** | `f48342bac`; `H2BGraphicBufferProducer@2.0 getConsumerUsage` and `EGLExt` JNI; `scenarios/camerax-video-record.yaml` records 1024x2048 H.264, 42 frames, 2493 ms |
| 4. `MediaRecorder.VideoSource.CAMERA` | **Honest refusal kept** | `463cb4105`; `prepare()` succeeds, `start()` fails with `RuntimeException: start failed.`; API-1 `ICameraService.connect` answers `UNSUPPORTED_OPERATION` (`hw.camera: connect (API-1 camera)`) |
| 5. Playback audio capture | **Works** | `936282c7d`; `AudioPolicyConfig` + mix routing + `forceRemoteSubmixFullVolume`; `scenarios/media-projection-playback-capture.yaml` records 48000 frames of 440 Hz (`tone=true`); RecorderX records H.264 + AAC |
| 6. Shim safety | **Done** | `7a4a3ee10`; build-id check, component entry release, per-recorder input-surface bindings; sequential and parallel recordings pass with distinct frames |
| 7. Report | **Written** | This file |
| 8. Wider `_endless_animation_node` rule | **One app changes** | Matrix Rain Live Wallpaper: degraded `OBSERVATION_UNSETTLED` (`queue`) with the old rule, **works** with the wider rule (`app.matrixrain.MatrixRainView`, 3 frames); screenshot checked |
| Full Rust test suite | **3,426 passed, 0 failed** | Required five crates: 3,426 passed, 0 failed, 42 ignored, 1 skipped by `ACOS_ALLOW_ART_SKIP`; details below |
| Doc contract tests | **21 passed, 0 failed** | `acos-mcp` docs/guide/documentation_args 19 passed and `acos-services` `modules_doc` 2 passed |
| Release binaries | **Built** | `acos`, `acos-art`, `acos-mcp`, `acos-netd`, `acos-webview` |
| Layout and private-data check | **pass** | `tools/verify/check-layout.sh`: `check-private: ok`, `check-layout: ok` |

## Supported video and audio paths

| Path | Result |
|---|---|
| `MediaCodec.createInputSurface()` | Works (`scenarios/media-projection-encoder.yaml`) |
| `MediaCodec.createPersistentInputSurface()` + `setInputSurface` | Works |
| `MediaCodec` byte buffers (`COLOR_FormatYUV420Flexible`) | Works (`BYTEBUF in=8 out=7`) |
| `MediaRecorder` `VideoSource.SURFACE` | Works; records H.264 MP4 from `MediaProjection` and `MediaCodec` Canvas frames |
| MediaProjection screen recording | Works; with and without microphone (`scenarios/media-projection-record.yaml`, `media-projection-record-mic.yaml`) |
| Camera2 -> `MediaRecorder` `SURFACE` | Works (`scenarios/camera-record.yaml`) |
| CameraX `VideoCapture` | Works (`scenarios/camerax-video-record.yaml`) |
| Playback audio capture | Works (`scenarios/media-projection-playback-capture.yaml`) |
| RecorderX real app | Works with internal sound: H.264 720x1600 + AAC stereo 44.1 kHz MP4 |
| `MediaRecorder.VideoSource.CAMERA` | Not implemented in v0.12.0; answers through the absent API-1 camera path with a real `start failed.` |
| Live wallpaper `WallpaperInfo` | Stores the component and reports it; no home-screen wallpaper is drawn |

## Root causes and fixes

1. **`bad_weak_ptr` in `Component::asInputSink` (`07b0bdd9c`).** Codec2 components run in-process through `libacos_media.so`. The component store returned raw pointers without a `shared_ptr` owner, so `weak_from_this` threw. The shim keeps a shared owner for every component.
2. **Input-surface timing and reentrant buffer release (`5f21093e2`).** The media shim normalizes `GraphicBufferSource`/codec timestamps and moves reentrant `GraphicBufferSource::onInputBufferEmptied` calls to a worker thread.
3. **Camera timestamps (`2e7d300f7`).** Camera frame timestamps use `CLOCK_BOOTTIME` and increase strictly per frame, above `GraphicBufferSource` `skip-frames-before`.
4. **MediaProjection review points (`97f1dc4b6`).** `FLAG_SECURE` layers composite opaque black in app captures; `IVirtualDisplayCallback` receives `onPaused`, `onResumed` and `onStopped`; a capture with no frame sink records one `unsupported.jsonl` note; `PermissionEnforcer` texts match AOSP.
5. **Live wallpaper state (`e3594a348`, `69540dd56`).** `setWallpaperComponent` stores the component, `getWallpaperInfo` reports it, and `WallpaperInfo.writeToParcel` uses `writeInt` for booleans as in API 34 AOSP.
6. **Agent capture and secure layers (`89bbd585c`).** `SurfaceState::capture_composite` keeps the real pixels for agent captures. App-facing consumers (`MediaProjection`, virtual display frames, `UiAutomation.takeScreenshot`) call `capture_composite_secure_masked`, which paints visible secure layers and their children black. PixelCopy does not use this path. `w35_composite` tests direct and inherited secure layers for both captures; `media-projection-secure` checks the projection frame `px=#ff000000` and the agent screenshot colour hash.
7. **MP4 decode checks (`d6816d144`).** The fixtures open their recorded files with `MediaExtractor` and `MediaCodec`, then log width, height, duration, frame count, rotation, sampled colours in the first and last frame, change flags and audio statistics. Scenarios assert these values. `scenarios/negative/camera-record-wrong.yaml` asserts a black first frame and fails with `ASSERTION_FAILED`; it no longer tests `bytes=0`.
8. **CameraX `VideoCapture` (`f48342bac`).** The known `libgui` build answers `H2BGraphicBufferProducer@2.0 getConsumerUsage` (`RGBA` and `GPU` usage bits) and the guest registers the `EGLExt` JNI natives. CameraX binds, records, injects a scripted frame and finalizes an MP4. The decode check finds 42 frames at 1024x2048 and a changed frame pair (`diff_max=129`, `diff_mean=89.64`).
9. **`MediaRecorder.VideoSource.CAMERA` (`463cb4105`).** `StagefrightRecorder.prepare()` succeeds. `start()` reaches the legacy API-1 `ICameraService.connect` call, which ACOS does not serve. The call answers `Status(-7, EX_UNSUPPORTED_OPERATION)` naming `hw.camera: connect (API-1 camera)`; `start()` throws `RuntimeException: start failed.` and writes no file. Camera2 apps record through `MediaRecorder.getSurface()`.
10. **Playback audio capture (`936282c7d`).**
    - `IAudioService.registerAudioPolicy` decodes `AudioPolicyConfig` (`AudioMix`, `AudioMixingRule`, `AudioFormat`, `AudioAttributes`) in `crates/acos-services/src/parcelable.rs` and `media_playback/capture.rs`. It checks registration permissions, mix rules and formats, holds callback/token/projection binder references, and releases them on unregister or process death.
    - Playback-capture `AudioRecord` sources read from a `REMOTE_SUBMIX` mix address. `route_playback_capture` mixes the emitted PCM of active `AudioTrack`s that match the mix rules. It honours track usages, the mix format, and `AudioAttributes.ALLOW_CAPTURE_BY_*` / `AudioManager.setAllowedCapturePolicy` flags (`FLAG_NO_MEDIA_PROJECTION`, `FLAG_NO_SYSTEM_CAPTURE`).
    - `forceRemoteSubmixFullVolume` requires `CAPTURE_AUDIO_OUTPUT`, tracks the callback binder, holds its reference, refuses duplicates and releases it on stop, death or scope cleanup. RecorderX logcat shows `Will record from REMOTE_SUBMIX at full fixed volume`.
    - The playback capture scenario records 48000 frames in 1000 ms of a 440 Hz stereo USAGE_MEDIA track as mono 48 kHz PCM (`amp440=15164.8`, `ratio=1.38`, `tone=true`, `errors=0`) and leaves `microphone.active_records: 0`.
11. **Shim safety (`7a4a3ee10`).** The shim reads GNU build IDs once for `libcodec2_client.so`, `libsfplugin_ccodec.so`, `libstagefright.so` and `libcodec2_hidl@1.2.so`; on a mismatch or missing library it logs `unsupported: <library> build <id> (expected <id>)` and refuses the media bridge/component instead of using a fixed offset. It erases a `g_weak_components` entry when its component is released. It replaces the single `g_gbs_self` with per-recorder input-surface bindings. `scenarios/media-projection-recorders.yaml` records two files one after the other and two at the same time; all four decode with 17 frames and distinct colours. The alternate-build refusal path was reviewed in code, but a second sysroot build was not available for a live run.
12. **Runner rule (`78b914303`).** `_endless_animation_node` now accepts a leaf `*View` subclass that is not a layout container or WebView. The old rule accepted only the exact class `View` (plus `ProgressBar`, `ImageView`, `SurfaceView`/`TextureView`). Matrix Rain Live Wallpaper is the only app in the saved sweeps and the 35-app recheck that changes result: with the old rule it is degraded `OBSERVATION_UNSETTLED` (`the last observation is not settled (queue)`); with the wider rule it is **works** with `endless animation: app.matrixrain.MatrixRainView [0,0][1080,2400] (3 frames)`. The screenshot shows the real Matrix Rain preview: title `>_ matrixrain`, falling green glyphs, `Set Live Wallpaper` and `Customization Settings`. Other saved endless-animation proofs use `android.view.View`, `android.widget.ProgressBar`, `android.view.TextureView` or an Open Camera `SurfaceView` subclass; those were accepted before. Periodic-queue apps such as pitcher do not use this rule.

## Scenario results

All runs used `acos verify` with the release binaries and `ACOS_ART_SYSROOT` pointing at the API 34 sysroot.

| Scenario | Result | Key evidence |
|---|---|---|
| `media-projection-secure` | pass | projection frames `FRAME w=8 h=8 px=#ff000000`; agent region hash `06f2842c9b5539ef8b36edfa59232b29da64e86a842e4ea0aff685e72cf7aa00` |
| `media-projection-encoder` | pass | codec count 54; `mediarecorder stop=ok bytes=3433`; `VIDEO label=encoder w=64 h=64 dur_ms=451 frames=3 ... changed=true match=true` |
| `media-projection-record` | pass | `RECORD stop=ok bytes=28982`; `VIDEO label=screen w=160 h=284 dur_ms=3017 frames=30 rot=0 ... first=#326696... last=#0066ca... changed=true match=true` |
| `media-projection-record-mic` | pass | `RECORDMIC stop=ok bytes=51696`; video 29 frames, 2914 ms; `AUDIO label=mic sr=44100 ch=1 dur_ms=2879 mm_dur_ms=2914 frames=126976 rms=2717.0 amp440=3717.9 ratio=1.37 tone=true match=true`; microphone `active_records: 0` |
| `media-projection-recorders` | pass | `RECSEQ` and `RECPAR`: `seq_a`/`seq_b` and `par_a`/`par_b` each 17 frames, 1023 ms, colours `#346798 -> #326696` and `#9a3467 -> #993365`, `changed=true match=true` |
| `camera-record` | pass | `RECORD stop=ok bytes=31994`; `VIDEO label=record w=640 h=480 dur_ms=3003 frames=89 rot=0 first=#ffffff,#fe0100,#0000fc last=#ffffff,#fd0000,#0000fc changed=true match=true` |
| `camerax-video-record` | pass | `RECORD finalize err=0 bytes=102342 cause=none`; `VIDEO label=record w=1024 h=2048 dur_ms=2493 frames=42 rot=0 first=#fd01fc,#00fe00,#fd01fc,#00fe00,#fd01fc last=#ffffff,#fd0000,#00fe00,#0000fc,#fdff00 diff_max=129 diff_mean=89.64 changed=true match=true` |
| `media-projection-recorder-camera-legacy` | pass | `RECCAM prepare=ok`; `RECCAM err=java.lang.RuntimeException: start failed.`; logcat `Status(-7, EX_UNSUPPORTED_OPERATION): 'unsupported Android API: android.hardware.ICameraService code 3 (hw.camera: connect (API-1 camera))'`; `MediaRecorder: start failed: -19` |
| `media-projection-playback-capture` | pass | `AUDIOCAP state=1 sr=48000 ch=1 frames=48000 dur_ms=1000 rms=11018.3 peak=16000 amp440=15164.8 ratio=1.38 tone=true errors=0`; `microphone.active_records: 0` |
| `negative/camera-record-wrong` | fail as expected | `ASSERTION_FAILED: log assertion did not hold`; real decoded first frame is `#ffffff,#fe0100,#0000fc`, not black |

## RecorderX end-to-end and Host ffprobe

RecorderX (`com.zygisk_enc.RecorderX`) launched on ART with `core:real`, `system.permissions:real`, `system.media-projection:real` and `media.playback:real`. The UI default audio source was `SYS` (internal sound). After the camera, audio and notification prompts and the MediaProjection consent (`Start now`), the app recorded `Movies/RecorderX/RecorderX_20261228_155731.mp4` in shared storage (3,453,307 bytes).

Logcat evidence:

- `V android.media.AudioRecord: Will record from REMOTE_SUBMIX at full fixed volume`
- `I RecorderX_Session: Recording session started successfully`
- `D RecorderX_Session: Muxer started (videoTrack=0, audioTrack=1, originUs=24320435918, firstVidUs=24320435918, firstAudUs=24320436340, preBufferedVideo=1, preBufferedAudio=1)`

Host `ffprobe -v error -show_entries format=duration,size,bit_rate:stream=index,codec_name,codec_type,width,height,r_frame_rate,avg_frame_rate,nb_frames,sample_rate,channels,duration -of json` output:

```json
{
    "programs": [
    ],
    "stream_groups": [
    ],
    "streams": [
        {
            "index": 0,
            "codec_name": "h264",
            "codec_type": "video",
            "width": 720,
            "height": 1600,
            "r_frame_rate": "179/6",
            "avg_frame_rate": "2850000/286583",
            "duration": "28.658300",
            "nb_frames": "285"
        },
        {
            "index": 1,
            "codec_name": "aac",
            "codec_type": "audio",
            "sample_rate": "44100",
            "channels": 2,
            "r_frame_rate": "0/0",
            "avg_frame_rate": "0/0",
            "duration": "28.630204",
            "nb_frames": "1233"
        }
    ],
    "format": {
        "duration": "28.658300",
        "size": "3453307",
        "bit_rate": "963994"
    }
}
```

The RecorderX Session was destroyed after the test.

## Open limits

- **`MediaRecorder.VideoSource.CAMERA`**: not implemented. The API-1 `ICameraService.connect` path is absent and fails honestly. Camera2 and CameraX work through camera frames and `MediaRecorder.getSurface()` / `VideoCapture`.
- **Playback capture scope**: the mix captures guest `AudioTrack` PCM that matches the registered policy. It is not a hardware audio line capture. Non-linear encodings and non-player mix targets are refused or skipped.
- **Build-id gates**: the Codec2 shim and the `H2BGraphicBufferProducer` patch apply only to the API 34 library builds listed in the code. Other builds log the unsupported mismatch and keep the stock path.
- **Single-app screen capture**: still returns `RESULT_CANCELED`.
- **Live wallpaper drawing**: Set and `WallpaperInfo` work, but no home-screen wallpaper is drawn behind apps.
- **Known baseline test**: `crates/acos-binder-peer/tests/peer.rs::soft_unsupported_note_is_logged_as_an_unsupported_record` is outside the required package list and was not changed.
- **Matrix Rain**: the wider endless-animation rule changes this one app result. The app preview is real and animated, but the result depends on a rule change that only this app uses.

## Commits (branch `v0120/video-record`, not pushed)

Part 1:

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
- `f528630d5` docs: add V012 video recording handoff report

Review part 2 and merge:

- `9b6b8e43d` Merge branch `release/0.12.0` into `v0120/video-record`
- `89bbd585c` fix(capture): keep secure pixels in agent captures and mask app captures
- `7a4a3ee10` fix(media): guard shim ABI and isolate per-recorder input surfaces
- `d6816d144` test(media): decode recorded MP4 frames and audio in fixtures
- `f48342bac` feat(media): support H2B consumer usage and EGLExt for CameraX video capture
- `463cb4105` test(camera): record the honest API-1 refusal for VideoSource.CAMERA
- `936282c7d` feat(media): capture playback audio through AudioPolicy and AudioRecord
- Documentation and report update: separate commit on the same branch

## Tests and builds

Run environment: `source tools/dev/agent-env.sh`, `CARGO_TARGET_DIR=$PWD/.cache/target`, `CARGO_BUILD_JOBS=10`, private `ACOS_RUNTIME_DIR` and `ACOS_SESSION_SOCKET`, `ACOS_NETD_BIN=$PWD/.cache/target/release/acos-netd`. `ACOS_ART_SYSROOT` is unset for Cargo tests.

| Command | Result |
|---|---|
| `cargo build --release --bin acos --bin acos-art --bin acos-mcp --bin acos-netd --bin acos-webview` | **pass**; all five binaries rebuilt |
| `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-services -p acos-wm -p acos-art -p acos-cli -p acos-mcp` | **pass** (`rc=0`): 3,426 passed; 0 failed; 42 ignored; 0 measured; 0 filtered out across 261 test binary runs (including doc tests). One skipped test: `SKIP SUMMARY: 1 test(s) skipped in this process (ACOS_ALLOW_ART_SKIP or a private reference app that is absent)` during `acos-cli` `tests/sandbox_s8.rs` |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | **pass**: `docs` 1 passed; `documentation_args` 4 passed; `guide` 14 passed; 0 failed; 0 ignored (19 total) |
| `cargo test -p acos-services --test modules_doc` | **pass**: 2 passed; 0 failed; 0 ignored |
| `python3 -I tools/compat/test_run_app_set.py` | **207 tests OK** |
| `tools/verify/check-layout.sh` | **pass**: `check-private: ok`; `check-layout: ok` |
