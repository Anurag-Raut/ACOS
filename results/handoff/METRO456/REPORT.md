# METRO4/5/6: React Native dev-loop polish (redbox as data, dev menu without a shake, symbolication)

Branch `feat/tier1-metro-polish`. Plan: `docs/METRO_PLAN.md` §§ METRO4–6 (each step's outcome is recorded there).

## What landed

| step | surface | where |
|---|---|---|
| METRO4 | `JsError` / `BundleUnreachable` / `RnDevState` protocol types; `verdict.json` `rn` block; codes `JS_ERROR` (fail) and `BUNDLE_UNREACHABLE` (blocked, `host_guard`, retryable) | `crates/acos-protocol/src/{rn,error,verdict}.rs`, `schema/*.json` |
| METRO4 | `assert_js_error` step (`name`, `message`, `file`+`line`, `symbolicated`, `none`, `bundle_unreachable`, `since_previous_step`, `timeout_ms`) with validation | `crates/acos-protocol/src/scenario.rs`, `schema/scenario.json` |
| METRO4 | parser for React Native's report shapes (JSStackTrace.format, `Error.stack` + component stack, JSON redbox payload, Metro transform errors, the redbox dialog's texts) and the bundle-fetch failures | `crates/acos-verify/src/rn_errors.rs` |
| METRO4 | executor: wait + evaluate `assert_js_error` (logs plus the redbox tree when present); verdict `rn`; live `acos_logs` `rn` block | `crates/acos-verify/src/executor.rs`, `crates/acos-cli/src/engine/serve.rs` |
| METRO5 | `dev_server: {op: dev_menu}` (Metro `/message` `devMenu` after `getpeers`; no app connected = failure) | `crates/acos-verify/src/dev_server.rs` |
| METRO5 | `acos_service_ctl {module: react_native, op: reload \| dev_menu, args: {metro_port?}}`: a host-originated `<pkg>.RELOAD_APP_ACTION` broadcast (launcher peer op `rn_reload`; zero receivers = `UNSUPPORTED_RN`) and `KEYCODE_MENU` | `crates/acos-art/src/launch.rs`, `crates/acos-cli/src/engine/art.rs` |
| METRO5 | `debug_http_host`: `dev_server: {op: start, debug_http_host: true}` (before `launch`) or `ACOS_RN_DEBUG_HTTP_HOST` makes the launcher write RN's own preference before the guest boots (merge, XML-escaped); no `10.0.2.2` emulation | `crates/acos-art/src/rn_prefs.rs`, `crates/acos-cli/src/verify.rs` |
| METRO5 | `adb reverse` equivalent documented: `acos_net {action: hostport, port}` / `acos-netd hostport add PORT`, app dials `localhost:PORT` | `docs/AGENT_GUIDE.md` |
| METRO6 | symbolicator: Metro `POST /symbolicate` first, then `index.map` (VLQ source map v3), cached per map SHA-256 under `<artifacts>/source-maps/`; strict timeouts; honest `symbolicated: false` + reason | `crates/acos-verify/src/symbolicate.rs` |
| acceptance arm | `scenarios/metro-redbox.yaml` (runtime ReferenceError → assert error + App.js frame → fix → `none: true`) | passes live (see below) |

Zero cost when unused: the parser reads React Native tags only and runs on demand; symbolication runs only for an
unsymbolicated JS error; `debug_http_host` is written only when asked for; no new process or thread exists unless a
dev-loop step asks for it.

## Verification (this branch, 2026-11-28)

- `tools/verify/check-layout.sh`: ok.
- `cargo test -p acos-protocol` (with `ACOS_ALLOW_ART_SKIP=1`: the host has no built `a11y-names-probe.apk` /
  `rn-debug.apk`, so 76 scenario files are counted skips; `metro-redbox.yaml` was validated separately with
  `Scenario::from_yaml_str`): 102 + 10 + 9 + 7 + 3 + 3 + 2 pass. Schemas regenerated (`UPDATE_SCHEMA=1`).
- `cargo test -p acos-verify`: 147 lib (12 `rn_errors`, 6 `symbolicate` against a mock Metro, 3 new `dev_server`)
  + 49 `tests/scenarios.rs` (4 new METRO4 end-to-end) pass.
