# V012 text boxes for long `TextView`s

## Summary

| Item | Result | Evidence |
|---|---|---|
| Paragraph boxes | Done | A `TextView` with 2 or more paragraphs gets one child box per paragraph, split by newline with empty parts ignored. |
| Link boxes | Done | Each `ClickableSpan` or `URLSpan` gets one box per line it uses, with its text and, for `URLSpan`, its URL. |
| Geometry | Done | Boxes come from the real `android.text.Layout` (lines, scroll, padding, gravity, RTL) and are clipped to the visible part. No `Layout` gives no child boxes. |
| Hit order | Done | Link boxes are above paragraph boxes; paragraph boxes are above the `TextView` box. The `TextView` stays selectable where no child covers it. |
| Annotate mode | Done | ACOS Annotate picks the same link and paragraph boxes. |
| Cost rule | Done | The extra guest work runs only for the live view `/api/tree` request (`text_boxes: true`). Normal `acos observe` and MCP `acos_observe_tree` output has no `text_boxes`. |
| Caps | Done | At most 64 paragraph boxes and 64 link boxes per `TextView`, enforced in the guest and host parser. |
| Password views | Done | Password nodes never get `text_boxes` in the tree, DOM, or `/api/tree`. |
| Compose texts | Limit | Compose semantics have no `android.text.Layout`, so they get no child boxes. |
| Fixture | Done | `fixtures/apps/text-input` has `LongTextActivity`: 3 paragraphs (English, English with 2 links, Arabic RTL), first link over 2 lines, scrolled to the end. |
| Real Chromium check | Pass | 79 `elementsFromPoint` checks on 6 boxes, max sample-to-box gap 0 px, DOM geometry within 1 display px. Annotate picked the link with its URL. |

## Implementation

- Protocol: `TextLayoutBox` and `UiNode.text_boxes` in `crates/acos-protocol/src/ui.rs`.
- Guest: `LaunchMain.java` extracts paragraph and link boxes from `TextView.getLayout()`. It uses line bounds, `getSelectionPath` and `computeBounds`, line visible ends, `compoundPaddingLeft`, `getTotalPaddingTop()`, scroll offsets, and the ancestor clip. It handles RTL and caps both box kinds.
- Probe protocol: one-shot `PROBE LAYOUTS` and `PROBE RESET LAYOUTS` control lines, with a top-level `text_layouts` flag in the probe snapshot. The fast tree path waits and retries for layouts only when requested.
- Host: `acos-cli` parses and caps boxes, emits them only from the full node JSON path when non-empty, and drops them on password nodes. The live view hub adds `text_boxes: true` only to its own `acos_observe_tree` request and removes boxes on password nodes during redaction.
- Page: `view/page.rs` flattens synthetic boxes into the mirror tree with stable keys, inherited class/id/window/activity/package, `role="paragraph"` or `role="link"`, `data-kind`, `data-url`, URL in `aria-label`, and link/paragraph/TextView z-order. Synthetic boxes are excluded from button-label gathering.
- Fixture: `LongTextActivity`, `res/layout/long_text.xml`, manifest activity entry, and `ACTION_LONG_TEXT` routing from `MainActivity`.

## Real headless Chromium check

The fixture session ran at 1080x2400 with `ACTION_LONG_TEXT`. `/api/tree` returned 6 boxes:

| Kind | Bounds | Text / URL |
|---|---|---|
| paragraph | `[53,275][1013,405]` | Paragraph one (clipped at top after scroll) |
| paragraph | `[53,487][1017,1553]` | Paragraph two with both links |
| paragraph | `[121,1635][1027,2284]` | Arabic RTL paragraph |
| link | `[53,651][910,733]` | `https://example.com/notes/text-boxes` (line 1) |
| link | `[53,733][346,801]` | `https://example.com/notes/text-boxes` (line 2) |
| link | `[325,815][701,883]` | `Live view docs` -> `https://example.com/live-view` |

Results:

- 79 `document.elementsFromPoint` samples returned the expected box.
- Max sample-to-box edge gap was 0 px on the screenshot.
- DOM geometry matched display bounds within 1 display px.
- At a link point, the stack had the link above its paragraph; the `TextView` gap point selected the `TextView`.
- Annotate picked the link box `[53,651][910,733]` with URL `https://example.com/notes/text-boxes`.
- Normal `acos observe --tree --full --json` had no `text_boxes` for both `text-input` and `counter`.
- MCP `acos_observe_tree` returned no `text_boxes` for both sessions.

## Tests

| Check | Result |
|---|---|
| `cargo test -p acos-cli` (full run) | 42 suites: 632 passed, 6 failed, 32 ignored. |
| `cargo test -p acos-cli --test negative_verify` after `build-negative-apps.sh` | 1 passed (fixes `broken_fixtures_never_false_pass`). |
| `cargo test -p acos-cli --test w_jdwp` after `cargo build -p acos-netd` | 1 passed (fixes `jdb_breaks_prints_steps_resumes_and_release_build_is_refused`). |
| Remaining `acos-cli` failures | 4 external prerequisites: 3 tests need testlab APKs from `tools/build/build-instrumented-tests.sh`; 1 test needs `ACOS_S8_LIVE_HOSTILE=1`. |
| `cargo test -p acos-cli --bin acos` | 479 passed, 0 failed, including the 3 new text-box tests. |
| `cargo test -p acos-mcp` | 22 suites: 202 passed, 2 failed, 2 ignored. Both failures need unbuilt Flutter/RN fixture apps (`flutter_launch_observe_tap_round_trip`, `rn_launch_observe_tree_tap_round_trip`). |
| `cargo test -p acos-art -- --test-threads=1` with `ACOS_CLEANUP_TEST_DIR=/dev/shm/v012tb` | 22 suites: 457 passed, 0 failed, 1 ignored. |
| `acos-art` cleanup tests without the override | Long worktree path fails `the_scratch_root_leaves_room_for_the_run_sockets` and `log_spam_keeps_the_launcher_peak_rss_under_256_mib` (`sun_path` 116 bytes, limit 107). The short `ACOS_CLEANUP_TEST_DIR` makes all cleanup tests pass. |
| Doc checks | `acos-mcp` docs 1, guide 4, documentation_args 14; `acos-services` modules_doc 2. All passed. |
| `tools/verify/check-layout.sh` | Pass. |
| `python3 tools/verify/check-private.py`, `--staged` | Pass. |

New tests:

- `view::page::tests::mirror_text_boxes_flatten_hit_test_dom_and_annotate`
- `view::hub::tests::observe_tree_requests_text_boxes_and_redacts_password_nodes`
- `engine::tests::ui_tree_parses_text_boxes_caps_them_and_drops_password_boxes`

## Commits

Branch `v0120/text-boxes`, base `ac98f02b1`.

- `e18b7ae09` feat(view): add paragraph and link text boxes
- Final report commit: this file.
