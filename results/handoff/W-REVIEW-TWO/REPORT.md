# W-REVIEW-TWO: five release review findings

Branch `v0110/review-two`, base `b009c4412`. One commit per item.

| Item | Before (base binary, live) | Now |
|---|---|---|
| 1a name + directory in one update | the row names a missing file (`FileNotFoundException`) | one move, file and row agree |
| 1b used name | the file is replaced, then `cannot move row` | the new name gets a number, the other file stays |
| 1c refused move | `updated=1`, `row=none`, file lost | error, file and row stay |
| 2 change notice | no `ContentObserver` got a media change | insert, update, rename and delete arrive |
| 3 unordered + ordered broadcast | the finish of the first ended the ordered one | each finish matches its receiver |
| 4 `-e log true` | `passed: true` | status `listed`, not a pass |
| 5 failure without a test name | skipped, the run can pass | counted as an error |

## 1. Storage

- One update computes one final path, does the checks, moves once and returns every error. The row changes in the same SQLite transaction. If one side fails, the other goes back.
- Rules from the MediaProvider source at `android-14.0.0_r75`: ` (1)` names, DCF names, `.pending-` and `.trashed-` names, allowed directories per collection. For a name that only a row holds, target SDK 30 and later gets `SQLiteConstraintException`; older apps replace their own row.
- The move uses `RENAME_NOREPLACE`. A path rename through FUSE replaces only a file that the caller may write; otherwise it returns `EPERM`.
- Insert with `_data`, delete and FUSE unlink had an ignored error or an overwrite too. They now return the error.
- MediaProvider was not in the local AOSP reference. It was read from the public tag.

## 2. Change notice

- `update_rows` now sends `NOTIFY_UPDATE` for the URIs of the row (`acceptWithExpansion`).
- The live run found a second, older bug: the `Uri[]` of `onChangeEtc` had no presence marker before each element, so no guest observer got any media change. Fixed in the same commit.
- A FUSE rename sends one update, not a delete and an insert.

## 3. Broadcasts

- `assumeDelivered=false` was correct. AOSP `BroadcastRecord.isAssumedDelivered` is true only for a **registered** receiver of an unordered broadcast. A manifest receiver always calls `finishReceiver`.
- The cause was that ACOS gave one process several receivers at a time. AOSP does not. Now a process gets the next manifest or ordered receiver after the finish, the death or the timeout (10 s; 60 s for a background unordered broadcast) of the one before.
- One exception: unordered receivers of a broadcast that the Host injects do not wait for each other. Without it `widgets-config` failed: the configure activity ran before `APPWIDGET_UPDATE`. On a device the pause of the old activity keeps this order; ACOS starts a Host activity at once.
- Nothing else waited for that finish. Jobs, alarms, notifications, widgets, push and process stop pass live.

## 4 and 5. Test results

- Only `log` and `listTestsForOrchestrator` make the AndroidX runner skip the run without a sign. The other `RunnerArgs` select tests, and `numtests` then counts only these.

## Tests

- `acos-services`: 1794 passed, 0 failed. `acos-mcp` docs, guide and argument tests: pass.
- `acos-cli` and `acos-art`: 1077 passed, 4 failed. Two fail only with the environment of this worktree and pass without it. Two `cleanup` tests (`sigkill_of_the_launcher...`, `guest_crash_still...`) also fail on the base; the integration branch has a later fix for the cleanup tests.
- With each fix of items 2 to 5 taken out, the new unit tests fail (7 tests). For item 1 the scenarios ran on the base binary: `storage-move-rename`, `storage-move-refused` and `storage-name-used` fail there, and so does `broadcast-unordered-finish`. `storage-name-free` passes on both; it guards the free name.
- Live on the final build: 148 of 148 scenarios have the expected result (84 positive, 64 negative, 0 false passes). They cover each name group of the brief, and also widgets, push, services, settings, permissions, media and task starts.
- Live `acos test`: 3 of 3 in `crates/acos-cli/tests/instrumentation.rs`.

New scenarios: `storage-move-rename`, `storage-move-refused`, `storage-name-used`, `storage-name-free`, `broadcast-unordered-finish`. Negative twins: `storage-move-rename-wrong`, `storage-name-used-wrong`, `broadcast-unordered-finish-wrong`.

## Existing tests that changed

- The storage observer test expects `/images/media/<id>`, not `/images`. This is the URI that AOSP sends.
- Three AMS tests and the `gms_module` helper now finish each receiver before they take the next one. Their assertions are the same.

## Risks

- An app that never finishes a `goAsync` receiver delays its next manifest receivers until the timeout. A device does this too.
- A custom runner that sends status -1 or -2 without a test name now fails the run. A custom runner with its own `log` argument gets `listed`.
- `log` in the manifest meta-data of the test APK is not covered.
- Unit tests of this task ran from 09:01 to 09:12 on 2026-12-25, while the v0.10.0 control measurement ran in another worktree. Repeat 1 and the start of repeat 2 of that control can be too slow.

## Cost when unused

No new thread, timer or process. Without an observer, an update does one check. A media update adds one SQLite transaction.
