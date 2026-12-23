# W-MEDIA part A — volume keys, audio mode/capture, view key audit

Branch: `v0110/media-first-use`
Base: `1fab6b7cb5b0cc9bc5581444d2a963241f3af1ce`
Code commit: `220c677ec7b31f6d7d5bd143d9b81c98245b710b`
Status: live scenarios pass, narrow tests pass, no push.

## Summary

| Area | Result | Evidence |
|---|---|---|
| Hardware volume keys with `media.session` off | **pass** live | `scenarios/media-volume-keys.yaml`: 13 steps, `art-reference`, 2070 ms |
| Hardware volume keys with `media.session` attached | **pass** live | `scenarios/media-volume-keys-attached.yaml`: 13 steps, `art-reference`, 2082 ms |
| `IAudioService.setMode` / `getMode` | implemented, tested | 49/50 handlers; permissions and validation in `media_volume_modes.rs` |
| `IAudioService.setAllowedCapturePolicy` / `getAllowedCapturePolicy` | implemented, tested | 143/144 handlers; per-uid policy, invalid value throws `EX_ILLEGAL_ARGUMENT` |
| `ISessionManager` codes 7/8/9 | implemented on core, module, and off tombstone | shared `AudioState`; volume key does not attach or consume the first-use hook |
| `acos view` hardware key audit | done, volume path fixed | Back/Home live pass; volume live pass; Recents/Power documented below |
| Narrow tests | **45 + 2 + 19 passed, 0 failed** | services audio/volume/media-session tests, modules doc, MCP docs |
| Docs and explorer | updated | `docs/MODULES.md`, `docs/MEDIA_PLAN.md`, `docs/explorer/explorer.html` |
| Part B (`media.playback` first-use real attach) | **not run** | explicit scope exclusion; remains a separate state owner |

## What changed

- `crates/acos-services/src/misc.rs`: `AudioState` is the single volume, mute, mode, and per-uid capture policy owner. It uses AOSP stream defaults (`STREAM_MUSIC` default 10, min 0, max 15), clamps volume changes, unmutes on raise, updates stream mute, and queues `VOLUME_CHANGED_ACTION` / `STREAM_MUTE_CHANGED_ACTION` intents. `AudioService` implements stream volume getters/setters, adjust/mute, `setMode` (49), `getMode` (50), `setAllowedCapturePolicy` (143), and `getAllowedCapturePolicy` (144). `setMode` follows AOSP: permission check, null callback no-op, invalid mode no-op, `MODE_CURRENT` resolves the current mode, `MODE_CALL_SCREENING` is rejected, and in-call/redirect modes require `MODIFY_PHONE_STATE`.
- `crates/acos-services/src/host.rs` and `crates/acos-services/src/registry.rs`: `ServiceHost` holds the shared `AudioState`; the registry publishes it to `AudioService::with_permissions`.
- `crates/acos-services/src/modules/media_session.rs`: `ManagerService` handles `ISessionManager` codes 7/8/9 against the shared audio state. Code 7 parses the stock nullable `KeyEvent` parcel and applies volume up/down/mute on `ACTION_DOWN` only, with no step on `ACTION_UP`, no mute toggle on repeat, and a `musicOnly` skip when music is inactive. Code 8 parses `MediaSession.Token` and falls back to default stream handling. Code 9 resolves `USE_DEFAULT_STREAM_TYPE`/unknown streams to music. Broadcasts drain through `drain_broadcasts`.
- `crates/acos-services/src/module.rs`: the off tombstone handles raw codes 7/8/9 for `ISessionManager` without attaching, consuming the first-use hook, or adding nodes. Every other transaction remains `ModuleUnavailable` while off. Bare hosts without the core audio state get a private fallback state.
- `crates/acos-services/tests/media_volume_modes.rs`: six integration tests cover clamping, mute/unmute/raise, invalid stream/direction, mode permissions and no-op cases, per-uid capture policies and invalid policy, off tombstone volume plus broadcast and hook retention, explicit off `createSession` refusal with working volume keys, and attached scripted volume stream/musicOnly handling.
- `crates/acos-services/tests/audio_dispatchers.rs`: the unsupported-method negative twin now uses `setSpeakerphoneOn` code 62; `setMode` is no longer refused.
- `scenarios/media-volume-keys.yaml` and `scenarios/media-volume-keys-attached.yaml`: both run `media-playback-probe.apk`, press `volume_down` and `volume_up`, assert the app's `VOLUME_EVENT` broadcast log and `AudioManager` readback (`vol=9`, then `cur=10`), and assert no crash.
- `docs/MODULES.md`: regenerated with `gen-modules-docs`; `docs/MEDIA_PLAN.md` and `docs/explorer/explorer.html` describe the new volume and audio state behavior.

## Volume-key behavior

1. `PhoneWindow`/`PhoneFallbackEventHandler` sends volume keys through `MediaSessionManager`: `dispatchVolumeKeyEventAsSystemService` / `dispatchVolumeKeyEventToSessionAsSystemService` (`ISessionManager` codes 7/8).
2. Code 7 accepts keycodes 24 (`VOLUME_UP`), 25 (`VOLUME_DOWN`), and 164 (`VOLUME_MUTE`). On `ACTION_DOWN`: up raises one step (unmuting first), down lowers one step, mute toggles once when `repeatCount == 0`. `ACTION_UP` does not change volume. The step clamps to the stream range.
3. Index changes queue `android.media.VOLUME_CHANGED_ACTION` with flags `0x04000000` and extras `EXTRA_VOLUME_STREAM_TYPE`, `EXTRA_VOLUME_STREAM_VALUE`, `EXTRA_PREV_VOLUME_STREAM_VALUE`, and `EXTRA_VOLUME_STREAM_TYPE_ALIAS`. Mute changes queue `STREAM_MUTE_CHANGED_ACTION`.
4. With no playing music (core reports `isMusicActive = false`), `musicOnly=true` skips the change. `USE_DEFAULT_STREAM_TYPE` and unknown streams resolve to `STREAM_MUSIC` (3).
5. With `media.session` off, `ManagerService` is tombstoned, but raw codes 7/8/9 still adjust the shared core `AudioState`; codes 1/16 and all other transactions keep their refusal and the first-use hook stays installed.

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

