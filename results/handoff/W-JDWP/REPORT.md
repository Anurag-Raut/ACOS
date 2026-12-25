# W-JDWP report

## Summary

| Item | Result |
|---|---|
| Stock `libadbconnection.so` / `libjdwp.so` path | **pass**: loads and talks JDWP in a debuggable Guest App Process |
| `adb jdwp`, `track-jdwp`, `track-app` | **pass**: Host PID matches `adb shell pidof`; `track-jdwp` uses the 4-hex prefix; `track-app` sends `AppProcesses` protobuf |
| `adb forward tcp:N jdwp:PID` + `jdb` | **pass**: breakpoint, `locals`, `print this$0.clicks = 0`, `next`, `cont`, app logs `greet` |
| `adb forward tcp:N tcp:M` | **pass**: Host port reaches a guest `ServerSocket` on `127.0.0.1:19090`; `--list`, `--remove`, `--remove-all` work; a closed guest port closes without reaching a Host service |
| `am start -D` | **pass**: without `-W` it returns immediately, force-stops the old guest, exposes the waiting guest to `adb jdwp`, and runs `onCreate` after `jdb` attaches; `-W` waits and prints stock lines |
| `am start` without `-W` | **pass**: returns immediately; a later launch failure stays visible in `logcat` and the next guest command returns `Error: Activity not started: ...` |
| `Debug.waitForDebugger()` | **pass**: `onCreate` waits, then resumes after `jdb` attaches |
| Stopped at breakpoint | **pass**: exact message `a debugger is attached; the app did not answer; it may be stopped at a breakpoint`; code `STOPPED_BY_DEBUGGER`, status `blocked`; not `TIMEOUT`/ANR |
| Responsive debugger negative test | **pass**: attached debugger with a running app gives `status: pass`, not `STOPPED_BY_DEBUGGER` |
| Release / non-debuggable build | **pass (negative twin)**: `adb jdwp` empty, `jdb` handshake fails, `/proc/<pid>/maps` has 0 `libadbconnection`/`libjdwp` mappings |
| Scripted test | **pass**: `crates/acos-cli/tests/w_jdwp.rs` (1 test, 17.20 s after the integration merge) |
| Unit / protocol / doc checks | **pass**: 22 adb tests, 18 protocol schema/invariant/roundtrip tests, layout and diff checks clean |
| `v0110/integration` merge | **merged** (`0d2d0c336`), no conflicts |
| `cargo test -p acos-protocol --test scenarios` | **still fails** on `scenarios/wifi-first-use.yaml`: steps 20 and 27 drive `system.permissions` and `net.wifi` without a `services:` entry or earlier attach (9 passed, 1 failed) |
| Not run | Android Studio GUI, `--suspend`, native debugging, method tracing, split APKs |
| Cost when unused | **pass**: a launch without `--adb` loads no `libadbconnection`/`libjdwp` and creates no JDWP/ADB-JDWP thread |

## Proof: stock JDWP libraries load and connect

Status: **pass**. Stock ART `libadbconnection.so` and `libjdwp.so` load in a
debuggable Guest App Process and talk to a host control socket.

- APK: `fixtures/build/apps/hello-views.apk` (manifest `debuggable=true`).
- `artshim.c` redirects the abstract `@jdwp-control` `connect()` to the device
  filesystem socket bound at `/data/jdwp-control.sock`, reports `uid=0` in
  `SO_PEERCRED` for that one fd, and the per-run props set
  `init.svc.adbd=running`.
- `acos-art` adds `-XjdwpProvider:adbconnection` and
  `-Xcompiler-option --debuggable` only when `ACOS_JDWP_CONTROL` is set and the
  installed package has `FLAG_DEBUGGABLE`.
- The guest sends a 32-byte `ProcessInfo` (`pid=2 debuggable=1 profileable=0
  arch="x86_64"`), accepts an `SCM_RIGHTS` socketpair fd, answers
  `JDWP-Handshake`, and `libjdwp.so` replies to `VirtualMachine.Version` with
  `Java Debug Wire Protocol (Reference Implementation) version 1.8` and
  `JVM version 8 (Dalvik, )`.

## Implementation

