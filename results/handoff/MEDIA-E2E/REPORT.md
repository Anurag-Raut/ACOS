# MEDIA-E2E: end-to-end media playback (plan slices M4b, M5, M6, M7, M8)

Branch `feat/media-playback-e2e`, based on `main` 68d3d5b3a (M1, M2, M3a, M3b and M4a were already merged).
Everything below ran on real ART (`acos verify --engine art`, API 34 x86_64), debug build, one host (32 cores).

## What now works

| Area | Result |
|---|---|
| `libacos_media.so` (built from `crates/acos-art/shim/acos_media_shim.cpp` against the sysroot `libc++`, `LD_PRELOAD`ed only when `media.playback:real` is requested) | `MediaCodecList` lists 54 `c2.android.*` codecs (156 ms the first time, 17 ms warm); `MediaCodec` decodes through the stock APEX Codec2 plugins; `MediaExtractor` / `MediaMetadataRetriever` / `MediaPlayer` / `VideoView` run through the stock extractors and `libmediaplayerservice` (NuPlayer) in the app process. No `/dev/hwbinder`, no extra daemon. |
| AAC | 88 ADTS frames -> `c2.android.aac.decoder` -> 180,224 PCM bytes, peak 6168 -> `AudioTrack`; module reports `has_non_silent_audio` and `head_advanced` |
| H.264 | 20 Annex-B access units -> `c2.android.avc.decoder` -> `SurfaceView`: 20 frames in 1.07 s, YV12 buffers composited by C1, `assert_region` sees 6+ distinct colours (testsrc bars) |
| MediaPlayer / VideoView | 64x64 H.264 + AAC MP4 plays to `OnCompletionListener` (pos 2020 ms of 2023 ms); audio-only WAV too; `MediaMetadataRetriever` returns dur/w/h and a non-black `getFrameAtTime(0)` |
| SurfaceTexture (GLES) | MediaPlayer -> `SurfaceTexture` on an EGL pbuffer context: 20 frames available, 19 `updateTexImage()`, `glGetError()==0` |
| Honest failures | corrupt H.264 -> 0 frames and no fake `has_video_frames`; `MediaDrm` -> `UnsupportedSchemeException` fast; `TextureView` -> `isHardwareAccelerated()==false` |
| AndroidX Media3 `ExoPlayer` 1.9.0 (oracle) | local MP4, HTTP MP4 and HLS (2 TS segments) over `network:real` all go BUFFERING -> READY -> ENDED, `onVideoSizeChanged` 64x64, `onRenderedFirstFrame` |

## Root causes found and fixed on the way

