# W-STORAGE report

Branch: `v0110/shared-storage`. Part A made the volume, the MediaStore provider,
the Settings switch and the agent file operations; none of it had run live. Part
B added direct file paths, ran everything live and corrected part A.

## Summary

| Area | State |
|---|---|
| Direct paths (`/storage/emulated/0`, `/sdcard`), Java and native | Works live, with the API 34 rules and errno values |
| Grant and revoke during the run | Works live; the next path operation uses the new state |
| MediaStore and paths show the same files and owners | Works live |
| Part A scenarios | 6 of 6 pass, 6 of 6 negative twins fail with the stated code, after the corrections below |
| New path scenarios | 2 of 2 pass, 2 of 2 negative twins fail as stated |
| Real apps | Material Files, AnkiDroid, Vinyl Music Player pass; Markor passes with the grant from `system.permissions`, its own permission screen flow fails (see Remains) |
| Hard limits | Proved by `crates/acos-art/tests/shared_mount.rs` and live kills |
| Cost when unused | No thread, no process, no measurable time or memory; two descriptors |

## Design

| Option | Cost | Result |
|---|---|---|
| 1. FUSE server, one mount per Guest App Process | A helper before `bwrap`, a small FUSE server | **Chosen.** The mount names the caller. Java, libc, raw syscalls, `mmap` and child processes cannot go around it |
| 2. Path rules in `artshim.c` | Most file functions of libc, plus directory and descriptor emulation | Rejected. Static code and raw syscalls go around it |
| 3. Bind mounts by permission | Smallest | Rejected. No owner per file, no live revoke, no MediaStore owner |

```text
cgroup / network wrappers -> acos-art storage-exec -> bwrap -> guest
                                   |  FUSE descriptor
                                   v
                        Session Controller peer loop --first request--> thread
```

The helper mounts FUSE, binds the package's own `Android/data/<package>` natively
over it, sends the descriptor and becomes `bwrap`. The server
(`crates/acos-services/src/shared_storage/fuse.rs`) asks the path rules with the
grants of that moment.

## Sandbox change

- One user namespace (own uid and gid only) and one mount namespace are added
  outside of `bwrap`. No privilege, no setuid program.
- `/storage/emulated` is a read-only tmpfs with the FUSE mount
  (`nosuid,nodev,noexec`) at `0`. It replaces the read-only package view.
- Landlock has one more writable root: `/storage/emulated/0`.
- seccomp has no change. The guest has no `/dev/fuse` descriptor.
- `ANDROID_STORAGE` is `/storage` (it was `/data`), `EXTERNAL_STORAGE` is
  `/sdcard`, and `/sdcard`, `/mnt/sdcard` and `/storage/self/primary` are links.
- If a step fails, `bwrap` starts with the old read-only package view.

## Hard limits

`cargo test -p acos-art --test shared_mount`, 3 passed. The guest is a shell in the
same helper and the same storage arguments as an app:

- `..`, symbolic links, hard links, a link that the test planted in the volume,
  `rename` from the package directory, `/proc/self/fd`, `/proc/1/root`,
  `/proc/self/cwd`, `mount` and `umount` do not reach a Host folder. No mount
  shows in the mount table of the Host.
- Server gone: `ENOTCONN`, and the guest continues. Server slow: the call waits,
  and a killed guest ends at once.

Live, after `destroy`, `kill -9` of the guest, of the Session Controller and of
the daemon: no process, no mount and no FUSE connection stays.

The review of the server closed two gaps: a name such as `..` in a FUSE request
is refused, and the setup socket is removed when the mount fails. The server also
takes only a `/dev/fuse` descriptor.

## Cost when unused

`counter.apk`, 10 alternating launches of each variant, two rounds, warm daemon:

| Variant | Launch median (ms) | Processes | Threads | Descriptors |
|---|---|---|---|---|
| v0.10.0 | 305 / 313 | 4 | 35 | 99 |
| This build, mount off | 312 / 310 | 4 | 35 | 99 |
| This build, mount on | 310 / 319 | 4 | 35 | 101 |

Memory (PSS of the Session): 107.8 / 107.4 MiB with the mount off and 107.7 /
107.6 MiB with it on. v0.10.0 shows 220 MiB, but the two variants of this build
share pages with each other and v0.10.0 does not, so that is not a gain.

Paid before the first access, per app process: one `exec` of `acos-art`, two
namespaces, two mounts and one socket message (287 µs in the prototype, below the
noise of a launch), and one descriptor. Per Session: one epoll descriptor. The
first version also started the server thread in every launch, because of one
`stat` of the mount root; the helper now caches that answer.

The speed of large reads and writes through FUSE is not measured.

## Corrections to part A

- MediaStore selection, sort, group and limit run in SQLite on the rows that the
  caller may see. The hand-written parser refused most columns.
- `openTypedAssetFile` was missing, so `openInputStream` always failed.
- `scan_file` never found a file and returned the URI under a wrong key.
- The first query failed until something else had opened the volume.
- Playlist, artist, album and genre queries failed. Vinyl Music Player showed its
  crash dialog for this.
- An update or a delete touches only rows that the caller may write; an item of
  another app is a `SecurityException`.
- Any app could give itself all-files access with `setMode`. Now only the system,
  the shell and the Settings app can.
- The scenarios put `text` beside `selector` in `wait_for`, where the parser
  ignores it. Those waits checked nothing.
- `/sdcard` of the adb file commands is now the shared volume.

Two faults outside of storage blocked the apps and are fixed: an app that shows a
dialog in `onCreate` had the dialog below its window, and two processes that
attach at the same time could get each other's start sequence.

## Changed contracts and assertions

- `appops_checks`: an app's own `setMode` of op 92 must now fail.
- `landlock` test: `/storage/emulated/0` is now an allowed root;
  `/storage/emulated` and `/storage/emulated/0/Download` are refused.
