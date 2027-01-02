# adb endpoint

Status: **implemented** (`crates/raydo-cli/src/adb/`). It is opt-in: without
`--adb`, `raydo serve` starts no listener and no adb thread.

`raydo serve --adb` exposes each Raydo session as a local adb emulator device, so
the stock `adb` client can install apps, read logs, send input, take
screenshots, push and pull files, and run `am`, `pm`, `input`, `wm`, `settings`
and `dumpsys` commands. The Session Controller translates every adb service to
the same engine calls the agent verbs use. A Session has no `adbd`, no guest
shell process, and no root; unsupported commands fail with clear text.

## Start and connect

Start the daemon with `--adb`:

```bash
raydo serve --adb --json
```

The JSON banner carries the permanent device:

```json
{
  "adb": true,
  "adb_device": {
    "exposed": true,
    "serial": "emulator-5554",
    "adb_port": 5555,
    "session_id": "adb-5554"
  }
}
```

Use a private adb server port, so the Raydo device stays apart from physical
phones and any existing adb server on port 5037:

```bash
export ANDROID_ADB_SERVER_PORT=5151
adb start-server
adb devices
```

The daemon never starts an adb server. If one is already listening on
`ANDROID_ADB_SERVER_PORT` (or on 5037 when the variable is unset), the daemon
sends it `host:emulator:<adb_port>` when a device opens. A device uses the
first free port pair in `5554..5585` and serial `emulator-<console_port>`.
Console connections receive `KO: an Raydo session has no emulator console`.

Loopback connections are accepted only from the same uid. The daemon keeps
one permanent device from startup to shutdown. A launched session takes over
the permanent device when it has no packages, no app data, and no adopted
session; otherwise it gets a device of its own. When a session is destroyed,
its device is removed and its ports are freed.

## Get the serial

There are two machine-readable sources:

- **Permanent device before any session**: the `raydo serve --adb --json`
  banner field `adb_device` (shown above).
- **One session**: the `raydo launch` reply and each row of
  `raydo session list --json` carries an `adb` field:

```json
{"exposed": true, "serial": "emulator-5556", "adb_port": 5557, "session_id": "..."}
```

When no port pair is free, the field is `{"exposed": false, "reason": "..."}`.
In a shell, the serial is the `adb.serial` value in the session list JSON:

```bash
raydo session list --json | jq -r '.result.sessions[0].adb.serial'
```

A launch response returns the same object under `result.adb`.

## Install before a launch

The permanent device exists before any app runs, so this works:

```bash
adb install app.apk
adb install-multiple base.apk split_config.x86_64.apk split_feature.apk
adb shell am start -n com.example.app/.MainActivity
```

`adb install` sends `pm install -S <size>` and streams the APK to a temporary
file. `adb install-multiple` (and raw `pm install-create`, `pm install-write`,
`pm install-commit`, `pm install-abandon`) stages the base and split APKs in a
device-private session directory, then commits them as one package set. The
daemon validates package name, version code, signing certificates, SDK level,
target SDK, native ABIs, duplicate split names, required splits
(`isSplitRequired` / `requiredSplitTypes`), and `testOnly` flag, then stores
the base and splits in its private device directory (`pm path <pkg>` prints one
`package:/data/app/...` line per APK). Supported flags are `-r`, `-t`, `-g`,
`-d`, `-R` and `--bypass-low-target-sdk-block`. Missing required splits fail
with `INSTALL_FAILED_MISSING_SPLIT`; mismatched package, version, or signer
fail with `INSTALL_FAILED_INVALID_APK` / `INSTALL_FAILED_UPDATE_INCOMPATIBLE`;
ARM-only native splits fail with `INSTALL_FAILED_NO_MATCHING_ABIS`.
The first `am start` launches a guest with the selected package (base + splits)
and every other installed package attached. Later starts reuse a live guest
that already has the package; changing packages stops the old guest and keeps
app data and saved launch options.

## Services

`crates/raydo-cli/src/adb/wire.rs` knows these adb services:

| Service | Behavior |
|---|---|
| `shell:` | `adb shell` with raw output |
| `shell,v2,raw:` | `adb shell` with `shell_v2` stdout/stderr/exit-code packets |
| `exec:` | raw output for `adb exec-out` |
| `sync:` | file sync v1: `STAT`, `LIST`, `SEND`, `RECV`, `QUIT` |
| `reverse:` | `reverse:forward:<remote>;<local>`, `list-forward`, `killforward:<spec>`, `killforward-all` |
| `root:` | text refusal: `adbd cannot run as root in an Raydo session` |
| `remount:` | text refusal: Raydo system files are read-only |
| `jdwp` | newline-separated Host PIDs of debuggable guest processes |
| `jdwp:<pid>` | bidirectional JDWP stream to the debuggable guest with Host PID `<pid>` |
| `tcp:<port>` | connection to `127.0.0.1:<port>` inside the guest's Session network |
| `track-jdwp` | 4-hex length-prefixed PID list stream |
| `track-app` | 4-hex length-prefixed `adb.proto.AppProcesses` protobuf stream |

