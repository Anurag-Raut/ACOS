# raydo-protocol — agent-facing wire contract

## Purpose
Runtime-free typed contract shared by CLI, verify, MCP, services and wm: commands, envelopes, errors, scenarios, artifacts, verdicts, MCP descriptors and schemas. `#![forbid(unsafe_code)]`, `#![deny(missing_docs)]`.

## Key files
- `src/lib.rs`: crate root, invariant docs, public re-exports
- `src/error.rs`: `ErrorCode`, `ProtocolError`, error taxonomy
- `src/envelope.rs`: `Envelope`, `Status`, fidelity/evidence shapes
- `src/commands.rs`, `src/reply.rs`: command requests/responses and reply shaping
- `src/scenario.rs`: scenario schema and validation
- `src/verdict.rs`, `src/artifacts.rs`: verdict and artifact layout
- `src/events.rs`, `src/frame.rs`, `src/ui.rs`: event/frame/UI-tree types
- `src/launch.rs`, `src/identity.rs`, `src/provenance.rs`, `src/rn.rs`: launch and metadata types
- `src/mcp.rs`, `src/schema.rs`: MCP descriptors and schema generation
- `src/assertion.rs`, `src/diff.rs`, `src/app_files.rs`: assertions, diffs, app file policy

## Invariants and traps
- `ok: true` is representable only with `status: pass`; non-pass status carries an error whose code maps to that status.
- `unsupported`, `crash`, `timeout`, and `blocked` are never passes.
- Frames are request/cause sequenced; stale frames cannot satisfy a capture.
- Verdicts claiming pass require existing artifacts; validation reports every error with a path.
- Missing-doc lint is denied: add `///` docs to every new public item.
- Wire/schema changes ripple into `raydo-cli`, `raydo-verify`, `raydo-mcp` and doc contract tests.

## Verify
```bash
source tools/dev/agent-env.sh
export CARGO_TARGET_DIR="$PWD/.cache/target"
tools/guard/guarded.sh --mem 4G --time 900 -- tools/dev/q test -p raydo-protocol
```

## More context
`docs/AGENT_API.md`, `docs/ERROR_CODES.md`, `docs/internals/glossary.md`.
