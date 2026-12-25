# ACOS real-APK fixtures

Six gradle-free Android APKs built with `aapt2 + javac + d8 + zipalign +
apksigner` (see `../../tools/build/build-apps.sh`). They are the first real,
signed APK inputs for the `acos-apk` ingest crate and, later, the Rust
runtime.

All are debug-signed with a **throwaway** keystore generated under
`fixtures/build/apps/debug.keystore` (never committed). All target
`minSdkVersion 26`, `targetSdkVersion 34`, and contain no AndroidX.

Build and verify:

    tools/build/build-apps.sh

Outputs (gitignored): `fixtures/build/apps/hello-views.apk`,
`hello-jni.apk`, `counter.apk`, `todo-list.apk`, `multi-activity.apk` and
`form-validation.apk`.

## hello-views

`dev.acos.fixtures.helloviews` — a plain `android.app.Activity` with a
`LinearLayout` created from `res/layout/main.xml`.

| id | widget | initial text |
|---|---|---|
| `title` | `TextView` | `Hello ACOS` (`@string/title`) |
| `input` | `EditText` | hint `Enter your name` |
| `btn` | `Button` | `Greet` |
| `result` | `TextView` | `clicks: 0` (`@string/initial_result`) |

Expected observable behaviour:

1. On launch, `title` shows **Hello ACOS** and `result` shows **clicks: 0**.
2. Tapping `btn` with `input` = `Ada` sets `result` to
   **`Hello, Ada! clicks: 1`**; a second tap with `input` = `Bob` sets it to
   **`Hello, Bob! clicks: 2`**.
3. Lifecycle callbacks are logged under tag **`AcosFixture`**, in order:
   `onCreate`, `onStart`, `onResume` (and on the way out `onPause`,
   `onStop`, `onDestroy`).
4. The click counter is stored in `onSaveInstanceState` and restored after
   recreation; `result` is repopulated as `clicks: N`.

Manifest facts to assert: package `dev.acos.fixtures.helloviews`,
versionCode `1`, versionName `1.0`, minSdk `26`, targetSdk `34`, one
launcher activity `.MainActivity`, permission
`android.permission.INTERNET`, app label `Hello Views`.

## hello-jni

`dev.acos.fixtures.hellojni` — loads `libhellojni.so` (built for
`x86_64` and `arm64-v8a` with NDK clang, API 26) and shows a `TextView`
whose text is a newline-separated report.

Expected text lines:

    stringFromJNI=Hello from native C
    add(20,22)=42
    sumArray([1,2,3,4,5])=15
    javaCallbackResult=42
    voidCallback=from-native
    registeredEcho=echo!
    throwFromJNI caught=thrown from native

Native behaviours exercised:

- `stringFromJNI()` — return a `jstring` (`NewStringUTF`).
- `add(int,int)` — primitive arguments and return.
- `sumArray(int[])` — `GetArrayLength` + `GetIntArrayElements` /
  `ReleaseIntArrayElements`.
- `callBack()` — native → Java: `CallStaticIntMethod` into
  `javaCallback(int)` and `CallVoidMethod` into `voidCallback(String)`.
- `registeredEcho(String)` — dynamically registered with
  `RegisterNatives` from `JNI_OnLoad`.
- `throwFromJNI()` — `ThrowNew(IllegalStateException, "thrown from
  native")`, caught in Java.

Log lines use tag **`AcosJniFixture`**: `onCreate`,
`javaCallback x=21`, `voidCallback s=from-native`.

Manifest facts to assert: package `dev.acos.fixtures.hellojni`,
versionCode `2`, versionName `2.0`, minSdk `26`, targetSdk `34`, one
launcher activity `.MainActivity`, permission
`android.permission.INTERNET`, app label `Hello JNI`, and native libs
under `lib/x86_64/` and `lib/arm64-v8a/`.

## counter

`dev.acos.fixtures.counter` — a `TextView` (`id/count`) plus two framework
`Button`s (`id/inc`, `id/reset`). Plain framework APIs only.

Expected observable behaviour:

1. On launch `count` shows **0**; the buttons read **Increment** and **Reset**.
2. Tapping `inc` sets `count` to `1`, then `2`, … and logs
   `increment value=N`.
3. Rotating the device recreates the activity; the count is restored from
   `onSaveInstanceState` (`onSaveInstanceState count=N` then `restored count=N`).
4. Tapping `reset` sets `count` back to **0** and logs `reset value=0`.
5. Lifecycle is logged under tag **`AcosCounter`**.

Manifest facts: package `dev.acos.fixtures.counter`, versionCode `1`,
versionName `1.0`, minSdk `26`, targetSdk `34`, one launcher activity
`.MainActivity`, permission `android.permission.INTERNET`, label `Counter`.

## todo-list

`dev.acos.fixtures.todolist` — `EditText` (`id/input`) + framework `ListView`
(`id/list`, `android.R.layout.simple_list_item_1`) + `Add`/`Clear all` buttons.
No RecyclerView, no AndroidX.

Expected observable behaviour:

1. `add` appends the input text to the list and logs
   `add item=<text> size=N`; tapping a row removes it (`remove item=… size=N`).