The view keyboard map also sends: `Backspace`→67, `Delete`→112, `Enter`→66, `Escape`→4, arrows→19/20/21/22, `Home`→122, `End`→123, `PageUp`→92, `PageDown`→93, `Ctrl+A`→29 with meta `0x3000`, and single printable characters as `t:"text"` (InputConnection path). `Tab` is deliberately not captured by the page so browser keyboard navigation remains available. Live probes delivered these keycodes through `acos session key`; guest acknowledgements reported `handled=true` on `ACTION_DOWN` for D-pad and Menu, `handled=false` for Power, Home/End/PageUp/PageDown, Forward Delete, Escape, and Backspace, and mixed down/up handling for Enter and Tab. Back was delivered to the Activity and finished it. Several probes returned settle timeouts because no visual change occurred; the delivery and guest handling flags are the audit evidence. No small code fix was needed beyond the volume-key path.

## Verification commands and results

Local setup (untracked): `.cache/live-env.sh` sets `$E` and slice `v0110-media`, sources the agent environment, and uses `run-exclusive` plus the host guard. Release binaries were built with:

```bash
flock .cache/art-locks/light-build.0 \
  tools/guard/guarded.sh --mem 12G --time 1800 -- \
  cargo build -j 8 --release -p acos-cli -p acos-art -p acos-mcp -p acos-netd -p acos-webview
```

Live scenarios (all through `art_run acos verify ... --engine art --json`):

| Scenario | Status | Fidelity | Wall | Peak RSS |
|---|---|---|---|---|
| `scenarios/media-volume-keys.yaml` | pass | `art-reference` | 2070 ms | 21,200,896 B |
| `scenarios/media-volume-keys-attached.yaml` | pass | `art-reference` | 2082 ms | 21,278,720 B |
| `scenarios/back-layers.yaml` | pass | `art-reference` | 6283 ms | 20,869,120 B |
| `scenarios/launcher-home.yaml` | pass | `art-reference` | 1888 ms | 20,402,176 B |

Exact scenario commands:

```bash
art_run acos verify scenarios/media-volume-keys.yaml \
  --engine art --artifacts "$E/out/media-volume-keys" --overwrite --json \
  > "$E/media-volume-keys.json" 2> "$E/media-volume-keys.err"

art_run acos verify scenarios/media-volume-keys-attached.yaml \
  --engine art --artifacts "$E/out/media-volume-keys-attached" --overwrite --json \
  > "$E/media-volume-keys-attached.json" 2> "$E/media-volume-keys-attached.err"

art_run acos verify scenarios/back-layers.yaml \
  --engine art --artifacts "$E/out/back-layers" --overwrite --json \
  > "$E/back-layers.json" 2> "$E/back-layers.err"

art_run acos verify scenarios/launcher-home.yaml \
  --engine art --artifacts "$E/out/launcher-home" --overwrite --json \
  > "$E/launcher-home.json" 2> "$E/launcher-home.err"
```

The volume scenarios' captured app log contains these lines (the `reqFocus` suffix on `AUDIO` lines is omitted here):

```text
READY mediaplaybackprobe
AUDIO mode=0 music=false fixed=false vol=10 min=0 max=15 mute=false
VOLUME_EVENT stream=3 val=9
AUDIO mode=0 music=false fixed=false vol=9 min=0 max=15 mute=false
VOLUME_EVENT stream=3 val=10
VOL stream=3 cur=10 min=0 max=15
```

Narrow tests (guarded, light-build lock, `-j 4`):

- `cargo test -p acos-services --test media_volume_modes --test audio_dispatchers --test media_session_first_use --test media_session_module`: **45 passed, 0 failed** (`6 + 8 + 13 + 18`).
- `cargo test -p acos-services --test modules_doc`: **2 passed, 0 failed**.
- `cargo test -p acos-mcp --test docs --test guide --test documentation_args`: **19 passed, 0 failed** (`1 + 14 + 4`).
- `tools/verify/check-layout.sh` and `tools/verify/check-private.py`: **ok** before commit.

## Not run and remaining risks

- Not run: full workability matrix, full workspace test suite, and `media.playback` part B (`media.playback` real first-use attach). Part B is outside this task.
- `media.playback` still replaces the `audio` service with its own `MediaPlaybackState`/`AudioServiceNode`; its volume changes do not share the core `AudioState`. Unifying those owners belongs with part B.
- `dispatchVolumeKeyEventToSessionAsSystemService` has no per-session volume provider: both known and unknown tokens currently fall back to default stream handling.
- Core `isMusicActive` is always `false`, so `musicOnly=true` always skips volume changes. This is intentional for the core state, which has no active audio output.
- Audio mode is a single session-global value. Per-device/per-stream mode, call screening, and phone/communication routing are not modeled beyond the AOSP permission no-op checks.
- Non-volume media keycodes, `requestAudioFocus`, and the large remaining `IAudioService` surface stay structured unsupported. Explicit `media.session: off` still refuses `createSession` and unrelated calls.
- Power has no display power state; Recents remains honestly unsupported; Home needs the launcher module.
- Cost when unused: no new process, thread, or guest class; the shared `AudioState` is one `Arc` per session, empty maps/vectors allocate nothing, and the tombstone adds no nodes or attach work.
