# Agent-Ergonomics PR (Groups 1 + 2)

## Summary

| Group | Result |
|---|---|
| Group 1 — tooling & passive maps | `tools/dev/q`, `docs/TASK_BRIEF_TEMPLATE.md`, `tools/dev/gen-code-map.py` (280-line output), 8 nested `AGENTS.md` files, README/DEV_WORKFLOW registration |
| Group 2 — inline test extraction | 6 giant files shrunk from 62,234 to 43,068 lines (-19,166 lines); 27 sibling `*_tests.rs` files linked via `#[cfg(test)] #[path = "..."]` |
| Verification | Workspace test check, crate test suites, docs/module contracts, silent-skip audit, and layout check all pass |
| Public API / behavior | Unchanged; module names and test paths preserved |

## Group 1 — Tooling & Passive Maps

- `tools/dev/q` (48 lines): wraps `cargo check|build|test|clippy`, writes full output to `.cache/logs/q-<timestamp>-<pid>.log`, adds `--message-format=short`, filters `cargo test` to compiler errors, failure blocks, `test result:` lines, exit status, and log path. Respects `CARGO_TARGET_DIR` and runs inside `tools/guard/guarded.sh`.
- `docs/TASK_BRIEF_TEMPLATE.md` (39 lines): Goal, Scope, Commands, Constraints, Verification, Handoff Summary sections.
- `tools/dev/gen-code-map.py` (135 lines): stdlib-only Python; excludes frozen crates, generated AIDL tables, and tests; emits crate/module/public-symbol coordinates to `.cache/CODE_MAP.md` (280 lines) or `--out`.
- Nested crate guides (all <= 34 lines): `crates/{acos-services,acos-art,acos-cli,acos-verify,acos-mcp,acos-protocol,acos-wm,acos-webview}/AGENTS.md`.
- Registered both tools in `tools/README.md` and mentioned `tools/dev/q` plus code map generation in `docs/DEV_WORKFLOW.md`.

## Group 2 — Extracted Inline Tests

| File | Before lines | After lines | Removed | Sibling test files |
|---|---:|---:|---:|---|
| `crates/acos-art/src/launch.rs` | 19,189 | 14,680 | 4,509 | 15 `*_tests.rs` files |
| `crates/acos-cli/src/engine/art.rs` | 12,636 | 8,498 | 4,138 | `engine/art_tests.rs` |
| `crates/acos-verify/src/executor.rs` | 9,138 | 5,699 | 3,439 | 8 `*_tests.rs` files |
| `crates/acos-cli/src/engine/serve.rs` | 11,413 | 7,594 | 3,819 | `engine/serve_tests.rs` |
| `crates/acos-services/src/ams.rs` | 6,403 | 4,487 | 1,916 | `ams_tests.rs` |
| `crates/acos-art/src/live_view.rs` | 3,455 | 2,110 | 1,345 | `live_view_tests.rs` |
| **Total** | **62,234** | **43,068** | **19,166** | **27 files** |

Each module is now `#[cfg(test)] #[path = "..."] mod <same_name>;` (or the existing visibility), preserving specifications and private visibility. No test lines were dropped; the only parent-file change is the module link attributes.

## Verification

| Command | Result |
|---|---|
| `tools/dev/q check --offline --workspace --tests` | exit 0 (all workspace tests compiled) |
| `cargo test --offline -p acos-art --lib` | 281 passed, 0 failed, 1 ignored |
| `cargo test --offline -p acos-services --lib ams::` | 44 passed, 0 failed |
| `cargo test --offline -p acos-cli --bin acos` | 415 passed, 0 failed |
| `cargo test --offline -p acos-verify --lib` | 232 passed, 0 failed |
| `ACOS_BIN="$PWD/.cache/target/debug/acos" cargo test --offline -p acos-mcp --test docs --test guide --test documentation_args` | docs 1 passed, guide 4 passed, documentation_args 14 passed |
| `cargo test --offline -p acos-services --test modules_doc` | 2 passed, 0 failed |
| `python3 tools/dev/gen-code-map.py` | exit 0, `.cache/CODE_MAP.md` 280 lines |
| `tools/verify/audit-silent-skips.sh` | `SILENT-SKIP SITES: 0` |
| `ACOS_LAYOUT_BASE=origin/main bash tools/verify/check-layout.sh` | `check-layout: ok` |

All cargo commands were run through `tools/guard/guarded.sh` with `CARGO_TARGET_DIR="$PWD/.cache/target"` and sourced `tools/dev/agent-env.sh`. `fixtures/build` was linked temporarily from the main checkout (ignored) for the local `acos-verify` run and removed before finishing; `.cache/target` was deleted before handoff.