2. `clear` empties the list (`clear size=0`).
3. The list is persisted to `SharedPreferences` in `onPause` (`saved count=N`)
   and reloaded in `onCreate` (`loaded count=N`), so it survives rotation and
   process restart.
4. Lifecycle is logged under tag **`AcosTodo`**.

Manifest facts: package `dev.acos.fixtures.todolist`, versionCode `1`,
versionName `1.0`, minSdk `26`, targetSdk `34`, one launcher activity
`.MainActivity`, permission `android.permission.INTERNET`, label `Todo List`.

## multi-activity

`dev.acos.fixtures.multiactivity` — `MainActivity` (`EditText id/message`,
`Button id/send`) starts `SecondActivity` (`TextView id/received`,
`Button id/finish`) with a `message` extra.

Expected observable behaviour:

1. `send` starts `SecondActivity` with `putExtra("message", …)`; the second
   activity shows **`Received: <message>`** and logs `Second.received=<msg>`.
2. `finish` (or Back) returns to `MainActivity` through the back stack; the
   typed message is still there.
3. Rotating `MainActivity` saves/restores the message via
   `onSaveInstanceState` (`Main.onSaveInstanceState message=…`).
4. Lifecycle is logged under tag **`AcosMulti`**, prefixed `Main.`/`Second.`.

Manifest facts: package `dev.acos.fixtures.multiactivity`, versionCode `1`,
versionName `1.0`, minSdk `26`, targetSdk `34`, launcher `.MainActivity`,
non-exported `.SecondActivity`, permission `android.permission.INTERNET`,
label `Multi Activity`.

## task-start-probe

`dev.acos.fixtures.taskstart` — seven activities with the same screen
(`TextView id/title`, `TextView id/status`, one `Button` per start). `title`
shows the class, the instance number and `first-task` or `other-task`.
`status` shows `created`, `new intent` or `canceled`. `OtherAffinityActivity`
has its own `taskAffinity`; `TopActivity`, `SingleTaskActivity` and
`SingleInstanceActivity` have the launch mode of their name. Every lifecycle
callback is logged under tag **`AcosTaskStart`** as `<Class><n> <callback>`.
The `pi_*` buttons send activity, broadcast, service, one-shot and cancelled
`PendingIntent`s. `unordered_finish` sends two broadcasts to `AsyncReceiver`, which
finishes 300 ms late, and then an ordered one. Used by
`scenarios/task-start-*.yaml`, `scenarios/pending-intent-send.yaml` and
`scenarios/broadcast-unordered-finish.yaml`.

## opaque-extras-probe

`dev.acos.fixtures.opaqueextras` — `MainActivity` (`Button id/bind`,
`Button id/rebind`, `Button id/start`, `Button id/pending`,
`TextView id/result`) sends an enum Parcelable, a nested Parcelable, a
Serializable, a `short`, a `long[]`, a `Parcelable[]` and a raw binder to
`ProbeService` and to `TargetActivity` (`TextView id/received`,
`Button id/again`, `Button id/finish`). ACOS does not know the app classes.

Expected observable behaviour (each line ends with
**`small=7 longs=[5000000000, -1] choices=[FIRST, SECOND] remote=true`**):

1. `bind` starts and binds the service. `result` shows the Intent of `onBind`:
   **`probe choice=SECOND args=true/bind/FIRST note=bind/42 …`**.
2. `rebind` unbinds, then binds with the label `second`. `result` shows
   `rebind` and the Intent of `onRebind`, which still has the label `bind`: the
   system ignores extras when it compares bind Intents.
3. `start` uses `startActivityForResult`; `received` shows
   **`choice=SECOND args=true/start/FIRST note=start/42 …`**.
4. `again` reaches the same `singleTop` instance through `onNewIntent`, with the
   label `again`.
5. `finish` returns the extras as result data, with the label `result`.
6. `pending` sends a mutable `PendingIntent` with the extras in the fill-in
   Intent, with the label `fill-in`.
7. Each reading is logged under tag **`AcosOpaqueExtras`**.

## form-validation

`dev.acos.fixtures.formvalidation` — `EditText`s (`id/name`, `id/email`),
`Button id/submit`, inline error `TextView id/error`, `Toast` on failure and an
`AlertDialog` on success.

Expected observable behaviour:

1. Submit with an empty name → `error` = **Name is required**
   (`validation_failed reason=name …`).
2. Name but empty email → **Email is required** (`reason=email`).
3. Malformed email → **Invalid email** (`reason=email_format`).
4. Valid name + email → `error` cleared, a Toast, and an `AlertDialog`
   titled **Success** with message **`Submitted: <name>`**
   (`validation_ok name=… email=…`).
5. Lifecycle is logged under tag **`AcosForm`**.

Manifest facts: package `dev.acos.fixtures.formvalidation`, versionCode `1`,
versionName `1.0`, minSdk `26`, targetSdk `34`, one launcher activity
`.MainActivity`, permission `android.permission.INTERNET`, label
`Form Validation`.

## prefs-seed

