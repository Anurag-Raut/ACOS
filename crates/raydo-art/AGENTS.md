# raydo-art — ART launch substrate and guest harness

## Purpose
Builds the bwrap mini-Android sysroot, runs stock `dalvikvm64` with the real API-34 boot classpath, installs `artshim.so`, and drives launches/probes/live frames for a Session.

## Key files
- `src/lib.rs`: `ArtRoot`, sandbox/sysroot layout, shim build, run-dir retention
- `src/launch.rs`: `LaunchOpts`, `launch()`, interactive line-JSON launch protocol, probe state
- `src/launcher.rs`: `dalvikvm64` argv/env, rlimits, timeout, outcome classification
- `src/main.rs`: `raydo-art` binary entry point
- `src/live_view.rs`: live frame channel and encoding
- `src/session.rs`, `src/host_zygote.rs`, `src/zygote_prod.rs`: session and zygote modes
- `guest/java/dev/acos/art/LaunchMain.java`: guest harness
- `src/hot_reload.rs`, `guest/java/dev/acos/art/HotReload.java`, `shim/hot_reload_agent.c`: `raydo session reload` (compare, guest side, JVMTI agent)
- `shim/artshim.c`: freestanding `LD_PRELOAD` binder/log/property shim
- `src/boot_image.rs`, `src/props.rs`, `src/logd.rs`, `src/crash.rs`: boot image, properties, log sink, crash records
- `src/oat_repair.rs`: repair of the x86_64 `dex2oat64` `VarHandle` defect in a new boot image

## Invariants and traps
- Never silently fall back to another engine; missing sysroot/binary/boot files are structured layout errors.
- `launch.rs` tests are split into sibling `*_tests.rs` modules linked by `#[cfg(test)] #[path = "..."]`.
- Keep the extracted tests under their original parent modules for access to private items. `src/live_view_tests.rs` is a child of `live_view`, and the tests linked from `src/launch.rs` are children of `launch`.
- The host-side live-view box lives in `crates/raydo-cli/src/view`; `live_view.rs` here is the frame producer/channel.
- Guest-facing env contracts are pinned in tests; do not rename `RAYDO_ART_*` / `RAYDOLAUNCH_*` keys silently.

## Verify
```bash
source tools/dev/agent-env.sh
export CARGO_TARGET_DIR="$PWD/.cache/target"
tools/guard/guarded.sh --mem 4G --time 900 -- tools/dev/q test -p raydo-art --lib
```

## More context
`docs/internals/overview.md`, `docs/LIVE_VIEW.md`, `docs/AOSP_REFERENCE.md`.