- `cargo test -p acos-mcp`: everything passes, including `docs`, `guide` and `documentation_args`. Seven tests
  failed first only because of a fixtures symlink outside the worktree (`UNSAFE_PATH`); they pass with a hard-linked
  copy.
- `cargo test -p acos-cli --bin acos` (the crate has no lib target): 276 pass (3 `zygote_host` tests need a short
  `TMPDIR` for AF_UNIX paths).
- `cargo test -p acos-art --lib rn_`: 5 pass (prefs write/merge/escape, `rn_reload` receiver count).
- `cargo clippy --no-deps -p acos-protocol -p acos-verify -p acos-cli -p acos-mcp -p acos-art --all-targets`: no
  warning on any line this branch adds.

## Not done / open

- Dev-build errors logged as `console.error(error)` get no frames (LogBox shows only a toast), and live `acos_logs`
  reads the log alone, so it reports name and message without frames for these errors.
- `throw 'text'`: the message and an empty name, no frames, `kind: soft`. LogBox shows `Unknown` and only React
  Native's own frames for it, so the dialog is not matched to the log line.
- The LogBox frames exist only while the dialog is open; a dismissed dialog leaves name and message.
- LogBox recognition is pinned to React Native 0.81.4's dialog; other versions are unverified. A native (not JS)
  dialog that puts an RN root view directly in its content and draws LogBox's exact texts would be read as LogBox.