`dev.acos.fixtures.prefsseed` — one `TextView` (`id/tally`) that reads the
`refapp_lookup_tally` `SharedPreferences` (`key: tally`) at create time.

Expected observable behaviour:

1. `id/tally` shows **`Tally: <value>`** when the preference exists, and
   **`Tally: none`** when it is absent.
2. Tag **`AcosPrefs`** logs `tally=<value>` (or `tally=none`).
3. `scenarios/prefs-seed.yaml` seeds
   `shared_prefs/refapp_lookup_tally.xml` from
   `fixtures/app-files/refapp_lookup_tally.xml` through `launch.app_files`, so
   the app's first read sees `Tally: 7`; `acos_files` pushes/pulls the same
   file on a live session.

Manifest facts: package `dev.acos.fixtures.prefsseed`, versionCode `1`,
versionName `1.0`, minSdk `26`, targetSdk `34`, one launcher activity
`.MainActivity`, label `Prefs Seed`.

## pip-probe

`dev.acos.fixtures.pip` — Picture-in-picture fixture. `PipActivity` declares
`supportsPictureInPicture="true"` and the config changes for window bounds;
`PlainActivity` declares neither and is the negative twin.

`PipActivity` controls:

| id | action |
|---|---|
| `pip_state` | text: `inPip`, `pipCb`, `lastPip`, `mw`, `wmode`, `feature`, `fired` |
| `pip_params` | text: requested ratio, auto enter, seamless resize, actions, hint, error |
| `btn_params` | store 16:9 params with two actions, close action, source hint `[0,0,800,1200]`, auto enter, seamless off |
| `btn_bad_ratio` | call `setPictureInPictureParams` with `Rational(20, 1)` (stock `IllegalArgumentException`) |
| `btn_auto` | store 16:9 params with `setAutoEnterEnabled(true)` |
| `btn_leave` | store 16:9 params with auto enter off and arm `onUserLeaveHint` entry |
| `btn_enter` | call `enterPictureInPictureMode` with 16:9 params |
| `btn_plain` | start `PlainActivity` |

The long launch extra `reaction_delay_ms` delays the reaction of `PipActivity` to
a remote action. A negative value means that it never reacts.

`PlainActivity` has `plain_state` and `plain_enter`; its `enterPictureInPictureMode`
call throws the stock `IllegalStateException`.

Log tag **`AcosPip`** records `enter result=…`, `leaveEnter result=…`,
`onPictureInPictureModeChanged inPip=… cb=… wmode=…`,
`onMultiWindowModeChanged mw=…`, `onConfigurationChanged wmode=…`,
`onUserLeaveHint …`, lifecycle callbacks, `actionFired action=… count=…`
(PendingIntent broadcasts), `badRatio=…`, and `plainEnter …`.

Scenarios: `scenarios/pip-lifecycle.yaml` (params, app enter, callbacks,
bounds, menu tap/actions, drag/snap, expand, close), `scenarios/pip-home-auto.yaml`
(Home auto-enter, legacy `onUserLeaveHint`, expand, `close_pip`),
`scenarios/pip-late-action.yaml` (an action with an 800 ms late reaction), and
negative twins `scenarios/negative/negative-pip-non-pip-wrong.yaml`,
`scenarios/negative/negative-pip-bad-ratio-wrong.yaml` and
`scenarios/negative/negative-pip-action-no-reaction.yaml`.

Manifest facts: package `dev.acos.fixtures.pip`, versionCode `1`,
versionName `1.0`, minSdk `26`, targetSdk `34`, launcher activity `.PipActivity`,
label `PiP Probe`.

## slow-first-frame

`dev.acos.fixtures.slowfirstframe` — a red first screen with an application
overlay on top. **`Open second`** starts a green Activity whose first draw takes
400 ms. `scenarios/slow-first-frame.yaml` asserts that the reply shows the green
pixels; `scenarios/negative/slow-first-frame-stale-pixels.yaml` claims the red
ones and must fail.

## storage-probe and storage-second

`dev.acos.fixtures.storageprobe` uses shared storage through MediaStore and by
path (`PathProbe.java`: `java.io.File`, `android.system.Os`, `mmap` and a child
process). `dev.acos.fixtures.storagesecond` owns one MediaStore image and two
files that it writes by path. `scenarios/storage-paths-own.yaml` checks what an
app without a permission does with its own files, and the errno of each refusal.
`scenarios/storage-paths-other.yaml` checks the files of the second app without a
permission, with `READ_MEDIA_IMAGES`, with all-files access and after each
revoke. `MoveProbe.java` renames and moves files through MediaStore for
`scenarios/storage-move-*.yaml` and `scenarios/storage-name-*.yaml`. The other `scenarios/storage-*.yaml` files check MediaStore, the Settings
switch and the pickers. Each one has a twin in `scenarios/negative/`.

## Device verification status

`tools/build/build-apps.sh` runs `apksigner verify` and `aapt2 dump badging`
for every APK. Installation on an actual device/emulator is attempted
**only** when a device is already attached (`adb devices` shows one); no
emulator is started automatically. When no device is present the build
prints `not device-verified`.
