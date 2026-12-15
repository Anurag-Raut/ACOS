# TREE-CAP: cap visible compact nodes after filtering (A1, A3, A4)

Branch: `v080/tree-cap`. Fixes v0.8.0 PR1 ("Tree cap"): A1, A3, A4 from
`.cache/feedback-triage/v1/VERDICTS.md`.

## Summary

| Item | Status | Change |
|---|---|---|
| A1 `max_nodes:60` returned 0 nodes with `status:pass` | fixed | Guest tree is serialized completely once, compacted to visible `text`/`content_desc` nodes, then `max_nodes` caps that compact list, then `cursor` pages it. |
| A3 transition-time trees looked truncated at low caps | fixed | Same root cause; `max_nodes` no longer burns the budget on structural wrappers. |
| A4 `max_nodes:1` returned 0 nodes with pass | fixed | `max_nodes:1` returns the first visible compact node. |
| Completeness / absence honesty | fixed | Reply carries `tree.complete`, `tree.truncated_by` (`"max_nodes"`/`"guest"`/`null`), `tree.guest_truncated`, `tree.max_nodes_truncated` (and result-level `tree_complete`/`tree_truncated_by`). Guest truncation is kept separate from the cap; the full `tree_path` artifact stays complete with the guest's own `truncated` flag. Empty complete compact trees remain valid for canvas/icon-only screens. |
| Other consumers | audited | ART `observe`, `launch`, `reset`, input `observe`, CLI `observe`/`session observe` (added `--max-nodes`), MCP shaping (`shape_reply_tree`), RN/Flutter/native tree routes now use the same compact-then-cap rule with default 2000. `UiTree` selectors/assertions keep operating on the full probe tree; `truncated` remains the guest-probe flag there. |

## Review fixes (Astra round)

| # | Finding | Fix |
|---|---|---|
| 1 | Stale schemas for `ObserveRequest.max_nodes` | Regenerated `crates/acos-protocol/schema/observe-request.json` and `commands.json` with `UPDATE_SCHEMA=1 cargo test -p acos-protocol --test schemas`; `schemas_are_up_to_date` passes. |
| 2 | Byte cap left `result.tree_next_cursor`/`tree_returned` stale after `shrink_tree_page` | `shrink_tree_page` now updates both tree-level and result-level `returned`/`next_cursor`. Test `byte_cap_keeps_result_tree_cursor_in_sync_across_every_page` follows the result-level cursor across all 200 rows with no gaps or repeats. |
| 3 | Oversized `full:true` replies truncated the raw tree while keeping `complete:true` with no cursor | `enforce_cap` converts a non-compact full tree into a real compact page before shrinking, with honest `complete`/`truncated_by` values and a `next_cursor`; the `tree_path` artifact stays complete. Test `oversized_full_tree_becomes_compact_page_with_cursor_and_complete_artifact` covers conversion, artifact completeness and paging the full tree through cursors. |
| 4 | CLI daemon routes outside ART ignored `--max-nodes` and did not echo it | Legacy daemon replies for `acos_observe_tree`/`acos_observe` are shaped once at the daemon boundary (`shape_legacy_tree_reply`) with max_nodes default 2000, cursor/full args, and echoed `max_nodes`/`tree_max_nodes`; MCP `shape_reply_tree` and CLI `prepare_reply` also default to 2000. Test `legacy_daemon_tree_reply_shapes_and_echoes_max_nodes` covers small cap, default 2000, full artifact and negative absence. |
| 5 | `acos_observe {tree:true,text:true,max_nodes:1}` text was uncapped | Text now renders from the same capped compact page via `compact_page_text`, with `text_node_count`/`text_next_cursor` matching the tree page. Unit test `compact_page_text_renders_the_capped_page_only` and integration coverage in `tree_cap.rs`. |
| 6 | Full clone of raw tree on the compact fast path | `render_compact_view` copies only compact metadata keys (`windows`, `text_available`, `node_budget`, `window_count`, `max_nodes`, `package`, `frame`) instead of cloning the whole `nodes` tree. Latency measured below. |
| 7 | YAML twins did not catch the max_nodes bug | `scenarios/tree-cap.yaml` and `scenarios/negative/tree-cap-wrong.yaml` now state they are fixture sanity checks; `crates/acos-cli/tests/tree_cap.rs` is the named regression gate. |
| 8 | Five internal `///` doc comments on non-schema structs | Removed in round 1; round 2 restored short public field docs required by `deny(missing_docs)` and removed `#[allow(missing_docs)]`. |

### Review round 2 fixes

