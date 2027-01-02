# raydo-services — in-process Android system services

## Purpose
Rust implementations of the Android 14 framework services Raydo answers inside the Session Controller. Pure state machines over parsed `Parcel` buffers; no guest VM dependency. `#![forbid(unsafe_code)]`.

## Key files
- `src/lib.rs`: crate root, module exports, `workspace_path`
- `src/host.rs`: `ServiceHost`, Binder transaction dispatch, pending deliveries, `ServiceObject`
- `src/module.rs` + `src/modules/`: attachable modules and `ModuleRegistry::standard()`
- `src/ams.rs`: Activity Manager (launches, intents, filters, receivers, process spawn requests)
- `src/atms.rs`: ActivityTaskManager state
- `src/pms.rs`: PackageManager records and manifest resolution
- `src/codec.rs` + `src/parcelable.rs`: field-order codecs from AIDL/framework bytecode
- `src/error.rs`: structured error codes, including `UNSUPPORTED_ANDROID_API`
- `src/modules/jobs.rs`, `src/modules/media_playback.rs`, `src/modules/location.rs`: larger optional modules

## Invariants and traps
- Unknown `(descriptor, code)` or unattached services return structured `UNSUPPORTED_ANDROID_API`, never fake success.
- Never reorder parcel fields by hand; follow `codec.rs`/`parcelable.rs` order from the decoded AIDL tables.
- `ams.rs` test coverage lives in `src/ams_tests.rs`; keep new AMS tests there.
- Attached modules exist only in their declared lifecycle (`at-launch` or `hot`); teardown must leave no registrations or threads.
- `docs/MODULES.md` is generated from `ModuleRegistry::standard()`; regenerate with the command in `AGENTS.md`.

## Verify
```bash
source tools/dev/agent-env.sh
export CARGO_TARGET_DIR="$PWD/.cache/target"
tools/guard/guarded.sh --mem 4G --time 900 -- tools/dev/q test -p raydo-services
```

## More context
`docs/internals/overview.md`, `docs/internals/glossary.md`, `docs/MODULES.md`.
