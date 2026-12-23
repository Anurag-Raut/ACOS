# W-STORAGE report

Branch: `v0110/shared-storage` (base `1fab6b7cb`).

## Summary

| Area | State | Notes |
|---|---|---|
| Session-shared volume | In progress | Private volume below the Session storage root; no Host folder. |
| Scoped-storage path rules | In progress | AOSP order and errno policy, unit-tested in Rust. |
| Per-app syscall interception | Not implemented | Guest libc cannot yet reach the shared volume; apps still see their private package view. Direct file access is not claimed to be enforced. |
| MediaStore provider | Planned | Own small provider unless stock MediaProvider is feasible; serves the shared volume over Binder. |
| All-files access (op 92) | Planned | Settings actions plus grant/revoke control. |
| Agent shared-storage files | Planned | Extend `acos_files` with shared-storage operations and closed schema docs. |
| Picker family | Planned | Check and report the existing picker paths. |
| Fixtures and scenarios | Planned | Positive and negative twins. |

## Design

### Volume

The volume lives at `<app data>.storage/@shared/volume` in the Session's private
storage root. It is created lazily on the first read or write. No Host path is
exposed. The volume has the API 34 default directories and `Android/{data,media,obb}`.

### Storage rules

`shared_storage` keeps one Rust state for path rules and MediaStore rows.
`paths.rs` mirrors the `*ForFuse` methods of AOSP `MediaProvider` and
`AccessChecker`. It checks private paths, caller ownership, media permissions,
legacy mode, all-files access, MIME placement, sanitation and symlink escape.
Errors keep Android's `ENOENT`, `EACCES`, `EPERM` and `EEXIST` differences.

### Sandbox limit

The current `bwrap` sandbox mounts only the per-package view at
`/storage/emulated/0` and owns no system-call or FUSE interception for the
shared volume. Mounting the shared volume read-write into every app would break
scoped-storage isolation. This change therefore does **not** mount the shared
volume into the guest and does **not** claim that direct libc path access is
enforced by the Android rules. The Rust policy and MediaStore provider use the
shared volume. A later change needs a per-caller interception layer, such as a
filtered FUSE view or a controlled mount per caller.

### MediaStore

The provider is served in the Session Controller under `content://media`.
Rows live in one SQLite index beside the volume and are created on first use.
Supported collections include images, audio, video, files and downloads. Query
supports projections, selection, sort order, limit and offset. Insert, update,
delete, `IS_PENDING`, `openFile`, and observer notifications follow API 34
behavior. Unsupported columns and operations return Android-style errors, not
empty success.

### All-files access

`appops` op 92 (`MANAGE_EXTERNAL_STORAGE`) is the source of truth.
`Environment.isExternalStorageManager()` reads it. Settings answers both
all-files intents with a switch for the calling app. A control beside the
permission controls grants and revokes op 92.

### Agent files

`acos_files` gains shared-storage operations to push, list and read files. The
operations use `StorageCaller::shell()` rights and never expose a Host path
outside the allowed roots. The MCP schema stays closed and docs are regenerated.

### Picker

Check `ACTION_OPEN_DOCUMENT`, `ACTION_OPEN_DOCUMENT_TREE` and `PICK_IMAGES`.
Keep the working picker paths and refuse unsupported pieces with structured
errors.

### Zero cost when unused

No listener, thread, provider process, guest class load or volume directory is
created until the first access. State and SQLite open lazily on first use.
