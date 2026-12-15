# RESET-SCOPE — v0.8.0 PR5 "Reset keeps data" (E1, E3, E5)

## Summary

| Verdict | Status | Fix | Evidence |
|---|---|---|---|
| E1 reset scope | fixed | `task` restarts the guest process against session-owned app-data (`data_cleared:false`); `app`/`data`/`all` clear it (`data_cleared:true`); unknown scope -> `INVALID_ARGUMENT` before any destructive action | unit tests, real-ART `scenarios/reset-scope.yaml` + 2 negative twins, MCP stdio check, CLI check |
| E3 live relaunch | fixed | reused live launch is honest: `reused_live_session:true`, `relaunch:false`; explicit `replace:true` restarts the task through the reset `task` path (`relaunch:true`, app data preserved) | unit test, MCP stdio check |
| E5 finished task status | fixed | `acos_status` reports `launched:false`, `reason:"task_finished"` (and `task_finished:true`); daemon session list reports `launched:false`/`mode:"finished"` | unit test, MCP stdio check on two-activity |

## What changed

- **Session-owned app-data**: `ArtSession` now owns an app-data directory passed to the ART launcher via `ACOS_ART_APP_DATA_DIR`; the launcher binds that directory at `/data/app-data` instead of the per-guest RunDir (primary and secondary processes). `reset(scope)` preserves it for `task` and removes it for `app`/`data`/`all`; fresh sessions start empty.
- **Zygote path**: the keeper stores session app-data at `<plan>/<tag>/app-data` (outside the per-child run root), binds it at `/data/app-data`, preserves it in `prepare_session`, and clears it only through the reset path / `clear_app_data`.
- **Scope plumbing**: scenario `reset` passes its declared scope to the backend; CLI `acos session reset` defaults to `--scope task` (also supports `--scope app|data|all` and `--keep-data`); serve validates scope before rotating tokens or touching app data.
- **Launch reply**: reused live launch reports `reused_live_session:true` and `relaunch:false`; `replace:true` runs the reset `task` path and reports `relaunch:true`; descriptor/schema document this.
- **MCP status**: MCP-owned `acos_status` propagates `launched`, `reason` and `task_finished` from the daemon entry.
- **Docs/descriptors**: updated `docs/AGENT_GUIDE.md`, tool descriptors/help, `docs/MCP.md` generated tool table.
- **Fixture**: text-input saves SharedPreferences with `commit()` so the persistence scenario is deterministic.

## Tests run

| Check | Result |
|---|---|
| `cargo test -p acos-art -p acos-protocol -p acos-verify --lib` | pass (271 + 105 + 224) |
| `cargo test -p acos-cli --bin acos` | pass (349) |
| `cargo test -p acos-mcp` (all; flutter_session skipped by env missing shared flutter-1 prerequisite; e2e/protocol passed after copying `fixtures/build/dexprogs`) | pass except env-skipped flutter prereq |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | pass |
| `cargo test -p acos-services --test modules_doc` | pass |
| `scenarios/reset-scope.yaml` (real ART) | pass (12 steps) |
| `scenarios/negative/reset-task-clears-data-wrong.yaml` | fail as expected: `ASSERTION_FAILED` ("Saved: kept") |
| `scenarios/negative/reset-app-keeps-data-wrong.yaml` | fail as expected: `ASSERTION_FAILED` ("Nothing saved yet") |
| `scenarios/counter.yaml` | pass |
| `scenarios/form-validation.yaml` | pass |
| `scenarios/mproc3-two-process.yaml` | pass |
| `scenarios/v1-reset.yaml`, `w22-counter-reset.yaml`, `suite/T09-reset-good.yaml` | pass |
| `scenarios/suite/T09-reset-wrong.yaml` | fails as expected (`ASSERTION_FAILED`: expected 1 got 0) |
| MCP stdio script: reuse, replace, reset task/app, invalid scope, E5 status | pass (`MCP_CHECKS_OK`) |
| CLI: `launch --keep`, `session reset --keep-data`, `--scope app`, `--scope bogus`, destroy | pass |
| `tools/verify/check-layout.sh` | pass before push |

Notes:
- `grep -li zygote scenarios/` matched no scenarios in this tree; zygote app-data lifetime is covered by unit tests in `crates/acos-art/src/zygote_prod.rs`.
- `tools/art-runtime/run-exclusive.sh` was used for every real-ART scenario run.
