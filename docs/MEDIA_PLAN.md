# Media / Video & Audio Playback Plan (`ExoPlayer` / `MediaCodec` / `MediaPlayer` / `AudioTrack`)

Status: M1-M8 are implemented (see `results/handoff/MEDIA-E2E/REPORT.md`); sections 1-2 keep the original recon measured on `main` (`6ff3aabea`), real ART (`raydo verify --engine art`, API 34 `x86_64`). Roadmap item: Tier 2 #7 (`docs/ROADMAP.md`).
Probe sources (`media-probe`) stayed local in `/tmp/raydo-media-spec/` (not committed); slice `M2` commits the framework-only fixture under `fixtures/apps/media-playback-probe/`.

---

## 1. Current State & Empirical Measurements

### 1.1 What Raydo has today

- **`core` `audio` (`crates/raydo-services/src/misc.rs:1980-2041`, `registry.rs:64,479,636`)**: registers `audio` (`android.media.IAudioService`), but implements only four methods: `areNavigationRepeatSoundEffectsEnabled` (`false`), `playSoundEffect` (records `(effect, user)` in `AudioState::effects`), `playSoundEffectVolume` (no-op), and `isMasterMute` / `isStreamMute` (`false`). Every other `IAudioService` transaction returns structured `UNSUPPORTED_ANDROID_API`.
- **`media.session` (`crates/raydo-services/src/modules/media_session.rs`)**: attachable module (`off`/`stub`/`scripted`, hot attach, 1 MiB / 5 ms budget) serving `media_session` (`ISessionManager`, `ISession`, `ISessionController`). It covers `MediaSession` metadata, `PlaybackState`, agent transport callbacks (`play`, `pause`, `next`, `seek`), the play queue (`setQueue`, kept as the app wrote it), artwork in shared memory (kept as its file descriptor), and `ISessionManager` volume-key/suggested-stream dispatch (codes 7/8/9, including the off tombstone) against the shared `IAudioService` state, **not** audio output, audio focus, codecs, extractors, or video rendering.
- **`media_router` (`MediaRouterService` in `crates/raydo-services/src/misc.rs`)**: a `core` service. It gives the answers of a device whose only output is the built-in speaker. An app can register, set a discovery request and select its own route. `getState` returns null, because AOSP gives the global route state only to a client with `CONFIGURE_WIFI_DISPLAY`. The app builds the speaker route itself from `IAudioService`. `isPlaybackActive` reads the shared audio state. `getSystemRoutes` returns the speaker route. `getSystemSessionInfo` and `getSystemSessionInfoForPackage` return the system session that selects that route. An app can register a `MediaRouter2` router and set its discovery or listing preference; no remote provider exists, so `getRemoteSessions` is empty and no callback fires. A2DP and the volume of a global route are refused by name. This replaces the old decision to refuse the whole service, because a real device never fails there (VLC closed on `MediaRouter.getInstance`).
- **Guest `Surface` / C1 compositor (`crates/raydo-services/src/surface_client.rs`, `crates/raydo-art/shim/gralloc_shim.c`, `render_shim.c`)**:
  - `SurfaceView` (`SurfaceControl` + `BLASTBufferQueue` + `Surface`) JNI natives are registered in `LaunchMain.java:5275-5286`, and `gralloc_shim.c` already supports `HAL_PIXEL_FORMAT_RGBA_8888` (`1`), `HAL_PIXEL_FORMAT_BLOB` (`0x21`), and `HAL_PIXEL_FORMAT_YCBCR_420_888` (`0x23`, planar I420 layout + `lockYCbCr`).
  - **Gap for video**: `surface_client.rs:415,1311` (`capture_composite` / `capture_layer`) rejects any layer buffer where `buffer.format != 1` (`CompositeError::UnsupportedFormat`). Video decoders (`CCodec` / `libcodec2_soft_*`) emit `YCbCr_420_888` (`0x23`) or `YV12` (`0x32315659`), so `SurfaceView` layers from a stock decoder fail capture unless converted. (Camera2 preview worked around this in `render_shim.c:630-635` by forcing `RGBA_8888`.)
  - **`TextureView`**: closed by the framework overlay (section 2.3). `SurfaceTexture` GL texture sampling requires software GLES (`RAYDO_GUEST_GLES`, property `raydo.guest.gles`).
- **Missing JNI registrations (`crates/raydo-art/guest/java/dev/acos/art/LaunchMain.java:5232-5459`)**:
  - None of the `libandroid_runtime.so` media registrations (`register_android_media_AudioSystem`, `AudioTrack`, `AudioRecord`, `AudioAttributes`, `AudioDeviceAttributes`, `AudioEffectDescriptor`, `AudioProductStrategies`, `AudioVolumeGroups`, `AudioVolumeGroupChangeHandler`, `MicrophoneInfo`, `ToneGenerator`, `audio_common_AidlConversion`, `midi`) are called in `LaunchMain.registerNatives()`, even though `libandroid_runtime.so` exports all of them.
- **Missing media Binder services (`crates/raydo-services/src/module.rs:988-1190`, `registry.rs`)**:
  - None of `media.player`, `media.extractor`, `media.audio_flinger`, `media.audio_policy`, `media.metrics`, `media.aaudio`, or `media.resource_manager` are registered or listed in `TOMBSTONES`.

### 1.2 What exists in the API-34 sysroot (`.cache/art/sysroot`)

All 33 APEX directories under `<sysroot>/system/apex/` are bind-mounted read-only at `/apex/<mount>` inside `bwrap` (`crates/raydo-art/src/lib.rs:1762`), and `ld.config.txt` sets `namespace.default.isolated = false` (`visible = true`).