- `crates/acos-cli/src/adb/jdwp.rs`: `JdwpHub` on a per-device `SOCK_SEQPACKET`
  socket, `ProcessInfo` records keyed by Host PID (`SO_PEERCRED`), socketpair
  fd passing, `jdwp` PID list, `track-app` protobuf encoding, and an attached
  bridge counter.
- `crates/acos-cli/src/adb/wire.rs`: services `jdwp`, `jdwp:<pid>`,
  `tcp:<port>`, `track-jdwp`, `track-app`; banner advertises
  `shell_v2,cmd,track_app`; nonblocking bidirectional `bridge_fd` with `A_OKAY`
  acknowledgements.
- `crates/acos-cli/src/adb/mod.rs`: per-device hub creation/close,
  `jdwp_control_for`, `abort_prepared`, `jdwp_attached`; pending launch
  generation and stored launch error.
- `crates/acos-cli/src/adb/am.rs`: `am start -D` parses `-D`, force-stops a
  running app for the debug start, and launches with `wait_for_debugger`.
  Without `-W`, cold starts run in a background thread and return after the
  start request; a failure is archived into the log and stored as the next
  command's honest error. `launch_options` resolves `pasta` through
  `acos_netd::pasta::resolved_path()`.
- `crates/acos-cli/src/adb/shell.rs`: guest commands return the stored launch
  error, except `am`, `pm`, `cmd`, `logcat`, info and file commands.
- `crates/acos-cli/src/adb/forward.rs`: `tcp:<port>` device service asks the
  network relay supervisor for a guest-port forwarder and bridges the adb stream
  to its private Unix socket.
- `crates/acos-cli/src/adb/reverse.rs`: unchanged `reverse` behavior; comment
  points to `forward.rs`.
- `crates/acos-cli/src/engine/art.rs`, `serve.rs`,
  `serve/adb_ops.rs`: pass the control socket and wait-for-debugger flag to
  `acos-art`; keep failure evidence from `logd-final.jsonl`; rewrite
  timeout/ANR envelopes to `STOPPED_BY_DEBUGGER` while a debugger is attached;
  resolve the real `dalvikvm64` PID instead of matching any command line that
  mentions it.
- `crates/acos-art/guest/java/dev/acos/art/LaunchMain.java`: waits with
  `android.os.Debug.waitForDebugger()` when `ACOSLAUNCH_WAIT_FOR_DEBUGGER=1`.
- `crates/acos-art/src/launch.rs`: forwards `ACOSLAUNCH_WAIT_FOR_DEBUGGER`;
  reports the relay session's real guest PID (from `net-guest.pid`) in
  `guest_process_group`, so `adb shell pidof`, JDWP, the memory watchdog and
  teardown all see the guest.
- `crates/acos-netd-ctl/src/{proto,client}.rs`, `crates/acos-netd/src/*`:
  `GuestPort` request, supervisor `guest_port`, `guest-forward` subcommand,
  `serve_unix_ready`/`proxy_unix`; the forwarder joins the session netns, dies
  with the session, and is removed on detach.
- `crates/acos-protocol/src/error.rs`: additive `STOPPED_BY_DEBUGGER` code,
  status `blocked`, class `harness`, retryable; schemas regenerated.
- `fixtures/apps/net-echo-server`: loopback echo fixture on `127.0.0.1:19090`;
  `tools/build/build-apps.sh` builds it.
- `docs/ADB.md`, `docs/ERROR_CODES.md`: service table, forward contract, async
  `am start`, JDWP section, limits, and error row updated.

## Live results (adb server port 5153)

- `adb jdwp` lists the debuggable guest Host PID; `adb shell pidof
  dev.acos.fixtures.helloviews` prints the same Host PID on the relay network
  arm. `adb track-jdwp` sends `0008` followed by `<pid>\n`. `adb track-app`
  prints `Processes: ... pid: <pid>, debuggable: true, architecture: "x86_64"`.