- `external-app-files`: the old read-only view was stricter than Android. An app
  may write in all of its own `Android/data/<package>`, and a list of
  `Android/data` is empty. The scenario now checks that the directory above the
  package is denied. This follows the AOSP source; it was not run on an emulator.

## Remains

- **Markor permission screen.** Markor opens the all-files screen and a runtime
  dialog together. When the dialog ends, ACOS resumes Markor and not the Settings
  screen above it, because a result always resumes its caller. The fix belongs in
  `AtmsState::deliver_result`. The grant from `system.permissions` works.
- Android stops an app when all-files access is revoked. ACOS keeps it alive.
- `acos_reset` scope `task` clears the grants.
- `wait_for` still ignores unknown keys. Scenarios outside of this task have the
  same mistake (`theme-*`, `emu-*`, `activity-theme-override`,
  `requested-orientation-rotate`), so some of their waits check nothing.
- Tags, thumbnails from metadata and EXIF redaction, `FileObserver` across
  processes, `MAP_SHARED` across processes, observer messages for agent files, and
  the directory tree picker are not available.
- Hosts without unprivileged FUSE, and the opt-in Host Zygote, keep the read-only
  package view.

## Sessions that did not exit (`v0110/session-exit`)

| Item | Result |
|---|---|
| Cause | the Session Controller waited for the mount that it serves itself |
| 56 stress Sessions stopped during reads and writes | 56 clean |
| 20 VLC Sessions stopped during playback | 20 clean |
| Before the fix, VLC Sessions with the video open | 7 of 7 hung |
| Time of a normal stop | 66 ms before, 66 ms after (15 stops each) |

**Cause.** An app can give the Session Controller a file of the mount in a binder call. VLC gives the open video, and a `MediaSession` can carry any descriptor. When a process ends, the kernel closes its files one after the other. The close of a FUSE file sends `FLUSH` and waits for the answer without a time limit. The kernel releases `/dev/fuse` only after all closes. The last thread thus waited for an answer that only its own process could give. `SIGKILL` cannot end this wait. The number of the descriptor does not matter. Any other request on its own mount (`fstat`, `read`, `mmap`) has the same risk, if the process is killed at that moment.

The setup had the same fault: `storage-exec` answered its own mount setup on a thread. 19 of 1000 kills at that moment left the helper.

**Fix.** There is no reaper. The wait cannot occur any more:

- The server opens each file with `FOPEN_NOFLUSH`, so a close sends no request that the caller waits for. A write through a shared map still reaches the volume at the unmap; a test proves it.
- The Session Controller makes no request on a guest descriptor before it knows that it is not a file of the mount. Shared memory is recognised with `F_GET_SEALS`, and a window buffer by its name.
- `storage-exec` starts a child that owns the FUSE descriptor and answers the setup. The kernel ends the mount if the child ends. 0 of 1000 kills left the helper. The setup takes 1.86 ms, before 1.62 ms (median, debug build).
- The Host daemon reaps a Session Controller that ended on its own within one second. Before, it stayed a zombie until the next request.

`FOPEN_NOFLUSH` needs Linux 5.16. An older kernel ignores the flag and keeps the old risk.

**Live proof.** Each stress Session had three threads that write and read files of 32 MB, one of them with a shared map. The Session Controller held four files of the mount. After each stop the check looked at every process of the Session with its start time, the FUSE connection with its inode, the systemd scope and the descriptors of the daemon.

| Stop | Stress | Median | VLC | Median |
|---|---|---|---|---|
| `acos session destroy` | 7 | 88 ms | 4 | 101 ms |
| `SIGKILL` of the Session Controller | 7 | 696 ms | 4 | 963 ms |
| `SIGTERM` of the Session Controller | 7 | 685 ms | 4 | 954 ms |
| `SIGKILL` of the app process | 7 | 21 ms | 4 | 22 ms |
| crash (`SIGSEGV`) of the app process | 7 | 219 ms | - | - |
| `SIGKILL` of the Host daemon | 7 | 21 ms | 4 | 20 ms |
| `SIGTERM` of the Host daemon | 7 | 51 ms | - | - |
| the owner process of the daemon ends | 7 | 736 ms | - | - |

The times of a killed Session Controller contain the wait for the one-second check of the daemon. For the app process, the time is that of the process; a `destroy` followed, and then nothing was left.

Six more Sessions were stopped while a process was frozen with `SIGSTOP`. A frozen app process ended in 68 ms. A frozen Session Controller ended clean after 120 s, the existing time limit of a request.

**What remains.** A Session whose Session Controller died stays in the list of the daemon until the next request, so that the agent can read the reason. It keeps two pipe descriptors of the daemon for that time. A frozen Session Controller holds `destroy` for 120 s.

**Tests.** `acos-art --test shared_mount`: 7 passed. The new tests are `a_controller_that_holds_a_file_of_its_mount_ends` (it fails without the fix), `a_helper_that_is_killed_during_the_setup_ends` and `a_write_through_a_shared_map_is_in_the_volume_after_the_unmap`.

## Bypasses

None is known for path access. A descriptor that is open keeps its access after a
revoke, as on Android.

## Tests

`acos-services` complete (1685 passed; the 19 `microg_identity` tests passed after
the local microG files were linked), `acos-art --lib` 348, `acos-art --test
shared_mount` 3, `acos-wm` and `acos-binder-peer` complete, `acos-cli --bins` 457,
`acos-protocol`, `acos-apk`, and the `acos-mcp` document tests. One
`authorized_processes` test failed once (`Connection refused` at start) and then
passed 12 of 12 times. Regression scenarios: dialogs, windows, two processes,
reset and `external-app-files` pass.
