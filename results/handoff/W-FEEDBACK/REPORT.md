# W-FEEDBACK — Part A items 1–7

## Summary

| Item | Status | Main change | Live proof |
|---|---|---|---|
| 1 | Done | Guest `setpriority` accepts kernel `EACCES`/`EPERM` inside the guest; `ESRCH`/`EINVAL` and outside targets still fail; startup text corrected | `priority_adapter` test + startup text in live stderr |
| 2 | Done | `launch --stable-for <seconds>` / MCP `stable_for_ms`; default off | `--stable-for 2` → 2001 ms, `--stable-for 0` → 1 ms, non-ART refused, SIGABRT inside 8 s window → `APP_CRASHED` |
| 3 | Done | `session status` / `acos_status` reports real refused calls, `artifacts_dir`, effective display; crash/error exits carry `unsupported_apis` | `camera-probe` camera call appears in status and after guest kill in tap error |
| 4 | Done | Launch reply has `display: {requested, effective}` and `DISPLAY_MISMATCH` warning when they differ | New and reused session with `--display 1125x2436 --density 480`; PNG is 1125x2436 |
| 5 | Done | `system.permissions` unknown config keys refused with accepted key list; guide documents keys and ops | Unknown `grants` refused with `INVALID_ARGUMENT`; valid `grant` attaches and launches |
| 6 | Done | Lean module list (attached only + counts); one crash stack in failed launch plus `session_exit_path` | Failed launch 11,177 bytes, 15-frame stack once, no duplicate stacks; lean launch 6,244 bytes |
| 7 | Done | Live guest keeps different-APK refusal naming `acos session destroy`; dead guest allows another APK in same session id | Refusal names `acos session destroy s_cli`; after kill, launch succeeds with `replaced_guest` |

Branch: `v0110/feedback`, base `v0110/integration` (`f996ca296` merge), HEAD `797eef805`.

Commits for items 1–7:
- `0ba088415` — item 1
- `4d9ba52a1` — item 2
- `76693c958` — item 3
- `400f90a41` — item 5
- `31f93f66c` — item 4
- `c11cbfe5f` — item 6
- `797eef805` — item 7

Committed order differs from item number order because item 5 is independent of item 4; all seven items are in the branch.

## Details

### 1. Guest `setpriority`

`crates/acos-art/shim/artshim.c` treats kernel `EACCES`/`EPERM` as success for a thread in the current guest process, keeps `ESRCH`/`EINVAL` as errors, and still refuses a target outside the guest. `crates/acos-art/src/watchdog.rs` startup text now says the guest adapter serves `THREAD_PRIORITY_DISPLAY` at the current priority. `crates/acos-art/tests/priority_adapter.rs` covers the 10 → 0 case, negative clamp, error cases, and outside-target refusal.

Live proof: `$HOME/acos-evidence/v0110/W-FEEDBACK/item1/priority_adapter.out` — `cargo test -p acos-art --test priority_adapter`: 1 passed.

### 2. `launch --stable-for`

CLI parses `--stable-for <seconds>` in 0..=600000 range; MCP exposes `stable_for_ms`. Absent or `0` adds no wait. The wait runs after the first frame and returns the normal failure envelope when the guest dies. A non-ART route is refused with `--stable-for needs the ART session host`. Live stderr also showed the corrected startup line `Process.setThreadPriority(THREAD_PRIORITY_DISPLAY) succeeds through the guest setpriority adapter at the thread's current priority`.

Live proof:
- `$HOME/acos-evidence/v0110/W-FEEDBACK/item2/stable2.json`: pass, `metrics.wall_ms=2001`, `result.timing.total_ms=2001`.
- `.../item2/stable0.json`: pass, `metrics.wall_ms=1`.
- `.../item2/non-art.json`: `INVALID_ARGUMENT`, message `--stable-for needs the ART session host`.
- `.../item2-fail6/launch.json`: during an 8-second window, `SIGABRT` to the guest returned `status=crash`, `code=APP_CRASHED`, `class=app_crash`, `error.details.crash.exception=SIGABRT`; the launch did not report pass.

Guide line added: check `session status` again before reporting a pass.

### 3. Session status and unsupported calls

`session status` / `acos_status` now returns `artifacts_dir`, `display: {width, height, density}`, and the deduplicated `unsupported` list. The list comes from `art-frames/unsupported.jsonl`, session-exit fallback, and reply markers. Error details on a dead guest include top-level `unsupported_apis` and `session_exit.unsupported_apis`.

Live proof (`$HOME/acos-evidence/v0110/W-FEEDBACK/item3-camera/`):
- `status.json`: launched `camera-probe.apk`; status has `artifacts_dir`, `display={1080,2400,420}`, and `unsupported` with `android.hardware.ICameraService`, method `code 9`, error `UNSUPPORTED_ANDROID_API`.
- `tap-after-kill.json`: after killing the guest, tap error is `GUEST_EXITED` and carries the same call in both `details.unsupported_apis` and `details.session_exit.unsupported_apis`.

### 4. Display in launch reply

Launch replies carry `display: {requested, effective}`. If requested and effective differ, a `DISPLAY_MISMATCH` warning is attached.

Live proof (`$HOME/acos-evidence/v0110/W-FEEDBACK/item4/`):
- `launch-new2.json`: new session; requested and effective both `1125x2436` density `480`; `warnings=null`.
- `launch-reused.json`: reused live session; requested and effective both `1125x2436@480`; `warnings=null`.
- `new.png` and `reused.png`: both 1125×2436, 75,047 bytes.

