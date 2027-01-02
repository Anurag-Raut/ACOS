# raydo-verify — scenario runner and evidence verdicts

## Purpose
Parses scenarios with `raydo-protocol`, executes steps against a `Backend`, enforces settle/assertion rules, and returns an evidence-backed `Envelope`. `#![forbid(unsafe_code)]`, `#![deny(missing_docs)]`.

## Key files
- `src/lib.rs`: crate root and public re-exports
- `src/verify.rs`: top-level `verify` / `verify_with_clock` entry
- `src/executor.rs`: `run_scenario`, step execution, settle and input handling; tests in sibling `*_tests.rs` files
- `src/backend.rs`: `Backend` trait, `BackendError`, launch/observation types
- `src/settle.rs`, `src/assertions.rs`, `src/screenshot.rs`, `src/display.rs`: settle and assertion logic
- `src/artifacts.rs`, `src/retention.rs`, `src/clock.rs`, `src/deadline_io.rs`: evidence layout, retention, clock, deadlines
- `src/dev_server.rs`, `src/rn_errors.rs`, `src/symbolicate.rs`: React Native dev-server support
- `src/native.rs`, `src/reference.rs`, `src/manifest.rs`: backends and manifest helpers

## Invariants and traps
- Honesty rules: `ok: true` requires `status: pass`; `unsupported`, `crash`, `timeout`, and `blocked` are never passes.
- A non-pass verdict always carries a structured error and supporting artifacts.
- Timeout/unsupported is never converted into success; expected `fail`/`non_pass` scenarios cannot pass accidentally.
- `executor.rs` test modules are external sibling `*_tests.rs` files; preserve exact module names and private visibility.
- `docs/` and `AGENT_API.md` describe the contract; schema changes touch `raydo-protocol` and doc tests.

## Verify
```bash
source tools/dev/agent-env.sh
export CARGO_TARGET_DIR="$PWD/.cache/target"
RAYDO_APP_ONLY=hello-views tools/guard/guarded.sh --mem 4G --time 900 -- tools/build/build-apps.sh
tools/guard/guarded.sh --mem 4G --time 900 -- tools/dev/q test -p raydo-verify --lib
```

## More context
`docs/AGENT_API.md`, `docs/internals/overview.md`, `docs/internals/glossary.md`.