| # | Finding | Fix |
|---|---|---|
| 1 | RN/Flutter array replies shaped twice across daemon → MCP | Added result-level `tree_shaped: true` once at every daemon boundary (`shape_result_tree` sets it; ART serve replies include it); `shape_result_tree` honours it before looking at `tree.compact`, so array pages are never reshaped. Test `daemon_shaped_array_tree_is_not_reshaped_by_mcp` pages all 100 array nodes and checks `max_nodes:1` preserves `complete:false`, `truncated_by:"max_nodes"` and `tree_path`. |
| 2 | Oversized `full:true` ignored `max_nodes` and lost honesty fields | `convert_full_tree_for_cap` now reuses `shape_compact_page` with the reply's original `max_nodes`, computing `max_nodes_truncated`/`truncated_by`/cursor correctly; byte cap checks after conversion before shrinking. Test covers `full:true` with `max_nodes:1` and `max_nodes:5`, complete artifact and honest fields. |
| 3 | Text/tree pagination diverged; RN and CLI text rendered raw tree | `shape_result_tree`, full-tree conversion and `shrink_tree_page` regenerate `result.text`, `text_node_count` and `text_next_cursor` from the final compact page. Legacy RN text and standalone CLI text now render from the compact page too. Test `text_is_regenerated_from_final_compact_page_after_shaping_and_shrink` verifies line count/text/cursor after shaping and after byte-cap shrinking. |
| 4 | Public docs suppressed | Restored short `///` field docs on `TreeShapeOptions` and `ShapedTree`; removed `#[allow(missing_docs)]`. |

### Review round 4 fixes

| # | Finding | Fix |
|---|---|---|
| 1 | Oversized RN/Flutter compact array pages falsely reported completion and skipped due cursor 0 | Added internal `tree_compact` / `tree_cursor` result markers alongside `tree_shaped`: compact arrays are no longer re-compacted, full arrays still convert with `max_nodes`; `tree_page_len` and `shrink_tree_page` now handle compact array pages using the original `tree_node_count` total and advancing `tree_cursor`/`tree_next_cursor` correctly. Regression `capped_shaped_array_page_shrinks_and_pages_all_nodes` uses 100 array nodes with 500-byte labels, goes through `enforce_cap(MAX_REPLY_BYTES)`, and pages all 100 (and 60 under `max_nodes:60`) with no gaps/repeats and honest completeness. |
| 2 | ART `result.node_count` stale after full-tree conversion | Both `tree_node_count` and existing `node_count` now update from the same capped total during conversion and shrinking; covered by `oversized_full_tree_respects_max_nodes_and_marks_incomplete` and live RefApp `full:true, max_nodes:1` (`node_count:1`, `tree_node_count:1`). |
| 3 | Text consistency: MCP string bound cut text; CLI `--full --text` mismatch | MCP `tool_result` now shrinks the compact page before string bounding (`shrink_tree_page_for_text_cap`), regenerating text/cursor; `/result/text` is exempt from string middle-cutting and page shrinks keep text lines aligned with tree nodes. `final_mcp_reply_shrinks_text_pages_and_strips_internal_markers` proves final serialized reply keeps `text` ≤ cap, line count == page nodes, cursor sync, no marker leak. CLI rejects `--full` with `--text` as `INVALID_ARGUMENT` in both `observe` and `session observe`, covered by unit test. |
| 4 | `tree_shaped` leaked to public replies | Added `strip_internal_reply_markers` removing `tree_shaped`, `tree_compact`, `tree_cursor`; called at final MCP `tool_result` and CLI `prepare_reply`/`print_json` boundary, leaving markers only on the daemon→client hop. Covered by reply and CLI tests plus RefApp `markers: []`. |

## RefApp Settings MCP repro (built `acos-mcp`, real ART)

Before (v0.7.0, from verdicts): Settings `acos_observe_tree {settle:"content", max_nodes:60}`
returned `status:pass`, `node_count:0`, `tree.nodes:[]`, `truncated:true`; `max_nodes:1`
also returned 0 nodes; omitted `max_nodes` returned 31 nodes.

After (this branch, same launch/onboarding/Settings flow):
`max_nodes:60` -> `status:pass`, `node_count:31`, `tree.returned:31`,
`truncated:false`, `tree_complete:true`, `tree_truncated_by:null`;
`max_nodes:1` -> `status:pass`, `node_count:1`, `tree.returned:1`,
`truncated:true`, `tree_complete:false`, `tree_truncated_by:"max_nodes"`,
first node `id:n25_`, `content_desc:"Settings"`, bounds `[58,188][1022,304]`;
omitted `max_nodes` -> 31 nodes, complete. The `tree_path` artifact held the
complete 327-node nested tree (`truncated:false`).