Gap: the `DISPLAY_MISMATCH` branch was not triggered live because the requested geometry matched the effective geometry. No dedicated unit test was added for the warning branch.

### 5. `system.permissions` config validation

`validate_specs` validates `system.permissions` config. Accepted keys: `grant`, `deny`, `deny_never_ask_again`, `system_ui`, `apk`. Unknown keys fail with `INVALID_ARGUMENT` naming the accepted keys. Guide documents the keys and control ops (`grant`, `deny`, `revoke`, `state`).

Live proof (`$HOME/acos-evidence/v0110/W-FEEDBACK/item5/`):
- `unknown-key.json`: config `{"grants":[]}` → `INVALID_ARGUMENT`, message `unknown config key "grants"; accepted keys: grant, deny, deny_never_ask_again, system_ui, apk`.
- `valid-key.json`: config `{"grant":["android.permission.CAMERA"]}` → pass; `modules` attached `core` and `system.permissions`; `modules_off=34`, `modules_total=36`.

### 6. Lean launch reply and one crash stack

Successful launch replies list only attached modules and counts (`modules`, `modules_off`, `modules_total`, `modules_note`). Failed-launch and error replies keep one crash stack in `details.crash`, strip duplicate stacks from `details.crash.causes`, `root_cause`, `session_exit.guest_crash`, `session_exit.guest_crash_detail`, and `stderr_tail`, and keep `details.session_exit_path` for the full record. `docs/ERROR_CODES.md` and `docs/AGENT_GUIDE.md` were updated to match.

Live proof (`$HOME/acos-evidence/v0110/W-FEEDBACK/item6-fixed/`):
- `lean-launch.json`: pass, 6,244 bytes; `modules=[{id:"core",profile:"real"}]`, `modules_off=35`, `modules_total=36`, `modules_note="full catalog: acos_services"`.
- `crash-launch.json`: `broken-crash.apk` failed with `APP_CRASHED`, 11,177 bytes (old reply in `item6/crash-launch.json` was 17,052 bytes). `crash.stack` has 15 frames starting `dev.acos.fixtures.helloviews.MainActivity.onCreate(MainActivity.java:34)`; every frame occurs exactly once in the JSON; `MainActivity.java:34` occurs once; `causes[0].stack` absent; `root_cause` has only `class`/`message`; `session_exit.guest_crash_detail` has no stack; `stderr_tail` contains no stack frame; `session_exit_path` is present.
- The full record at `session_exit_path` is 21,915 bytes and still contains the stack and guest crash line.

Environment note: one intermediate item 6 run happened while root disk was at 85% using the already-built binary; the recorded final proof above ran through `art_run` after disk returned to 84%. No build was run at 85%.

### 7. Different APK on a dead guest

A live guest still refuses a different APK; the CLI message and hint name `acos session destroy <id>`. When the held guest is dead, the same session id accepts a different APK and reports `replaced_guest.previous_apk` and `replaced_by_apk`.

Live proof (`$HOME/acos-evidence/v0110/W-FEEDBACK/item7/`):
- `refusal-live.json`: launching `hello-views.apk` while `counter.apk` is live returns `INVALID_ARGUMENT`; message says `run \`acos session destroy s_cli\` before launching another APK`; hint names `acos session destroy s_cli` and `acos_destroy`.
- `launch-b-dead.json`: after killing the `counter` guest, `hello-views.apk` launches pass; `replaced_guest.previous_apk` is `counter.apk`, `replaced_by_apk` is `hello-views.apk`.

## Tests

| Command | Result |
|---|---|
| `cargo test -p acos-cli --bin acos failure::tests` | 15 passed |
| `cargo test -p acos-cli --bin acos engine::serve::tests` | 88 passed |
| `cargo test -p acos-cli --bin acos engine::art::tests` | 75 passed |
| `cargo test -p acos-art --test priority_adapter` | 1 passed |
| `cargo test -p acos-services --lib config_rejects_unknown_keys_and_names_accepted_keys` | 1 passed |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | docs 1, documentation_args 4, guide 14 passed |
| `cargo test -p acos-services --test modules_doc` | 2 passed |

`tools/verify/check-layout.sh` and `git diff --check` passed.

## Not Run

- Part B live checks.
- Part A items 8–10 (other builders).
- Item 4 `DISPLAY_MISMATCH` warning branch live; no mismatch was produced.
- Full scenario suite and MCP live client conformance run.

## What Remains

- No remaining Part A 1–7 code work.
- Other builders own items 8–10 and Part B.
- Do not push: branch is local at `797eef805`.

## Risks

- Item 2 stability window polls guest liveness; it detects process death, not visual instability.
- Item 4 warning path has no dedicated unit test.
- Item 3 unsupported reporting depends on the launcher writing `unsupported.jsonl` or session-exit/reply markers.
- Item 6 intentionally removes duplicate stack copies from error replies; the full stack remains in the `session_exit_path` record.
- Item 5 validates `system.permissions` at launch; hot module config validation follows the same module validator path.

## Cost When Unused

| Item | Cost when unused |
|---|---|
| 1 | Only the existing preload shim branch; no extra work for priorities that do not hit `EACCES`/`EPERM` |
| 2 | Zero: `stable_for_ms=0`/absent adds no wait |
| 3 | Small status read of existing files; no extra guest work |
| 4 | Small JSON fields in launch replies; no runtime cost |
| 5 | Config check runs only when `system.permissions` is validated at launch |
| 6 | Smaller replies on success; duplicate copying avoided on failure |
| 7 | One liveness check on launch with an existing session id |