| Asset in `.cache/art/sysroot` | Present? | Details verified on disk |
|---|---|---|
| `/apex/com.android.media.swcodec` | **Yes** | `bin/mediaswcodec` (11.7 KB), `etc/media_codecs.xml` (382 lines: full `c2.android.*` decoder/encoder XML for AVC/HEVC/VP8/VP9/AV1/MPEG4/H263/MPEG2/AAC/MP3/Opus/Vorbis/FLAC/AMR/G711/RAW), `lib64/libmedia_codecserviceregistrant.so`, `lib64/libcodec2_hidl@1.0..1.2.so`, and **28 stock `libcodec2_soft_*.so` plugins** exporting `CreateCodec2Factory` / `DestroyCodec2Factory` |
| `/apex/com.android.media` | **Yes** | `javalib/{updatable-media,service-media-s}.jar` and **10 stock extractors** under `lib64/extractors/` (`lib{aac,amr,flac,midi,mkv,mp3,mp4,mpeg2,ogg,wav}extractor.so`) exporting `GETEXTRACTORDEF` |
| `/system/bin/` media daemons | **Yes** | `mediaserver`, `mediaextractor`, `audioserver`, `mediametrics` |
| `/system/lib64/` native libs | **Yes** | `libmedia_jni.so`, `libmediandk.so`, `libmedia.so`, `libstagefright.so`, `libsfplugin_ccodec.so`, `libmedia_codeclist.so`, `libcodec2_client.so`, `libcodec2_vndk.so`, `libmediaplayerservice.so`, `libmediaextractorservice.so`, `libaudioclient.so`, `libaudioflinger.so`, `libaudiopolicyservice.so`, `libaaudioservice.so`, `libhidlbase.so` |
| `/vendor` media/audio configs | **No** | `/vendor` contains only `.no-fonts` (no `media_codecs_performance*.xml`, no `audio_policy_configuration.xml`, no vendor Audio/OMX HAL) |
| `/dev/hwbinder` (`hwservicemanager`) | **No** | `crates/raydo-binder-peer/native/binder_driver.c:2067` intercepts `/dev/binder`, `/dev/hwbinder`, and `/dev/vndbinder` onto the single `/dev/binder` `ServiceHost` socket, which does not serve `android.hidl.manager@1.0..1.2::IServiceManager`; `HidlServiceManagement::defaultServiceManager()` returns `null` |

### 1.3 Empirical measurements (`media-probe` on real ART, `6ff3aabea`)

Measured with a framework-only APK (`dev.raydo.probe.media`, targetSdk 34) exercising `AudioManager`, `AudioTrack`, `MediaCodecList`, `MediaCodec`, `MediaExtractor` (WAV & H.264/AAC MP4), `MediaMetadataRetriever`, and `MediaPlayer` with no modules attached:

| API probed | Measured Raydo behaviour today | Root cause |
|---|---|---|
| `AudioManager.getMode()` / `isMusicActive()` / `isVolumeFixed()` / `getStreamVolume()` / `getStreamMaxVolume()` / `requestAudioFocus()` | Throws `UnsupportedOperationException` (`IAudioService` codes `50`, `161`, `211`, `21`, `23`, `70`) | `AudioService` in `misc.rs` only handles 4 methods |
| `AudioManager.isStreamMute(STREAM_MUSIC)` | Returns `false` | Implemented in `misc.rs:2027` |
| `AudioManager.getProperty(...)` / `generateAudioSessionId()` | Throws `UnsatisfiedLinkError: No implementation found for int android.media.AudioSystem.native_getMaxChannelCount()` (then `NoClassDefFoundError`) | `LaunchMain.registerNatives()` omits `register_android_media_AudioSystem` |
| `AudioManager.getDevices(GET_DEVICES_OUTPUTS)` | Throws `UnsatisfiedLinkError: AudioPortEventHandler.native_setup(Object)` | Same missing `AudioSystem` / port-handler registration |
| `AudioTrack.getMinBufferSize(...)` / `new AudioTrack.Builder()...build()` | Throws `NoClassDefFoundError: android.media.AudioSystem` (called from `AudioFormat.<clinit>`) | Poisoned `AudioSystem` class init; even with JNI registered, `libaudioclient.so` loops forever waiting on `media.audio_flinger` |
| `new MediaCodecList(ALL_CODECS)` / `MediaCodec.createDecoderByType(...)` | Blocks **5,019 ms** in `waitForService('media.player')`, logs `HidlServiceManagement: getService: defaultServiceManager() is null`, then **crashes with `SIGABRT` (exit 134)** in `Codec2Client` (`Check failed: serviceManager Hardware service manager is not running.`) | `media.player` missing; `Codec2Client::GetService` calls `LOG(FATAL)` when `/dev/hwbinder` has no `hwservicemanager` |
| `MediaExtractor.setDataSource(...)` | Blocks **5,093 ms** in `waitForService('media.extractor')`, then throws `IOException: Failed to instantiate extractor.` | `media.extractor` missing; `ServiceManagerCppClient` polls 5 s before returning `NULL` |
| `MediaMetadataRetriever.setDataSource(...)` | **Hangs indefinitely** (> 45 s scenario timeout), logging `W MediaMetadataRetriever: MediaPlayerService not published, waiting...` every 5.5 s | `IMediaDeathNotifier::getMediaPlayerService()` retries `getService("media.player")` in an unbounded `while (binder == 0)` loop |
| `new MediaPlayer()` | **Hangs indefinitely** (> 45 s scenario timeout), logging `W AudioSystem: AudioFlinger not published, waiting...` every 5.5 s | `AudioSystem::get_audio_flinger()` retries `getService("media.audio_flinger")` in an unbounded loop |

