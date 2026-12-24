# W-FLAKES: two rare start failures (v0.11.0)

Branch: `v0110/start-flakes` (base `v0110/integration` at `ed569e5b0`, fix commit `bfee8c2b0`).

## Summary

| Item | Status | Root cause | Fix | Evidence |
|---|---|---|---|---|
| 1. SIGABRT of `acos-launch-watcher` | Evidence fixed; abort path not reproduced | bionic FORTIFY aborted on destroyed mutex `0x7f808b220488`. Seccomp denied `process_vm_readv`, so libunwindstack stopped at `abort+192`. `crash_dump64` could not read the abort mapping (`Permission denied`). | The driver reads the bionic abort mapping and prints `ACOSABORT`. The driver serves self `process_vm_readv` reads. The crash record keeps `abort_message` and the full backtrace. | Live abort run records `ACOSABORT ACOS crash test abort` and 15 frames. Original evidence keeps the FORTIFY line. |
| 2. Display event receiver `status=-9` | Fixed and proven | libbinder closes `BINDER_TYPE_FD` descriptors in `Parcel::freeDataNoInit`/`closeFileDescriptors` before `BC_FREE_BUFFER`. The driver closed the same fd numbers again. An unrelated fd reused the number, so `BitTube::readFromParcel` `dup()` failed with `EBADF`. | Remove the reply fd table and the second close on `BC_FREE_BUFFER`. libbinder owns reply descriptors. | New driver test fails before the fix (`valid_after_free=0`) and passes after it (`valid_after_free=1`). 1000 interactive starts pass. |

## Item 1: SIGABRT evidence and abort path

The original evidence (`~/acos-evidence/v0110/FLAKES/webview-cache`) has:

- `logcat.txt`: `FORTIFY: pthread_mutex_lock called on a destroyed mutex (0x7f808b220488)`.
- `native-crash.txt`: `Fatal signal 6 (SIGABRT), code -1 (SI_QUEUE)`, thread 16 `acos-launch-wat`, and one frame `libc.so (abort+192)`.
- `logcat.txt`: `failed to read abort message header: Permission denied`.

bionic `__fortify_fatal` calls `async_safe_fatal_va_list`, which calls `android_set_abort_message`. The abort message is in an anonymous mapping with magic `0xb18e40886ac388f0`/`c6dfba755a1de0b5`, a size at offset 16 and text at offset 24. `libunwindstack` `MemoryLocal::Read` calls `process_vm_readv@plt` for self reads. The guest seccomp filter denies `SYS_process_vm_readv`, so ART's own dump stopped at `abort+192`.

The fix in `crates/acos-binder-peer/native/binder_driver.c`:

- Add a `process_vm_readv` interposer. It serves `pid == getpid()` and `flags == 0` reads with `memcpy` after it validates local and remote ranges against `/proc/self/maps`. It returns `EACCES` for other pids. It uses raw syscalls for `/proc/self/maps`.
- Add an abort message reader in the crash handler. It finds the `[anon:abort message]` mapping (or scans small readable anonymous mappings for the magic), sanitizes the text, and writes one `ACOSABORT <text>` line to stderr.
- The deterministic crash test mode `abort` now calls `android_set_abort_message("ACOS crash test abort")` before `raise(SIGABRT)`.

The fix in `crates/acos-art/src/crash.rs` and `launch.rs`:

- Add `NativeCrash.abort_message`, parse `ACOSABORT ` from stderr, stdout or logs, and write it in `native-crash.json`.
- Keep the `ACOSABORT` line in `native-crash.txt`.
- Add a unit test for the new field. The existing ART dump test asserts `abort_message` is `None` when the marker is absent (negative twin).

Live abort result (`~/acos-evidence/v0110/FLAKES/fix-abort/`):

- `native-crash.txt` has `ACOSABORT ACOS crash test abort` and 15 frames.
- `native-crash.json` has `"abort_message": "ACOS crash test abort"`.
- Frames include `libc.so (tgkill+7)`, `libacos_binder_driver.so (Java_dev_acos_art_Nat_crashTest+43)`, `libart.so (art_quick_generic_jni_trampoline+219)`, `classes.dex (dev.acos.art.LaunchMain.watch+2150)` and `classes.dex (dev.acos.art.LaunchMain$28.run+12)`.
- The guest still dies of SIGABRT (`guest_signal=6`, `code=GUEST_KILLED_BY_SIGNAL`).

The exact owner of the destroyed mutex at `0x7f808b220488` is still unknown. The original evidence has no process maps for that run. 1000 interactive starts (4 at a time) did not reproduce the abort. The next occurrence will record the abort message and the full Java/native stack.

