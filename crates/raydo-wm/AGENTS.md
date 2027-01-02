# raydo-wm — window manager, compositor and input state machines

## Purpose
In-process Rust replacement for WindowManagerService, SurfaceFlinger layer bookkeeping, input dispatch, IME and vsync. Event-driven state machines with no owned threads or sleeps. `#![forbid(unsafe_code)]`.

## Key files
- `src/lib.rs`: crate root, module layout, public re-exports
- `src/facade.rs`: `SessionWm`, the integration facade for native/agent layers
- `src/wms.rs`: `IWindowSession`/`IWindowManager` window state and relayout
- `src/compositor.rs`, `src/layers.rs`, `src/geom.rs`: layer tree, z-order and geometry
- `src/codec.rs`: typed Parcel codecs for WMS parcelables
- `src/callbacks.rs`, `src/transport.rs`: outgoing window callbacks and transport plumbing
- `src/input.rs`, `src/ime.rs`: input dispatch/ack accounting and IME state
- `src/vsync.rs`, `src/clock.rs`, `src/display.rs`: vsync deadlines, virtual clock, display geometry
- `src/replay.rs`: replay measured binder traces through the state machine

## Invariants and traps
- Nothing owns a thread or sleeps; timers go through `Clock`/`VirtualClock` so idle means zero wakeups.
- Frame layer/inset behavior must match `docs/WINDOW_LAYERS.md` and AOSP geometry; regenerate that table via `tools/build/gen-window-layer-table.py`.
- Keep `#![warn(missing_debug_implementations)]` satisfied for new public types.
- `raydo-wm` owns WMS/IME interfaces reported as owner `raydo-wm` by `raydo-services`; do not fake them there.
- Pure Rust crate: no `unsafe`, use safe `rustix` wrappers.

## Verify
```bash
source tools/dev/agent-env.sh
export CARGO_TARGET_DIR="$PWD/.cache/target"
tools/guard/guarded.sh --mem 4G --time 900 -- tools/dev/q test -p raydo-wm
```

## More context
`docs/WINDOW_LAYERS.md`, `docs/internals/overview.md`, `docs/AOSP_REFERENCE.md`.