## Observe-tree latency before/after (clone fast-path fix)

Debug build (`cargo build -p acos-cli -p acos-art -p acos-mcp`), held `acos serve`
daemon over its Unix socket, `acos_observe_tree {settle:"fast", max_nodes:2000}`,
2 warm-up calls then 30 timed calls per tree; p50/p95 in ms include the guest
probe round trip. The ~2000-node case used a temporary 1913-node fixture
(1900 non-text views + 3 visible text nodes) removed after measurement.

| Tree | Raw nodes | Compact nodes | Before p50 / p95 | After p50 / p95 | Change p50 |
|---|---:|---:|---:|---:|---:|
| RefApp Settings | 327 | 31 | 80.27 / 82.41 | 78.30 / 79.07 | -2.4% |
| ~2000-node fixture | 1913 | 3 | 181.74 / 378.20 | 170.55 / 174.45 | -6.2% |

No regression observed; the debug-build end-to-end values are dominated by the
guest traversal (the 0.51 ms fast-tree figure in `results/metrics/README.md` is a
release benchmark), so treat these as same-profile before/after evidence only.

## Tests and evidence

| Test | Result |
|---|---|
| `cargo test -p acos-protocol` | pass (full crate incl. schemas and scenarios) |
| `cargo test -p acos-cli --bin acos` | pass (357) |
| `cargo test -p acos-verify --lib` | pass (224) |
| `cargo test -p acos-mcp --lib` | pass (105) |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args --test compact_reply` | pass |
| `ACOS_BIN=$PWD/.cache/target/debug/acos cargo test -p acos-mcp --test e2e` | pass |
| `acos observe --full --text --json` | `status:error`, `INVALID_ARGUMENT` as required |
| Full `cargo test -p acos-mcp` | lib + args/art_default/bounded/compact_reply/docs/documentation_args/e2e/fb5 pass; `flutter_session` blocked by missing `.cache/flutter-1` prereq in this worktree (environmental) |
| `cargo test -p acos-services --test modules_doc` | pass |
| `scenarios/tree-cap.yaml` (fixture sanity check, 120 non-text views before 3 visible text nodes) | pass |
| `scenarios/negative/tree-cap-wrong.yaml` (fixture sanity negative, `ASSERTION_FAILED`) | fail as expected |
| `tools/verify/check-layout.sh` | ok |
| Regression `counter` / `form-validation` / `a11y-probe` / `multiwindow-split` / `mproc3-two-process` | all pass |

### Regression gate for the max_nodes fix

The YAML twins are fixture sanity checks only; they run `acos verify` in-process
and would pass on the old buggy code. The regression gate is:

```sh
source tools/dev/agent-env.sh
export CARGO_TARGET_DIR=$PWD/.cache/target
env -u TMPDIR tools/art-runtime/run-exclusive.sh --task TREE-CAP-TEST -- \
  tools/guard/guarded.sh --mem 12G --time 900 -- \
  cargo test -p acos-cli --test tree_cap -- --ignored --test-threads=1
```

It boots real ART with `fixtures/build/apps/tree-cap.apk` and asserts
`max_nodes:1` returns exactly `First visible` with `tree_complete:false` /
`tree_truncated_by:"max_nodes"` and a complete full-tree artifact, `max_nodes:2`
returns the second visible node, `max_nodes=full_count` is complete, and
`acos_observe {tree:true,text:true,max_nodes:1}` renders only the capped page.

## Files changed

- `crates/acos-protocol/src/reply.rs`
- `crates/acos-protocol/src/lib.rs`
- `crates/acos-protocol/src/commands.rs`
- `crates/acos-protocol/schema/observe-request.json`
- `crates/acos-protocol/schema/commands.json`
- `crates/acos-cli/src/engine/serve.rs`
- `crates/acos-cli/src/session.rs`
- `crates/acos-cli/src/main.rs`
- `crates/acos-cli/tests/tree_cap.rs`
- `crates/acos-mcp/src/server.rs`
- `crates/acos-mcp/src/session_backend.rs`
- `crates/acos-mcp/src/descriptors.rs`
- `crates/acos-mcp/src/help.rs`
- `docs/AGENT_GUIDE.md`
- `docs/MCP.md` (regenerated tool block + prose)
- `fixtures/apps/tree-cap/*`
- `scenarios/tree-cap.yaml`
- `scenarios/negative/tree-cap-wrong.yaml`
- `tools/build/build-apps.sh`

## Not done / notes

- No new "empty tree on non-blank frame is unsettled" rule was added (canvas/icon-only screens are valid).
- Per updated finishing instruction: no PR opened; merged `origin/release/0.8.0` into the branch before pushing.
