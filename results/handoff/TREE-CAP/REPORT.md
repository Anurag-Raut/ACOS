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
| Other consumers | audited | ART `observe`, `launch`, `reset`, input `observe`, CLI `observe`/`session observe` (added `--max-nodes`), MCP shaping (`shape_reply_tree`), RN/Flutter/native tree routes now use the same compact-then-cap rule. `UiTree` selectors/assertions keep operating on the full probe tree; `truncated` remains the guest-probe flag there. |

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

## Tests and evidence

| Test | Result |
|---|---|
| `cargo test -p acos-protocol --lib reply::tests` | pass (16) |
| `cargo test -p acos-cli --bin acos engine::serve::tests` | pass (57) |
| `cargo test -p acos-mcp --lib` | pass (102) |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | pass |
| `cargo test -p acos-services --test modules_doc` | pass |
| `cargo test -p acos-mcp --test compact_reply` | pass |
| `scenarios/tree-cap.yaml` (new fixture `tree-cap`: 120 non-text views before 3 visible text nodes) | pass |
| `scenarios/negative/tree-cap-wrong.yaml` (`expectation: fail`, `expect_error: ASSERTION_FAILED`) | fail as expected |
| `cargo test -p acos-cli --test tree_cap -- --ignored` (live ART max_nodes 1/2/full, artifact complete, negative: capped reply omits second node with `complete:false`/`truncated_by:"max_nodes"`) | pass |
| Regression `counter` | pass |
| Regression `form-validation` | pass |
| Regression `a11y-probe` | pass |
| Regression `multiwindow-split` | pass |
| Regression `mproc3-two-process` | pass |
| `tools/verify/check-layout.sh` | ok |

## Files changed

- `crates/acos-protocol/src/reply.rs`
- `crates/acos-protocol/src/commands.rs`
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