`adb forward tcp:N jdwp:<pid>` works: the adb server accepts the forward and
opens the device service `jdwp:<pid>` when a debugger connects.
`adb forward tcp:N tcp:M` reaches a `ServerSocket` listening on `127.0.0.1:M`
in the running guest when the guest has the network module. The network relay
supervisor runs a forwarder inside the Session network namespace; the device
service bridges to it over a private Unix socket, so the guest port stays
inside the Session and nothing else on the Host is reachable. The forwarder
dies with the Session. `adb forward --list`, `--remove` and `--remove-all`
manage the Host listener. Other forward targets are not supported: the device
closes unknown services. `adb reverse tcp:P tcp:P` works for a live
guest when both ports are equal; it opens a Host loopback port through the
network module and reopens it on the next launch.
`reverse:forward:tcp:A;tcp:B` with `A != B` fails with a clear `FAIL`
message. Unknown service names close the stream.

## JDWP debugging

JDWP is opt-in with `--adb`. `raydo-art` adds `-XjdwpProvider:adbconnection`
and `-Xcompiler-option --debuggable` only when the installed package has
`FLAG_DEBUGGABLE`. Without `--adb`, no control socket, no JDWP flag, and no
`ADB-JDWP Connection Control Thread` exists. A non-debuggable package starts
normally, but `adb jdwp` omits it, `libadbconnection.so` and `libjdwp.so` are
not loaded, and `jdb` attach fails.

`raydo serve --adb` plays adbd: the guest's stock `libadbconnection.so`
connects to the abstract `@jdwp-control` socket, redirected by `artshim.so` to
the device control socket, sends `ProcessInfo`, and accepts a socketpair fd
over `SCM_RIGHTS`. The Session Controller reports the Host PID everywhere
(`jdwp`, `track-jdwp`, `track-app`, `jdwp:<pid>`), matching
`adb shell pidof`.

```bash
export ANDROID_ADB_SERVER_PORT=5153
raydo serve --adb --json &
adb install -r fixtures/build/apps/hello-views.apk
adb shell am start -n dev.acos.fixtures.helloviews/.MainActivity
adb jdwp
adb track-jdwp
adb track-app
PID=$(adb jdwp | head -1)
adb forward tcp:8700 jdwp:$PID
jdb -attach localhost:8700
```

`am start -D` force-stops an already-running app and starts a fresh guest that
waits for a debugger before the activity's `onCreate` (as ActivityManager does
through `setDebugApp`). Without `-W` the command returns after the start
request like stock `am start`; `-W` waits and prints the stock launch lines.
`Debug.waitForDebugger()` in app code also waits until a debugger attaches.
While a debugger is attached and a request times out, `raydo serve` reports
`STOPPED_BY_DEBUGGER` (status `blocked`, class `harness`,
`details.stopped_by_debugger: true`) with the message `a debugger is attached;
the app did not answer; it may be stopped at a breakpoint`, instead of
`TIMEOUT` or `APP_NOT_RESPONDING`; a settled observation that timed out carries
`result.stopped_by_debugger: true`. Resume or detach the debugger and retry. An
attached debugger with a responsive app gives the normal result.

Limits: only the stock JDWP provider is supported. `--suspend` is not parsed.
`track-app` carries `pid`, `debuggable`, `profileable`, and `architecture`.
Native debugging and method tracing are not implemented.

The sync service advertises no feature flags, so the client uses v1 `STAT`.
`STAT` returns the v1 16-byte record; `LSTAT_V2` and `STAT_V2` fail with
`stat_v2 is not supported by Raydo sessions`. `SEND` writes to a temporary file
and renames it into place after `DONE`; `RECV` streams `DATA` chunks of at
most 64 KiB.

## Shell commands

The command table is `COMMANDS` in `crates/raydo-cli/src/adb/shell.rs`. The
line parser supports quotes, `;`, `&&`, `||`, pipelines, `grep [-iFEvcq]`,
`2>&1`, and redirects to `/dev/null`. Expansions (`$`, backticks, `&`, `<`,
other redirects) are refused with exit 127 rather than treated as literals.

Commands:

- `am start` / `am start-activity` (`-n`, `-a`, `-d`, `-t`, `-c`, `-p`, `-W`,
  `-S`, `-D`, `-f`, extras `-e`, `--es`, `--ei`, `--el`, `--ef`, `--ed`,
  `--ez`, `--esa`), `am instrument` (`-w`, `-r`, `-e key value`,
  `--no-window-animation` / `--no_window_animation`, `--user`, `--abi`), `am
  force-stop`, `am broadcast`, `am monitor` refusal, and `monkey`. `am start`
  prints the same `Starting: Intent { ... }` text as Android and reports
  `Status: ok`, `LaunchState`, `Activity`, `TotalTime` and `Complete` with
  `-W`. Without `-W` it returns after the start request like stock Android and
  the launch continues in the background. If that background launch fails, the
  failed guest's log stays readable in `logcat` and the next guest command
  returns `Error: Activity not started: ...`. `am instrument` resolves the test package from the device package store
  and routes to the one `raydo test` seam (`crates/raydo-cli/src/instrument.rs`);
  it prints the `am instrument -w -r` text with `-r`, the pretty stream without
  it, and exits 1 for a refused start. `-w` is required: an Raydo session cannot
  run a detached instrumentation. `am force-stop` of the main app ends its
  guest. For another package in the Session it removes the tasks, services,
  receivers, jobs, alarms and notifications, ends the process and marks the
  package as stopped.
- `pm install`, `pm uninstall`, `pm list packages` (`-f`,
  `--show-versioncode`, name filter), `pm path`, `pm clear`, `pm grant`,
  `pm revoke`, `pm resolve-activity`, `pm dump`.
- `cmd appops set|get|query-op|reset` (`--uid`, `--user`), with the operation
  names, modes and texts of Android 14. The modes are the ones that
  `AppOpsManager` in the app reads.
- `logcat` with `-d`, `-c`, `-t`, `-T`, `-m`, `-v` (`brief`, `tag`,
  `process`, `time`, `threadtime`, `long`, `raw`), `-s`, `--pid`, `-b` and
  tag filters. Without `-d`, logcat follows until the stream closes or the
  client disconnects.
- `input tap`, `input swipe`, `input text`, `input keyevent` and touch source
  prefixes.
- `getprop`, `pidof`, `date +%s`, `echo`, `export ANDROID_LOG_TAGS=...`,
  `id`, `whoami`, `true`, `false`.
- `wm size`, `wm density`, `settings get`, `settings put`, `screencap -p`
  (or `-p <path>`), `uiautomator dump`, and `dumpsys` for `activity`, `window`
  and `package` with the fields common tools read.
- `cmd package`, `cmd activity`, `cmd window`, `cmd settings`, `cmd input`,
  `cmd uimode night`.
- File commands: `cat`, `ls`, `cp`, `mkdir`, `rm`, and `run-as`.

A command the transport does not know exits 127 with
`raydo: \`<line>\` is not supported by an Raydo session` on stderr. A known
command with unsupported arguments exits non-zero with its own error line.
A command that needs a live guest when none runs fails with
`no app is running in this Raydo session; start one with \`am start -n ...\``.
Nothing unsupported returns an empty success.

## File paths

`adb push`, `adb pull`, `adb shell cat/ls/cp/mkdir/rm` and `run-as` share one
resolver in `crates/raydo-cli/src/adb/files.rs`. Paths are validated; `..`,
NUL, `/`, and storage roots other than `/storage/emulated/0` are refused.
Symlinks are opened with `O_NOFOLLOW` and never followed. Writes use a
temporary file in the target directory and rename it into place.

| Path | Host location | Access |
|---|---|---|
| `/data/local/tmp/...` | daemon-private `tmp` directory for the device | read/write; **not** visible inside the guest |
| `/sdcard/...`, `/storage/emulated/0/...` | `<app-data>.storage/@shared/volume/`, the shared storage volume of the Session | read/write with shell rights, except `Android/data/...`; MediaStore lists a pushed file |
| `/sdcard/Android/data/<live package>/...` | `<app-data>.storage/<live package>/` view | read-only, except writable `.../files/...` and `.../cache/...` |
| `/data/app-data/<pkg>/...`, `/data/data/<pkg>/...`, `/data/user/0/<pkg>/...` | `<app-data>/<pkg>/` | only through `run-as <pkg>` for an installed debuggable package |

`/sdcard` requires a live guest. Relative paths under `run-as <pkg>` resolve
to that package's private directory. `run-as` also accepts `--user 0` and
supports `cat`, `ls`, `cp`, `mkdir`, `rm` and `pwd`; other commands fail with
a clear refusal. `cat` refuses files larger than 64 MiB.

## Instrumented tests (connectedAndroidTest)

`adb shell am instrument -w -r ...` runs an installed androidTest APK through
the same seam as `raydo test`. The fixture APKs come from
`tools/build/build-instrumented-tests.sh`:

```bash
export ANDROID_ADB_SERVER_PORT=5152
raydo serve --adb --json &
adb install -r -t fixtures/build/apps/testlab.apk
adb install -r -t fixtures/build/apps/testlab-android-test.apk
adb shell am instrument -w -r \
  -e class dev.acos.fixtures.testlab.GreeterTest \
  dev.acos.fixtures.testlab.test/androidx.test.runner.AndroidJUnitRunner
```

Gradle and Android Studio use this command shape (`-w -r`, `-e` per runner
argument, optional `--no-window-animation`). The stdout is the stock
`IInstrumentationWatcher` text: `INSTRUMENTATION_STATUS: key=value` with
`INSTRUMENTATION_STATUS_CODE`, then `INSTRUMENTATION_RESULT:` with
`INSTRUMENTATION_CODE`. Without `-r`, a result `stream` replaces the key lines
as `am instrument -w` does. A failed test keeps exit code 0, as on a device;
Gradle reads the code and stream. A refused start prints the platform error and
exits 1.

Negative twins are separate runs so one crash cannot hide a failure:

```bash
adb shell am instrument -w -r \
  -e class dev.acos.fixtures.testlab.NegativeTest#wrongLogicFails \
  dev.acos.fixtures.testlab.test/androidx.test.runner.AndroidJUnitRunner
adb shell am instrument -w -r \
  -e class dev.acos.fixtures.testlab.NegativeTest#crashOnTheMainThread \
  dev.acos.fixtures.testlab.test/androidx.test.runner.AndroidJUnitRunner
```

`am instrument` needs `-w`, does not implement protobuf output (`-m`, `-f`) or
runtime profiling (`-p`), and refuses those options by name.

UiAutomation is served by the Session Controller for the test process: the
`IUiAutomationConnection` lifecycle (`connect`, `disconnect`, `shutdown`),
accessibility tree/windows/events, input injection, screenshots, shell
commands (`executeShellCommand`, `executeShellCommandRw`, `executeShellCommandRwe`),
rotation, animation scales, runtime permission grant/revoke for installed
packages, and `adoptShellPermissionIdentity`. The test process gets no
permissions beyond the shell emulator identity; non-instrumented apps cannot
connect. `getWindowContentFrameStats` and `clearWindowContentFrameStats` answer
`UNSUPPORTED_ANDROID_API`; the animation frame stats methods return an empty
stats object.

`UiAutomator`, `GrantPermissionRule`, ActivityScenario, Espresso and Compose
`ui-test` work on this seam. The Compose fixture comes from
`tools/build/build-compose-instrumented.sh`:

```bash
tools/build/build-compose-instrumented.sh
raydo test --json --app fixtures/build/apps/compose-instrumented.apk \
  --test fixtures/build/apps/compose-instrumented-android-test.apk \
  --artifacts out/compose --timeout 240 \
  -e class dev.acos.fixtures.composeinstrumented.ComposeUiTest
```

## Extension points

There is one place to add an adb service and one place to add a shell
command:

- **New adb service**: add the name to `parse_service` in
  `crates/raydo-cli/src/adb/wire.rs`, add a `Service` variant, and handle it in
  `run_service`. JDWP services (`jdwp`, `jdwp:<pid>`, `track-jdwp`,
  `track-app`) live in `crates/raydo-cli/src/adb/jdwp.rs` and `wire.rs`. A
  service that `parse_service` does not return currently ends with `A_CLSE`;
  the transport has no other service table.
- **New shell command** (for example `am instrument` in `am`): add the
  top-level name and handler to `COMMANDS` in `crates/raydo-cli/src/adb/shell.rs`.
  Add subcommands in the matching `match` of the existing handler (for
  `am instrument`, in `crates/raydo-cli/src/adb/am.rs`).

No agent tool or protocol field changes are needed for either extension.

## Scope and limits

- A Session without an app has no guest shell, no Android runtime process,
  and no `/sdcard` view. The permanent device still accepts package operations
  and `getprop`.
- `adb install` installs one APK synchronously; `adb install-multiple` and
  staged `pm install-create`/`install-write`/`install-commit`/`install-abandon`
  install multi-APK split sets (base + config/feature splits). Missing required
  splits or incompatible split sets fail with standard `INSTALL_FAILED_*`
  errors rather than pretending to install.
- `adb shell` is not a full shell: pipes, `grep`, quoting, and
  `/dev/null` redirects are supported by the line parser, while expansions,
  globbing, background jobs, and arbitrary redirects are refused.
- `adb logcat` reads the Session log only; buffers other than `main`,
  `system`, `crash`, `default` and `all` are refused.
- `adb root` and `adb remount` always refuse. `adb forward` supports
  `jdwp:<pid>` and `tcp:<port>` targets; `tcp:<port>` needs a running guest
  with the network module. Other forward targets are not supported.
- adb streams count as daemon activity; the idle timeout does not exit
  `raydo serve --adb` while an adb stream is open.
