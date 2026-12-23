# W-STORAGE report

Branch: `v0110/shared-storage` (base `1fab6b7cb`).

## Summary

| Area | State | Notes |
|---|---|---|
| Session-shared volume | Done | Private `<app data>.storage/@shared/volume` with API 34 default directories; no Host folder. Created lazily on first access. |
| Scoped-storage path rules | Done for served paths | Rust policy mirrors AOSP ownership, media permissions, legacy mode, all-files access, placement, sanitization and symlink escape. |
| Per-app syscall enforcement | Not implemented | Guest libc calls stay on the package view at `/storage/emulated/0`; `bwrap` has no FUSE or syscall interception for the shared volume. Direct file access is not claimed to be enforced. |
| MediaStore provider | Done (subset) | In-process provider under `content://media` over the shared index; query, insert, update, delete, `IS_PENDING`, `openFile`, observers and `scan_file`/`scan_volume`. |
| All-files access (op 92) | Done | AppOps `setMode`/`setUidMode`, `Environment.isExternalStorageManager()`, Settings switches for both actions, `system.permissions` grant/revoke. |
| Agent shared-storage files | Done | `shared_put`, `shared_ls`, `shared_read`, `shared_rm` on `acos_files` and `acos session files shared-*`; shell rights, `scope: "shared"`. |
| Picker family | Done for single files; tree refused | `OPEN_DOCUMENT`, `CREATE_DOCUMENT`, `PICK_IMAGES`, `GET_CONTENT`, `PICK` captured; `OPEN_DOCUMENT_TREE` refused with `IllegalStateException` and a capability prompt. |
| Fixtures and scenarios | Sources written; local build OK; live NOT RUN | `storage-probe`, `storage-second`, `picker-probe`, Settings all-files switches, 6 positive scenarios and 6 negative twins. |
| Zero cost when unused | Done for threads, processes, guest classes, volume and SQLite | No listener, thread, provider process, guest class load, boot step, volume directory or SQLite open until first access. A small in-process provider entry is registered with the session's content providers. |

## Design and implementation

### Volume and state

`crates/acos-services/src/shared_storage/` owns one per-Session state and one
SQLite index beside the private volume root. `paths.rs` mirrors the `*ForFuse`
path rules of API 34 `MediaProvider` and `AccessChecker`; `index.rs` stores
MediaStore rows, query options, selection, sort order, updates, deletes and
written-file refresh. The session binds the state to its private storage root at
launch, but creates no directory and opens no database until the first access.

### Sandbox limit

The current `bwrap` sandbox mounts only the per-package view at
`/storage/emulated/0`. It owns no FUSE mount or syscall interception for the
shared volume. Mounting the shared volume read-write into every app would break
scoped-storage isolation. This change therefore does **not** mount the shared
volume into the guest and does **not** claim that direct libc path access is
enforced by the Android rules. The Rust policy, MediaStore provider and agent
file operations use the shared volume; the limitation is also documented in
`docs/AGENT_GUIDE.md`. A later change needs a per-caller interception layer,
such as a filtered FUSE view or a controlled mount per caller.

### MediaStore provider

The stock MediaProvider module requires the provider APK, its FUSE daemon and
framework hooks that are not part of the current Session Controller, so the
provider is a small in-process service registered for `content://media`.
Rows live in the SQLite index and are created on first insert or scan. Supported
collections are images, audio, video, files and downloads. Query supports the
22 MediaStore columns listed in `media_provider.rs`, selection, selection args,
sort order, limit and offset. Insert, update, delete, `IS_PENDING`, `openFile`
and `openAssetFile` follow API 34 rules; `openFile` failures answer
`FileNotFoundException`. Insert, update and delete publish content-observer
notifications. `call("scan_file")` adds a visible shared file to the index;
`scan_volume` returns an empty bundle; every other provider call returns
`UNSUPPORTED_ANDROID_API`. Unknown projection columns and unsupported values
return Android-style errors, not empty success. Thumbnails, transcoding and
other MediaProvider extensions are not implemented.

### All-files access

`appops` op 92 (`MANAGE_EXTERNAL_STORAGE`) reads the one permission store.
`AppOpsService::setMode` and `setUidMode` update the store entry for the
session's package, and `Environment.isExternalStorageManager()` reads it.
`com.android.settings` answers `ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION`
with a per-app switch (id `settings_all_files_switch`) and
`ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION` with one switch per installed
package; toggling calls hidden `AppOpsManager.setMode(String, int, String, int)`
for the literal op `"android:manage_external_storage"`. `system.permissions`
`grant` and `revoke` accept `android.permission.MANAGE_EXTERNAL_STORAGE` beside
the runtime permissions.

### Agent files

`acos_files` adds `shared_put`, `shared_ls`, `shared_read` and `shared_rm`.
Paths are relative to `/storage/emulated/0`; parent directories are created for
`shared_put`; `overwrite: true` is needed to replace an existing file; `..`,
absolute paths and symlinks are refused. The operations act as
`StorageCaller::shell()` and never expose a Host path. The CLI exposes the same
four operations as `acos session files shared-put|shared-ls|shared-read|shared-rm`.
MCP schemas stay closed, and `docs/AGENT_API.md`, `docs/AGENT_GUIDE.md` and
`docs/MCP.md` describe the operations.

