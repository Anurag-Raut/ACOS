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
| Known limits | effects, microphone, TextureView video, `media_router` |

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

Not run: the full workspace tests, the workability matrix, and playback in VLC, NewPipe or Plain.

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

## What remains

- **VLC playback.** VLC starts, but a video opens `MediaRouter`, and `IMediaRouterService.registerClientAsUser` is refused by a documented decision. Each app that creates a `MediaRouter` meets this refusal. Proposed fix: accept codes 1, 2, 7 and 8, and return an empty state for code 4.
- **Element Classic.** The crash is now `IAppTask.getTaskInfo` (code 2). Some runs crash earlier in `IInputMethodManager.addClient` with `<aux binder is not a service>`. Both also occur on `aec711df2`: the second one in 4 of 12 runs there and in 2 of 12 runs here.
- **TextureView video** decodes, but it is not drawn. A Surface shows the picture.
- **Effects and the microphone** are refused by name.

## Risks

- The first media call on a Host with a cold build cache compiles the bridge while the service lock is held. This occurs once for each Host and shim version. The duration is not measured.
- The first-use attach works only on the exec launch path. The zygote seams refuse an explicit `real` and get no first-use hook.
