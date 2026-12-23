# W-JDWP report

## Summary

| Item | Result |
|---|---|
| Stock `libadbconnection.so` / `libjdwp.so` path | **pass**: loads and talks JDWP in a debuggable Guest App Process |
| `adb jdwp`, `track-jdwp`, `track-app` | **pass**: Host PID matches `adb shell pidof`; `track-jdwp` uses the 4-hex prefix; `track-app` sends `AppProcesses` protobuf |
| `adb forward tcp:N jdwp:PID` + `jdb` | **pass**: breakpoint, `locals`, `print this$0.clicks = 0`, `next`, `cont`, app logs `greet` |
| `am start -D` | **pass**: `am start` waits until a debugger attaches, then `onCreate`/`onStart`/`onResume` run |
| `Debug.waitForDebugger()` | **pass**: verified in a scratch debuggable fixture: `onCreate` waits, then resumes after `jdb` attaches |
| Release / non-debuggable build | **pass (negative twin)**: `adb jdwp` empty, `jdb` handshake fails, `/proc/<pid>/maps` has 0 `libadbconnection`/`libjdwp` mappings |
| Stopped at breakpoint | **pass**: request returns `STOPPED_BY_DEBUGGER` (`blocked`, `details.stopped_by_debugger: true`), not `TIMEOUT`/ANR |
| Scripted test | **pass**: `crates/acos-cli/tests/w_jdwp.rs` (1 test, live, includes `-D` and release twin) |
| Unit / protocol / docs tests | **pass**: 22 adb tests, 18 protocol schema/invariant/roundtrip tests, 19 doc tests, 2 modules-doc tests |
| Not run | Android Studio GUI, `--suspend`, native debugging, method tracing, split APKs, `tcp:PORT` device forward to a guest server |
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
- The guest sent a 32-byte `ProcessInfo` (`pid=2 debuggable=1 profileable=0
  arch="x86_64"`), accepted an `SCM_RIGHTS` socketpair fd, answered
  `JDWP-Handshake`, and `libjdwp.so` replied to `VirtualMachine.Version` with
  `Java Debug Wire Protocol (Reference Implementation) version 1.8` and
  `JVM version 8 (Dalvik, )`.

## Implementation

- `crates/acos-cli/src/adb/jdwp.rs`: `JdwpHub` on a per-device `SOCK_SEQPACKET`
  socket, `ProcessInfo` records keyed by Host PID (`SO_PEERCRED`), socketpair
  fd passing, `jdwp` PID list, `track-app` protobuf encoding, and an attached
  bridge counter.
- `crates/acos-cli/src/adb/wire.rs`: services `jdwp`, `jdwp:<pid>`,
  `track-jdwp`, `track-app`; banner advertises `shell_v2,cmd,track_app`;
  nonblocking bidirectional `bridge_jdwp` with `A_OKAY` acknowledgements.
- `crates/acos-cli/src/adb/mod.rs`: per-device hub creation/close,
  `jdwp_control_for`, `abort_prepared`, `jdwp_attached`.
- `crates/acos-cli/src/adb/am.rs`: `am start -D` parses `-D` and launches with
  `wait_for_debugger`.
- `crates/acos-cli/src/engine/art.rs`, `serve.rs`: pass the control socket and
  wait-for-debugger flag to `acos-art`; abort the prepared device on a failed
  launch; rewrite timeout/ANR envelopes to `STOPPED_BY_DEBUGGER` while a
  debugger is attached.
- `crates/acos-art/guest/java/dev/acos/art/LaunchMain.java`: waits with
  `android.os.Debug.waitForDebugger()` when `ACOSLAUNCH_WAIT_FOR_DEBUGGER=1`.
- `crates/acos-art/src/launch.rs`: forwards `ACOSLAUNCH_WAIT_FOR_DEBUGGER` into
  the guest environment.
- `crates/acos-protocol/src/error.rs`: additive `STOPPED_BY_DEBUGGER` code,
  status `blocked`, class `harness`, retryable; schemas regenerated.
- `docs/ADB.md`, `docs/ERROR_CODES.md`: service table, JDWP section, limits, and
  error row updated.