**ExoPlayer / AndroidX Media3 check (host Gradle cache)**:
`androidx.media3:{media3-exoplayer,media3-common,media3-extractor,media3-container,media3-datasource,media3-ui,media3-session,media3-decoder,media3-exoplayer-hls,media3-exoplayer-dash,media3-exoplayer-smoothstreaming}:1.9.0` runtime JARs exist in `~/.gradle/caches/9.3.1/transforms/`. Bytecode inspection (`javap -c`) confirms Media3's demuxers/containers (`media3-extractor`) run **100% in-process in Java** (never touching `media.extractor`), while `ExoPlayer` initialization and playback hit: (1) `AudioManager` (`generateAudioSessionId`, `getProperty`, `getDevices`, `requestAudioFocus`), (2) `MediaCodecUtil.getDecoderInfos()` -> `new MediaCodecList(ALL_CODECS)` (instant `SIGABRT` today), (3) `MediaCodec.createByCodecName` -> `configure(..., surface, ...)` -> `queueInputBuffer`/`dequeueOutputBuffer`, and (4) `DefaultAudioSink` -> `AudioTrack` (`getMinBufferSize`, `write`, `getPlaybackHeadPosition`, `getTimestamp`).

---

## 2. AOSP-First Architecture Options & Trade-offs

Following `docs/ENGINEERING_POLICY.md` (reuse ladder: unchanged AOSP -> AOSP with config -> small shim -> subset -> custom only when justified) and `docs/internals/overview.md` (no `system_server`, keep per-session RAM low for N=10..20 parallel sessions):

### 2.1 Software Decoding (`MediaCodec` / `MediaCodecList`)

| Option | Rung | Mechanism | Pros | Cons / Verdict |
|---|---|---|---|---|
| **A. Full stock daemons (`mediaswcodec` + `mediaextractor` + `mediaserver` + `audioserver`) per Session** | Rung 1 | Boot the 4 stock native binaries inside each `bwrap`, add `hwservicemanager` (`/dev/hwbinder` + `BufferPool`) + dummy vendor audio HAL + vendor XMLs | 100% stock AOSP C++ stack | **Rejected as default**: 4 extra processes/Session (~60–120 MiB RAM), requires full HIDL `/dev/hwbinder` + FMQ in `raydo-binder-peer`, `minijail` seccomp conflicts inside Raydo seccomp, missing `/vendor` Audio HAL, and no deterministic capture/fault-injection hooks |
| **B. Host-shared `mediaswcodec` daemon** | Rung 2 | 1 `mediaswcodec` process on Host shared across Sessions | Amortizes static `.so` pages | **Rejected**: `.so` pages (`libcodec2_soft_*.so`) are already host-shared RO via Linux page cache when `dlopen`ed in-process; sharing a C++ video decoder across Sessions adds CVE blast radius and HIDL `BufferPool` cross-session IPC complexity for negligible RAM gain |
| **C. In-process stock APEX Codec2 + Extractor adapter (`libacos_media.so`, `real` profile) + lightweight Rust `stub`/`scripted` controls (Recommended)** | Rung 3 | A small native adapter in `raydo-art/shim` (loaded lazily **only** when `media.playback` is attached) wraps `/apex/com.android.media.swcodec/lib64/libcodec2_soft_*.so` (`CreateCodec2Factory` + `media_codecs.xml`) and `/apex/com.android.media/lib64/extractors/*.so` (`GETEXTRACTORDEF`) in-process, feeding `libstagefright` (`SetPreferredCodec2ComponentStore` / `Codec2Client` local `ComponentStore` + `IMediaExtractorService::setDefaultImpl` + `IMediaPlayerService::setDefaultImpl`) | **Zero extra daemons**, **zero `/dev/hwbinder` transport work**, real Google software decoders (AVC/HEVC/VP8/VP9/AV1/AAC/MP3/Opus/Vorbis/FLAC) & stock extractors, RO `.so` pages shared by Linux page cache across N=20 Sessions, **0 MiB / 0 ms when `off`** | Needs a focused C++ bring-up spike (`M3a`) to verify `libcodec2_hidl@1.2.so::ComponentStore` / `SetPreferredCodec2ComponentStore` symbol visibility and ABI against the image's `libstagefright.so` / `libcodec2_vndk.so` |
| **D. Pure Rust/stub metadata-only playback (no `libcodec2_soft_*`)** | Rung 5 | Static `MediaCodecList`, timer-driven `MediaPlayer`, synthetic colorbars `Surface` | Smallest code, zero C++ | **Only suitable for `stub` / `scripted` profiles**: fails real `ExoPlayer`/`Media3` verification where apps pass real AAC/H.264 packets to `MediaCodec` and inspect decoded `MediaFormat`, timestamps, and pixels |

### 2.2 Audio Sink (`AudioManager` / `AudioSystem` / `AudioTrack`)

Raydo runs headless with no ALSA/PulseAudio/PipeWire hardware. The clean AOSP-first design:
1. Register `LaunchMain` audio JNI methods (`register_android_media_{AudioSystem,AudioTrack,AudioAttributes,AudioDeviceAttributes,AudioEffectDescriptor,AudioProductStrategies,AudioVolumeGroups,AudioVolumeGroupChangeHandler,MicrophoneInfo,ToneGenerator,audio_common_AidlConversion}`) gated cleanly or always safe once `media.audio_flinger`/`media.audio_policy` handle tombstones without hanging.
2. Serve `audio` (`android.media.IAudioService`), `media.audio_policy` (`android.media.IAudioPolicyService`), and `media.audio_flinger` (`android.media.IAudioFlingerService`) in **Rust `raydo-services`** over Raydo's existing `/dev/binder` AIDL bridge (`libaudioclient.so` speaks standard AIDL on `IAudioFlingerService` via `AudioFlingerClientAdapter::createTrack`).
3. **`IAudioTrack` memfd FIFO + deterministic null/capture sink**: `createTrack` allocates a `memfd` containing `audio_track_cblk_t` + circular PCM buffer; a pacing task (or host tick) advances `mServer` at the stream's exact sample rate (`44100`/`48000` Hz), tracks `frames_written`, `underruns`, peak amplitude & non-silence RMS (proving real decoded PCM vs all-zero silence), and optionally writes WAV output to an artifact via `capture_audio`.

### 2.3 Video Frame Delivery (`SurfaceView` / `TextureView` / `ImageReader` / C1 Settle)

