# RESET-SCOPE — v0.8.0 PR5 "Reset keeps data" (E1, E3, E5)

## Summary

| Verdict / review item | Status | Fix / evidence |
|---|---|---|
| E1 reset scope | fixed | `task` restarts the guest process against session-owned app-data (`data_cleared:false`); `app`/`data`/`all` clear it (`data_cleared:true`); unknown/non-enum/explicit-null scope `INVALID_ARGUMENT` before token rotation or teardown |
| E3 live relaunch | fixed | reused live launch reports `reused_live_session:true`, `relaunch:false`; `replace:true` restarts through reset `task` (`relaunch:true`, `data_preserved:true`) |
| E5 finished-task status | fixed | `acos_status` reports `launched:false`, `reason:"task_finished"`; MCP status propagates it; daemon list reports `launched:false`/`mode:"finished"` |
| Review 1: session app-data lifetime | fixed | Session-owned private dir under `<ACOS_ART_DATA>/session-data` (not inside exported artifacts). Explicit cleanup on close/teardown/Drop and failed startup; ownership transferred across task reset; dead-owner sweeper in `ArtRoot::ensure_data`; zygote per-tag data uses the same owned dir and cleanup |
| Review 2: deletion errors | fixed | `remove_dir_all` errors except `NotFound` propagate; clearing reset and fresh zygote dir creation refuse to launch on failure and return structured `INTERNAL` |
| Review 3: confinement | fixed | App-data root validates owner/uid/private mode; package/shared_prefs paths use `openat`/`mkdirat`/`renameat` with `O_NOFOLLOW`, directory-relative read and exclusive temp+atomic rename for RN prefs; symlink traversal tests |
| Review 4: explicit `scope:null` | fixed | daemon keeps omitted-scope `all` compatibility only when key absent; explicit null/non-string rejected `INVALID_ARGUMENT` before destruction (unit + MCP checks) |
| Review 5: launch after task finished | fixed | launch detects `task_finished()`, restarts through reset `task`, preserves data, reports `restarted_finished_task:true`, `data_preserved:true`, `relaunch:true` |
| Review 6: docs | fixed | migration note in `AGENT_GUIDE`/`AGENT_API`/`MCP`: clean-state automation must use `--scope all`; fixed `--keep-data` wording; legacy Flutter/RN error names `--scope all`; omitted daemon default documented |
| Zygote | verified | real `reset-scope.yaml` with `ACOS_ART_ZYGOTE=on`: pass; epoch `249345014` unchanged; children 8 -> 42 (task reset) -> 73 (app reset), all killed; `session-data` empty after run; no `app-data` dir in plan |
| Negative twin | fixed | `reset-task-clears-data-wrong.yaml` now asserts both `"Nothing saved yet"` and `"Saved: kept"` after task reset: new code fails at the first claim (`got Saved: kept`), old code would pass the first and fail the second (`got Nothing saved yet`) |
| Mproc persistence | added | `scenarios/reset-scope-mproc.yaml`: proc-b persists SharedPreferences visits=1, task reset preserves it, next proc-b process reads visits=2 (pass, 13 steps) |

## Implementation notes

- **Private data ownership**: `crates/acos-art/src/session_data.rs` owns `SessionData` guards, owner files outside the guest-writable directory, 0700 checks, dead-owner sweep, and secure directory/file helpers. App-data lives under `<ACOS_ART_DATA>/session-data`, never under the session's exported artifacts.
- **Cross-reset ownership**: `ArtSession::reset` takes the `SessionData` guard before relaunch and moves it into the fresh session only after the first frame binds; old incarnation has no guard and cannot delete the replacement. Failed relaunch drops the guard and cleans the directory.
- **Zygote**: per-tag data lives under the same session-data root as `zygote-<key>-<tag>` and is bound into the zygote namespace at `/session-data/...` -> `/data/app-data`; `prepare_session` no longer creates/uses `<plan>/<tag>/app-data`. The keeper sandbox binds the session-data root at `/session-data`. `research/zygote-proto/z3/build.sh` now includes current guest sources (`SoftwareKeyStore.java`, `ViewChildren.java`) and builds `libacos_seccomp_guest.so` needed by the real zygote run.
- **Deletion failure**: `SessionData::create_at`/`clear_contents` and `PersistentZygote::clear_app_data` propagate errors except `NotFound`; `ArtSession::reset` returns structured `INTERNAL` before spawning when clearing fails; startup guard cleanup covers failed ready/bind paths.
- **Confinement**: `ACOS_ART_APP_DATA_DIR` root validates directory, ownership and no group/other permissions; package dirs and `shared_prefs` are opened/created with `O_NOFOLLOW` relative operations; RN prefs temp file uses `O_CREAT|O_EXCL|O_NOFOLLOW` and `renameat`; symlink roots/files/subdirs are rejected.
- **Launch after finished**: serve launch handles `session.task_finished()` like an explicit task restart; fresh launch replies include `restarted_finished_task:false`, `data_preserved:false`; finished restart sets both honestly with a note.

## Tests run (final)

| Check | Result |
|---|---|
| `cargo test -p acos-art -p acos-protocol -p acos-verify --lib` | pass (275 + 105 + 224) |
| `cargo test -p acos-cli --bin acos` | pass (351) |
| `cargo test -p acos-mcp --no-fail-fast` | pass except `flutter_session` missing shared `flutter-1` prerequisite (environment) |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | pass (1 + 14 + 4) |
| `cargo test -p acos-services --test modules_doc` | pass |
| `scenarios/reset-scope.yaml` | pass (12 steps) |
| `scenarios/negative/reset-task-clears-data-wrong.yaml` | fails as expected: `ASSERTION_FAILED` expected `Nothing saved yet`, got `Saved: kept` |
| `scenarios/negative/reset-app-keeps-data-wrong.yaml` | fails as expected: `ASSERTION_FAILED` expected `Saved: kept`, got `Nothing saved yet` |
| `scenarios/reset-scope-mproc.yaml` | pass (13 steps, visits=1 -> task reset -> visits=2) |
| Zygote `reset-scope.yaml` (`ACOS_ART_ZYGOTE=on`, `ACOS_ART_ZYGOTE_BUILD=.cache/z3-build`) | pass (12 steps); child 8/42/73, epoch unchanged, session-data empty, no app-data under plan |
| `scenarios/counter.yaml` | pass |
| `scenarios/form-validation.yaml` | pass |
| `scenarios/mproc3-two-process.yaml` | pass |
| `scenarios/v1-reset.yaml`, `w22-counter-reset.yaml`, `suite/T09-reset-good.yaml` | pass |
| MCP stdio checks: reuse, replace, reset task/app, explicit null/unknown, finished status + finished relaunch, cleanup empty | pass (`MCP_CHECKS_OK`) |
| `tools/verify/check-layout.sh` | pass |

Notes:
- No `zygote` scenarios existed under `scenarios/`; the zygote reset-scope run above covers the required verification.
- Zygote cleanup evidence was captured inside the run (`session-data` empty after verify; no `app-data` under `plan/0`).