## Live results (adb server port 5153)

- `adb jdwp` printed `1134537`; `adb shell pidof dev.acos.fixtures.helloviews`
  printed the same Host PID.
- `adb track-jdwp` sent `0008` followed by `<pid>\n`.
- `adb track-app` printed `Processes: ... pid: <pid>, debuggable: true,
  architecture: "x86_64"`.
- `adb forward tcp:8700 jdwp:<pid>` then `jdb -attach localhost:8700`:
  - `version` returned the stock JDWP/Java SE 17 banner and `JVM version 8
    (Dalvik, )`.
  - `stop in dev.acos.fixtures.helloviews.MainActivity$1.onClick` set the
    breakpoint.
  - Tapping the Greet button hit `Breakpoint hit: "thread=main",
    dev.acos.fixtures.helloviews.MainActivity$1.onClick(), line=45 bci=0`.
  - `locals` listed the `Button` argument; `print this$0.clicks` printed
    `this$0.clicks = 0`; `next` printed `Step completed ... line=46 bci=14`;
    `cont` resumed and `logcat -s AcosFixture` logged
    `greet name= clicks=1`.
- While stopped at the breakpoint, `acos session tap ... --settle-timeout-ms
  1500 --json` returned `status: blocked`, `error.code: STOPPED_BY_DEBUGGER`,
  `details.reason: stopped_by_debugger`; `acos session observe --tree` returned
  `result.stopped_by_debugger: true` and a `settle.warning` starting with
  `stopped by debugger:`.
- `adb shell am start -D -n ...` blocked; `adb jdwp` listed the waiting guest;
  after `jdb -attach` the command printed `Starting: Intent ...` and logcat
  showed `onCreate`, `onStart`, `onResume`.
- Release twin (manifest `debuggable=false`): `adb jdwp` was empty, `jdb`
  failed with `handshake failed - connection prematurally closed`, and
  `/proc/<pid>/maps` had 0 `libadbconnection`/`libjdwp` entries.
- Cost when unused: `acos launch fixtures/build/apps/hello-views.apk --keep`
  without `--adb`; the `dalvikvm64` guest had no `libadbconnection`/`libjdwp`
  mappings and no `ADB-JDWP`/`JDWP` thread.

## Tests

- `cargo test -j 4 -p acos-cli --test w_jdwp`: **1 passed**, 0 failed
  (13.8 s; covers `adb jdwp`, trackers, forward, breakpoint, variable, step,
  resume, `STOPPED_BY_DEBUGGER`, `am start -D`, release twin).
- `cargo test -j 4 -p acos-cli --bin acos -- adb::`: **22 passed**, 0 failed
  (435 filtered out).
- `cargo test -j 4 -p acos-protocol --test schemas --test invariants --test
  roundtrip`: **18 passed** (2 + 7 + 9), 0 failed.
- `cargo test -j 4 -p acos-mcp --test docs --test guide --test
  documentation_args`: **19 passed** (1 + 4 + 14), 0 failed.
- `cargo test -j 4 -p acos-services --test modules_doc`: **2 passed**, 0 failed.
- `tools/verify/check-layout.sh` and `git diff --check`: clean.
- Note: the full `acos-protocol` `scenarios` test has an unrelated pre-existing
  failure in `scenarios/wifi-first-use.yaml` (`system.permissions` and
  `net.wifi` are not attached by the scenario); the schema/invariant/roundtrip
  tests above pass.

## Not run / limits

- Android Studio GUI was not driven; proof uses the stock `adb` CLI and `jdb`.
- `am start --suspend` is not parsed; only `-D` is.
- `adb forward tcp:N jdwp:PID` is supported; `tcp:PORT` device forwards to a
  guest server, `localabstract:` targets, native debugging, method tracing and
  split APKs are not implemented.
- `am start -D` returns only after a debugger attaches because ACOS launches
  synchronously. On an already-live guest `-D` does not pause the running
  activity.
- `STOPPED_BY_DEBUGGER` is selected when a request times out while a debugger
  bridge is attached; it does not parse JDWP suspend state from the wire.