- **`SurfaceView` (ExoPlayer `PlayerView` default, `VideoView`, `MediaPlayer.setDisplay`)**:
  - Uses existing `SurfaceControl` + `BLASTBufferQueue` -> `surface_client.rs` + C1 (`raydo-wm`).
  - **Fix required (`M4`)**: `crates/raydo-services/src/surface_client.rs` (`capture_layer` / `capture_composite`) must decode `HAL_PIXEL_FORMAT_YCBCR_420_888` (`0x23`) and `HAL_PIXEL_FORMAT_YV12` (`0x32315659`) memfd buffers to RGBA for screenshots/compositing, rather than failing with `CompositeError::UnsupportedFormat`. `YCbCr_420_888` keeps the planar I420 layout (Y, then Cb, then Cr) that `gralloc_shim.c` already owns.
  - **Fix required (`M4`)**: `crates/raydo-art/shim/gralloc_shim.c` today allocates and `lockYCbCr`s only `YCbCr_420_888` (`do_lock_ycbcr` rejects any other format). `M4` adds `YV12` allocation sizing and a `lockYCbCr` path with the AOSP `YV12` plane order (Y, then **Cr**, then Cb; 16-byte-aligned strides), and `surface_client.rs` decodes each format with its own plane order. The existing I420 layout for `YCbCr_420_888` stays unchanged.
- **`ImageReader` (`MediaCodec` offscreen decode)**: works out-of-the-box with `gralloc_shim.c` (`YUV_420_888` and `RGBA_8888`) + `libmedia_jni.so`.
- **`TextureView`**: `TextureViewOverlay` (framework overlay, since v3) takes the newest buffer from the `SurfaceTexture` with the CPU and draws it on the software window canvas. It works without GLES. **`Surface.lockHardwareCanvas()`** (framework overlay v4) returns a software canvas through `lockCanvas(null)`, so a live wallpaper `WallpaperService.Engine` renders its frames on the Session compositor without hwui. See [`internals/decisions.md`](internals/decisions.md).
- **`SurfaceTexture` with a GL consumer**: needs `RAYDO_GUEST_GLES` (`angle-swiftshader`) (`M6`).
- **Settle semantics (ADR-0032)**: continuous video frames keep `BLASTBufferQueue` changing at 24–60 fps, so `strict` tap/wait settle would time out during playback. Scenarios either pause/seek to a target frame before `strict` `assert_region` checks, or use `settle: content` for player UI assertions while verifying rendered frames via `service_ctl media.playback status` (`has_video_frames: true`) and frame hashes.

### 2.4 Zero-Cost & Honesty Invariants

- **Zero cost when `off`**: `0 ms` boot / `0 MiB` RAM. `libacos_media.so` is never `dlopen`ed, no `libcodec2_soft_*.so` or extractors are mapped, and no `AudioTrack` pacing state exists.
- **No silent fake success**:
  - Unimplemented `MediaDrm` / Widevine L1 DRM, hardware codecs, spatial audio, or live microphone capture answer `UNSUPPORTED_ANDROID_API` / `UnsupportedSchemeException` (never fake-decrypted frames).
  - `real` vs `scripted` vs `stub` is explicitly named in `verdict.json` notes (`media.playback:real(swcodec,null-audio-sink)` vs `media.playback:scripted` vs `media.playback:stub`).
  - `DynamicsProcessing` is control-only. When it was enabled, the label is `real(swcodec,null-audio-sink,effects-unprocessed:DynamicsProcessing)`, because the measured samples are the samples before the effect. All other effects are refused by name.
  - `real` mode **must fail honestly** (`MediaCodec.CodecException` / `MediaPlayer.MEDIA_ERROR_UNKNOWN`) on corrupt bitstreams or unsupported MIME types (e.g., `video/dolby-vision`).

### 2.5 Input surfaces and video recording (v0.12.0)

Codec2 components are built in the Guest App Process by the in-process store.
The `bad_weak_ptr` crash in `Component::asInputSink` happened because the
component was not owned by a `shared_ptr`; "Cannot find an IOmxStore service"
was only a log line on the same path. `libacos_media.so` now keeps a valid
`shared_ptr` owner for each component, normalizes codec/`GraphicBufferSource`
timing, and defers reentrant `GraphicBufferSource::onInputBufferEmptied` to a
worker thread. Camera frame timestamps use `CLOCK_BOOTTIME` and increase
strictly, above `GraphicBufferSource` `skip-frames-before`.

Supported recording inputs:

- `MediaCodec.createInputSurface()` and
  `MediaCodec.createPersistentInputSurface()` + `setInputSurface` encode real
  frames with the stock `c2.android.*` encoders.
- `MediaRecorder` with `VideoSource.SURFACE` records H.264 MP4 from a
  `MediaProjection` virtual display, with or without microphone AAC audio
  (`scenarios/media-projection-record.yaml`,
  `scenarios/media-projection-record-mic.yaml`).
- Camera2 repeating capture into `MediaRecorder.getSurface()` records H.264
  MP4 (`scenarios/camera-record.yaml`).
- CameraX `VideoCapture` records H.264 MP4 from Camera2 frames
  (`scenarios/camerax-video-record.yaml`). The known `libgui` build answers
  `H2BGraphicBufferProducer@2.0 getConsumerUsage` and the guest registers the
  `EGLExt` JNI natives.
- Playback audio capture: `IAudioService.registerAudioPolicy` accepts
  `AudioPolicyConfig` (`AudioMix` and `AudioMixingRule`), enforces the
  registration permissions, and holds callback references. Playback-capture
  `AudioRecord` sources receive the mixed PCM of matching active `AudioTrack`s,
  honour usage, `ALLOW_CAPTURE_BY_*` policy and `forceRemoteSubmixFullVolume`
  (`scenarios/media-projection-playback-capture.yaml`). RecorderX with internal
  sound records H.264 video with AAC audio.

