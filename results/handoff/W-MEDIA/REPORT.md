# W-MEDIA: sound and video work without a named module

Branch: `v0110/media-first-use`, merged with `v0110/integration` at `aec711df2`.

## Summary

| Area | Result |
|---|---|
| `media.playback` attaches as `real` on first use | pass live: AudioTrack, SoundPool, MediaPlayer and MediaCodec on a Surface |
| Explicit `off` | pass live: each scenario has an off twin, and the calls are refused |
| Real app | Fossify Music Player played a seeded track to its end in a default Session |
| Audio codes of the task | answered or refused by name (list below) |
| `IAudioService.setMode` | pass live, with the module attached and with it off |
| Volume keys with `media.session` off | pass live |
| Cost when unused | no measurable difference (table below) |
| VLC sound | pass live with the control-only `DynamicsProcessing` and a sink in real time (see "Audio effect" and "Sink clock") |
| Known limits | all other effects, microphone, `MediaRouter2` |

## Design

**Why the module attached at launch.** The codec bridge `libacos_media.so` replaced C++ symbols of stock media libraries through `LD_PRELOAD`. bionic binds these symbols when the process starts, so a late preload is not possible. The bridge also needed session properties and a bind mount. `AudioSystem` caches its service binders, so a new binder after the attach would never be used.

**What changed.**

1. The shim that every app process already loads (`render_shim.c`) owns 17 small forwarding stubs for the replaced symbols.
2. The first audio, extractor or player transaction reaches the off tombstone. The Session Controller stages the bridge in a read-only directory of the run and attaches `media.playback` as `real`. It replaces the tombstones in place, so the cached binders stay valid.
3. The stubs then load the bridge with `dlopen`. Without a staged bridge, they keep the stock path and the codec list is empty.
4. An explicit `off` installs no first-use hook and stages no bridge.
5. The verdict and the module list name the attach as `first media.playback transaction`.

**One owner.** `misc::AudioState` in `core` owns volume, mute, mode, capture policy and music activity. `media.playback` wraps this service and adds focus, routing and tracks. A volume change before the attach is kept after it.

## Live results (release build after the merge)

| Set | Result |
|---|---|
| `scenarios/media-*.yaml` | 16 of 16 pass |
| `scenarios/audio-record-min-buffer*.yaml` | 2 of 2 pass |
| `scenarios/negative/media-*.yaml` | 8 of 8 fail with `ASSERTION_FAILED`, as they must |

The new scenarios are `media-first-use-audio-track`, `media-first-use-soundpool` and `media-first-use-video`, their `-off` twins, and `negative/media-first-use-wrong`.

**Volume and mode.** `media-first-use-audio-track` presses Volume down before the attach, reads 9, presses it again and reads 8. It also calls `AudioManager.setMode` and reads mode 3, then 0. The off twin reads 9 and the same modes.

**Fossify Music Player**, default modules, one WAV file put in shared storage: 88,200 frames written, 88,159 not silent, RMS -21.1 dB.

**Launch of real apps, default modules:**

| App | Result | Refused calls |
|---|---|---|
| Fossify Music Player | pass | `IAudioFlingerService` 41 |
| VLC, NewPipe, Plain | pass | none |
| Fossify Gallery, Vinyl | pass | `IAppWidgetService` 24 |
| Element Classic | crash, not in audio | see "What remains" |

## Audio calls of the task

| Service | Codes | Answer |
|---|---|---|
| `IAudioFlingerService` | 23, 24, 35, 36, 38, 45 | answered; 24 reports no input buffer, 38 reports no effects |
| `IAudioFlingerService` | 41 `createEffect` | refused by name: ACOS has no effect library |
| `IAudioPolicyService` | 8, 43, 50, 51, 52, 77 | answered |
| `IMediaExtractorService` | 1 | answered by the first-use attach |
| `IMediaPlayerService` | 1, 7 | answered by the first-use attach |
| `IAudioService` | 49 `setMode` | answered in `core` |

`MediaRouter` also needed `IDisplayManager.getWifiDisplayStatus` and `IAudioService.startWatchingRoutes`. Both now report no remote display and no route.

## Cost when unused

Counter app, 10 pairs in alternating order, against `aec711df2`, medians:

| Metric | Integration | This branch |
|---|---|---|
| Boot | 164.5 ms | 165.0 ms |
| Launch wall time | 306.0 ms | 308.5 ms |
| App memory (PSS) | 206.9 MiB | 207.0 MiB |
| App private dirty memory | 33.0 MiB | 32.9 MiB |
| App threads | 19 | 19 |
| Session processes | 5 | 5 |
| Session Controller PSS | 15.4 MiB | 15.3 MiB |

Boot ranges overlap: 161 to 181 ms and 161 to 183 ms.

## Tests

| Crates | Passed | Failed | Ignored |
|---|---|---|---|
| `acos-services`, `acos-binder-peer`, `acos-protocol` | 1923 | 1 | 3 |
| `acos-art` | 420 | 2 | 1 |
| `acos-mcp` (`docs`, `guide`, `documentation_args`) | 19 | 0 | 0 |

The three failures also occur on `aec711df2`:

- `sysui4_result_ordering` expects the old text of `PauseActivity`. The picture-in-picture work added two fields.
- `shared_mount::a_dead_server_is_an_error_and_leaves_nothing` expects other words from the host `ls` command.
- `webview_socket::default_host_dir_is_the_short_runtime_session_directory` fails when the test shell sets a private WebView broker socket, as this one did.

Not run: the full workspace tests, the workability matrix, and playback in NewPipe or Plain. The follow-up section has the VLC result.

## Contract changes

- `media-off-honest` and `negative/media-off-wrong` now set `media.playback: "off"`. The default is no longer off.
- `service_ctl media.playback` is valid without a `services` entry. The Session still refuses it while the module is off.
- The integration branch had a no-op answer for `ISessionManager` 7, 8 and 9. The merge keeps the real volume change of this branch, so the no-op assertions are gone.
- `audio_dispatchers.rs` uses `setSpeakerphoneOn` as its unsupported example, because `setMode` is now answered.

## Volume keys

`ISessionManager` 7, 8 and 9 change the shared audio state with `media.session` off or attached. They do not attach `media.session`. A key press on `ACTION_DOWN` changes the index by one, clamps it, and sends `VOLUME_CHANGED_ACTION`.

## `acos view` hardware key audit

The view sends `t:"key"` down/up frames from its toolbar buttons. `page.rs` maps the toolbar and keyboard events to these AOSP keycodes:

| View control | Keycode | AOSP path | Service calls | ACOS answer | Verification |
|---|---|---|---|---|---|
| Back button / `Escape` | 4 | `PhoneWindow.onKeyDown/Up` then Activity `onBackPressed` | InputChannel to focused window; Activity/ATMS lifecycle | Delivered to the guest; dialog/IME/Activity layer decides, matching AOSP order | `scenarios/back-layers.yaml` **pass** live (6283 ms) |
| Home button | 3 | `PhoneWindowManager` intercepts before the app | Host `launch_home` through `ServiceHost` (`ACTION_MAIN` + `CATEGORY_HOME`) | With `system.launcher` `real`, switches to launcher; without one, returns structured `UNSUPPORTED_ANDROID_API` (`HOME_UNAVAILABLE`) and keeps the app foreground | `scenarios/launcher-home.yaml` **pass** live (1888 ms); session probe returned `HOME_UNAVAILABLE` without launcher |
| Recents button | 187 | `PhoneWindowManager` intercepts before the app | None; host returns immediately | Structured `UNSUPPORTED_ANDROID_API`, message `recents not implemented`; no guest input is sent | `recents_key_tests.rs` and live `acos session key 187` returned the structured refusal |
| Volume down | 25 | `PhoneWindow`/fallback handler → `MediaSessionManager` | `ISessionManager` code 7/8 → shared `IAudioService` state | Lowers `STREAM_MUSIC` by 1, clamps, queues `VOLUME_CHANGED_ACTION`; works with `media.session` off or attached | `scenarios/media-volume-keys*.yaml` **pass** live; app logged `VOLUME_EVENT stream=3 val=9` |
| Volume up | 24 | same | same | Raises `STREAM_MUSIC` by 1, unmutes, clamps, queues broadcast | same; app logged `VOLUME_EVENT stream=3 val=10` and `VOL stream=3 cur=10` |
| Power | 26 | `PhoneWindowManager` (system policy, not `PhoneWindow`) | None in ACOS; no display power policy | Delivered as a normal input key event; guest acknowledged `handled=false`; no screen off/wake is claimed | live session probe returned `accepted=true`, guest `handled=false`; view tooltip says “Send KEYCODE_POWER key event” |

