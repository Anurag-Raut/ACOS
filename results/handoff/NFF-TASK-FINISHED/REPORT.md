# NFF-TASK-FINISHED: `NO_FRESH_FRAME` after the last window closes is a non-retryable failure

## Problem
When an input (for example `key: back`, `settle: content`) removes the app's last window, the step's evidence already says `handled_evidence.source = host_window_removed`. The content settle then has no frame to bind and ACOS answered `NO_FRESH_FRAME` as class `infra_timeout`, `retryable: true`. A retry can never help: the app closed itself. Real case: `scenarios/hello-views.yaml` step 23 on main.

## Decision A1 (owner-approved)
- The code stays `NO_FRESH_FRAME`; the step still fails (`status: error`).
- When the missing frame follows an input whose delivered window the host removed and the following traversal shows an empty window forest: class `assertion`, `retryable: false`, `details.task_finished: true`, `details.handled_source: host_window_removed`, hint "the app's last window closed after this input (host_window_removed); nothing is drawn after that ... use a `back: {}` / window-gone step or assert the app finished".
- Every other `NO_FRESH_FRAME` is unchanged (`infra_timeout`, retryable).

## Design
No new code, no new `ErrorClass`. `ProtocolError` already carried class/retryable/hint per instance, so:
- `acos-protocol`: `with_class`, `with_retryable`, `ProtocolError::no_frame_after_task_finished`, `TASK_FINISHED_DETAIL`, `NO_FRAME_TASK_FINISHED_HINT`; deserialization restores `class` from the code, except for `NO_FRESH_FRAME` with `details.task_finished: true` (assertion, non-retryable). Schemas regenerated (doc comments only).
- `acos-cli` engine/art.rs: `content_settle_after_input` marks the failing traversal when the last input was delivered with `window_removed` and the cached tree has no windows.
- `acos-verify` `BackendError::to_protocol_error` maps the marked error to the new classification.
- `acos-cli` engine/serve.rs `art_error` keeps class/retryable for the marked case (live `acos_key`/`acos_tap`).
- Docs: AGENT_GUIDE error playbook, AGENT_API, ERROR_CODES, mcp help.rs playbook text.

## End to end (live ART)
`scenarios/hello-views.yaml` from main, unchanged (still stale), step 23:
before `class=infra_timeout retryable=true` -> after `class=assertion retryable=false`, hint above, `details.task_finished=true`; still exit 1 / `status: error`. `counter` and `back-layers-ime` pass. `multi-activity` fails exactly as on main (stale IME scenario, unrelated).

## Tests
New unit tests in acos-protocol, acos-verify (backend + executor), acos-cli (failure, serve, and an `ArtSession` test against a fake guest for both the marked and the plain case).
`cargo test --no-fail-fast -p acos-cli -p acos-protocol -p acos-verify`: 889 passed, 2 failed (environment: zygote `peer.sock` path length in the worktree, provenance test with a symlinked TMPDIR; the latter passes with a real path), 27 ignored. acos-mcp docs/guide/documentation_args, acos-services modules_doc, `tools/verify/check-layout.sh`: pass. `cargo test -p acos-mcp --lib`: 1 environment failure (`paths::tests::acos_home_wins_over_the_checkout`).


## Review follow-up

- MCP `envelope_from_cli_value` (`acos-mcp/src/backend.rs`) now deserializes the CLI `/error` as a `ProtocolError` (fallback to the old rebuild for an unknown code), so `acos_verify` over MCP carries the CLI class, retryable and hint. Regression test `cli_error_envelope_keeps_the_task_finished_classification`.
- The marker is only set when a traversal taken after the input was sent bound the cached tree (`trees_bound > trees_bound_at_input`) and that tree has no windows and no nodes. A window removal over a live activity, or a stale pre-input cache, stays `infra_timeout` and retryable.
- `ProtocolError` deserialization ignores a wire `class` (an unknown class string no longer fails) and only refines `NO_FRESH_FRAME` carrying `details.task_finished: true`.
- `details.handled_source` is derived with `acos_protocol::ui::handled_source` from the last input delivery.
- Doc comments, schemas and `docs/ERROR_CODES.md` state the one exception.
- Live `hello-views` step 23 is marked through the CLI (`acos verify --json`) and through the MCP server `acos_verify`.