Open limits: `MediaRecorder.VideoSource.CAMERA` answers
`UNSUPPORTED_ANDROID_API` because Raydo has no API-1 `ICameraService.connect`;
`prepare()` succeeds, then `start()` fails with `RuntimeException: start
failed.` and logcat shows `Status(-7, EX_UNSUPPORTED_OPERATION)` naming
`hw.camera: connect (API-1 camera)`
(`scenarios/media-projection-recorder-camera-legacy.yaml`).

---

## 3. Recommended Design & Module Control Surface

### 3.1 Core Honesty Fixes (`M1` — no module, 0 MiB / 0 ms)

1. **Fast-fail tombstones for media services**: Add `media.player`, `media.extractor`, `media.audio_flinger`, `media.audio_policy`, `media.metrics`, `media.aaudio`, and `media.resource_manager` to `TOMBSTONES` (`module.rs`) with `AospReaction::Tombstone` (or `off_node` returning immediate failure instead of `checkService == null`), eliminating the 5 s `waitForService` stalls and the infinite `MediaMetadataRetriever` / `AudioSystem` retry loops. Verify C++ `interface_cast` / `pingBinder` behaviour against `libmedia.so` / `libaudioclient.so` so callers receive an immediate error instead of looping or null-dereferencing.
2. **Safe read-only `IAudioService` answers in `core` (`misc.rs`)** (baseline, not an owner decision; extends how `core` already answers `isMasterMute` / `isStreamMute`): Implement `getMode` (`0` = `MODE_NORMAL`), `isMusicActive` (`false`), `isVolumeFixed` (`false`), `getStreamMaxVolume` (`15`), `getStreamMinVolume` (`0`), `getStreamVolume` (`10`), `abandonAudioFocusRequest` (`1`) in `AudioService` so non-playback apps querying audio state do not crash with `UnsupportedOperationException`. Keep `requestAudioFocus` honest (`UNSUPPORTED_ANDROID_API` naming `media.playback` when off, or `AUDIOFOCUS_REQUEST_GRANTED` when `media.playback` is attached).
3. **Prevent `MediaCodecList` `SIGABRT` when `off`**: When `media.playback` is `off`, `new MediaCodecList(...)` must return an empty codec list (`0` codecs) or throw a catchable Java exception rather than aborting the entire process with `SIGABRT` in `Codec2Client::GetService`. (Verified in `M1` via `libacos_media` pre-check or Java/JNI guard in `LaunchMain`.)

### 3.2 `media.playback` Module Control Surface

- **Module ID**: `media.playback` (pending Open Decision D1; `media.session` remains separate and composes cleanly).
- **Profiles**: `off` (default), `stub`, `scripted`, `real`.
- **Attach**: at launch when a spec names it, else once as `real` on the first call that needs it (`auto: first media.playback transaction`); see [`internals/decisions.md`](internals/decisions.md). An explicit `off` always wins.
- **Declared budgets**: `off`: `0 MiB / 0 ms`; `stub`/`scripted`: `2 MiB / 5 ms`; `real`: `4 MiB / 15 ms` controller budget (+ lazy in-guest `libcodec2_soft_*.so` mmap/decode buffers ~12–28 MiB only when an app opens a decoder).
- **Services provided**: `audio` (replaces `core` handler on attach), `media.audio_flinger`, `media.audio_policy`, `media.player`, `media.extractor`, `media.metrics`, `media.resource_manager`, `media.aaudio`, plus `MediaCodec` / `MediaCodecList` bridge.

Example attach via `raydo_launch`:
```json
raydo_launch {
  "apk": "/path/to/app.apk",
  "services": [
    {"id": "media.playback", "profile": "real"},
    {"id": "media.session", "profile": "scripted"}
  ]
}
```

Control ops via `raydo_service_ctl` (`module: "media.playback"`):