- `adb forward tcp:8700 jdwp:<pid>` then `jdb -attach localhost:8700`:
  - `version` returns the stock JDWP/Java SE 17 banner and `JVM version 8
    (Dalvik, )`.
  - `stop in dev.acos.fixtures.helloviews.MainActivity$1.onClick` sets the
    breakpoint.
  - Tapping the Greet button hits `Breakpoint hit: "thread=main",
    dev.acos.fixtures.helloviews.MainActivity$1.onClick(), line=45 bci=0`.
  - `locals` lists the `Button` argument; `print this$0.clicks` prints
    `this$0.clicks = 0`; `next` prints `Step completed ... line=46 bci=14`;
    `cont` resumes and `logcat -s AcosFixture` logs `greet name= clicks=1`.
- While stopped at the breakpoint, `acos session tap ... --settle-timeout-ms
  1500 --json` returns `status: blocked`, `error.code: STOPPED_BY_DEBUGGER`,
  `error.message: "a debugger is attached; the app did not answer; it may be
  stopped at a breakpoint"`, `details.stopped_by_debugger: true`. A settled
  observation carries `result.stopped_by_debugger: true` and a settle warning.
- After `cont`, with the debugger still attached and the app running, `acos
  session observe --tree --json` returns `status: pass` (responsive-debugger
  negative test).
- `adb shell am start -D -n ...` without `-W` returns at once with `Starting:
  Intent ...`; the old guest is gone, `adb jdwp` lists the new waiting guest,
  and `jdb -attach` lets it run `onCreate`.
- `adb shell am start -n ...` without `-W` against a crashing app returns
  immediately; `logcat` shows the crash, and `adb shell pidof` returns exit 1
  with `Error: Activity not started: APP_CRASHED: ...`. `logcat` stays
  readable after the failure.
- `adb forward tcp:N tcp:19090` with `net-echo-server`: a Host TCP client sends
  `ping` and receives `echo:ping`; `--list` shows the mapping; `--remove` stops
  the Host listener; re-add then `--remove-all` clears it. A forward to a closed
  guest port closes without reaching any Host service.
- Release twin (manifest `debuggable=false`): `adb jdwp` is empty, `jdb` fails
  with `handshake failed - connection prematurally closed`, and
  `/proc/<pid>/maps` has 0 `libadbconnection`/`libjdwp` entries.
- Cost when unused: `acos launch fixtures/build/apps/hello-views.apk --keep`
  without `--adb`; the `dalvikvm64` guest has no `libadbconnection`/`libjdwp`
  mappings and no `ADB-JDWP`/`JDWP` thread.

## Tests

- `cargo test -j 4 -p acos-cli --test w_jdwp`: **1 passed**, 0 failed
  (17.20 s after merging `v0110/integration`; covers `adb jdwp`, trackers,
  JDWP forward, breakpoint, variable, step, resume, `STOPPED_BY_DEBUGGER`
  wording, responsive-debugger negative test, `am start -D` without `-W`,
  release twin, async `am start` failure logcat/error, and `tcp:PORT` forward
  with `--list`/`--remove`/`--remove-all`).
- `cargo test -j 4 -p acos-cli --bin acos -- adb::`: **22 passed**, 0 failed.
- `cargo test -j 4 -p acos-protocol --test schemas --test invariants --test
  roundtrip`: **18 passed** (2 + 7 + 9), 0 failed.
- `cargo test -j 4 -p acos-protocol --test scenarios`: **9 passed, 1 failed**
  (`every_checked_in_scenario_parses_and_validates` fails on
  `scenarios/wifi-first-use.yaml`: `steps[20].service_ctl` uses
  `system.permissions` and `steps[27].service_ctl` uses `net.wifi` without a
  `services:` entry or earlier `service_ctl: {op: attach}`).
- `tools/verify/check-layout.sh` and `git diff --check`: clean.

## Not run / limits

- Android Studio GUI was not driven; proof uses the stock `adb` CLI and `jdb`.
- `am start --suspend` is not parsed; only `-D` is.
- `adb forward` supports `jdwp:<pid>` and `tcp:<port>`; `tcp:<port>` requires a
  running guest with the network module. `localabstract:`, `localreserved:`,
  `dev:` targets, native debugging, method tracing and split APKs are not
  implemented.
- `STOPPED_BY_DEBUGGER` is selected when a request times out while a debugger
  bridge is attached; it does not parse JDWP suspend state from the wire.
