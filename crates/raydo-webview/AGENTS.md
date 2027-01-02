# raydo-webview — host-side WebView broker

## Purpose
Host side of the Raydo WebView engine (ADR-0031): pinned `chrome-headless-shell` installer/sandbox, one shared broker engine per Host, one Chromium `BrowserContext` per Session, one CDP target per View, and the framed guest wire protocol. No guest code lives here.

## Key files
- `src/lib.rs`: crate root, build identity/fingerprint helpers, public re-exports
- `src/main.rs`: `raydo-webview` broker binary entry point
- `src/broker.rs`: `Broker`, lazy engine start, crash restart, idle stop
- `src/server.rs`: session sockets, request dispatch, per-view event pumps
- `src/view.rs`: one target (navigation, JS, frames, input, interception)
- `src/fair.rs`: fair `beginFrame` capture queue and priorities
- `src/gate.rs`: per-session lazy listener handing first connection to shared broker
- `src/engine.rs`, `src/sandbox.rs`, `src/cdp.rs`: engine install/checksum, bwrap argv, DevTools pipe
- `src/wire.rs`: normative framed guest protocol; `src/ax.rs`: accessibility tree; `src/error.rs`: wire errors

## Invariants and traps
- Never spawn the broker inside a Session cgroup; it must live in its own systemd scope so Session teardown cannot kill the Host daemon.
- Version-pin the `attach:2` handshake with `build_id()`; mismatched daemons must not serve new builds.
- Engine restart means every view died: return `ENGINE_RESTARTED`, never `NO_VIEW`.
- `beginFrame` is serialized across targets via `fair.rs` (one in flight, bounded waits, input preemption); do not call it concurrently.
- Verdicts must report host Blink fidelity via `fidelity_note`.

## Verify
```bash
source tools/dev/agent-env.sh
export CARGO_TARGET_DIR="$PWD/.cache/target"
tools/guard/guarded.sh --mem 4G --time 900 -- tools/dev/q test -p raydo-webview
```

## More context
`docs/internals/decisions.md` (ADR-0031), `docs/internals/overview.md`.
