<!-- RAYDO_MODULES_BEGIN -->
# Service modules (generated)

Generated from `ModuleRegistry::standard()` (ADR-0029). Do not edit this block by hand: `cargo run -p raydo-services --example gen-modules-docs > docs/MODULES.md`, and `crates/raydo-services/tests/modules_doc.rs` fails when it is stale.

A module is a set of Android system pieces attached to a session. `off` is always available and is not listed under `profiles`; a profile that is listed is an implementation, and a verdict that relies on `stub` or `scripted` says so. `attach` is `at-launch` (only in `raydo_launch {services: [...]}`) or `hot` (also on a live session with `raydo_services`).

At launch the session also auto-attaches `system.permissions` (`real`) when the APK manifest declares a dangerous permission, `webview` (`real`) when the manifest declares `android.software.webview` or its DEX references `android.webkit.WebView`, `accessibility` (`real`, `config: {introspection: true}`) when the APK bundles `lib/x86_64/libflutter.so` (Flutter semantics), `location` (`scripted`) when the manifest declares `android.permission.ACCESS_MOCK_LOCATION` or the DEX references a `LocationManager` test-provider method (`addTestProvider`, `removeTestProvider`, `setTestProviderLocation`, `setTestProviderEnabled`), `system.settings` (`real`) when the DEX names a handled `android.settings.*` action, `system.wallpaper` (`real`) when the manifest declares `android.software.live_wallpaper` or its DEX references live wallpaper APIs, `system.media-projection` (`real`) when the manifest declares `android.permission.FOREGROUND_SERVICE_MEDIA_PROJECTION` or its DEX references MediaProjection, `system.downloads` (`real`) when the DEX references `android.app.DownloadManager`, and `network` (`real`) when the manifest declares `android.permission.INTERNET` and the Host can give a network; an explicit `services` spec for that module (including `off`) always wins, and an auto-attached module whose declared system APK is missing is skipped as `off` with the reason added to `auto` so launch still succeeds; an explicit `real` spec with a missing system APK still refuses with `SYSTEM_APK_MISSING`. The launch reply's `modules[]` row carries `auto` with the reason (for example `manifest declares android.permission.CAMERA`), and `off` hardware modules answer Android's no-hardware path through their off nodes. On the first valid `ISessionManager.createSession` transaction, a default detached `media.session` module attaches once as `scripted` with `auto: first media.session transaction`; an explicit `services` spec (including `off`), manual attach or detach always wins, and malformed or unrelated calls leave it off. The first call that needs audio output, audio focus, a codec, an extractor or a media player attaches a default detached `media.playback` once as `real` with `auto: first media.playback transaction` (in-process stock software codecs and a null audio sink that records PCM, never a speaker); volume keys, stream volume and audio mode stay with `core`, and an explicit `off` always wins. An omitted `security.keystore` module stays `off` with a lightweight `raydo.keystore` first-use hook and zero vault, file, crypto or owner work; the first authenticated `raydo.keystore` transaction attaches it `real` once with `auto: first security.keystore transaction` and reports `SECURITY_LEVEL_SOFTWARE` (never a Host vault path). An explicit `services` spec (`real` or `off`) or inherited `RAYDO_ART_KEYSTORE` always wins; explicit `off` installs no host node and keeps the honest `AndroidKeyStore not found` diagnostic. The first lookup of `wifi` or `servicediscovery` auto-attaches a default detached `net.wifi` once as `scripted` with `auto: first wifi service lookup` and `fidelity_label: net.wifi:simulated(first-use)`; an explicit `services` spec (including `off`) always wins. The first lookup of `phone`, `iphonesubinfo`, `telephony.registry` or `isms` auto-attaches a default detached `net.telephony` once as `stub` with no-SIM state (`sim_state: absent`, `icc_present: false`, `line1: null`, `network_type: unknown`) and `auto: first telephony service lookup`; an explicit `services` spec (including `off`) always wins.

## Modules

