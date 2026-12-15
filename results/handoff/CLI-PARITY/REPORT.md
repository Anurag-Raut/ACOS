# CLI-PARITY — CLI and MCP parity (v0.8.0 PR9)

Branch: `v080/cli-parity` (based on `origin/release/0.8.0`, with
`origin/v080/settle-input` merged for `session swipe`/settle work and
`origin/release/0.8.0` merged again after it gained webview-settings and
settle-input).
No PR opened. One report for the whole task.

## Summary

| Item | What changed | Verification |
|---|---|---|
| D1 tap index/bounds | `acos session tap --index/--bounds`; MCP `acos_tap {index,bounds}`; selector parsing and scenario tap target resolution honour both | CLI forwarding test + live `tap-duplicate-bounds` scenario |
| D2 scroll parity | `acos session scroll` shares `session swipe` flags (`--session`, `--settle`, `--settle-timeout-ms`, direction/from/to, fling) | CLI forwarding test |
| D3 secrets + net | `acos_text {from_file}` and `session text --from-file` read UTF-8 under allowed roots and never echo the secret; `acos session net offline|online|status|delay|hostport`; MCP `acos_net` reaches a CLI-owned session through the shared daemon | Fake-ART integration test greps reply, session artifacts and logcat; CLI net test; MCP shared-daemon test |
| D4 numeric keys | Numeric CLI codes are sent as JSON integers; serve also accepts numeric strings; help/errors list accepted names | CLI forwarding test; error text updated |
| D5 clear | `acos_text {clear}` and `session text --clear` clear via the real InputConnection (select all, then delete), including clear-only; `acos_action` still rejects `clear` | Live `text-clear` scenario + negative twin; fake-ART test sees `clear_text` |
| D6 no daemon | `acos observe --session … --tree` with no daemon returns `SESSION_NOT_FOUND`, `details.reason=daemon_not_running` and `details.socket` | CLI integration test |
| D7 keep detach | `launch --keep` starts its daemon in a new session and returns `kept:true`, `daemon_pid`, `socket` | Process-group kill test; metadata test |
| D9 serve detach | `acos serve --detach` (setsid, log in runtime dir, prints pid/socket, exits) | Integration test starts detached daemon and lists sessions |

## Details

### Input (D1, D2, D4, D5)

- `selector_of` now parses `bounds` as `[left,top][right,bottom]` with a
  structured `INVALID_ARGUMENT` on bad input, and keeps `index` ANDed with the
  other fields. Scenario tap target resolution now honours `index`/`bounds`
  instead of always taking the first text match.
- `SessionCommand::Scroll` reuses `SessionSwipeArgs`; no second swipe verb was
  added.
- Numeric key strings are converted at the CLI boundary; `serve` also accepts a
  numeric string for MCP callers. Both errors now name every accepted symbolic
  key.
- Clear is a new `clear_text` guest command. `LaunchMain.java` runs
  `InputConnection.performContextMenuAction(android.R.id.selectAll)` then
  `commitText("", 1)` on the focused editor. The host settles it like any input
  and reports `INPUT_NOT_HANDLED` when no editable focus exists. The scenario
  `type: {clear: true}` path uses the same command.

### Secrets and network (D3)

- `acos_mcp::safety::read_text_file` validates against canonical allowed roots,
  rejects non-files/oversized/non-UTF-8 files, and is used by the ART engine and
  the legacy MCP text path.
- A from-file text forces masking: the target reports `masked: true`,
  `text_masked: true`, `chars` and a reason, with no `node` text and no
  `changes` diff. `observe.tree` attachment is skipped for it, so the secret is
  not written into a session tree artifact.
- `SessionBackend` now checks the shared daemon for an explicit `acos_net`
  session id when no external daemon is configured; if the shared daemon lists
  that session, the call is served there.

### Daemon lifecycle (D6, D7, D9)

- `start_daemon` and the new `serve --detach` path call `setsid()` in
  `pre_exec`; the detached serve redirects stdout/stderr to
  `<runtime-dir>/serve.log`.
- `launch --keep` annotates a successful launch result with `kept`, `daemon_pid`
  (from the hello identity) and `socket`.
- With no daemon listening (and `ACOS_NO_DAEMON` unset), top-level observe
  reports the missing session/socket instead of a stateless `not_ready` tree.

## Tests run

| Test | Result |
|---|---|
| `cargo test -p acos-cli --bin acos` (379 tests) | pass |
| `cargo test -p acos-cli --test cli_parity` (11 tests) | pass |
| `cargo test -p acos-cli --test v060_input_settle` (10 passed, 3 ignored live) | pass |
| `cargo test -p acos-mcp --lib` (106 tests) | pass |
| `cargo test -p acos-mcp --test art_default` (8 tests) | pass |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | pass |
| `scenarios/tap-duplicate-bounds.yaml` (live ART) | pass |
| `scenarios/negative/tap-duplicate-bounds-wrong.yaml` | fail as expected (`INPUT_NOT_HANDLED`) |
| `scenarios/text-clear.yaml` (live ART) | pass |
| `scenarios/negative/text-clear-still-old.yaml` | fail as expected (`ASSERTION_FAILED`) |
| `scenarios/counter.yaml` | pass |
| `scenarios/long-press.yaml` and `negative/swipe-noop-expect-change.yaml` | pass / expected `ASSERTION_FAILED` |
| `net-check.yaml`, `net-check-offline.yaml`, `net-network-off.yaml`, `net-network-offline.yaml`, `net-network-real.yaml` | pass |

## Notes / not done

- The live duplicate-label scenario uses exact `bounds` (the scenario selector
  model's `index` also works after the target-resolution fix; the CLI/MCP
  forwarding tests cover `--index`).
- `acos_action {type, clear}` remains rejected on purpose, as requested.
- No PR opened; branch pushed for the release lead to merge.