| `op` | `args` | Result / Behaviour |
|---|---|---|
| `status` | `{}` | `profile`, `fidelity` (`real(swcodec,null-audio-sink)` / `scripted` / `stub`), active `audio_tracks`, `codecs`, `extractors`, `players`, `audio_focus_owner`, `frames_written`, `non_silent_frames`, `rms_db`, `video_frames_rendered`, plus boolean summaries `has_audio_frames` (`frames_written > 0`), `has_non_silent_audio` (`non_silent_frames > 0`), `head_advanced` (any track's `head_pos` moved since its previous sample), `effects` (each with `processed: false`), `effects_note` (set when an effect was enabled since the last `reset`), `has_video_frames` (`video_frames_rendered > 0`) |
| `codecs` | `{}` | Declared/active `MediaCodecInfo` list (`c2.android.*` software codecs) and active codec instances with input/output formats & buffer counts |
| `audio` | `{}` | Per-track PCM accounting (`track_id`, `sample_rate`, `channels`, `encoding`, `state`, `frames_written`, `non_silent_frames`, `head_pos`, `underruns`, `peak_pcm`, `rms_db`, `pcm_sha256`, `head_advanced`) plus top-level boolean summaries `has_audio_frames`, `has_non_silent_audio`, `head_advanced`, and the same `effects` and `effects_note` as `status` (`capture_audio` has them too). `service_ctl` `expect.value` compares scalar JSON values for equality, so scenarios assert these booleans; the raw counters stay for diagnostics |
| `focus` | `{"action": "loss" \| "loss_transient" \| "duck" \| "gain", "package"?: "..."}` | (`scripted` / `real`) Dispatches real `IAudioFocusDispatcher.dispatchAudioFocusChange` to the app's `OnAudioFocusChangeListener` |
| `set_volume` | `{"stream"?: 3, "index": 0..15, "mute"?: bool}` | Updates `AudioService` stream volume/mute and broadcasts `VOLUME_CHANGED_ACTION` |
| `inject_error` | `{"target": "create_track" \| "get_output" \| "focus" \| "start", "code"?: N, "clear"?: bool}` | Makes the next matching audio-stack call fail with the stored status. `codec`, `player`, `extractor` and `audio_service` are not consumed by any failable Session Controller call, so the control rejects them instead of reporting an error that never happens |
| `set_frame` | `{"source": "test_pattern" \| "path" \| "base64", ...}` | (`scripted`) Overrides synthetic video frames pushed to `MediaPlayer`/`MediaCodec` `Surface` |
| `capture_audio` | `{"path": "...", "track_id"?: N}` | (`real`) Writes captured PCM stream from the session's `AudioTrack` sink to a WAV file for host verification (float tracks as IEEE-float WAV; an aggregate export is refused when the captured tracks differ in format) |
| `events` | `{"limit"?: 32}` | Ordered log of focus transitions, codec lifecycle, track play/pause/stop, and errors |
| `reset` | `{}` | Clears event counters and captured stats without detaching active module |

Closed-schema enforcement applies (`ModuleRejected` on unknown `op` or `args`). Example control call:
```json
raydo_service_ctl {"module": "media.playback", "op": "status", "args": {}}
```

---

## 4. Acceptance Scenarios (Positive + Negative)

New framework-only fixture `fixtures/apps/media-playback-probe/` (with `res/raw/` tiny generated WAV, raw ADTS AAC, raw Annex-B H.264, and H.264/AAC MP4, plus buttons for `AudioManager`/`AudioTrack`, `MediaCodecList`/`MediaCodec`, `MediaExtractor`/`MediaMetadataRetriever`, `MediaPlayer`, `VideoView`/`SurfaceView`).

### Positive scenarios (`scenarios/`)

| Scenario | Services | Steps & Assertions |
|---|---|---|
| `media-off-honest` (`M1`, module `off`) | none | Launch probe; verify `AudioManager.getMode/getStreamVolume` succeed cleanly, `MediaCodecList` returns `0` codecs without `SIGABRT`, `MediaExtractor` / `MediaMetadataRetriever` / `AudioTrack` / `MediaPlayer` fail in `< 1 s` (no 5 s timeout, no infinite loop). |
| `media-audio-track-real` (`M3b`) | `media.playback: real` | Call `AudioManager` focus + `AudioTrack` (`MODE_STREAM` + `MODE_STATIC`) writing a 440 Hz PCM sine wave; `service_ctl media.playback audio` asserts `has_audio_frames: true`, `has_non_silent_audio: true`, `head_advanced: true` (booleans derived from `frames_written`, `non_silent_frames`, `head_pos`), and focus loss callback reaches app via `focus {action: "loss_transient"}`. |
| `media-codec-audio-real` (`M4`) | `media.playback: real` | App feeds raw elementary AAC frames (ADTS, from `res/raw/`, no `MediaExtractor`) directly into `MediaCodec` (`c2.android.aac.decoder`) decodes to PCM -> `AudioTrack` consumes it; `status` reports active codec `c2.android.aac.decoder`, `has_non_silent_audio: true`. |
| `media-codec-video-surface-real` (`M4`) | `media.playback: real` | App feeds raw Annex-B H.264 access units (from `res/raw/`, no `MediaExtractor`) directly into `MediaCodec` (`c2.android.avc.decoder`) decodes onto `SurfaceView` `Surface`; pause at frame 3, `assert_region` checks non-black decoded testsrc pixels (`YCbCr_420_888`/`YV12` composited in C1), `status` reports `has_video_frames: true` (raw `video_frames_rendered >= 3` recorded for diagnostics). |
| `media-player-av-real` (`M5`) | `media.playback: real` | `MediaExtractor` demuxes `sample.mp4` audio + video tracks; `MediaPlayer` + `VideoView` plays `sample.mp4` to completion; `OnPreparedListener`, `getVideoWidth/Height == 64`, `OnCompletionListener` fire; `MediaMetadataRetriever` returns `dur`, `w=64`, `h=64`, and non-null `getFrameAtTime(0)` `Bitmap`. |
| `media-playback-scripted` | `media.playback: scripted` | Synthetic `MediaPlayer` + `AudioTrack` + `focus {action: "duck"}` + `inject_error {target: "start"}`; verifies deterministic UI reaction and `media.playback:scripted` verdict label. |
| `media-surfacetexture-gles` (`M6`) | `media.playback: real` + `RAYDO_GUEST_GLES=angle-swiftshader` | `MediaPlayer` renders onto a `SurfaceTexture` consumed by a GLES context; the probe imports frames with `updateTexImage` and reports frame metrics with `glErr=0`. |
| `media-textureview-real` | `media.playback: real` | `MediaPlayer` renders onto a `TextureView`: listener calls, window pixels, `getBitmap`, a new transform, and a second view on the same `SurfaceTexture`. Negatives: `media-textureview-pixels-wrong`, `media-textureview-wrong`. |

### Local-only Oracle (`results/handoff/<TASK>/REPORT.md`, never committed)

- **`media3-probe`** (using real `androidx.media3:media3-exoplayer:1.9.0`, `media3-ui`, `media3-extractor`, `media3-common` from `~/.gradle`): builds and runs `ExoPlayer` with `PlayerView` (`SurfaceView`) playing local MP4 (H.264 + AAC) and HLS/HTTP stream (`network: real`), asserting `STATE_READY` -> `STATE_ENDED`, `onVideoSizeChanged`, `non_silent_frames > 0`, and composited video pixels.

### Negative scenarios (`scenarios/negative/`, `expectation: fail`)

| Scenario | What it asserts wrongly (must `fail`, never `pass`) |
|---|---|
| `media-off-wrong` | With `media.playback` `off`: asserts `service_ctl media.playback status` returns `ok: true` (must reject with `module is off`), or asserts `AudioTrack` writes non-silent PCM. |
| `media-corrupt-bitstream-wrong` | Feeds invalid/corrupt bytes to `MediaCodec` (`c2.android.avc.decoder`) in `real` profile and asserts `service_ctl media.playback status` `has_video_frames: true` without `CodecException` (proves corrupt media fails honestly). |
| `media-drm-unsupported-wrong` | Requests Widevine L1 `MediaDrm` / protected playback and asserts success (proves DRM answers `UnsupportedSchemeException` / `UNSUPPORTED_ANDROID_API`). |
| `media-scripted-label-wrong` | In `scripted` profile, asserts `verdict` fidelity does not carry `scripted` or asserts `real` hardware codec decoding. |

---

## 5. Slice Plan (`M1..M8`, each <= 60 minutes)

Common verification per slice: `source tools/dev/agent-env.sh; export CARGO_TARGET_DIR=$PWD/.cache/target`; run builds/tests under `tools/guard/guarded.sh`; run `cargo test -p raydo-mcp --test docs --test guide --test documentation_args` and `cargo test -p raydo-services --test modules_doc` after doc/module changes.

| Slice | Content | Files | Done when |
|---|---|---|---|
| **M1** | **Core honesty fixes (zero open decisions, 0 MiB / 0 ms):** non-hanging tombstones for `media.{player,extractor,audio_flinger,audio_policy,metrics,aaudio,resource_manager}` (verified against `libmedia`/`libaudioclient` C++ retry loops), read-only `IAudioService` queries (`getMode`, `isMusicActive`, `isVolumeFixed`, `getStream*Volume`, `abandonAudioFocusRequest`), and `MediaCodecList` `SIGABRT` guard when `off`. | `crates/raydo-services/src/{module.rs,misc.rs}`, `crates/raydo-art/` | `MediaCodecList` returns `[]` without `SIGABRT`, `MediaMetadataRetriever`/`MediaPlayer` fail in `< 1 s` instead of hanging forever; unit tests + `media-off-honest` logic verified. |
| **M2** | **Fixture `media-playback-probe` + `media-off-honest` & `media-off-wrong` scenarios.** Framework-only APK with generated tiny WAV/MP4 raw assets. | `fixtures/apps/media-playback-probe/`, `tools/build/build-apps.sh`, `scenarios/` | APK builds; `media-off-honest` passes and `media-off-wrong` fails on ART. |
| **M3a** | **Feasibility spike: In-process Codec2 & Extractor bridge (`libacos_media.so`).** Verify `SetPreferredCodec2ComponentStore` / `libcodec2_hidl@1.2.so::ComponentStore` + `CreateCodec2Factory` (`libcodec2_soft_{aacdec,avcdec}.so`) + `GETEXTRACTORDEF` (`libmp4extractor.so`) on real ART. | `results/handoff/MEDIA-M3A/REPORT.md` (notes/spike only) | `MediaCodecList` lists `c2.android.*` codecs and `c2.android.aac.decoder` decodes 1 AAC frame in-process without `/dev/hwbinder`. |
| **M3b** | **Audio stack & `media.playback` module skeleton (`off`/`stub`/`scripted`/`real`).** The `real` profile here covers the audio sink only (`AudioTrack` -> `IAudioTrack` memfd FIFO + null/capture sink); `MediaCodec` / `MediaExtractor` / `MediaPlayer` stay honestly `UNSUPPORTED_ANDROID_API` (or empty `MediaCodecList`) under `real` until `M4`/`M5`. Register `AudioSystem`/`AudioTrack`/`AudioAttributes` JNI in `LaunchMain`, implement `IAudioService` focus/volume + `IAudioPolicyService` + `IAudioFlingerService` (`IAudioTrack` memfd FIFO + PCM RMS accounting) in Rust, wire module manifest & `service_ctl` (`status`, `audio`, `focus`, `set_volume`, `events`, `reset`, and `inject_error` for the `scripted` profile). | `crates/raydo-art/guest/java/.../LaunchMain.java`, `crates/raydo-services/src/modules/media_playback.rs`, `crates/raydo-services/src/{registry.rs,module.rs,parcelable.rs}` | `media-audio-track-real` & `media-playback-scripted` pass; `modules_doc` green; `off` byte-identical to `M1`. |
| **M4** | **C1 YUV compositing (`YCbCr_420_888` / `YV12` -> `RGBA_8888`) + `MediaCodec` `real` integration (no `MediaExtractor`).** Add `YV12` allocation + `lockYCbCr` (Cr-before-Cb plane order) in `gralloc_shim.c` while keeping the I420 layout for `YCbCr_420_888`; add per-format YUV420 planar conversion in `surface_client.rs`; promote `libacos_media.so` Codec2 bridge under `media.playback: real`, wire `codecs` / `capture_audio` ops. | `crates/raydo-services/src/surface_client.rs`, `crates/raydo-art/shim/gralloc_shim.c`, `crates/raydo-art/shim/`, `crates/raydo-services/src/modules/media_playback.rs` | `media-codec-audio-real` & `media-codec-video-surface-real` (raw elementary AAC / Annex-B H.264 fed straight into `MediaCodec`) pass with decoded non-black pixels in C1 screenshot. |
| **M5** | **`MediaExtractor`, `MediaMetadataRetriever`, and `MediaPlayer` / `VideoView` (`real` profile, MP4 demuxing).** Wire stock `lib*extractor.so` + `MediaPlayerService` / `NuPlayer` (or in-process `MediaExtractor` + `MediaCodec` + `AudioTrack` player bridge) to `Surface` & `AudioTrack`. | `crates/raydo-art/shim/`, `crates/raydo-services/src/modules/media_playback.rs` | `media-player-av-real` & `media-corrupt-bitstream-wrong` & `media-drm-unsupported-wrong` pass/fail as specified. |
| **M6** | **`SurfaceTexture` support (GLES-gated).** Register `register_android_graphics_SurfaceTexture` when `raydo.guest.gles` is active; verify `MediaPlayer` output on a `SurfaceTexture` consumed through GLES. `TextureView` came later with the framework overlay. | `crates/raydo-art/guest/java/.../LaunchMain.java`, `scenarios/media-surfacetexture-gles.yaml` | `media-surfacetexture-gles` passes with `angle-swiftshader`; `media-textureview-wrong` fails honestly. |
| **M7** | **ExoPlayer / AndroidX Media3 local oracle (`media3-probe`) + `N=10` RAM/latency benchmark.** Run real Media3 `1.9.0` local MP4 + HLS playback (`network: real`), measure per-session RSS/PSS and startup delta. | `results/handoff/MEDIA-M7/REPORT.md` | ExoPlayer `STATE_READY` -> `STATE_ENDED`, video pixels & non-silent PCM verified; RSS/PSS recorded. |
| **M8** | **Docs & explorer sync.** Update `docs/MODULES.md` (generated), `docs/AGENT_GUIDE.md`, `docs/internals/decisions.md`, `docs/explorer/explorer.html`, run `check-layout.sh`. | `docs/` | All doc/contract tests and `check-layout.sh` green. |

**Dependencies**: `M1` can start immediately (zero open decisions). `M2` needs `M1`. `M3a` can run in parallel with `M1`/`M2`. `M3b` needs `M1` + owner decisions `D1`–`D2`. `M4` needs `M3a` + `M3b`. `M5` needs `M4`. `M6` needs `M4`. `M7` needs `M5`. `M8` runs last.

---

## 6. Open Owner Decisions

Foundation slice **`M1`** (and `M2`, `M3a`) require **no open decisions** and can start immediately. Before **`M3b`–`M5`**, please confirm:

1. **D1 — Module shape (`media.playback` vs split `media.audio` + `media.codec`)**:
   - **A (Recommended)**: One `media.playback` module owning audio (`audio`, `media.audio_flinger`, `media.audio_policy`, `AudioTrack`) and codecs/players (`MediaCodec`, `MediaExtractor`, `MediaPlayer`). Rationale: ExoPlayer/Media3 and almost all media apps initialize both `AudioManager`/`AudioTrack` and `MediaCodecList`/`MediaCodec` together; one attach and one `docs/MODULES.md` row matches `system.jobs` (`D1=A`).
   - **B**: Two modules (`media.audio` and `media.codec`).
2. **D2 — `real` decoder & extractor execution path**:
   - **A (Recommended)**: In-process guest adapter (`libacos_media.so`, loaded only when `media.playback` is attached) wrapping stock APEX `libcodec2_soft_*.so` + `lib*extractor.so` + Rust `IAudioFlinger`/`IAudioPolicyService` over `/dev/binder` (`M3a` validates the `C2ComponentStore` seam in < 60 min).
   - **B**: Boot stock `mediaswcodec` + `mediaextractor` + `mediaserver` + `audioserver` daemons + implement `/dev/hwbinder` in `raydo-binder-peer`.

Only `D1` and `D2` are open. Safe read-only `IAudioService` answers in `core` are part of the `M1` baseline (§3.1 item 2), not an open decision.

---

## 7. Local Repro Summary

All measurements taken on `main` (`6ff3aabea`) with `.cache/target/debug/raydo` + `.cache/target/debug/raydo-art` against `/tmp/raydo-media-spec/media-probe.apk` (`dev.raydo.probe.media`):

```text
1796537121343  I RaydoMediaProbe: am.getMode ERR UnsupportedOperationException: unsupported Android API: android.media.IAudioService code 50 (getMode)
1796537121344  I RaydoMediaProbe: am.isMusicActive ERR UnsupportedOperationException: unsupported Android API: android.media.IAudioService code 161 (isMusicActive)
1796537121344  I RaydoMediaProbe: am.isVolumeFixed ERR UnsupportedOperationException: unsupported Android API: android.media.IAudioService code 211 (isVolumeFixed)
1796537121344  I RaydoMediaProbe: am.getStreamVolume ERR UnsupportedOperationException: unsupported Android API: android.media.IAudioService code 21 (getStreamVolume)
1796537121344  I RaydoMediaProbe: am.getStreamMaxVolume ERR UnsupportedOperationException: unsupported Android API: android.media.IAudioService code 23 (getStreamMaxVolume)
1796537121344  I RaydoMediaProbe: am.isStreamMute=false
1796537121347  I RaydoMediaProbe: am.propSampleRate ERR UnsatisfiedLinkError: No implementation found for int android.media.AudioSystem.native_getMaxChannelCount()
1796537121347  I RaydoMediaProbe: am.getDevices ERR UnsatisfiedLinkError: No implementation found for void android.media.AudioPortEventHandler.native_setup(java.lang.Object)
1796537121349  I RaydoMediaProbe: am.audioFocus ERR UnsupportedOperationException: unsupported Android API: android.media.IAudioService code 70 (requestAudioFocus)
1796537121375  I ServiceManagerCppClient: Waiting for service 'media.player' on '/dev/binder'...
1796537126394  W ServiceManagerCppClient: Service media.player didn't start. Returning NULL
1796537126394  E HidlServiceManagement: getService: defaultServiceManager() is null
1796537126394  E OmxInfoBuilder: Cannot find an IOmxStore service.
1796537126394  E Codec2Client: Check failed: serviceManager Hardware service manager is not running.
Fatal signal 6 (SIGABRT), code -6 (SI_TKILL) in /data/shim/libartshim.so (__android_log_call_aborter+92)

1796537268887  I ServiceManagerCppClient: Waiting for service 'media.extractor' on '/dev/binder'...
1796537273980  W ServiceManagerCppClient: Service media.extractor didn't start. Returning NULL
1796537273980  E MediaExtractorFactory: extractor service not running
1796537273980  I RaydoMediaProbe: ex(sample.wav) ERR IOException: Failed to instantiate extractor.
1796537279001  W MediaMetadataRetriever: MediaPlayerService not published, waiting...  (repeats every 5.5 s indefinitely)

1796537351504  I ServiceManagerCppClient: Waiting for service 'media.audio_flinger' on '/dev/binder'...
1796537356567  W AudioSystem: AudioFlinger not published, waiting...  (repeats every 5.5 s indefinitely)
```