## Follow-up: binder handles, MediaRouter, TextureView

| Item | Cause | Result |
|---|---|---|
| `<aux binder is not a service>` | the guest driver never freed a handle; at 512 it answered with handle 0, the service manager | 0 of 30 Element Classic runs |
| `MediaRouter` | `IMediaRouterService` was refused by a decision | VLC opens and plays a video |
| `TextureView` | the stock class works only on a hardware canvas | the video is drawn |

### Binder handles

This was not a race. The handle table of the guest driver had 512 places and never freed one. A full table returned handle 0, so `addClient` went to `IServiceManager`. The app fills the table because its two activities start each other about 200 times.

The driver now counts strong references, weak references and buffers. It frees the entry at zero, uses the lowest free number again, and lets the table grow. A binder object that names nothing fails the transaction. Reply buffers were also never freed, and they are now.

- `driver_test.c` checks 38 to 41 hold 1500 binders. They fail on the integration driver and on the v0.10.0 driver, and pass now. So the defect is old.
- Element Classic, 30 runs: the error 0 times, a full table 0 times. Before: 3 of 4, 4 of 12 and 2 of 12 runs.
- All 30 runs still stop for the activity loop: 29 before the first live frame, 1 with a `NullPointerException`.
- v0.10.0 stops earlier in all 12 runs, so the error cannot be seen live there.

### MediaRouter

`MediaRouterService` in AOSP gives the route state only to a client with `CONFIGURE_WIFI_DISPLAY`. For each other app `getState` returns null, not an empty state. The app builds the speaker route itself. `core` now has this service, and `docs/MEDIA_PLAN.md` has the new decision.

VLC then stopped at four more calls, which are now real:

- `ISession.setQueue`, `resetQueue` and `getQueue`. The queue is kept as the app wrote it.
- Artwork in shared memory. The controller gets the same file descriptor.
- `MediaSession.Token` in the notification of `startForeground`.
- `isBluetoothA2dpOn` in `core`, for a Session with `media.playback` off.

VLC 3.7 (API 34, target 36) plays a 25 fps test clip in real time: 56, 134, 212 and 290 frames at 3 second steps, and the clock in the picture agrees. The test grants `MANAGE_EXTERNAL_STORAGE` with `system.permissions`, because VLC needs all-files access for a `file:` path.

### TextureView

`TextureView.draw` does nothing on a software canvas. It does not make its `SurfaceTexture`, so the player never gets a surface. The framework overlay (now v3) does these steps on the software canvas with a CPU copy of the newest buffer. It adds no GPU path, EGL context or process. `docs/internals/decisions.md` has the details.

- **The sysroot must be built again.** Run `tools/fetch/art-sysroot.sh`. With the older overlay a `TextureView` stays empty. The live runs here used a private sysroot.
- `media-textureview-real` checks the listener, the window pixels, `getBitmap`, a new transform, and a second view on the same texture. It fails with the old overlay.
- Negative twins: `media-textureview-pixels-wrong` and `media-textureview-wrong`.
- Cost: 3.7 ms for a 1920x1080 YUV frame, measured for the conversion loop on the Host. A view that is not a `TextureView` has no cost for each frame.
- A phone returns `LAYER_TYPE_HARDWARE` from `getLayerType()`. ACOS returns `LAYER_TYPE_NONE` in a software window.

### Tests

Six crates (`acos-services`, `acos-binder-peer`, `acos-protocol`, `acos-aidl`, `acos-art`, `acos-mcp`) ran in full. The first run gave 2557 passed and 13 failed. Ten of the 13 came from this test setup: private environment variables, an older `acos` binary, run folders of stopped Sessions, and one busy file. They pass in a clean repeat. Three failures remain, and this branch does not cause them:

- `sysui4_result_ordering` expects the old text of `PauseActivity`.
- `rn_session` sends `testID` to `acos_action`, which the tool schema refuses. This branch does not change `acos-mcp`.
- `flutter_session` needs `flutter-hello.apk`, which was not built here.

