# V090-W3 — taps on animated screens

| Item | Change | Result |
|---|---|---|
| 1. Fresh target resolution | `point_for` resolves selectors on `fresh_input_tree()` for `strict`, `content` and `fast`; reply timing carries `resolve_kind`, `resolve_ms`, `resolve_age_ms`; post-action settle stays per requested mode | pass |
| 2. Strict TIMEOUT diagnostics | Guest settle JSON carries `infinite_animators`, `active_view_animations`, `changing_regions`; timeout error details expose all three and hint suggests `settle: content` or `animations: off`; strict semantics unchanged | pass |
| 3. Docs | `docs/AGENT_GUIDE.md` animated-screen recipe (strict vs content vs fast vs animations:off); `docs/AGENT_API.md` timing fields and fresh-resolution note | pass |
| Probe fixture | `fixtures/apps/anim-hw-probe` cherry-picked and trimmed to looping animations only (no HARDWARE bits); added to `tools/build/build-apps.sh` | pass |
| Acceptance scenarios | positive fast-tap, non-pass strict-timeout, negative wrong-text twin | pass |

Branch: `v090/w3-animated-taps` (based on `origin/release/0.9.0`).

## Implementation notes

- **Target resolution.** `EngineBackend::point_for` now always calls `ArtSession::fresh_input_tree()`; there is no strict/resolution traversal before acting. `fresh_input_tree` records a resolution record (`fresh-fast`, elapsed ms, sample timestamp) and `input_command` converts it into `InputTiming::{resolve_kind,resolve_ms,resolve_age_ms}`. The verify/scenario paths use fresh-fast for every settle mode and keep the requested post-action settle (`strict`/`content`/`fast`). The live session selector tap/long-press path records `bound-cache` resolution timing without adding a second traversal (keeps M8 fast-tap latency). `tap_text` records its bound resolution timing. Not-found and off-screen selector errors are unchanged.
- **Guest diagnostics.** `LaunchMain.SettleSignals` collects running `AnimationHandler` callbacks (`infinite_animators`), active view animations (`active_view_animations`: view animation / ViewPropertyAnimator / LayoutTransition) and dirty/animating view regions (`changing_regions`). These arrays are appended to every probe settle JSON; `acos-art` parses them into `ProbeSample` and inserts them into tree-timeout and input-timeout `settle` blocks. The host `settle_timeout_error` and MCP `settle_timeout_envelope` copy them into error `details` and keep the hint naming `settle: content` and `animations: off`. Verdict semantics are unchanged (TIMEOUT stays TIMEOUT).
- **Fixture.** `anim-hw-probe` keeps the looping shimmer (`ValueAnimator` infinite reverse), blink, progress, ticks and `tap_target`/`tap_result` controls. Package `dev.acos.fixtures.animhwprobe`, label `Anim Probe`.

## Acceptance evidence (release build)

Fast tap on shimmering screen (`scenarios/anim-hw-probe-fast-tap.yaml`): pass; tap step duration 41 ms median across 3 fresh release runs (41, 41, 41 ms; 1st run 43 ms); post-tap tree changed `taps: 0 -> taps: 1` and `state_change` assertion saw both tree and screenshot changed. Raw run artifacts under untracked `out/anim-hw-probe-fast-tap`, logs under `.cache/w3-fast-*.log`.

Strict tap on the same screen (`scenarios/anim-hw-probe-strict-timeout.yaml`): non_pass as designed, `TIMEOUT` at the tap step. Error details contained `infinite_animators: ["ValueAnimator dur=800 repeat=INFINITE"]`, `active_view_animations: []`, `changing_regions: ["[21,788][546,955]"]`; hint named `settle: content` and `animations: off`.

Negative twin (`scenarios/negative/anim-hw-probe-wrong-text.yaml`): `expectation: fail`, observed `ASSERTION_FAILED` (`expected text exactly "taps: 99", got text "taps: 1"`).

## Regression scenarios (release `acos verify --engine art`)

| scenario | result |
|---|---|
| `scenarios/counter.yaml` | pass |
| `scenarios/text-clear.yaml` | pass |
| `scenarios/theme-backstack.yaml` | pass |
| `scenarios/record-counter.yaml` | pass |
| `scenarios/covered-screens.yaml` | pass |
| `scenarios/long-press.yaml` | pass |

(`touch-probe.apk` was rebuilt locally from current fixture source because the copied build artifact predated the `longclick` fixture controls; no fixture binary is committed.)

## Unit, doc and layout checks

| check | result |
|---|---|
| `cargo test -p acos-cli --bin acos` | 420 passed |
| `cargo test -p acos-art --lib` | 282 passed, 1 ignored |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | 1 + 4 + 14 passed |
| `tools/verify/check-layout.sh` | ok |

Unit coverage added: all three settle modes resolve `tap`/`long_press` on one fresh traversal; strict timeout details expose diagnostics and hint; `compact_timing` preserves resolve fields; `InputTiming::to_json` reports resolve kind/ms/age.

## Not done / notes

- No live `acos serve` daemon client smoke was run; the new timing fields are covered by unit tests (`InputTiming::to_json`, `compact_timing`) and the verify-path resolution behavior is covered by unit + acceptance scenarios.
- No binaries, run output, or `.cache/target` are committed.