- `console.error('text', error)` (extra arguments of the app's own) is not read.
- `react_native` control ops have unit coverage of their outcome logic only (no fake `ArtSession` harness exists).
- Indexed (`sections`) source maps are refused with a reason; Metro does not emit them for dev bundles.

## Second review round (PR #16, 9 threads)

- Source maps are bound to a bundle revision (renewed by every `dev_server` `start` and `edit`); an older error is
  never mapped by newer maps or sent to a newer Metro. Live `acos_logs` does not know the revision, so it keeps no disk
  cache, remembers results per logged error, and contacts Metro after releasing the session lock (2 s per request,
  4 s per call, failures retried after 10 s). A first poll made after a refresh is still answered by Metro's current
  bundle.
- An `assert_js_error` wait maps the latest error and applies the step's own full check.
- Redbox title classification, `httpClient.ts`, bare `index.bundle` names and chunked-reply framing are fixed.
- New scope `since_last_js_assert`; `metro-redbox.yaml` uses it for the no-error assertion.

Live check with an uncommitted variant of the scenario that throws a shape the parser reads
(`console.error(new Error('acosLiveProbe').stack)`):

| run | result |
|---|---|
| probe | pass, 19 steps; `symbolicated: true` by `metro /symbolicate`, `App.js:32`, same answer in `verdict.json` after the fix edits |
| a second error logged while the fix refreshes | fail (`a JS error is still reported: Error: acosRecoveryProbe`) |
| the same, with the old `since_previous_step` scope | pass (the false pass the new scope removes) |

## RN 0.81.4 dev errors (fix for the live failure)

What React Native does (`react-native@0.81.4` sources): in `__DEV__`, `ExceptionsManager.reportException` never calls
the native `NativeExceptionsManager`. It calls `LogBox.addException` and `console.error(e)`; the console polyfill
prints the object without a stack. So there is no native ExceptionsManager signal and no native redbox. No guest hook
or protocol change was needed.

| error | `E ReactNativeJS` line (live) | LogBox |
|---|---|---|
| uncaught in a handler | `[ReferenceError: Property 'acosMissingFunction' doesn't exist]` | opens, "Uncaught Error" |
| thrown in render | `{ [TypeError: acosRender]\n  componentStack: '...', isComponentError: true }` | opens |
| `console.error(error)` in a component | `[RangeError: acosSoft], { [Stack] name: 'Stack' }` (React DevTools appends the second part) | toast only |
| `throw 'text'` | `{ [acosThrownString] name: '' }` | opens, message "Unknown" |

Signals used (`crates/acos-verify/src/rn_errors.rs`):

1. The log record, only on tag `ReactNativeJS` at level E, and only when the whole record is that object: name,
   message, component stack.
2. The LogBox dialog from the UI tree, recognised by structure: a `TYPE_APPLICATION` window whose
   `android:id/content` holds `ReactRootView` / `ReactSurfaceView` directly, then header, title, message and footer in
   order. It adds the Metro-symbolicated frames and the fatal kind to the logged error with the same message. LogBox's
   views have no resource ids (JS `id` props are not in the tree). A dialog with no logged error in scope is itself
   the error, so `none: true` fails while it is up.

`assert_js_error`'s wait now reads the screen when the log alone does not settle it, and `verdict.json` keeps what the
step read after the dialog is gone. The native-redbox parser is unchanged.

Negative coverage: error values on `console.log` / `console.warn` or another tag; quoted, array, multi-argument and
sentence forms; the same dialog texts in the activity window, in an app `<Modal>`, or without the inspector's fixed
parts.

Verification:

- `cargo test --offline`: `-p acos-verify` 181 lib + 54 `tests/scenarios.rs`; `-p acos-protocol`
  (`ACOS_ALLOW_ART_SKIP=1`) 136, 42 counted skips; `-p acos-cli --bin acos` 277; `-p acos-mcp --test docs
  --test guide --test documentation_args` 1 + 14 + 4. All pass.
- `tools/verify/check-layout.sh`: ok. Clippy: no warning on a changed line.

Live (ART + Metro, RN 0.81.4 debug APK; the three committed scenarios unmodified):

| scenario | result |
|---|---|
| `metro-redbox.yaml` | pass, 19 steps; `ReferenceError`, `kind: fatal`, `App.js:32` column 23, `react native logbox`, same in `verdict.json` after the fix |
| `metro-reload.yaml` | pass, 12 steps, no `rn` block |
| `metro-reload-full.yaml` | pass, 12 steps, no `rn` block |
| probe: log/warn of error values + `<Modal>` with LogBox's texts | `none: true` passes |
| probe: render error | pass; `TypeError`, `App.js:21`, component stack |
| probe: `throw 'text'` | pass on message; name empty, no frames |
| probe: `console.error(new RangeError())` | pass on name and message |
| probe: `none: true` while LogBox is up | fails as intended (`a JS error is still reported`) |

The probes are uncommitted scenario variants.

## Final review resolution & `origin/main` merge (2026-11-29)

Resolved all 21 CodeRabbit threads on PR #16 (including post-`5b900f954` host-side SSRF/port authorization via `ArtSession::rn_debug_http_host` + `acos-netd` session `host_ports`, non-locking `PendingRn::finish` memo deadline, `executor.rs` UI-observation/deadline/service checks, `rn_errors.rs` bracket/Metro Error/LogBox occurrence disambiguation, `symbolicate.rs` atomic cache/CRLF/header guards, and `docs/METRO_PLAN.md`), merged `origin/main` (`51be65b68`, PR #15 / `0.6.2`), and updated `tools/build/build-rn-hello.sh` to stage native `.so` libraries from all dependency AARs in `deps.txt` (`libimagepipeline.so`, `libnative-filters.so`, `libnative-imagetranscoder.so`), preventing `OkHttp Dispatcher` `SoLoaderDSONotFoundError` under `0.6.2`'s `Thread.UncaughtExceptionHandler` when LogBox loads its banner icon from Metro.

Verification (post-merge):

- `cargo test -p acos-verify`: **197 lib + 54 `tests/scenarios.rs` = 251 passed, 0 failed**.
- `cargo build --workspace`: ok.
- `cargo test -p acos-mcp --test docs --test guide --test documentation_args`: **1 + 14 + 4 passed, 0 failed**.
- `cargo test -p acos-services --test modules_doc`: **2 passed, 0 failed**.
- `cargo test --offline -p acos-art --lib rn_`: **7 passed, 0 failed**.
- `cargo test --offline -p acos-cli --bin acos`: `repeated_log_polls_symbolicate_one_error_once` and `pending_rn_finish_does_not_hold_memo_lock_across_metro_io` pass; full bin suite: **278 passed, 3 `engine::zygote_host::tests::*` failed** only due to repo-local `TMPDIR` exceeding Linux's 108-byte `sun_path` limit (123–129 bytes).
- `tools/verify/check-layout.sh`: ok.

Live rerun (`acos verify --engine art --keep-artifacts all --json`, RN 0.81.4 debug APK, post-merge):

| scenario | status | steps | wall (ms) | key details |
|---|---|---|---|---|
| `scenarios/metro-redbox.yaml` | **pass** | 19/19 | 7926 | `ReferenceError`, `kind: fatal`, `App.js:32` col 23, `react native logbox`, `count: 1` after Fast Refresh fix, 0 crashes |
| `scenarios/metro-reload.yaml` | **pass** | 12/12 | 5537 | nodes `29 -> 18`, `"Hello Metro"` visible, `"Hello ACOS"` absent, no `rn` block, 0 crashes |
| `scenarios/metro-reload-full.yaml` | **pass** | 12/12 | 5850 | nodes `29 -> 29`, `"Hello Metro"` visible, `"Hello ACOS"` absent, no `rn` block, 0 crashes |

Zero orphan Metro `node` processes remained after all three runs.


## Third review round (PR #16, 2026-11-29)

18 threads plus two follow-ups on resolved threads (ambiguous console records, the live memo deadline).

Behaviour changes:

- Scenarios accept `service_ctl: {module: react_native, op: reload | dev_menu}` without a `services:` entry.
- `dev_menu` succeeds only when the focused window handled `KEYCODE_MENU` or Metro had a React Native app.
  `handled: true` is the window's answer, not proof that the menu opened.
- `dev_server: {op: dev_menu}` counts React Native apps only. `@react-native-community/cli-server-api` 20.0.0
  fails `getpeers` whenever another peer exists (`ws.upgradeReq` is unset under `ws` 6; reproduced with a
  two-client script against the pinned package), so METRO5's call failed with a real app connected. The fallback
  asks each earlier peer for an unknown method, which only React Native's client answers.
- `ActivityManager.isUserAMonkey` answers `false`. Opening React Native's dev menu calls it; the
  `UNSUPPORTED_ANDROID_API` answer crashed the app, so neither dev-menu route had ever worked. Found by the live
  probe below, outside the review threads.
- `assert_js_error` with `timeout_ms`: no read starts after the deadline, reads near it get only the remaining
  settle budget, and evidence completed later never passes the step.
- Every error-level `ReactNativeJS` record that starts with a printed error is an error, however its brackets read.
- A JS error on screen with no loader redbox outranks an older bundle failure; invisible LogBox nodes are ignored.
- Symbolication sends Metro generated frames only, never assumes column 0, and keeps the first successful mapping.
- Live `acos_logs`: both memo locks and the relay status query (1 s per read/write) are bounded.
- `build-rn-hello.sh` fails on an AAR it cannot list or extract, and no longer exits 141 after a successful build
  (`head` under `pipefail`).

Verification:

- `cargo build --workspace`: ok.
- `cargo test -p acos-verify`: 210 lib + 55 `tests/scenarios.rs`, 0 failed.
- `cargo test -p acos-cli --bin acos` (`TMPDIR` unset): 283 passed, 0 failed.
- `cargo test -p acos-protocol` (`ACOS_ALLOW_ART_SKIP=1`): 137 passed, 72 counted skips. `-p acos-netd-ctl`: 11.
- `cargo test -p acos-services --lib`: 211. `--test modules_doc`: 2.
- `cargo test -p acos-mcp --test docs --test guide --test documentation_args`: 1 + 14 + 4.
- `tools/verify/check-layout.sh`: ok. Clippy (`acos-protocol`, `-verify`, `-cli`, `-services`): nothing on a
  changed line. `acos-netd-ctl` does not pass clippy on an unchanged line (`pasta.rs:211`).
- `build-rn-hello.sh debug`: exit 0, the same nine x86_64 libraries. Failure paths checked with a harness over
  the staging function: corrupt AAR, missing AAR and unwritable destination fail; an AAR without libraries passes.

Live (ART + Metro, RN 0.81.4 debug APK; dev-profile build without debuginfo; committed scenarios unmodified):

| scenario | status | steps | wall (ms) | key details |
|---|---|---|---|---|
| `scenarios/metro-redbox.yaml` | pass | 19/19 | 7884 | `ReferenceError`, `kind: fatal`, `App.js:32` col 23, `react native logbox`, 0 crashes |
| `scenarios/metro-reload.yaml` | pass | 12/12 | 5889 | nodes `29 -> 18`, no `rn` block, 0 crashes |
| `scenarios/metro-reload-full.yaml` | pass | 12/12 | 6214 | nodes `29 -> 29`, no `rn` block, 0 crashes |
| dev-menu probe (uncommitted) | pass | 11/11 | 10037 | `service_ctl` dev_menu: `handled: true`, `apps_connected: 1`, "Reload" visible; again after `dev_server: dev_menu` |

Environment trap: a relay supervisor started by hand from the agent shell (`acos-netd status`) made every
`network: real` guest exit at launch (`GUEST_EXITED`, all four runs). After it was killed by PID and the runner
started its own, the same scenarios passed. The cause was not investigated.

Still open:

- `react_native` `reload` over `service_ctl` / `acos_service_ctl` has unit coverage only.

## Metro-port follow-up (review comment 4729997767, 2026-11-29)

- Live `acos_logs` maps a frame that names no server only against the configured `debug_http_host`; an opened
  `hostport` no longer stands in for it, and without the setting the frames stay unsymbolicated with the reason.
  An error mixing named and unnamed frames is sent only when the named port is the configured one.
- The dev-menu probe is now `scenarios/metro-dev-menu.yaml`.

Verification (`TMPDIR` unset): `-p acos-verify` 210 lib + 55 `tests/scenarios.rs`; `-p acos-cli --bin acos` 284;
`-p acos-protocol` (`ACOS_ALLOW_ART_SKIP=1`) 137; `-p acos-mcp --test docs --test guide --test documentation_args`
1 + 14 + 4 (after `cargo build --workspace`; `guide` needs the `acos` binary); `check-layout.sh` ok.

| scenario (live, ART + Metro) | status | steps | wall (ms) | key details |
|---|---|---|---|---|
| `scenarios/metro-redbox.yaml` | pass | 19/19 | 8080 | `ReferenceError`, `kind: fatal`, `App.js:32` col 23, `react native logbox` |
| `scenarios/metro-dev-menu.yaml` | pass | 11/11 | 10017 | `handled: true`, `apps_connected: 1`, "Reload" visible by both routes |

The live-session rule for unnamed frames has unit coverage only: the redbox run symbolicates through the scenario
runner's own dev server.

## Incomplete-fix follow-up (review replies 4730063705, 4730064096, 4730065524, 2026-11-29)

- `assert_js_error` with `timeout_ms`: expiry is checked before the screen read and again before the log fetch, and
  both get the remaining budget as their wait (`Backend::set_read_timeout`; the ART engine caps its command timeout
  with it and drops the late reply by `req_id`). A read that was cut off or never started leaves the last in-time
  verdict standing. Without one the step times out, except `none: true` over an error it already saw, which fails.
- An error-level `ReactNativeJS` record that opens like a printed error under an unknown name (`[A: x], [B: y]`,
  `[My Failure: x]`) is a JS error with a best-effort name and message.

Verification (`TMPDIR` unset): `cargo build --workspace` ok; `-p acos-verify` 212 lib + 55 `tests/scenarios.rs`;
`-p acos-cli --bin acos` 285; `-p acos-mcp --test docs --test guide --test documentation_args` 1 + 14 + 4;
`check-layout.sh` ok.

| scenario (live, ART + Metro) | status | steps | wall (ms) | key details |
|---|---|---|---|---|
| `scenarios/metro-redbox.yaml` | pass | 19/19 | 8769 | `ReferenceError`, `kind: fatal`, `App.js:32` col 23, `react native logbox` |
| `scenarios/metro-reload.yaml` | pass | 12/12 | 5704 | no `rn` block |

Limits:

- The read timeout bounds the wait for the answer; the guest still finishes the command. Engines that cannot cut a
  read short keep a no-op, and their late evidence never passes.
- Evidence-only reads outside the assertion (the refresh of a failed step's one-node tree, the end-of-run screen
  read) keep the session timeout.
- A custom error with an empty message prints as `[Name]`, which cannot be told from text, and is not counted unless
  the name ends in `Error` or `Exception`.

## Fourth review round (PR #16, 6 threads + 1 outside-diff comment, 2026-11-29)

Behaviour changes:

- `assert_js_error`: a screen cannot supersede a bundle failure fetched from the log after it was sampled. The
  failure stays the latest event, and a timed wait reads the screen again before it stops on that disagreement
  (the same re-read applies to a loader redbox and a JS error logged since).
- A JS error on screen that supersedes a bundle failure replaces the error logged before the failure, even with the
  same message, so its frames win.
- `timeout_ms` starts at step entry. The step-entry log fetch gets the remaining budget; a fetch or a symbolication
  that ends after the deadline can only fail the step. Steps without `timeout_ms` are unchanged.
- `{ [A: x] code: 1 }` has the message `x`.
- The Metro peer probe reports `unknown` (`apps_connected: null`, `probe_incomplete`) instead of 0 when it found no
  app and left an id unprobed or a probed peer silent. Both still fail `dev_server: {op: dev_menu}`.
- `metro-dev-menu.yaml`: the key-route step has no `metro_port`, so only `KEYCODE_MENU` can open the menu there.

Verification (`TMPDIR` unset): `cargo build --workspace` ok; `-p acos-verify` 217 lib + 56 `tests/scenarios.rs`;
`-p acos-cli --bin acos` 285; `-p acos-mcp --test docs --test guide --test documentation_args` 1 + 14 + 4;
`check-layout.sh` ok; clippy (`acos-verify`, `acos-cli`) reports no new warning. Each new regression test fails with
its fix removed.

| scenario (live, ART + Metro) | status | steps | wall (ms) | key details |
|---|---|---|---|---|
| `scenarios/metro-redbox.yaml` | pass | 19/19 | 7990 | `ReferenceError`, `kind: fatal`, `App.js:32` col 23, `react native logbox` |
| `scenarios/metro-reload.yaml` | pass | 12/12 | 5840 | no `rn` block |
| `scenarios/metro-reload-full.yaml` | pass | 12/12 | 6157 | no `rn` block |
| `scenarios/metro-dev-menu.yaml` | pass | 11/11 | 10146 | key route alone: `handled: true`, "Reload" visible; Metro route: `apps_connected: 1` |

The three limits recorded for this round are closed by the follow-up below.

## Order-unknown follow-up (2026-11-29)

Behaviour changes:

- An `assert_js_error` read whose screen and a later-fetched log line disagree on whether the bundle failure or the
  JS error came last now fails with `order unknown` (`ASSERTION_FAILED`), whatever the step asserts. This covers both
  directions: a loader redbox with a newer JS line, and a JS error on screen with a newer bundle-failure line. It
  applies to a single read and to the last read at the deadline; a timed step reads again first. Before,
  `bundle_unreachable: true` passed on such a read, and a JS-error assertion answered `BUNDLE_UNREACHABLE`.
  Reads whose order is established are judged as before.
- The `verdict.json` `rn` block selects the JS error as the assertion does: an error read off the screen after a
  logged bundle failure replaces the one logged before that failure, unless a JS error was logged since. When a bundle
  failure is the latest logged event, the end-of-run screen is read even if the logged error already has frames.

Verification (`TMPDIR` unset): `cargo build --workspace` ok; `-p acos-verify` 218 lib + 57 `tests/scenarios.rs`;
`-p acos-cli --bin acos` 285; `-p acos-mcp --test docs --test guide --test documentation_args` 1 + 14 + 4;
`check-layout.sh` ok; clippy (`acos-verify`) reports nothing on a changed line. With the two changes disabled, the two
order tests and the `rn` block test fail.

| scenario (live, ART + Metro) | status | steps | wall (ms) | key details |
|---|---|---|---|---|
| `scenarios/metro-redbox.yaml` | pass | 19/19 | 8159 | `ReferenceError`, `kind: fatal`, `App.js:32` col 23, `react native logbox` |
| `scenarios/metro-reload.yaml` | pass | 12/12 | 5814 | no `rn` block |
| `scenarios/metro-dev-menu.yaml` | pass | 11/11 | 10003 | `handled: true`, `apps_connected: 1` |

The order-unknown and superseding-screen cases have unit and mock-backend coverage only: no live scenario produces them.

Limits:

- Order is judged from when lines were fetched. A line logged before the screen was sampled but fetched after it is
  also `order unknown`, so a single read can fail although one side was in fact current; `timeout_ms` reads again.
- The `rn` block lists the latest JS error and the latest bundle failure without saying which came last.

## Final review round (PR #16, review 6101681320: 7 threads + 1 outside-diff comment, 2026-11-30)

Behaviour changes:

- `assert_js_error`: a logged event is as new as the **last** record of its message block. A loader failure that is
  only recognised once a later line (`Caused by: ... ECONNREFUSED`) arrives after the screen read is now
  `order unknown` instead of being superseded by that screen. The block's first record still identifies the occurrence.
- A dialog takes its name from the log only from lines after the last logged bundle failure.
- A step whose own entry log flush is cut off by `timeout_ms` times out; it no longer reports an earlier step's failed
  log fetch as its `fail`.
- The Metro example in `docs/AGENT_GUIDE.md` sets `debug_http_host: true`.

Declined (none of them can produce a pass): `duration_ms` of a timed step omits its entry flush; a runner paused past
the deadline still starts one 1 ms log read, whose result cannot pass the step; the message boundary below.

Limit: `{ [A: x] cache: stale] code: 1 }` (a message holding `] word: `) is read with the message `x`. The console
prints messages unescaped, so the boundary is a best guess. The record still counts as a JS error; an assertion on the
cut-off text fails.

Verification (`TMPDIR` unset): `cargo build --workspace` ok; `-p acos-verify` 220 lib + 58 `tests/scenarios.rs`;
`-p acos-cli --bin acos` 285; `-p acos-mcp --test docs --test guide --test documentation_args` 1 + 14 + 4;
`check-layout.sh` ok; clippy (`acos-verify`) reports nothing on a changed line. With the three behaviour changes
removed, the three new regression tests fail.

| scenario (live, ART + Metro) | status | steps | wall (ms) | key details |
|---|---|---|---|---|
| `scenarios/metro-redbox.yaml` | pass | 19/19 | 13788 | `ReferenceError`, `kind: fatal`, `App.js:32` col 23, `react native logbox` |
| `scenarios/metro-reload.yaml` | pass | 12/12 | 5735 | no `rn` block |
| `scenarios/metro-dev-menu.yaml` | pass | 11/11 | 9582 | `handled: true`, `apps_connected: 1` |

The split loader block, the stale name and the cut-off flush have unit and mock-backend coverage only.


## Non-meaningful screen follow-up (review comment 4735338377, 2026-11-30)

- `assert_js_error`: a blank/placeholder frame (`meaningful: false`) is no screen evidence. Its tree adds nothing, and
  `none: true` cannot pass on it: a timed step reads again, and an untimed step or the last in-time read answers
  `NO_FRESH_FRAME`, as the other UI and screenshot paths do. Late or incomplete evidence still times out. Log evidence
  is judged as before, and a backend with no screen is unchanged.

Verification (`TMPDIR` unset): `cargo build --workspace` ok; `-p acos-verify` 222 lib + 58 `tests/scenarios.rs`;
`-p acos-cli --bin acos` 285; `-p acos-mcp --test docs --test guide --test documentation_args` 1 + 14 + 4;
`check-layout.sh` ok; clippy (`acos-verify`) reports nothing on a changed line. With the check removed, both new
regression tests fail.

| scenario (live, ART + Metro) | status | steps | wall (ms) | key details |
|---|---|---|---|---|
| `scenarios/metro-redbox.yaml` | pass | 19/19 | 8118 | `ReferenceError`, `kind: fatal`, `App.js:32` col 23, `react native logbox` |
| `scenarios/metro-reload.yaml` | pass | 12/12 | 5574 | no `rn` block |
| `scenarios/metro-dev-menu.yaml` | pass | 11/11 | 10041 | `handled: true`, `apps_connected: 1` |

The blank-frame case has unit and mock-backend coverage only: no live scenario produces one.
