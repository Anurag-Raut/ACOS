# ACOS-FILES — app-data seeding (`acos_files`)

Branch: `v080/acos-files` (based on `origin/release/0.8.0`). Task: v0.8.0 item D3, decision D3=A.

## Summary

| Item | Result |
|---|---|
| `acos_files` MCP tool (`push`, `pull`, `ls`, `rm`, `read`) | implemented |
| CLI `acos session files push\|pull\|ls\|rm` | implemented |
| Path confinement (`files/`, `shared_prefs/`, `databases/`, `cache/`, `no_backup/`; no `..`, absolute paths or symlinks) | implemented, unit-tested |
| `host_path` under `ACOS_ALLOWED_ROOTS` | implemented through `acos_mcp::safety` |
| Replies report `bytes` + `sha256` (no inline bytes for push/pull), `read` capped at 16 KiB | implemented |
| `live_cache_warning` for live prefs/databases; `acos_reset {scope:"task"}` hint | implemented |
| `restart_task: true` on push (push, then reset task path) | implemented |
| Seed at launch: `acos_launch {app_files:[{path,host_path}]}` | implemented |
| Seed at launch in scenarios: `launch.app_files[]` | implemented |
| SharedPreferences fixture + positive/negative scenarios | `fixtures/apps/prefs-seed`, `scenarios/prefs-seed.yaml`, `scenarios/negative/prefs-seed-wrong.yaml` |
| Docs regenerated (`docs/MCP.md`), `docs/AGENT_GUIDE.md`, `docs/AGENT_API.md` updated | done |

## Design

- New protocol type/path validator: `crates/acos-protocol/src/app_files.rs` (`AppFile`, `AppDataPath`, `APP_DATA_DIRS`, `is_live_cached`). Scenario `LaunchStep` now carries `app_files: Vec<AppFile>`.
- Filesystem operations: `crates/acos-cli/src/engine/app_files.rs`. Every guest path walks directory-relative with `openat` + `O_NOFOLLOW`; writes use `O_CREAT|O_EXCL` + `renameat` (`session_data::write_file_atomic_at`), files are `0600`, created directories `0700`. `..`, absolute paths, empty components and any symlink along the path are refused. Max single file 64 MiB.
- Sessions seed before the guest boots in `ArtSession::start_inner` (after the session-owned app-data package directory exists, before the launcher is spawned). `acos_launch` on a live guest refuses `app_files` (`INVALID_ARGUMENT`) unless `replace:true`, which seeds first and restarts through the reset task path.
- Scenario `launch.app_files` are resolved before the session starts (`resolve_launch_app_files`), requiring every launch step to declare the same list; relative host paths resolve against the scenario file first, then the working directory, and are validated against `ACOS_ALLOWED_ROOTS` (working directory + `ACOS_ALLOWED_ROOTS`).
- `acos_files` is a session tool (`SESSION_TOOL_NAMES`), served by the ART daemon in `ServeEngine::call_art`. A push to `shared_prefs/`/`databases/` of a live app returns `live_cache_warning`; `restart_task:true` calls the same `reset_guest(scope:"task")` path used by `acos_reset`.
- The optional `read` op returns `bytes`+`sha256` and `content` only for UTF-8 files <= 16 KiB; otherwise `content:null` with `content_omitted: "too_large"|"not_utf8"`.

## Verification

Commands were run in the task worktree with `CARGO_TARGET_DIR=.cache/target`, `TMPDIR` unset, and `tools/guard/guarded.sh` for guest runs. Raw run output lives in the worktree `.cache/`/`out/` and is not committed.