### Picker family

`ACTION_PICK_IMAGES` is capture-eligible beside the existing single-file picker
actions, `ACTION_OPEN_DOCUMENT_TREE` is answered with `IllegalStateException`
and a capability prompt naming the missing DocumentsUI tree provider. The
picker provider keeps serving selected single files through
`content://com.acos.picker/...`.

### Fixtures and scenarios

Fixture sources: `fixtures/apps/storage-probe`, `fixtures/apps/storage-second`,
`fixtures/apps/picker-probe`, and the Settings all-files switch in
`fixtures/apps/settings`. They are registered in `tools/build/build-apps.sh`
and build locally with `bash tools/build/build-apps.sh`.

Positive scenarios: `storage-download-roundtrip`, `storage-empty-music`,
`storage-second-app-refused`, `storage-all-files-granted`,
`storage-all-files-settings` (the AnkiDroid permission path) and
`storage-picker-family`.

Negative twins under `scenarios/negative/`: `storage-download-roundtrip-wrong`,
`storage-empty-music-wrong`, `storage-second-app-refused-wrong`,
`storage-all-files-granted-wrong`, `storage-all-files-settings-wrong` and
`storage-picker-family-wrong`.

## Tests run

- `cargo test -p acos-services --lib shared_storage::` — 7 passed, 0 failed.
- `cargo test -p acos-services --lib media_provider::` — 2 passed, 0 failed.
- `cargo test -p acos-protocol --test scenarios every_checked_in_scenario_parses_and_validates` with `ACOS_ALLOW_ART_SKIP=1` (only the new fixtures were built locally; unrelated fixture APKs were absent and counted skipped by the test) — 1 passed, 0 failed; all 12 new scenarios parse and validate.
- Earlier focused suites on this branch: `acos-services` unit tests for intents, capability prompts, shared storage and media provider; `acos-cli` `files_verb`; `acos-services` `modules_doc`; `acos-mcp` `docs` and `documentation_args`.
- Fixture build: `ACOS_BUILD_ONLY=storage-probe`, `ACOS_BUILD_ONLY=storage-second`, `ACOS_BUILD_ONLY=picker-probe`, `ACOS_BUILD_ONLY=settings` all produced APKs locally (build output is not committed).

## Live runs: NOT RUN

The shared v0110 `LIVE-OK` gate file was absent, so no live ACOS session
or scenario was run. After the gate file exists, run:

```sh
bash tools/build/build-apps.sh
tools/art-runtime/run-exclusive.sh --task W-STORAGE -- tools/guard/guarded.sh --mem 12G --time 300 -- cargo run --release -p acos-cli -- verify scenarios/storage-download-roundtrip.yaml --engine art --artifacts out/storage-download-roundtrip --overwrite --json
tools/art-runtime/run-exclusive.sh --task W-STORAGE -- tools/guard/guarded.sh --mem 12G --time 300 -- cargo run --release -p acos-cli -- verify scenarios/storage-empty-music.yaml --engine art --artifacts out/storage-empty-music --overwrite --json
tools/art-runtime/run-exclusive.sh --task W-STORAGE -- tools/guard/guarded.sh --mem 12G --time 300 -- cargo run --release -p acos-cli -- verify scenarios/storage-second-app-refused.yaml --engine art --artifacts out/storage-second-app-refused --overwrite --json
tools/art-runtime/run-exclusive.sh --task W-STORAGE -- tools/guard/guarded.sh --mem 12G --time 300 -- cargo run --release -p acos-cli -- verify scenarios/storage-all-files-granted.yaml --engine art --artifacts out/storage-all-files-granted --overwrite --json
tools/art-runtime/run-exclusive.sh --task W-STORAGE -- tools/guard/guarded.sh --mem 12G --time 300 -- cargo run --release -p acos-cli -- verify scenarios/storage-all-files-settings.yaml --engine art --artifacts out/storage-all-files-settings --overwrite --json
tools/art-runtime/run-exclusive.sh --task W-STORAGE -- tools/guard/guarded.sh --mem 12G --time 300 -- cargo run --release -p acos-cli -- verify scenarios/storage-picker-family.yaml --engine art --artifacts out/storage-picker-family --overwrite --json
```

Also run each `scenarios/negative/storage-*-wrong.yaml` with `--overwrite` and
confirm `expectation: fail` with the stated error code, and run
`cargo test -p acos-mcp --test guide` when a built `acos` binary is present.

## Remains and risks

- Direct guest `open(2)` scoped-storage enforcement is not implemented; apps
  still see only their private package view through libc.
- Live ART behavior of MediaStore, AppOps op 92, Settings switches and the
  scenarios is unverified until the live gate opens.
- The Settings switch relies on the hidden framework signature
  `AppOpsManager.setMode(String, int, String, int)`.
- The MediaStore provider is a focused subset, not stock MediaProvider.
- Release metrics were not measured. Expected impact: zero idle memory, CPU,
  threads or boot time when unused; first use creates one private volume and
  one small SQLite index per Session.
