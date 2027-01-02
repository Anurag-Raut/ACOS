# raydo-cli — the `raydo` command-line interface

## Purpose
User- and agent-facing CLI for launching, observing, verifying, serving and viewing Sessions. Wires protocol types to the real ART, Rust-VM, fake and serve backends.

## Key files
- `src/main.rs`: CLI parsing, subcommand dispatch, `main()`
- `src/verify.rs`, `src/serve.rs`, `src/launch.rs`, `src/observe_tree.rs`: main command entry points
- `src/engine/mod.rs`: `Engine`, `SessionBackend`, `EngineBackend`, shared frame/tree helpers
- `src/engine/art.rs`: real-ART backend (`ArtSession`, `DeferredArtSession`); tests in `art_tests.rs`
- `src/engine/serve.rs`: hosted MCP/CLI serve backend; tests in `serve_tests.rs`
- `src/engine/rust_vm.rs`, `src/engine/fake.rs`: other backends
- `src/engine/zygote_host.rs`, `src/engine/host_mem.rs`: host integration helpers
- `src/view/`: `raydo view` hub/page/WS server
- `src/guide.rs`, `src/doctor.rs`: embedded guide and environment diagnostics

## Invariants and traps
- Backend trait boundaries live in `engine/mod.rs`; do not leak protocol-only types into guest code.
- `engine/art.rs` and `engine/serve.rs` test modules are external `*_tests.rs` files; keep test module names and `super::*` visibility.
- Unsupported engine capabilities must return structured errors, never an offline preview pass.
- Session teardown must reap process groups and own only pids it started (`ArtSession::owned_pids`).
- Build/test the CLI binary with `-p raydo-cli --bin raydo` when changes touch command wiring.

## Verify
```bash
source tools/dev/agent-env.sh
export CARGO_TARGET_DIR="$PWD/.cache/target"
tools/guard/guarded.sh --mem 4G --time 900 -- tools/dev/q test -p raydo-cli --bin raydo
```

## More context
`docs/AGENT_API.md`, `docs/AGENT_GUIDE.md`, `docs/LIVE_VIEW.md`, `docs/internals/overview.md`.