| Check | Command | Result |
|---|---|---|
| Protocol unit + schema tests | `cargo test -p acos-protocol` | pass (124 lib + suites) |
| CLI unit tests (incl. 4 new `app_files` tests) | `cargo test -p acos-cli` | pass; one unrelated env-gated S8 hostile test needs `ACOS_S8_LIVE_HOSTILE=1` |
| MCP tests (incl. e2e) | `cargo test -p acos-mcp` | pass; the Flutter round-trip needs the shared flutter-1 asset this worktree lacks |
| Verify crate tests | `cargo test -p acos-verify` | pass |
| Doc contract tests | `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | pass |
| Module docs | `cargo test -p acos-services --test modules_doc` | pass |
| Positive scenario (launch seed) | `acos verify --engine art scenarios/prefs-seed.yaml` | pass, 5 steps, `Tally: 7` |
| Negative twin | `acos verify --engine art scenarios/negative/prefs-seed-wrong.yaml` | fail as expected `ASSERTION_FAILED` (`Tally: 99` vs `Tally: 7`) |
| Regression reset-scope | `acos verify --engine art scenarios/reset-scope.yaml` | pass, 12 steps |
| Regression counter | `acos verify --engine art scenarios/counter.yaml` | pass, 24 steps |
| Regression form-validation | `acos verify --engine art scenarios/form-validation.yaml` | pass, 28 steps |
| MCP stdio: launch seed, live push+restart, pull sha256, read, ls, rm, traversal and host-root rejections | `.cache/mcp_files_check.py` over the real `acos-mcp` binary | pass |
| CLI files push/ls/pull against a live `acos serve` | `acos session files push\|ls\|pull ... --json` | pass; pulled sha256 matches the seed file |
| Repo layout | `tools/verify/check-layout.sh` | pass |

Key MCP observations:

- `acos_launch` with `app_files` (`shared_prefs/refapp_lookup_tally.xml`) boots to `first_frame`; `acos_observe_tree` shows `Tally: 7`.
- Push of a `tally=42` XML with `restart_task:true` returns `bytes=107`, `sha256=23c21e4fa59d…`, `restarted:true`, `restart_scope:"task"`; the relaunched guest shows `Tally: 42`.
- Same push without `restart_task` returns `live_cache_warning`.
- `pull` returns the same `sha256` as the pushed bytes and writes the same digest on disk.
- `path:"../outside.xml"` and `host_path:"/etc/passwd"` both return `UNSAFE_PATH`.
- `acos_launch` with `app_files` on an already-live session returns `INVALID_ARGUMENT` and names `acos_files`/`replace:true`.

## Review fix round (head 1eb81593b -> this branch)

| Finding | Fix | Proof |
|---|---|---|
| M1: `read_guest` could block on a FIFO and follow hard links | Opens with `O_NONBLOCK`, rejects non-regular files, rejects `st_nlink > 1`, clears `O_NONBLOCK` with `fcntl` only after the regular-file check | `every_op_rejects_a_fifo_and_push_rejects_a_host_fifo`, `read_and_pull_reject_hard_links` |
| M2: ELOOP / ENOTEMPTY / ENOTDIR mapped to `RENDER_IO` | `files_io` maps raw `ELOOP` to `UNSAFE_PATH`, `ENOTEMPTY`/`ENOTDIR` to `INVALID_ARGUMENT` | `files_verb_rejects_host_paths_outside_roots_for_every_op_and_warns_live_cache` (symlink/read, non-empty rm, ls-on-file) |
| M3: missing committed tests for every op | Added committed unit tests in `app_files.rs` covering all 5 ops for leaf/intermediate/package symlinks, FIFO, `..`, absolute paths and outside-allowlist paths; `serve.rs` test covers `host_path` outside `ACOS_ALLOWED_ROOTS` for all 5 ops; `app_files.rs` covers launch `resolve_spec` host path | `cargo test -p acos-cli --bin acos engine::app_files`, `... files_verb_rejects`, `... session_files_resolves` |
| m4: non-atomic non-overwrite guest write | Temp `0600` file in parent + `fchmod` + `linkat` (atomic EEXIST) for `overwrite:false`, `renameat` for `overwrite:true`; temp unlinked on any error | `push_pull_round_trip_matches_sha256_and_modes`, `overwrite_is_explicit_and_symlinks_are_never_followed` |
| m5: host read/write FIFO/race hardening | `read_host` opens `O_RDONLY\|O_NONBLOCK\|O_CLOEXEC`, fstats for regular+size; `write_host` writes a temp and uses `hard_link` (no overwrite) or `rename` (overwrite), cleaning temp on error | `every_op_rejects_a_fifo_and_push_rejects_a_host_fifo`, `pull_without_overwrite_does_not_clobber_an_existing_host_file` |
| m6: `rm` of prefs/databases missing `live_cache_warning` | `rm` arm returns `live_cache_warning` for `shared_prefs/`/`databases/`, none for `files/` | `files_verb_rejects_host_paths_outside_roots_for_every_op_and_warns_live_cache` |
| m7: CLI relative `--host-path` sent to daemon as-is | `session_files_daemon_args` resolves relative `--host-path` against the CLI caller's cwd before forwarding | `session_files_resolves_relative_host_path_against_cli_cwd` |
| n8: dead `stat_mode`, duplicate `#[allow(clippy::too_many_arguments)]` | removed | compile clean |

Fix-round verification:

| Check | Result |
|---|---|
| `cargo test -p acos-cli --no-fail-fast` | 392 unit tests pass; all integration pass except the unrelated env-gated `sandbox_s8::hostile_live_run_is_gated_and_recorded_separately` |
| `cargo test -p acos-protocol`, `-p acos-verify`, `-p acos-mcp` | pass |
| Doc tests (`docs`, `guide`, `documentation_args`) and `modules_doc` | pass |
| `prefs-seed.yaml` | pass (`Tally: 7`) |
| `negative/prefs-seed-wrong.yaml` | expected fail `ASSERTION_FAILED` (`Tally: 99` vs `Tally: 7`) |
| Regression `reset-scope`, `counter` | pass |
| `tools/verify/check-layout.sh` | pass |
| MCP stdio round-trip after fixes | pass (launch seed, push+restart, pull sha256, read, ls, rm, traversal/host-root rejection) |

## Not done / notes

- `acos_files` is host-side and therefore is refused on a dead guest by the existing `call_art` liveness check (`GUEST_EXITED`); relaunch the session first. This matches the current MCP session contract.
- `rm` removes one file or an empty directory only; recursive removal is not implemented.
- The unrelated `sandbox_s8::hostile_live_run_is_gated_and_recorded_separately` test remains env-gated (`ACOS_S8_LIVE_HOSTILE=1`) and was not run.
- The MCP Flutter round-trip test skipped/failed only on the missing shared `.cache/flutter-1` prerequisite this worktree does not have (`tools/dev/agent-env.sh` reports it); every other MCP test passed.
