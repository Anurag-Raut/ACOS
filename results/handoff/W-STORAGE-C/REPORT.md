# W-STORAGE-C handoff report

Branch: `v0110/storage-followups`, HEAD `671307356`. Not pushed. No subagents were used.

## Summary

| Item | Change | Commit | Verification | Result |
|---|---|---|---|---|
| 1 | Keep a deferred activity result under the activity that revealed it | `a02267bc1` | `sysui4_result_ordering` Rust test, 4/4 | Pass |
| 2 | Stop the app process when storage or permissions are revoked | `4a52a62c5` | Live revoke scenarios, `appops_checks` 10/10 | Pass |
| 3 | Preserve permission state across task reset and reset runtime grants on clear | `7860a871d` | `reset_scope_task...` Rust test 1/1, live reset scenarios, doc checks | Pass |
| 4 | Suppress the navigation-bar contrast scrim for the reference source | `1ffc3d248` | Unitto live repro, `w7-nav-bar-scrim` positive + negative, `acos-wm` tests 102/102 | Pass |
| 5 | Batch directory visibility rows in shared storage listing; add storage benchmark | `671307356` | Live `storage-bench` positive + negative, 20 storage scenarios, `shared_storage` tests 10/10 | Pass |

All worktree live runs used `.cache/live-env.sh` and completed in under 5 minutes. `release_build` passed after the item 5 fix. `release_docs` passed at the final HEAD: 1 `docs`, 4 `documentation_args`, 14 `guide`, 2 `modules_doc`; `check-layout` and `check-private` passed.

## Item details

### 1. Deferred result ordering (`a02267bc1`)

- Cause: a finished activity's pending result could resume a caller that was not the live top activity, pulling the caller over an intermediate activity.
- Fix: `ams_top_live()` checks the top live activity of the front task. `deliver_result` keeps the result pending while the caller is not that top, and `resume_below_after_finish` delivers pending results when the caller returns to the top.
- Tests: `art_run cargo test -p acos-services --test sysui4_result_ordering` passed 4/4.
- Not run: no dedicated live scenario; coverage is the Rust result-ordering test.

### 2. Revoke stops the app process (`4a52a62c5`)

- Cause: permission revocation and `MANAGE_EXTERNAL_STORAGE` app-op removal changed state without stopping the owning process as stock Android does.
- Fix: `PermissionStore` queues stock kill requests (`permissions revoked` and `MANAGE_EXTERNAL_STORAGE changed.`). The ART launcher carries them out and the CLI session proxy forwards the stop. Scenarios cover runtime permission, all-files, and both positive/negative paths.
- Live scenarios:
  - `permission-revoke-stops-process` reports `GUEST_EXITED` as expected (`expectation: non_pass`, pinned failure).
  - `negative/permission-revoke-stops-process-wrong` fails with `ASSERTION_FAILED`.
  - `storage-revoke-stops-process` reports `GUEST_EXITED` as expected (`expectation: non_pass`, pinned failure).
  - `negative/storage-revoke-stops-process-wrong` fails pinned with `ASSERTION_FAILED`.
  - `storage-all-files-granted` and updated `storage-all-files-settings` pass.
- Tests: `art_run cargo test -p acos-services --test appops_checks` passed 10/10.

### 3. Permission state across reset and clear (`7860a871d`)

- Cause: `reset` task relaunch lost permission state embedded in the session, and clearing scopes removed runtime grants differently from stock `pm clear`.
- Fix: the permission store attaches a persisted state file under session app-data. Task reset keeps that file. Clearing scopes removes runtime permission entries while keeping special app-op mode and the other-package all-files set.
- Scenario: `storage-reset-scopes` positive and `negative/storage-reset-scopes-wrong` pass.
- Test: `art_run cargo test -p acos-cli --bin acos reset_scope_task_preserves_app_data_and_clearing_scopes_remove_it` passed 1/1.
- Docs: `docs/AGENT_API.md` and `docs/AGENT_GUIDE.md` updated; doc tests and layout check passed at final HEAD.

