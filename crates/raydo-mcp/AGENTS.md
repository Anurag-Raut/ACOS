# raydo-mcp — MCP stdio server

## Purpose
Exposes Raydo agent tools to AI coding agents over MCP. Owns closed tool schemas, JSON-RPC transport, session lifecycle, safety/bounds checks and backend adapters.

## Key files
- `src/lib.rs`: crate exports (`Server`, `ServerConfig`, `SessionBackend`)
- `src/main.rs`: `raydo-mcp` binary entry point
- `src/descriptors.rs`: tool descriptors and closed JSON schemas
- `src/args.rs`: argument validation against schemas
- `src/server.rs`: JSON-RPC request handling and dispatch
- `src/transport.rs`, `src/jsonrpc.rs`, `src/bound.rs`, `src/process.rs`: transport and process plumbing
- `src/session.rs`, `src/session_backend.rs`, `src/backend.rs`: session state and ART backend
- `src/flutter_backend.rs`, `src/rn_backend.rs`: Flutter/React Native adapters
- `src/safety.rs`, `src/gate.rs`, `src/paths.rs`, `src/identity.rs`: guards, paths, identity
- `src/help.rs`: embedded agent guide/help resources
- `src/preview_tests.rs`: external preview tests

## Invariants and traps
- Tool schemas are closed: reject unknown arguments with `INVALID_ARGUMENT`; never silently ignore them.
- Do not add documented arguments without updating `descriptors.rs` and the docs contract tests.
- `docs/MCP.md` is generated via `cargo run -p raydo-mcp --example gen-tools-docs`; do not hand-edit it.
- Contract tests in `tests/docs.rs`, `tests/guide.rs`, `tests/documentation_args.rs` scan `docs/*.md` examples.
- The `raydo_help` resource mirrors the guide; regenerate rather than patching one copy.

## Verify
Build the CLI before running tests that invoke it. For app-backed tests, prepare the fixture and runtime prerequisites in `docs/DEV_WORKFLOW.md`.
```bash
source tools/dev/agent-env.sh
export CARGO_TARGET_DIR="$PWD/.cache/target"
tools/guard/guarded.sh --mem 4G --time 900 -- tools/dev/q build -p raydo-cli
tools/guard/guarded.sh --mem 4G --time 900 -- tools/dev/q test -p raydo-mcp
```

## More context
`docs/MCP.md`, `docs/AGENT_GUIDE.md`, `docs/AGENT_QUICKSTART.md`.
