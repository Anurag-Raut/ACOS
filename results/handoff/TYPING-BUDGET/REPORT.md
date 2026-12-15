# TYPING-BUDGET — v0.8.0 PR2 (typing + budget honesty)

Branch: `v080/typing-budget` (task `TYPING-BUDGET`).

## Summary

| Item | Fix | Status |
|---|---|---|
| B2 false green | Typing with no focused node, a complete non-empty ack list and every ack unhandled now fails `INPUT_NOT_HANDLED` with `details.reason: "no_focused_field"`, `acks`, `focused_node` (or null), `no_focused_editor`, target/settle and a tap-field-first hint. Focus is read from the fresh post-action tree; `no_focused_editor` from commitText fails even when a non-editable view holds focus. Partial unhandled sets keep today's result. Empty `text` is `INVALID_ARGUMENT`. Applied to `acos_text`, `acos_action` type, CLI `session text` daemon route and scenario `type` steps. | done |
| B4 zero budgets | `base.budget` (`wall_ms`, `memory_mib`, `cpu_ms`) and top-level `settle_timeout_ms` reject `0`, negative and non-integer values with `INVALID_ARGUMENT` naming the field before the gate/backend starts (covers RN/Flutter/native fallbacks). Serve/CLI/scenario validation check the same rules; TIMEOUT messages print the configured budget; `Instant + wall_ms` uses `checked_add`. | done |
| Review follow-ups | Removed duplicate serve focus helper; `acos_action` type rejects `selector`/`clear` on ART and handles null selector on the frozen path; added fresh-tree serve unit test, executor `InputAction::Type` unit test, and configured-budget timeout unit test. | done |

## Files changed

- `crates/acos-protocol/src/error.rs`: broadened `INPUT_NOT_HANDLED` hint to cover both `expect_handled` and no-focused-field typing.
- `crates/acos-protocol/src/identity.rs`: `ResourceBudget::from_json` strict positive-integer validation + unit tests.
- `crates/acos-protocol/src/ui.rs`: shared `focused_input_node`.
- `crates/acos-protocol/src/scenario.rs`: zero `settle_timeout_ms` validation for launch/tap/type/key/reset + unit test.
- `crates/acos-verify/src/backend.rs`: shared `unhandled_without_focus` / `unhandled_without_focus_error` + unit tests.
- `crates/acos-verify/src/executor.rs`: scenario `type` step fails `INPUT_NOT_HANDLED` before frame assertions when the rule holds.
- `crates/acos-cli/src/engine/serve.rs`: `type_text` rule, `acos_action` `type` kind, strict fallible `settle_timeout_ms` parsing + unit test.
- `crates/acos-cli/src/session.rs`: CLI `session` settle timeout accepts 1..=600000 only.
- `crates/acos-cli/tests/v060_input_settle.rs`: mock-daemon test for `acos_text` and `acos_action` type no-focus, partial-ack pass, zero settle timeout.
- `crates/acos-mcp/src/server.rs`: budget validation before gate/backend + `INVALID_ARGUMENT` envelope.
- `crates/acos-mcp/src/session_backend.rs`: frozen-VM `acos_action` type/text arm.
- `crates/acos-mcp/src/descriptors.rs`: `acos_text` description updated for `INPUT_NOT_HANDLED`.
- `crates/acos-mcp/tests/protocol.rs`, `crates/acos-mcp/tests/e2e.rs`: budget rejection tests (including real `acos-mcp` stdio).
- `scenarios/type-after-focus.yaml`, `scenarios/negative/type-no-focus.yaml`, `scenarios/negative/type-no-editor.yaml`: positive tap-then-type, negative no-focus control and negative non-editable-focus control, both pinned to `INPUT_NOT_HANDLED`.
- `docs/AGENT_GUIDE.md`, `docs/ERROR_CODES.md`, `docs/MCP.md`: behaviour and validation documented.

## Verification

| Check | Result |
|---|---|
| `cargo test -p acos-protocol --lib` | 107 passed |
| `cargo test -p acos-protocol --test schemas` | 2 passed |
| `cargo test -p acos-verify --lib` | 226 passed |
| `cargo test -p acos-cli --bin acos` | 347 passed |
| `cargo test -p acos-cli --test v060_input_settle unhandled_text_without_focus` | passed (stale focus, non-editable focus, empty text, selector/clear rejection) |
| `cargo test -p acos-mcp --lib` | 103 passed |
| `cargo test -p acos-mcp --test protocol --test e2e` | 21 + 1 passed (budget/settle/empty validation, real stdio) |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | all passed |
| `cargo test -p acos-services --test modules_doc` | 2 passed |
| `tools/verify/check-layout.sh` | ok |
| `acos verify --engine art scenarios/type-after-focus.yaml` | pass |
| `acos verify --engine art scenarios/negative/type-no-focus.yaml` | fail, `INPUT_NOT_HANDLED` pinned, reason `no_focused_field` |
| `acos verify --engine art scenarios/negative/type-no-editor.yaml` | fail, `INPUT_NOT_HANDLED` pinned, `no_focused_editor: true` |
| `acos verify --engine art scenarios/form-validation.yaml` | pass |
| `acos verify --engine art scenarios/counter.yaml` | pass |
| `acos verify --engine art scenarios/hello-views.yaml` | pass |
| `acos verify --engine art scenarios/w15-text-input.yaml` | pass |
| `acos verify --engine art scenarios/w16-text-input.yaml` | pass |
| `acos verify --engine art scenarios/w22-type-clear.yaml` | pass |

## Notes

- The frozen Rust VM `session.text` fallback already returns a structured non-pass `ELEMENT_NOT_FOUND` (`NoFocusedEditor`) before injecting when nothing is focused; the daemon/ART route now returns `INPUT_NOT_HANDLED` with delivery evidence.
- Scenario `type` with a focused field and handled acks (or partially handled acks) keeps its measured `pass` behaviour.
- Positive scenario run emitted `SCENARIO_ENGINE_MISMATCH` notes for legacy `native-preferred` metadata; the run itself passed.