### 4. Unitto white bottom strip (`1ffc3d248`)

- Root cause: the measured reference `fixtures/reference/hello-views/art-api34-x86_64/display.txt` sets the navigation-bar `InsetsSource id=fc050001` to `flags=SUPPRESS_SCRIM`. ACOS built the source with `flags=0`, so `DecorView` painted `SCRIM_LIGHT=0xE6FFFFFF` over Unitto background `(239,237,241)`, producing `(253,253,254)` in the bottom strip.
- Fix: add `InsetsSource::FLAG_SUPPRESS_SCRIM = 1` in `crates/acos-wm/src/codec.rs` and set it on the navigation-bar source in `reference_insets_state` in `crates/acos-wm/src/wms.rs`. Update the codec golden test.
- Scenario fixture: `insets-probe` now uses transparent bars, `setNavigationBarContrastEnforced(true)`, and background `(239,237,241)`.
- New scenario: `scenarios/w7-nav-bar-scrim.yaml` asserts rows `y=2337..2400` (1080x63) hash `97f9c386...`; `scenarios/negative/w7-nav-bar-scrim-wrong.yaml` asserts the old scrim hash `e333a536...`.
- Live results:
  - Unitto reproduction: bottom rows 2337–2399 are all `(239,237,241)`; the white strip is gone.
  - `release_scenarios w7-nav-bar-scrim`: `total=2 passed=1 pinned_failed=1 failed=0 false_pass=0 expectation_mismatch=0`; positive passes, negative fails pinned with `ASSERTION_FAILED`.
- Tests: `art_run cargo test -p acos-wm --test codec_golden --lib` passed 10 codec tests and 92 lib tests.
- Existing hash survey: all 570 scenario YAML files were parsed. There are 109 `assert_region` and 1 `assert_screenshot` pixel assertions. None of their regions overlaps `y=2337..2400`, the changed navigation-bar rows. T03 `equals_png` covers only the top, and `sysui10`/`sysui11` cover only the top 128 px status bar. Therefore **no existing full-frame-hash scenario changes**; the list of affected existing hashes is empty. The new `w7-nav-bar-scrim` pins the changed strip directly.

### 5. Storage benchmark and listing waste (`671307356`)

- Measurement fixture: `fixtures/apps/storage-bench` runs one 200 MB sequential write/read (64 KiB streams, 3 rounds, median reported) and one 5,000-file `File.list()` on `/sdcard/Download/storage-bench` (FUSE) and private `getFilesDir()/bench` (direct). The scenario requires both locations to report `files=5000 bytes=209715200`.
- Obvious waste found: `SharedStorage::list` called SQLite `row_at` once per file when the caller lacked full visibility, so a 5,000-file listing did 5,000 row queries.
- Fix: add `SharedStorage::visibility_rows(rel)` in `shared_storage/index.rs` (one `WHERE relative_path = ?1` query for the directory) and build one visible-name set per listing in `shared_storage/paths.rs`. Direct-child, caller readability, ownership, and pending rules are unchanged.
- Test: new `list_uses_direct_children_and_filters_by_caller` in `shared_storage/tests.rs`; `art_run cargo test -p acos-services --lib shared_storage` passed 10/10.

#### Measurements

All timings are milliseconds; 3 rounds per run. Shared storage uses FUSE; private storage uses direct app files. Values are medians from the scenario summaries.

| Run | Location | Write 200 MB | Read 200 MB | List 5,000 | Create 5,000 |
|---|---|---:|---:|---:|---:|
| Baseline (before fix), 2 runs | private | 60 (range 60–585; one host-writeback outlier) | 7 | 1 | 32–47 |
| Baseline (before fix), 2 runs | shared `/sdcard` | 73–74 | 57–60 | 28–32 (median 29) | 3472–3491 |
| After fix, 3 runs | private | 58–70 typical (range 58–438; one host-writeback outlier) | 6–7 | 1 | 32–47 |
| After fix, 3 runs | shared `/sdcard` | 72–77 | 59–83 (medians ~59–61; one 83 outlier) | 4 (all 3 runs) | 3407–3726 |