1. **Deadlock in the bridge**: `Codec2Client::ListComponents` held the init lock while the stock store `dlopen`ed `libcodec2_soft_*`, whose interposed `dlopen` took the same lock. Locks are recursive now and the ready flag is checked first.
2. **`INTERFACE_TRANSACTION` code was wrong** (`acos-binder-peer/protocol.rs` used `'_INT'`, libbinder uses `'_NTF'`), so NDK binder clients (`MediaCodec`'s `ResourceManagerServiceProxy`) read an empty descriptor and `MediaCodec` creation failed. Unit-tested against `B_PACK_CHARS`.
3. **`BufferCache` kept only 16 buffers per process** (real SurfaceFlinger: up to 64 per client plus explicit `uncacheBuffers`). A video decoder owns 15+ output buffers and evicted the app window's own buffers; the window then waited forever in `lockCanvas` (`NO_FRESH_TREE`). Cap is now 64 per owner / 512 total. Unit-tested.
4. **Blocking `AudioTrack.write` never woke up**: the Session Controller drained the memfd FIFO but never issued the `FUTEX_WAKE` the client sleeps on. New crate `acos-shm` is the one `unsafe` seam (mmap the control block, atomic or, `FUTEX_WAKE`); `acos-services` stays `forbid(unsafe_code)`.
5. **`MediaPlayer.invoke` bypassed `BnMediaPlayer::onTransact`**: with the in-process service the Java request token was never consumed, so `getTrackInfo` threw and `MediaPlayer` posted `MEDIA_ERROR (1,-1010)` right after prepare. The bridge now resets the parcel position and enforces `android.media.IMediaPlayer` before calling `Client::invoke`.
6. Missing answers: `IAudioPolicyService.getOffloadSupport` (NOT_SUPPORTED) / `isDirectOutputSupported` (false) for NuPlayer; `IAudioService` Spatializer queries and callback registration (unavailable, no-op) for ExoPlayer's `DefaultTrackSelector`.
7. `media.playback` is `at-launch` now (the bridge is loaded at launch; a hot attach would have claimed `real(swcodec,...)` without codecs). `real` is refused on the zygote seams for the same reason.
8. The `codecs` op no longer returns a hard-coded catalogue and `status` no longer reports constant `players`/`extractors` zeros: both only state what the resource manager observed.
9. `has_video_frames` counts YUV420 buffers posted to the compositor (it counted any `SurfaceView` frame before).

## Scenarios (all on real ART)

| Scenario | Expectation | Result |
|---|---|---|
| `media-off-honest` | pass | pass |
| `media-audio-track-real` (updated: real codec list, extractor, player) | pass | pass |
| `media-playback-scripted` | pass | pass |
| `media-codec-audio-real` | pass | pass |
| `media-codec-video-surface-real` | pass | pass |
| `media-player-av-real` (extractor, retriever, MediaPlayer, VideoView, WAV) | pass | pass |
| `media-surfacetexture-gles` | pass | pass |
| `negative/media-off-wrong`, `media-scripted-label-wrong`, `media-corrupt-bitstream-wrong`, `media-drm-unsupported-wrong`, `media-textureview-wrong` | fail | all fail with `ASSERTION_FAILED` for the stated reason |

Regression set, branch vs `origin/main` 68d3d5b3a (same host, separate worktree/build, 3 runs each for `hello-views`):

| Scenario | branch | main |
|---|---|---|
| `camera-probe`, `camera-preview`, `camera-scripted`, `camera-off`, `multiwindow-split`, `multiwindow-freeform`, `counter`, `gles-software`, `egl-probe`, `back-layers`, `form-validation`, `layer0-overlay-stack`, `hello-jni`, `jobs-run-scripted`, `location-probe`, `mproc3-two-process`, `launcher-home` | pass | pass (where run) |
| `hello-views` | `NO_FRESH_FRAME` 3/3 | `NO_FRESH_FRAME` 3/3 (pre-existing) |
| `a11y-probe` | `installed=2` vs `1` | same (pre-existing) |
| `webview-probe` | `GUEST_EXITED` | same: no `chrome-headless-shell` on this host |

## Numbers

* Unused cost (5 launches each, exclusive host): `media.playback` off 620 ms / 36.8 MiB peak RSS median; `real` but unused 617 ms / 37.7 MiB. Idle `real` costs about 1 MiB (the bridge `.so`) and no measurable time; `off` loads nothing.
* Active playback of the 2 s MP4 with `MediaPlayer`: 3.4-3.7 s wall for launch + playback, 38-40 MiB peak RSS per Session.
* N=10 Sessions playing at once: 10/10 pass, 4.6 s total wall (3.75-3.86 s each), 371.6 MiB summed peak RSS (37 MiB per Session, no shared codec daemon).
* Decode speed: 20 AVC frames in 24 ms to a buffer, 88 AAC frames in about 100 ms.
* ExoPlayer 1.9.0 oracle (jars from `~/.gradle/caches`, copied to `.cache/media3-oracle/libs`, never committed; build with `tools/build/build-media3-probe.sh`; scenarios live in `.cache/media3-oracle/`):

| Source | first frame after start | READY -> ENDED | wall (launch to ENDED) | peak RSS | audio frames / non-silent | video frames rendered |
|---|---|---|---|---|---|---|
| file | 104 ms | pos 2028 ms | 2.9 s | 45.2 MiB | 89,088 / 88,371 | 17 of 20 |
| HTTP (host server through the relay) | 105 ms | pos 2021 ms | 2.9 s | 45.6 MiB | 89,088 / 88,371 | 18 of 20 |
| HLS | 62 ms | pos 2029 ms | 2.7 s | 44.5 MiB | 88,064 / 86,896 | 16 of 20 |

ExoPlayer drops late frames by design, so fewer than 20 rendered frames is expected. The first oracle run found two real gaps (Spatializer `IAudioService` calls, fixed above; `androidx.collection` missing from the probe's classpath, a probe packaging fault).

## Tests

* New unit tests: `acos-shm` (3: set-bit/wake, alignment, wakes a blocked waiter), `surface_client` (YUV frames counted as video, 40-buffer working set stays cached), `media_playback` (spatializer answers, at-launch manifest, `codecs` op reports observed clients only), `acos-binder-peer` (`INTERFACE_TRANSACTION` / `PING_TRANSACTION` equal `B_PACK_CHARS`).
* See the PR description for the final counts of the full verify commands.

## v0.7.0 video framing check

On `c9650886d`, the decoder supplied a 64×64 crop inside a 128×64 YV12 buffer.
C1 used the crop for both sampling and placement, leaving half of the 256×256
SurfaceView transparent. The previous scenario sampled the controls above it.
Checking both halves of the video failed on the original build, with only one
color in the right half.

For YUV layers with a destination frame, C1 now uses the allocation dimensions
for placement and the crop for sampling. Three ART runs matched all 65,536
pixels of the final frame. The reference used FFmpeg to decode frame 20 from
the APK's `sample.h264`, C1's integer YUV conversion and a 4×4 block per source
pixel. This was a separate comparison. The automated scenario checks color
variation on both sides, and the unit test checks the edges and center of an
offset crop in both supported planar formats.

All 66 benchmark trials produced the expected outcome, with zero false passes.
M11 was 283.47 verified tasks per GiB-minute at N=10 against the 281.09
baseline. The 0.85% difference falls within the 5% noise threshold.

## Known limits

* Software codecs only; no hardware codecs, DRM (`MediaDrm.isCryptoSchemeSupported` throws `IllegalArgumentException` instead of returning false because the DRM HAL lookup fails; `new MediaDrm` throws `UnsupportedSchemeException`), no `AudioRecord`/microphone.
* A `TextureView` shows nothing: ACOS windows are software-rendered, and Android refuses `TextureView` without hardware acceleration. A `SurfaceTexture` consumer works. Covered by a negative scenario, not faked.
* Audio is judged by counters/SHA-256, not heard; the sink consumes PCM as fast as it is written, NuPlayer's own clock paces playback.
* A playing video keeps the screen changing, so `strict` settle needs the video to be paused or finished (the scenarios wait for the finish marker first).
* `real` is exec-launch only (refused on `ACOS_ZYGOTE_*`), and needs NDK clang++ on the host to build the bridge (cached by content hash).
* Environment-only failures on this host: `sandbox_s8` hostile run, `flutter_session` / `rn_session` (APKs not built), `acos-art --test cleanup guest_cannot_overwrite_boot_art_or_the_classpath` (shared warm `.cache/art/data` holds a `libartshim.so` older than the source; the test then sees the launcher reinstall it).
