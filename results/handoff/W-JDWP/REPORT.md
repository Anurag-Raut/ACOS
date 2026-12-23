# W-JDWP report

## Proof: stock JDWP libraries load and connect

Status: **pass**. Stock ART `libadbconnection.so` and `libjdwp.so` load in a
debuggable Guest App Process and talk to a host control socket.

### What ran

- APK: `fixtures/build/apps/hello-views.apk` (manifest `debuggable=true`).
- Host control socket: `SOCK_SEQPACKET` AF_UNIX listener outside the guest.
- Guest setup:
  - `artshim.c` redirects `connect()` for the abstract address
    `\0jdwp-control` to the filesystem socket bound at
    `/data/jdwp-control.sock`.
  - `artshim.c` reports `uid=0` in `SO_PEERCRED` for that one control fd.
  - Per-run `/data/acos.properties` sets `init.svc.adbd=running`.
  - `acos-art` adds `-XjdwpProvider:adbconnection` and
    `-Xcompiler-option --debuggable` only when `ACOS_JDWP_CONTROL` is set and
    the package has `FLAG_DEBUGGABLE`.

### Observed result

1. The guest connected to the control socket and sent a 32-byte
   `ProcessInfo`:
   `pid=2 debuggable=1 profileable=0 arch="x86_64"`.
2. The host sent one byte plus a `SOCK_STREAM` socketpair fd through
   `SCM_RIGHTS`.
3. The guest answered `JDWP-Handshake` with `JDWP-Handshake`.
4. The host sent a `VirtualMachine.Version` command (cmd set 1, cmd 1, id 1).
   The guest loaded `libjdwp.so` and replied with length 158, id 1, error 0.
   The reply body contained:
   `Java Debug Wire Protocol (Reference Implementation) version 1.8` and
   `JVM version 8 (Dalvik, )`.

### Conclusion

The stock JDWP path works. `acos serve --adb` can play the adbd role: accept
the control connection, keep the per-process PID record, pass a debugger
socketpair fd on `jdwp:<pid>`, and expose `track-jdwp` / `track-app` from the
same list.

## Next steps

- Add the per-session control socket and `jdwp:<pid>`, `track-jdwp`, and
  `track-app` adb services in `acos serve --adb`.
- Add `adb forward tcp:<port> jdwp:<pid>` host-side forwarding.
- Refuse non-debuggable packages.
- Report a process stopped at a breakpoint as "stopped by debugger", not ANR or
  timeout.
- Add a scripted `jdb` test: breakpoint, variable print, step, resume.