Live on the final build: 18 positive media scenarios, `hw-bitmap-draw` and `camera-preview` pass. The 9 negative media scenarios fail with `ASSERTION_FAILED`, as they must.

Changed assertions:

- `media_session_first_use.rs` and `media_session_module.rs` no longer expect a refusal from `media_router`, because it is now a `core` service.
- `parcelable.rs` expected a refusal for a `Bitmap` in shared memory. It now expects a round trip.
- `shared_mount.rs` checks the error and the status, not the words of the Host `ls`.

## What remains

- **Element Classic** no longer loops on the current integration branch. It opens `OnboardingActivity` once.
- **`MediaRouter2`** and the volume of a global route are refused by name.
- **The microphone and all effects except `DynamicsProcessing`** are refused by name.
- **A stopped Session could hang.** Fixed on `v0110/session-exit`. See `../W-STORAGE/REPORT.md`, "Sessions that did not exit".

## VLC follow-up (`v0110/session-exit`)

| Item | Cause | Result |
|---|---|---|
| Second video while the first one plays | ACOS lost `android:launchMode` of every compiled APK | fixed, pass live |
| No sound | ACOS refused the `DynamicsProcessing` audio effect | fixed on `v0110/audio-effect`, see "Audio effect" |

**Second video.** `aapt2` compiles `launchMode` to a number, so an APK carries `2` and not `singleTask`. The parser gave the text `2`, and `launch_mode_code` knows only names. Every activity thus ran as `standard`. VLC got a second `VideoPlayerActivity` above the live one. The two instances stopped the playback of each other, and VLC started again every 0.27 s. `Manifest` now gives the name for the number. The fix covers all apps with `singleTop`, `singleTask` or `singleInstance`. Live: five more videos opened during playback gave one `VideoPlayerActivity`, five `onNewIntent` calls, six decoder starts for six videos, and a steady 25 frames per second. Before, the decoder started again without end.

**No sound.** The chain is: VLC creates `DynamicsProcessing` for its volume. `IAudioFlingerService.createEffect` refuses it, because the Session has no effect library. The constructor throws. VLC treats an exception in its audio output as fatal and sets its error flag. Each later sound block is then dropped without a log line. Proof: a debugger cleared only this flag in the live process. VLC then wrote 518,382 frames at -25.1 dB with 0 underruns.

The image has no effect library (only `audio_effects.xml`), and the local AOSP checkout has no `frameworks/av`. The options are:

| Option | Work | Good | Bad |
|---|---|---|---|
| A. `DynamicsProcessing` as a control-only effect: descriptor, `IEffect` binder, parameters are kept and given back, and the module status says `processed: false` | about 300 to 400 lines, one fixture, two scenarios | VLC has sound; small; no DSP | the measured level is the level before the effect; needs a decision that this is honest |
| B. A, and the null sink applies the input gain to the measured level | A and about 100 lines | the level follows the volume boost of VLC | the compressor and limiter bands are still not processed |
| C. The stock effect library in the guest | a bionic build of `frameworks/av` effects, some days | real DSP, all standard effects | a new binary, cost in memory and CPU |
| D. No change | none | the refusal stays | VLC has no sound |

The decision is A, with the other effects still refused by name.

Not found to be a cause: the resampler (48 kHz sound had the same result), `IAudioFlingerService` 21, `IAudioPolicyService` 3 and `IAudioService.playerEvent`.

## Audio effect (`v0110/audio-effect`)

| Item | Result |
|---|---|
| VLC live | sound; the video plays (levels in "Sink clock") |
| `DynamicsProcessing` | control-only: parameters, enable, release, priority and control as in AOSP 14 |
| Honesty | `processed: false` in the status, the label, the level, the capture and the assertion message |
| Other effects | refused by name; `AudioEffect.queryEffects()` gives one entry |
| Destroying an effect | no longer stops the track (separate fix) |

**Rules.** One effect exists for each audio session, and all handles share it. The handle with the highest priority has control. The other handles can only read, and they get `IEffectClient` callbacks. The parameter sizes, defaults and error codes are those of the AOSP engine. A dead process loses its handles.