- Shared 5,000-file listing dropped from median 29 ms to 4 ms (about 7.3x faster). Private listing stayed at 1 ms.
- Shared 200 MB write and read remain roughly 72–77 ms and 59–61 ms; private read is 6–7 ms. Shared listing is now within 3 ms of private.
- Private write occasionally spikes (438–585 ms) from host writeback activity; this is an environment outlier, not a code regression.
- Live scenarios at final HEAD:
  - `release_scenarios storage-bench` (positive + negative) passed: `total=2 passed=1 pinned_failed=1 failed=0 false_pass=0 expectation_mismatch=0`. The negative asserts a wrong byte count and fails pinned with `ASSERTION_FAILED`.
  - All 22 storage follow-up scenario runs passed their expectations across the three batches: normal positive paths pass, revoke positive paths report `GUEST_EXITED` as expected (`non_pass`, pinned failure), and negative twins fail pinned with `ASSERTION_FAILED`. Coverage includes `storage-paths-own/other`, `storage-download-roundtrip`, `storage-all-files-granted/settings`, `storage-reset-scopes`, `storage-revoke-stops-process`, `storage-empty-music`, `storage-picker-family`, and `storage-second-app-refused`.

## Files changed

Key files:

- `crates/acos-services/src/atms.rs`, `crates/acos-services/tests/sysui4_result_ordering.rs`
- `crates/acos-art/src/launch.rs`, `crates/acos-cli/src/engine/art.rs`, `crates/acos-services/src/permissions.rs`, `crates/acos-services/src/modules/permissions.rs`
- `scenarios/permission-revoke-stops-process.yaml`, `scenarios/storage-revoke-stops-process.yaml`, `scenarios/storage-reset-scopes.yaml`, and their negatives
- `crates/acos-wm/src/codec.rs`, `crates/acos-wm/src/wms.rs`, `crates/acos-wm/tests/codec_golden.rs`, `fixtures/apps/insets-probe/.../MainActivity.java`, `scenarios/w7-nav-bar-scrim.yaml`, `scenarios/negative/w7-nav-bar-scrim-wrong.yaml`
- `crates/acos-services/src/shared_storage/index.rs`, `paths.rs`, `tests.rs`
- `fixtures/apps/storage-bench/`, `scenarios/storage-bench.yaml`, `scenarios/negative/storage-bench-wrong.yaml`, `tools/build/build-apps.sh`
- `docs/AGENT_API.md`, `docs/AGENT_GUIDE.md`

## Not run

- Full tier-2 suite and all 570 scenarios were not re-run; only the targeted scenarios above and the cited unit tests were run.
- No live scenario was added or run for item 1; it is covered by its Rust test.
- Unitto was not swept beyond the bottom-strip reproduction; no full downstream app sweep was run.
- The benchmark does not run filesystem-level `fsync` or direct I/O; it measures the Java stream and listing behavior only.

## Remaining risks

- Removing the navigation-bar contrast scrim matches the measured reference source. Any downstream app or new pixel test that expects a white scrim at the bottom will change. No existing scenario in this repo overlaps those rows.
- The benchmark runs on a shared host; private write and one shared read had writeback/cache outliers. Medians are reported, but single-run absolute numbers can vary with host I/O.
- Listing batching changes query count, not directory walk cost. Very large directories still pay one SQLite query plus `read_dir`; no further optimization was requested.

## Cost when unused

- Item 4 adds one constant flag to existing window-manager inset state; no new thread, service, or daemon.
- Item 5 adds no runtime daemon or background work. `visibility_rows` runs only during a shared-storage listing and replaces per-file queries with one query, so cost is lower than before. The new `storage-bench` fixture is built by `tools/build/build-apps.sh` with the other fixture APKs, which adds a small build/APK footprint; its benchmark runs only when the scenario launches it.