| module | profiles | attach | security | RAM (MiB) | startup (ms) | summary | provides | controls |
|---|---|---|---|---|---|---|---|---|
| `core` | `off`, `real` | `at-launch` | `in-process` | 16 | 250 | the Android system services every session boots with (AMS, ATMS, PMS, WMS, IME, clipboard, settings, display, extras) | `activity`, `window`, `activity_task`, `package`, `display`, `autofill`, `textservices`, `audio`, `media_router`, `graphicsstats`, `network_management`, `netpolicy`, `game`, `virtualdevice`, `content_capture`, `voiceinteraction`, `content`, `settings`, `input`, `input_method`, `ime_session`, `ime_tracker`, `clipboard`, `user`, `uimode`, `notification`, `statusbar`, `permission`, `appops`, `connectivity`, `androidfuture`, `SurfaceFlinger`, `mount`, `shortcut`, `jobscheduler`, `power`, `account`, `thermalservice`, `alarm`, `netstats`, `trust`, `restrictions`, `locale`, `appwidget`, `deviceidle`, `device_identifiers`, `time_detector`, provider `settings` | `started_services`, `clipboard_set`, `clipboard_get`, `clipboard_clear` |
| `accessibility` | `off`, `real` | `hot` | `in-process` | 2 | 10 | AccessibilityManagerService: enable services via secure settings, bind one service (any installed package), relay app events and window/node reads, overlay token, screenshots and gestures | `accessibility`, window `TYPE_ACCESSIBILITY_OVERLAY` | `enable`, `disable`, `list_events`, `global_action`, `status` |
| `system.permissions` | `off`, `real` | `hot` | `in-process` | 1 | 2 | runtime permissions: one shared store behind both checkPermission paths, flags, rationale, grant/deny/revoke, and the permission dialog served by the com.android.permissioncontroller system app | `permission`, `permission_checker`, app `com.android.permissioncontroller` | `grant`, `deny`, `revoke`, `state` |
| `system.notifications` | `off`, `real` | `hot` | `in-process` | 1 | 2 | notification channels, POST_NOTIFICATIONS gate, posted records with stock content-view shade and heads-up rows in the system-UI app, taps/actions/inline replies fired through the real PendingIntent sender, dismiss/clear, and an opt-in status bar strip (launch config status_bar, off by default) drawing clock, notification, battery and Wi-Fi glyphs | `notification`, app `com.android.systemui` | `list`, `tap`, `action`, `dismiss`, `state`, `open_shade`, `status_bar` |
| `sensors` | `off`, `stub`, `scripted` | `hot` | `in-process` | 2 | 5 | scripted sensors (accelerometer, gyroscope, magnetometer, light, proximity, rotation vector, step counter) through the native sensorservice; no `real` profile (Raydo has no sensor hardware) | `sensorservice` | `status`, `set_value`, `play`, `shake`, `tilt`, `enable`, `disable`, `events`, `reset` |
| `feedback.vibrator` | `off`, `stub`, `scripted` | `hot` | `in-process` | 1 | 5 | vibrator manager: off reports hasVibrator=false (cached absent manager needs Guest App Process relaunch after hot attach); stub/scripted (no vibration hardware) records what the app asked for | `vibrator_manager` | `calls`, `patterns`, `reset` |
| `location` | `off`, `stub`, `scripted` | `hot` | `in-process` | 2 | 10 | location: scripted providers, default Googleplex fix, tracks and geocoder (no GPS in a sandbox) | `location` | `set_location`, `play_track`, `stop_track`, `set_provider_enabled`, `set_location_enabled`, `set_permission`, `set_geocoder`, `delivered`, `reset` |
| `net.telephony` | `off`, `stub`, `scripted` | `at-launch` | `in-process` | 1 | 5 | telephony: scripted SIM/phone/network state, line-1 number, SMS send recording and SMS_RECEIVED/call-state events (no radio) | `phone`, `iphonesubinfo`, `telephony.registry`, `isms`, feature `android.hardware.telephony`, feature `android.hardware.telephony.messaging`, feature `android.hardware.telephony.subscription`, broadcast `android.provider.Telephony.SMS_RECEIVED` | `state`, `set`, `call_state`, `sms`, `reset` |
| `hw.bluetooth` | `off`, `stub`, `scripted` | `hot` | `in-process` | 1 | 5 | bluetooth: scripted adapter state, name/address, bonded-device list and classic-discovery results (no radio, no BLE/GATT) | `bluetooth_manager`, `bluetooth`, feature `android.hardware.bluetooth`, broadcast `android.bluetooth.adapter.action.STATE_CHANGED`, broadcast `android.bluetooth.adapter.action.DISCOVERY_STARTED`, broadcast `android.bluetooth.adapter.action.DISCOVERY_FINISHED`, broadcast `android.bluetooth.device.action.FOUND` | `state`, `set`, `bonded`, `scan`, `reset` |
| `hw.biometric` | `off`, `stub`, `scripted` | `hot` | `in-process` | 1 | 5 | biometrics: scripted canAuthenticate and BiometricPrompt authenticate results (no hardware, no prompt UI) | `auth` | `state`, `set`, `auth`, `reset` |
| `network` | `off`, `real`, needs `pasta`, `raydo-netd` | `at-launch` | `host-tool` | 2 | 100 | real internet through the raydo-netd relay (one pasta per host, one netns+veth per session, dnsproxyd in the guest); hot online/offline/latency/loss/throughput controls, the explicit host-port opt-in and the opt-in name block list (preset `telemetry` plus host names/wildcards); no `stub`/`scripted` profile (a fake network would be a fake success) | `connectivity` | `status`, `offline`, `online`, `delay`, `speed`, `hostport` |
| `webview` | `off`, `real`, needs `raydo-webview`, `chrome-headless-shell` | `at-launch` | `host-tool` | 4 | 11 | a real WebView: the `com.android.webview` provider package installed in the session plus the shared host Chromium behind the session's gate socket (one broker per host, ~130-140 MiB once, started on the first connect); `off` is Android's own no-provider path, and there is no stub/scripted profile | app `com.android.webview` | `status` |
| `net.wifi` | `off`, `stub`, `scripted` | `hot` | `in-process` | 1 | 5 | Wi-Fi client radio and in-session NSD: stub (one SSID from config) / scripted (connect, disconnect, rssi, scan -> WIFI_STATE_CHANGED, NETWORK_STATE_CHANGED, RSSI_CHANGED, SCAN_RESULTS, NetworkCallback loss/availability; servicediscovery register/discover/resolve inside the Session, no Host multicast); no real radio, no hotspot/P2P/configured networks | `wifi`, `servicediscovery`, feature `android.hardware.wifi`, broadcast `android.net.wifi.WIFI_STATE_CHANGED`, broadcast `android.net.wifi.STATE_CHANGE`, broadcast `android.net.wifi.RSSI_CHANGED`, broadcast `android.net.wifi.SCAN_RESULTS` | `state`, `enable`, `connect`, `disconnect`, `rssi`, `scan`, `reset` |
| `media.playback` | `off`, `real`, `stub`, `scripted` | `at-launch` | `in-process` | 4 | 15 | In-process APEX Codec2/Extractor/MediaPlayer bridge, AudioFlinger/AudioPolicy/AudioTrack PCM sink, AudioRecord microphone source, and Surface/GLES video frame accounting | `audio`, `media.audio_flinger`, `media.audio_policy`, `media.metrics`, `media.resource_manager`, `media.aaudio`, `media.player`, `media.extractor`, broadcast `android.media.VOLUME_CHANGED_ACTION` | `status`, `codecs`, `audio`, `focus`, `set_volume`, `inject_error`, `set_frame`, `capture_audio`, `set_microphone`, `events`, `reset` |
| `media.session` | `off`, `stub`, `scripted` | `hot` | `in-process` | 1 | 5 | media sessions: stub (record what apps publish) / scripted (agent play, pause, next, seek reach MediaSession.Callback); volume keys adjust the shared audio stream and broadcast through IAudioService; no media-key routing or remote sessions | `media_session` | `sessions`, `play`, `pause`, `stop`, `next`, `previous`, `fast_forward`, `rewind`, `seek`, `skip_to_item`, `custom_action`, `reset` |
| `hw.camera` | `off`, `stub`, `scripted` | `hot` | `in-process` | 1 | 5 | camera service (`media.camera`): one camera (id, facing, orientation, sensor size from the config) with real CameraCharacteristics, Camera2 device/session lifecycle (`ICameraDeviceUser` + `ICameraDeviceCallbacks`), deterministic `RAYDO_PATTERN_COLORBARS_V1` frames (`stub`) and host-injected PNG/JPEG frames via `set_frame` (`scripted`) into `ImageReader`/`Surface` (`YUV_420_888`, `BLOB`, `RGBA_8888`); no `real` profile (Raydo has no camera HAL) | `media.camera`, feature `android.hardware.camera`, feature `android.hardware.camera.any` | `status`, `camera`, `characteristics`, `calls`, `set_frame`, `reset` |
| `multiwindow` | `off`, `real` | `hot` | `in-process` | 1 | 5 | real multi-window task bounds and windowing-mode transitions on the live WMS (two-activity split with multi-resume and per-task configuration, single-task split, freeform task bounds with move/resize, resize and exit, and stock PiP controls enter/expand/close/action via the ServiceHost guest-command outbox; `off` keeps fullscreen and refuses control ops, no stub/scripted profile) | feature `android.software.picture_in_picture`, window `TYPE_APPLICATION` | `enter_split`, `resize`, `enter_freeform`, `move_resize`, `exit`, `enter_pip`, `expand_pip`, `close_pip`, `pip_action`, `status` |
| `system.launcher` | `off`, `real` | `at-launch` | `in-process` | 1 | 1 | guest Launcher system app (`com.raydo.launcher`) answering ACTION_MAIN / CATEGORY_HOME and listing MAIN/LAUNCHER apps from PackageManager | app `com.raydo.launcher` | `status` |
| `system.launcherapps` | `off`, `real` | `hot` | `in-process` | 2 | 5 | launcher apps: installed launcher activities and package state from the session package table | `launcherapps` | — |
| `system.widgets` | `off`, `real` | `at-launch` | `in-process` | 2 | 5 | home screen widgets: real IAppWidgetService records, package provider discovery, bind/unbind lifecycle broadcasts, RemoteViews and options, the guest launcher AppWidgetHost, tap PendingIntents and collections | `appwidget`, feature `android.software.app_widgets`, app `com.raydo.launcher` | `state`, `list`, `providers`, `open`, `add`, `resize`, `update`, `remove`, `tap`, `configure`, `pin`, `period` |
| `system.settings` | `off`, `real` | `hot` | `in-process` | 1 | 1 | guest Settings system app (`com.android.settings`) answering SETTINGS, APPLICATION_DETAILS_SETTINGS, WIFI_SETTINGS, ACCESSIBILITY_SETTINGS, MANAGE_OVERLAY_PERMISSION, APP_NOTIFICATION_SETTINGS, the all-files access actions, MANAGE_UNKNOWN_APP_SOURCES, MANAGE_DEFAULT_APPS_SETTINGS, and INPUT_METHOD_SETTINGS | app `com.android.settings` | `status` |
| `system.wallpaper` | `off`, `real` | `hot` | `in-process` | 1 | 2 | live wallpaper chooser system app (`com.android.wallpaper.livepicker`) answering ACTION_LIVE_WALLPAPER_CHOOSER, ACTION_CHANGE_LIVE_WALLPAPER and ACTION_SET_WALLPAPER with the real WallpaperService.Engine preview; setWallpaperComponent stores the selected component and getWallpaperInfo reports it truthfully (no home-screen wallpaper is drawn) | `wallpaper`, app `com.android.wallpaper.livepicker` | `status` |
| `system.media-projection` | `off`, `real` | `hot` | `in-process` | 1 | 2 | MediaProjection consent and token service (`IMediaProjectionManager`) backed by the system UI consent activity (`com.android.systemui.media.MediaProjectionPermissionActivity`), the Android 14 foreground-service and one-use token rules, and projection virtual displays that deliver Session frames to the app's Surface | `media_projection`, app `com.android.systemui` | `status` |
| `system.downloads` | `off`, `real` | `at-launch` | `in-process` | 1 | 5 | `DownloadManager` backed by the stock Android download provider (`com.android.providers.downloads`) from the locally extracted system image: the provider process starts on first use, and its download jobs run on their own as soon as their network and delay constraints hold | provider `downloads`, provider `com.android.providers.downloads.documents`, app `com.android.providers.downloads` | `status` |
| `security.keystore` | `off`, `real` | `at-launch` | `in-process` | 1 | 2 | software-backed AndroidKeyStore JCA provider (SECURITY_LEVEL_SOFTWARE, non-hardware-backed): AES-256-GCM/CBC/CTR/ECB, HmacSHA1/256/384/512, RSA/EC keys and self-signed X.509 chains with typed key lifecycle and metadata owned by the Session-private host vault outside guest mounts (no /data/app-data/<pkg>/raydo-keystore key files when raydo.keystore is bound); when omitted, a lightweight first-use hook waits with zero vault work and attaches real on the first authenticated raydo.keystore transaction (auto: first security.keystore transaction); explicit off fails honestly with AndroidKeyStore not found + diagnostic log breadcrumb; no TEE/StrongBox, no attestation, no user-auth/biometric-bound keys | provider `AndroidKeyStore` | `status` |
| `system.jobs` | `off`, `scripted` | `hot` | `in-process` | 2 | 5 | scripted JobScheduler and AlarmManager control surface: lists pending jobs/alarms, binds and runs/stops JobService jobs on demand via IJobService/IJobCallback, fires PendingIntent, alarm-clock, and listener alarms on demand with early_by_ms and repeating re-arm; never auto-runs or shifts the guest clock | `jobscheduler`, `alarm` | `status`, `list`, `run`, `stop`, `fire`, `cancel_all`, `events`, `reset` |
| `system.battery` | `off`, `scripted` | `hot` | `in-process` | 1 | 5 | scripted battery, charging, device-idle and storage-low state with sticky ACTION_BATTERY_CHANGED, transition broadcasts, batteryproperties and batterystats; no real hardware | `batteryproperties`, `batterystats`, broadcast `android.intent.action.BATTERY_CHANGED`, broadcast `android.intent.action.ACTION_POWER_CONNECTED`, broadcast `android.intent.action.ACTION_POWER_DISCONNECTED`, broadcast `android.intent.action.BATTERY_LOW`, broadcast `android.intent.action.BATTERY_OKAY`, broadcast `android.intent.action.DEVICE_STORAGE_LOW`, broadcast `android.intent.action.DEVICE_STORAGE_OK` | `status`, `set`, `reset` |
| `gms` | `off`, `stub`, `scripted`, `microg` | `hot` | `in-process` | 1 | 5 | optional Play services backend: synthetic unsigned com.google.android.gms package (versionCode 230000000, targetSdk 34), SEND permission reservation and exported RaydoFcmService with scripted FCM tokens/acks/push (stub/scripted); the opt-in microg profile verifies the stock microG Services and Companion APK pair against the pinned release signer and fake-signature metadata before activation | broadcast `com.google.android.c2dm.intent.RECEIVE`, app `com.google.android.gms`, app `com.android.vending` | `status`, `set_token`, `push` |
| `system.time` | `off`, `real` | `hot` | `in-process` | 1 | 1 | per-session guest time zone and CLOCK_REALTIME offset; sets persist.sys.timezone, TimeZone.getDefault() and auto_time/auto_time_zone settings, broadcasts ACTION_TIMEZONE_CHANGED and ACTION_TIME_CHANGED, leaves monotonic clocks unchanged | broadcast `android.intent.action.TIMEZONE_CHANGED`, broadcast `android.intent.action.TIME_SET` | `status`, `set_timezone`, `set_time` |
| `hw.usb` | `off`, `stub` | `hot` | `in-process` | 1 | 2 | USB host: stub (no USB hardware), empty device list and no configured functions | `usb` | — |
| `hw.midi` | `off` | `hot` | `in-process` | 1 | 1 | MIDI: off (no MIDI hardware), off node answers empty device lists and null device info | `midi` | — |
| `system.dropbox` | `off`, `stub` | `hot` | `in-process` | 1 | 2 | DropBox: stub (no system DropBox), no entries and no enabled tags | `dropbox` | — |
| `hw.nfc` | `off` | `hot` | `in-process` | 1 | 1 | NFC: off (no NFC hardware) | `nfc` | — |
| `system.print` | `off` | `hot` | `in-process` | 1 | 1 | print: off (no print service; the client is feature-gated) | `print` | — |
| `system.search` | `off` | `hot` | `in-process` | 1 | 1 | search: off (no search service and no searchable index) | `search` | — |
| `system.usage` | `off` | `hot` | `in-process` | 1 | 1 | usage stats: off (nothing records app usage) | `usagestats` | — |
| `system.dpm` | `off`, `stub` | `hot` | `in-process` | 1 | 2 | device policy: stub (no admin or owner), default no-admin/no-owner state; mutators unsupported | `device_policy` | — |
| `system.role` | `off`, `stub` | `hot` | `in-process` | 1 | 2 | role manager: stub (no role service), no role holders; queries answer false, empty or null | `role` | — |
| `geo.country` | `off` | `hot` | `in-process` | 1 | 1 | country detector: off (no location/country service) | `country_detector` | — |