**Honesty.** A level that was measured while the effect was enabled names the effect until `reset`. The assertion result has the note in its value and in its message. VLC creates the effect but keeps it disabled without a volume boost, so its level has no note. The `effects` list still shows `processed: false`.

**Session count.** `AudioEffect` acquires the audio session on create and releases it on destroy. ACOS ignored the acquire and ended every track of the session on release. It now counts per session and process, and a track ends with the last release.

**Refused by name.** Deferred parameters (`SET_PARAM_DEFERRED`, `SET_PARAM_COMMIT`; Java does not use them) and an effect on the output mix (session 0).

**Contract change.** `media_playback_first_use.rs` expected 0 effects from `queryNumberEffects`. It now expects 1. Its `createEffect` call now sends a null request and not an empty parcel, because the request is now read. The expected named refusal is the same.

**Tests.** Eight new unit tests. Scenarios: `audio-effect-control-only` with the twin `negative/audio-effect-level-label-wrong`, and `audio-effect-library` with the twin `negative/audio-effect-library-wrong`. The fixture is `audio-effect-probe`. A `Visualizer` was not tried live, because it needs the microphone permission.

## Sink clock (`v0110/audio-effect`)

| Item | Before | Now |
|---|---|---|
| VLC, clip of 40 s with a tone at 48 kHz | about 103,000 frames each second | 48,000 frames each second |
| Frames of the full clip | - | 1,920,105 (1,920,000 expected) |
| Inserted silence | about half of the frames | none (1,919,471 non-silent) |
| "playback way too early" in the VLC log | 4 each second | 0 |
| Level | -24.3 dB | -21.08 dB (the tone has -21.07 dB) |
| Session id of an effect and its track | different | the same |
| Fossify Music Player (Media3 ExoPlayer), MP3 of 20 s at 44.1 kHz | - | 882,479 frames (20.01 s), 0 underruns, stops at the end |

The clock follows AOSP 14 (`AudioTrackShared.cpp`, `Tracks.cpp`, `prepareTracks_l`):

| Case | Behaviour |
|---|---|
| Start | a stream starts when its buffer reaches the start threshold |
| Rate | sample rate and speed of the client (`setPlaybackRate`, `PlaybackParams`) |
| Pause, resume | the position and the buffer stay; a resumed stream needs a full buffer again |
| Stop | a stream plays its buffer up to the stop position; a static track ends at once |
| Flush, release | frames that did not play are discarded and are in no level |
| Underrun | the position waits, `getUnderrunCount` rises; after about 1 s the track is disabled, and the next write starts it again |
| Static track | position, loops, loop and end flags; the level counts each repeat |
| Head position | frames taken by the sink |
| `getTimestamp` | in the control block, 20 ms behind the head (`latency`); the binder call is for direct tracks only and answers `INVALID_OPERATION` |

**Cost.** No thread. A playing track gives the peer loop a 10 ms deadline, as before. A paused, stopped, ended or starved track gives none.

**Buffer size.** ACOS rounded each stream buffer to a power of two with 4096 frames as minimum. With a start threshold, an app that writes exactly its buffer would then never start. The buffer now has the size that the app asks for, with the AOSP minimum of two mixer buffers.

**Session id.** `createTrack` uses the id that the app asks for, makes one for 0, and refuses a negative id. Tracks can now share a session, so a release ends one track and not all tracks of the session.

**Not equal to a device.** The sink starts at once, and a mixer thread takes 20 ms blocks. The volume is not in the level, as before.

**Not a proof.** Next Player pauses its player soon after it opens a file. It does the same with the sink from before this change, so the clock is not the cause. The cause is not known.

**Proof.** 11 new unit tests with a clock that only the test moves. `audio-sink-real-time` checks a stream, a static buffer with a repeat and a clip in `MediaPlayer`; its twin is `negative/audio-sink-real-time-wrong`. No step of an older scenario was changed. Six older unit tests now set the start threshold to 1 and move the clock before they read the level, because `start` no longer takes the whole buffer at once. Their expected values are the same.

## Risks

- The first media call on a Host with a cold build cache compiles the bridge while the service lock is held. This occurs once for each Host and shim version. The duration is not measured.
- The first-use attach works only on the exec launch path. The zygote seams refuse an explicit `real` and get no first-use hook.