## Item 2: display event receiver `status=-9`

The original evidence (`~/acos-evidence/v0110/LIVE-1/plain-old/59.json`) has `Failed to initialize display event receiver. status=-9` from `DisplayEventReceiver.nativeInit`. `-9` is `-EBADF`.

The cause is proven from the image disassembly and AOSP:

- `libbinder.so` `Parcel::freeDataNoInit` calls `close@plt` for each `BINDER_TYPE_FD` object, then calls `freeBuffer`, which sends `BC_FREE_BUFFER`. `Parcel::closeFileDescriptors` does the same close.
- The driver also stored reply fds in `g_fdsets` and closed them in `release_fds` on `BC_FREE_BUFFER`. That closed the same fd numbers a second time.
- Between the two closes, another thread can open a new fd with the same number. The second close makes that new fd invalid. Then `BitTube::readFromParcel` `dup()` returns `EBADF`, and `Status::setFromStatusT` returns `-9`.

The fix in `crates/acos-binder-peer/native/binder_driver.c` removes `g_fdsets`, `remember_fds`, `release_fds` and the `release_fds` call. The driver closes reply fds only when it fails to build the reply buffer. On success, libbinder owns the descriptors and closes them when the parcel is destroyed.

The new check in `crates/acos-binder-peer/native/driver_test.c`:

- The peer replies with a `BINDER_TYPE_FD` object over `SCM_RIGHTS`.
- The guest closes the received fd, then `dup2` reuses that fd number for a new descriptor.
- The guest sends `BC_FREE_BUFFER` for the reply buffer and checks the reused descriptor with `fcntl(F_GETFD)`.

Result: the old driver fails with `received=7 reused=7 valid_after_free=0`. The fixed driver passes with `valid_after_free=1`.

## Tests

| Command | Result |
|---|---|
| `cargo test --release -p acos-art --lib crash::tests` | 5 passed, 0 failed |
| `cargo test --release -p acos-binder-peer --test driver` | 2 passed, 0 failed (`driver_test.c`: 42 checks, `RESULT failures=0`) |
| `cargo test --release -p acos-art --test r3_crash_evidence` | 3 passed, 0 failed |
| `cargo test --release -p acos-mcp --test docs --test guide --test documentation_args` | 19 passed, 0 failed |
| `cargo test --release -p acos-services --test modules_doc` | 2 passed, 0 failed |
| `cc -O1 -g -pthread -DACOS_DRIVER_HOST_TEST` on the old driver with the new test | check 7 fails (`valid_after_free=0`) |
| `tools/verify/check-layout.sh` | pass |
| `git diff --check` | pass |

## Live runs

| Run | Result |
|---|---|
| `ACOSLAUNCH_CRASH_TEST=abort` on `hello-views.apk` | crash with `ACOSABORT`, 15 frames, `abort_message` in `native-crash.json` |
| `r3_crash_evidence` (SIGSEGV, SIGABRT, host SIGKILL) | pass |
| 1000 interactive `hello-views.apk` starts, 4 parallel, stdin EOF | 0 failures, 0 aborts, 0 crashes |

## What was not run

- No live reproduction of the destroyed-mutex SIGABRT in the watcher thread.
- No stress run with the original Plain app (private compat APK).
- No full scenario matrix or workability run.
- No scenario YAML changes; the negative twin is the host driver test and the crash unit test.

## Remaining and risks

- The destroyed-mutex owner in item 1 remains open. The next occurrence must be read from `native-crash.json` (`abort_message`) and `native-crash.txt` (full backtrace).
- `crash_dump64` still cannot read the abort message across processes because seccomp denies `process_vm_readv`. The ACOS crash handler records the message and stack in the guest process.
- The `process_vm_readv` interposer serves self reads only. Other pids get `EACCES`. It reads `/proc/self/maps` for each validated range, so its cost occurs only during crash unwinding.
- A successful reply with more received fds than `BINDER_TYPE_FD` objects can still leak the extra descriptors. That path is not changed.

## Cost when unused

- No new thread, process, class load or startup allocation.
- Normal binder reply handling is smaller: the reply fd table and its lock use are removed.
- `process_vm_readv` and the abort message reader run only on a crash. The new `abort_message` field is one optional JSON field.

## Docs and evidence

- `docs/ERROR_CODES.md` names `abort_message` in the `APP_CRASHED` native crash record.
- No generated docs changed.
- Raw evidence stays local outside git under `~/acos-evidence/v0110/FLAKES/fix-abort/` and `~/acos-evidence/v0110/FLAKES/stress/`.