`RAM` is the manifest's declared attach budget.

## Control operations

`raydo_service_ctl {module, op, args}` (also `service_ctl:` in a scenario).

| module | op | args |
|---|---|---|
| `core` | `started_services` | none (read-only): started/foreground services, start ids, onStartCommand results and events |
| `core` | `clipboard_set` | {text | uri | text + html, label?} — set the primary clip and notify primary-clip-changed listeners |
| `core` | `clipboard_get` | none (read-only): stored clip label, MIME types, text, html, uri and source |
| `core` | `clipboard_clear` | none: clear the primary clip and notify listeners when a clip was present |
| `accessibility` | `enable` | {"services": ["pkg/.Class"]} — the Settings UI's switch: writes Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES/ACCESSIBILITY_ENABLED and lets the system's settings observer bind the service (AccessibilityManagerService.setEnabledServices -> bindServices) |
| `accessibility` | `disable` | none — the Settings UI switched off: clears the enable set, so the bound service is unbound (onUnbind/onDestroy) |
| `accessibility` | `list_events` | {"limit": N, "type": T, "dropped_by": "reason"} — the recent a11y events the apps sent (newest last, default 50), each with `delivered` and, when the bound service did not get it, `dropped_by` (not_bound, event_types, package_names, not_important, data_sensitive, unsupported_payload, unsupported_record, malformed); `type` filters to one event type and adds `for_type` {seen, any_delivered, dropped_by}; `dropped_by` keeps only the events dropped for that reason |
| `accessibility` | `global_action` | {"action": "BACK"|"HOME"|"RECENTS"|"NOTIFICATIONS"} — always refuses with the reason and performs nothing; a bound service's own performGlobalAction(BACK) is the one that presses Back |
| `accessibility` | `status` | none — the module's full honest state: enabled and bound services, not_bound (single-service limit), windows (process, flags, touchable, focusable), delivered and dropped event counters, screenshots, gestures, unsupported |
| `system.permissions` | `grant` | {permission} — grant a runtime permission (the app's checkSelfPermission answers granted) |
| `system.permissions` | `deny` | {permission, never_ask_again?} — deny it; `never_ask_again: true` also sets FLAG_PERMISSION_USER_FIXED |
| `system.permissions` | `revoke` | {permission} — clear the runtime state, back to the install-time answer |
| `system.permissions` | `state` | none — every permission with granted/never_ask_again/rationale/flags, the requests and the mutations |
| `system.notifications` | `list` | none — every posted notification with id/tag/title/text/channel/actions/content sender |
| `system.notifications` | `tap` | {id} or {tag} or {title}/{text} — fire the content PendingIntent (starts the target activity) |
| `system.notifications` | `action` | {id, index} — fire action `index`'s PendingIntent |
| `system.notifications` | `dismiss` | {id} or {tag} — remove the notification, like a user swipe (ongoing and foreground-service notifications are refused) |
| `system.notifications` | `state` | none — channels, posted, dropped (POST_NOTIFICATIONS), taps and the gate |
| `system.notifications` | `open_shade` | none — open the notification shade: start the com.android.systemui system app's ShadeActivity with one stock content-view row per posted notification; top-edge swipe down, expandNotificationsPanel and Back/swipe-up/outside-close keep the app resumed and toggle its window focus; an IMPORTANCE_HIGH post opens a heads-up overlay |
| `system.notifications` | `status_bar` | {} to query the optional status bar strip snapshot (enabled, visible, light_icons, icon_color, clock, timezone, offset_ms, notifications, battery_level, battery_charging, wifi_enabled, wifi_connected); {enabled: bool} to turn the strip on or off; launch config {status_bar: true} also opts in |
| `sensors` | `status` | none — the served sensor table, current values, live connections and counters |
| `sensors` | `set_value` | {sensor: <name|type>, values: [..]} — set one sensor's value and deliver it now |
| `sensors` | `play` | {sensor, samples: [{t_ms, values}], loop} — schedule a timeline of events |
| `sensors` | `shake` | {sensor?: accelerometer, amplitude?: 12.0, count?: 12, period_ms?: 40} |
| `sensors` | `tilt` | {angle_deg?: 30, axis?: x|y, duration_ms?: 250} — ramp the gravity vector |
| `sensors` | `enable` | {sensor} — enable a sensor on every open event connection (as a listener would) |
| `sensors` | `disable` | {sensor} — disable it again |
| `sensors` | `events` | {limit?: 32} — the delivered events a verdict can cite |
| `sensors` | `reset` | none — clear values, timelines and the event log |
| `feedback.vibrator` | `calls` | none — returns the recorded vibrate/cancel/haptic/query counts and every recorded pattern (token, length, hash) |
| `feedback.vibrator` | `patterns` | none — the recorded `vibrate(...)` patterns only |
| `feedback.vibrator` | `reset` | none — clears the recorded counts |
| `location` | `set_location` | {lat, lng, provider?, accuracy?, altitude?, speed?, bearing?, mock?} — one fix |
| `location` | `play_track` | {points: [{lat, lng, ...}], interval_ms, loop?, provider?} — updates at real timing |
| `location` | `stop_track` | none — stops a running play_track |
| `location` | `set_provider_enabled` | {provider, enabled} — toggles a provider and notifies its listeners |
| `location` | `set_location_enabled` | {enabled} — the Settings.Secure location setting |
| `location` | `set_permission` | {level: fine|coarse|none} — what callers may receive |
| `location` | `set_geocoder` | {present?, places?, by_name?} — scripted geocoder answers (`present:false` = none) |
| `location` | `delivered` | none — every fix delivered in this session (a verdict cites this) |
| `location` | `reset` | none — clears delivered fixes and geocoder, restores the attach-time fix |
| `net.telephony` | `state` | none — the scripted state, recorded sends and injected SMS |
| `net.telephony` | `set` | {sim_state?, icc_present?, phone_type?, network_type?, line1?, operator_numeric?, operator_name?} — change the scripted answers; a call-state change notifies every registered listener |
| `net.telephony` | `call_state` | {state: "idle"|"ringing"|"offhook", number?} — set the call state and deliver onLegacyCallStateChanged/onCallStateChanged to every listener that asked for it |
| `net.telephony` | `sms` | {from, body, pdu?} — inject an incoming SMS as the SMS_RECEIVED broadcast (a real GSM 03.40 SMS-DELIVER PDU; `pdu` hex overrides the encoder) |
| `net.telephony` | `reset` | none — clear recorded sends/injections (not the scripted state) |
| `hw.bluetooth` | `state` | none — the scripted adapter state, bonded/scan devices and recorded calls |
| `hw.bluetooth` | `set` | {on?, name?, address?} — set the adapter state; a change delivers ACTION_STATE_CHANGED and calls onBluetoothServiceUp/Down |
| `hw.bluetooth` | `bonded` | {devices: [{address, name, rssi?}]} — replace the bonded-device list `getBondedDevices` answers |
| `hw.bluetooth` | `scan` | {devices?: [{address, name, rssi?}]} — run a scripted discovery: ACTION_DISCOVERY_STARTED, one ACTION_FOUND per device, ACTION_DISCOVERY_FINISHED |
| `hw.bluetooth` | `reset` | none — clear the recorded calls (not the scripted state) |
| `hw.biometric` | `state` | none — canAuthenticate answer, enrolled flag, pending and answered authentications |
| `hw.biometric` | `set` | {can_authenticate?, enrolled?} — can_authenticate is success|no_hardware|none_enrolled|hw_unavailable|security_update |
| `hw.biometric` | `auth` | {result: success|failed|error|cancel|lockout, modality?, error?, vendor_code?} — answer the pending authenticate call; `error` needs modality/error (constants or names) |
| `hw.biometric` | `reset` | none — clear pending/answered records (not the scripted answers) |
| `network` | `status` | none — the relay state, this session's own row (`networked`, `offline`, `delay_ms`, `delay_jitter_ms`, `loss_pct`, `down_kbps`, `up_kbps`, `host_ports`) and the active resolver block (`blocked` names, count and `lookups_refused`) |
| `network` | `offline` | none — drop this session's traffic (its own veth only) |
| `network` | `online` | none — restore it |
| `network` | `delay` | {ms, jitter_ms, loss_pct} — shape this session's veth; `0/0/0` clears it |
| `network` | `speed` | {down_kbps, up_kbps} or {preset: gsm|edge|umts|hsdpa|lte|full} — cap this session's veth throughput; `0/0` or `preset: full` clears it |
| `network` | `hostport` | {port, on?} — the explicit host-loopback opt-in (Metro's `localhost`) |
| `webview` | `status` | none — the provider package and APK this session installs, the gate socket, whether the broker is listening, the frame resolution rule and the measured budget |
| `net.wifi` | `state` | none — the radio, the associated access point, the scan list and the call counters |
| `net.wifi` | `enable` | {on, autoconnect?, keep_network?} (scripted) — WIFI_STATE_CHANGED; off drops the connection (refused while the `network` module is `real` unless `keep_network` keeps the relay default network up: use `raydo_net offline`) |
| `net.wifi` | `connect` | {ssid?, bssid?, rssi?, frequency?, link_speed?} (scripted) — associate: NETWORK_STATE_CHANGED (CONNECTED) and onAvailable on the default network |
| `net.wifi` | `disconnect` | none (scripted) — NETWORK_STATE_CHANGED (DISCONNECTED) and onLost on the default network (refused while the `network` module is `real`) |
| `net.wifi` | `rssi` | {rssi} (scripted) — change the associated RSSI; RSSI_CHANGED |
| `net.wifi` | `scan` | {results?: [{ssid, bssid?, rssi?, frequency?, capabilities?}]} (scripted) — replace the scan list and complete a scan: SCAN_RESULTS_AVAILABLE and every IScanResultsCallback |
| `net.wifi` | `reset` | none — clear the call counters and unsupported-call list |
| `media.playback` | `status` | none |
| `media.playback` | `codecs` | none |
| `media.playback` | `audio` | optional {drain?: bool} |
| `media.playback` | `focus` | {change?: i32, action?: string, client_id?: string} |
| `media.playback` | `set_volume` | {stream: i32, index: i32, flags?: i32} |
| `media.playback` | `inject_error` | {target: string, code?: i32, clear?: bool} |
| `media.playback` | `set_frame` | {source: string, pattern?: string, path?: string, base64?: string, width?: u32, height?: u32, count?: u64} |
| `media.playback` | `capture_audio` | {path: string, track_id?: u32} |
| `media.playback` | `set_microphone` | optional {source?: "silence"|"wav", path?: string, loop?: bool} |
| `media.playback` | `events` | optional {limit?: usize} |
| `media.playback` | `reset` | none |
| `media.session` | `sessions` | none — every session: package, tag, active, playback state, metadata, delivered commands |
| `media.session` | `play` | {session?} (scripted) — ISessionCallback.onPlay reaches MediaSession.Callback.onPlay |
| `media.session` | `pause` | {session?} (scripted) — onPause |
| `media.session` | `stop` | {session?} (scripted) — onStop |
| `media.session` | `next` | {session?} (scripted) — onSkipToNext |
| `media.session` | `previous` | {session?} (scripted) — onSkipToPrevious |
| `media.session` | `fast_forward` | {session?} (scripted) — onFastForward |
| `media.session` | `rewind` | {session?} (scripted) — onRewind |
| `media.session` | `seek` | {session?, position} (scripted) — onSeekTo(position ms) |
| `media.session` | `skip_to_item` | {session?, id} (scripted) — onSkipToQueueItem(id) |
| `media.session` | `custom_action` | {session?, action} (scripted) — onCustomAction(action, null) |
| `media.session` | `reset` | none — clear the recorded `unsupported` calls |
| `hw.camera` | `status` | none — the served camera table, active frame source, open devices/frames, and the transaction log |
| `hw.camera` | `camera` | none — the single camera's fixed description (what `getCameraInfo` answers) |
| `hw.camera` | `characteristics` | none — the `CameraCharacteristics` the camera serves (hardware level, sensor, every metadata tag id/type/count), exactly what `getCameraCharacteristics` writes |
| `hw.camera` | `calls` | none — every transaction the app made (`{code, method, camera_id}`) |
| `hw.camera` | `set_frame` | {"path": "..."} | {"base64": "..."} | {"source": "test_pattern"} — inject a PNG/JPEG frame or restore `RAYDO_PATTERN_COLORBARS_V1` (`scripted` profile) |
| `hw.camera` | `reset` | none — clear the transaction log and counters |
| `multiwindow` | `enter_split` | {top: "<pkg>/.<Activity>", bottom: "<pkg>/.<Activity>", orientation?: "horizontal"|"vertical" (default "horizontal"), ratio?: 0.2..=0.8 (default 0.5)} — two-activity split: `top` keeps its task in the first pane, `bottom` is launched adjacent into a second task in the other pane, both RESUMED, `top` focused and top-resumed; or {position?: "top"|"bottom"|"left"|"right" (default "top"), ratio?, task?: i32} for the single-task split. A `resizeableActivity=false` activity is refused with UNSUPPORTED_ACTIVITY_NOT_RESIZABLE |
| `multiwindow` | `resize` | {ratio: 0.2..=0.8, position?: "top"|"bottom"|"left"|"right", task?: i32} — move the divider: in a two-activity split both tasks get new bounds and their activity override Configuration; in a single-task split the active pane is resized |
| `multiwindow` | `enter_freeform` | {bounds: [l, t, r, b], task_id?: i32, activity?: "<pkg>/.<Activity>"} — put the current activity's task in WINDOWING_MODE_FREEFORM (5) at `bounds` (display px, inside the display frame, at least 220dp per side); screenWidthDp/screenHeightDp come from the task appBounds and smallestScreenWidthDp is recomputed as their minimum. Refused while a split or freeform is active, for a `resizeableActivity=false` activity or alias (UNSUPPORTED_ACTIVITY_NOT_RESIZABLE), and for empty, inverted, too small or off-display bounds (SERVICE_BAD_REQUEST) |
| `multiwindow` | `move_resize` | {bounds: [l, t, r, b], task_id?: i32} — move and/or resize the active freeform task to `bounds` (same validation as enter_freeform) and deliver the new activity override Configuration; refused when no freeform task is active |
| `multiwindow` | `exit` | {task?: i32} (or empty) — clear task bounds, restore WINDOWING_MODE_FULLSCREEN and deliver the full-screen activity override Configuration; a two-activity split keeps `top` full-screen and finishes the `bottom` activity; a freeform task returns to the full display |
| `multiwindow` | `enter_pip` | none — pin the foreground activity in WINDOWING_MODE_PINNED (2) at the stock PiP default bounds using its stored PictureInPictureParams (or stock defaults), pause it with autoEnteringPip=true and queue the mode-2 window update; refused while a split or freeform is active, when the activity manifest lacks supportsPictureInPicture, or when nothing is resumed |
| `multiwindow` | `expand_pip` | none — expand the pinned task back to fullscreen: clear its bounds, raise and focus it, resume its activity with ResumeActivity and deliver the mode-1 window update; refused when nothing is pinned |
| `multiwindow` | `close_pip` | none — close the pinned task: clear its bounds and menu, finish its activity as stock does and deliver the finish command; refused when nothing is pinned |
| `multiwindow` | `pip_action` | {index: i32} (0-based) — fire the enabled RemoteAction at `index` from the pinned activity's PictureInPictureParams through its PendingIntent, dismiss the menu and report the delivery result; refused when nothing is pinned, the index is out of range, the action is disabled or the sender is missing or cancelled |
| `multiwindow` | `status` | none — current multi-window state (`fullscreen`, `single_task`, `two_activity`, `freeform` or `pinned`), every pane's task bounds, activity, resumed and focused flags, freeform bounds with width/height/smallest dp, the pinned PiP snapshot (task, bounds, params, menu state) only while pinned, and transition count |
| `system.launcher` | `status` | none — whether com.raydo.launcher is staged for HOME and app launching |
| `system.widgets` | `state` | none — providers, widget records, listening hosts and lifecycle events |
| `system.widgets` | `list` | none — alias of state |
| `system.widgets` | `providers` | none — installed app widget providers from PackageManager |
| `system.widgets` | `open` | none — start the guest launcher widget host activity if needed |
| `system.widgets` | `add` | {provider, width?, height?, update_period_ms?} — allocate and bind a widget, start the launcher host and configure activity, send onEnabled/onUpdate |
| `system.widgets` | `resize` | {id, width, height} — update widget options and send APPWIDGET_UPDATE_OPTIONS |
| `system.widgets` | `update` | {id?} — send APPWIDGET_UPDATE now for one widget or every bound widget |
| `system.widgets` | `remove` | {id} — delete the widget, notify the host and send onDeleted/onDisabled |
| `system.widgets` | `tap` | {id, viewId?, text?} — fire a RemoteViews click PendingIntent matching viewId or text |
| `system.widgets` | `configure` | {id} — run the provider configure activity if declared |
| `system.widgets` | `pin` | {provider, width?, height?, update_period_ms?} — pin a widget on a listening launcher host, bind it to the provider and deliver its update |
| `system.widgets` | `period` | {id, update_period_ms} — set the agent-controlled updatePeriodMillis for one widget |
| `system.settings` | `status` | none — whether com.android.settings is staged for settings intents |
| `system.wallpaper` | `status` | none — whether the live wallpaper chooser system app is staged |
| `system.media-projection` | `status` | none — whether the media projection service and system UI consent app are staged |
| `system.downloads` | `status` | none — the staged download provider APK and its waiting and running download jobs |
| `security.keystore` | `status` | none — whether software AndroidKeyStore is active, its per-session storage path, and its software security-level limits |
| `system.jobs` | `status` | none — profile, pending & running job counts, alarm counts, battery & connectivity sources, constraint readiness, exact-alarm policy, and auto_run=false |
| `system.jobs` | `list` | {package?, kind?: all, jobs, or alarms (default all)} — pending jobs (with constraints, blocked_by, attempt, eligible_at_ms, reschedule_in_ms, work_spec_id) and alarms |
| `system.jobs` | `run` | {job_id, namespace?, package?, force?: bool or [constraints], timeout_ms?} — evaluate constraints (CONSTRAINT_UNSATISFIED unless satisfied, deadline-overridden, or covered by force) and bind/run via IJobService.startJob |
| `system.jobs` | `stop` | {job_id, namespace?, package?, reason?, timeout_ms?} — send IJobService.stopJob to a running job and record backoff if rescheduled |
| `system.jobs` | `fire` | {alarm_id?, package?, tag?} — fire one PendingIntent, alarm-clock, or listener alarm (EXTRA_ALARM_COUNT=1 or IAlarmListener.doAlarm) |
| `system.jobs` | `cancel_all` | {package?} — cancel matching pending jobs and alarms |
| `system.jobs` | `events` | {limit?} — history of job runs, alarm fires, and bulk cancels |
| `system.jobs` | `reset` | none — clear module event history without wiping scheduled jobs or alarms |
| `system.battery` | `status` | none — current charging, level, battery_low, sent_low, idle, storage_low state and sticky broadcast status |
| `system.battery` | `set` | {charging?: bool, level?: 0..=100, idle?: bool, storage_low?: bool} — update scripted battery/idle/storage state (battery_low enters unplugged at level <= 20, clears on plug or level >= 25), refresh sticky ACTION_BATTERY_CHANGED and dispatch transition broadcasts |
| `system.battery` | `reset` | none — reset to scripted defaults (charging=false, level=80, idle=false, storage_low=false) and update sticky broadcast |
| `gms` | `status` | none — synthetic gms package, service, fcm token_set, counters and spoofed_signature |
| `gms` | `set_token` | {token: string} — scripted only; updates the FCM token and returns status |
| `gms` | `push` | {data:{string:string}, from?:string, message_id?:string} — scripted only; queues a data-only RECEIVE push and returns {matched,package,message_id} |
| `system.time` | `status` | none — current timezone, offset_ms and pending state |
| `system.time` | `set_timezone` | {tz} — IANA time zone id; sets persist.sys.timezone, TimeZone.getDefault() and broadcasts ACTION_TIMEZONE_CHANGED |
| `system.time` | `set_time` | {timestamp_ms} or {offset_ms} — per-session CLOCK_REALTIME offset visible to Java and native clocks; broadcasts ACTION_TIME_CHANGED |

## Names with no module attached

A name a phone publishes that this build does not. Each row says what the app observes: a structured `UNSUPPORTED_ANDROID_API` naming the module and the attach call, or Android's own missing path (`null`) where AOSP builds a working manager from it.

| name | module | answer | why |
|---|---|---|---|
| `vibrator_manager` | `feedback.vibrator` | Android's missing path (`null`) | no vibrator hardware model; off reports hasVibrator=false and a cached absent manager requires a Guest App Process relaunch after hot attach |
| `vibrator` | `feedback.vibrator` | Android's missing path (`null`) | no vibrator hardware model |
| `usb` | `hw.usb` | Android's no-hardware answer (off node: manager reports no hardware) | no USB host/device model |
| `midi` | `hw.midi` | Android's no-hardware answer (off node: manager reports no hardware) | no MIDI device model |
| `usagestats` | `system.usage` | structured `UNSUPPORTED_ANDROID_API` | no usage-stats service (nothing records app usage) |
| `dropbox` | `system.dropbox` | structured `UNSUPPORTED_ANDROID_API` | no DropBox service |
| `device_policy` | `system.dpm` | Android's no-hardware answer (off node: manager reports no hardware) | no device admin or owner (no managed device/profile) |
| `batterystats` | `system.battery` | Android's no-hardware answer (off node: manager reports no hardware) | no battery-stats service |
| `batteryproperties` | `system.battery` | Android's no-hardware answer (off node: manager reports no hardware) | no battery hardware |
| `fingerprint` | `hw.biometric` | Android's no-hardware answer (off node: manager reports no hardware) | no fingerprint/biometric HAL |
| `auth` | `hw.biometric` | Android's no-hardware answer (off node: manager reports no hardware) | no biometric authentication service |
| `print` | `system.print` | structured `UNSUPPORTED_ANDROID_API` | no print service |
| `country_detector` | `geo.country` | structured `UNSUPPORTED_ANDROID_API` | no country detector |
| `wallpaper` | `system.wallpaper` | Android's no-hardware answer (off node: manager reports no hardware) | no wallpaper is configured and none can be set; attach system.wallpaper:real for the live wallpaper chooser preview |
| `wifi` | `net.wifi` | Android's missing path (`null`) | no Wi-Fi stack (the network module owns real internet, ADR-0030) |
| `servicediscovery` | `net.wifi` | Android's missing path (`null`) | no network service discovery without the Wi-Fi module |
| `phone` | `net.telephony` | Android's missing path (`null`) | no telephony stack |
| `bluetooth` | `hw.bluetooth` | Android's missing path (`null`) | no Bluetooth stack |
| `bluetooth_manager` | `hw.bluetooth` | Android's missing path (`null`) | no Bluetooth stack |
| `nfc` | `hw.nfc` | Android's missing path (`null`) | no NFC stack |
| `media.camera` | `hw.camera` | Android's no-hardware answer (off node: manager reports no hardware) | no camera attached (module `hw.camera` is off; getCameraIdList returns [], openCamera/connectDevice answers UNSUPPORTED_ANDROID_API) |
| `media_session` | `media.session` | structured `UNSUPPORTED_ANDROID_API` | no media-session service |
| `search` | `system.search` | structured `UNSUPPORTED_ANDROID_API` | no search service |
| `role` | `system.role` | Android's no-hardware answer (off node: manager reports no hardware) | no role service (no role holders or default role applications) |
| `carrier_config` | `net.telephony` | Android's missing path (`null`) | no telephony stack |
| `webviewupdate` | `webview` | Android's missing path (`null`) | no WebView provider package installed (module `webview` is off; ADR-0031) |
| `media.player` | `media.playback` | structured `UNSUPPORTED_ANDROID_API` | no media-playback service |
| `media.extractor` | `media.playback` | structured `UNSUPPORTED_ANDROID_API` | no media-extractor service |
| `media.audio_flinger` | `media.playback` | structured `UNSUPPORTED_ANDROID_API` | no audio-flinger service |
| `media.audio_policy` | `media.playback` | structured `UNSUPPORTED_ANDROID_API` | no audio-policy service |
| `media.metrics` | `media.playback` | structured `UNSUPPORTED_ANDROID_API` | no media-metrics service |
| `media.aaudio` | `media.playback` | structured `UNSUPPORTED_ANDROID_API` | no AAudio service |
| `media.resource_manager` | `media.playback` | structured `UNSUPPORTED_ANDROID_API` | no media resource-manager service |
<!-- RAYDO_MODULES_END -->
