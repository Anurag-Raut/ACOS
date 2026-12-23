# W-TEST report: instrumented tests on ACOS

## Summary

| Item | Status |
|---|---|
| Branch / base | `v0110/instrumentation` / `1fab6b7cb` |
| Head before this report | `dbfa2c3fc` (`60d08d644` merged `v0110/adb`) |
| Session Controller instrumentation | Present in 3 earlier commits; audited |
| `acos test` and `acos_test` MCP tool | Present; generated MCP docs regenerated |
| Exact `am instrument` text tests | Added for pass, fail, ignored, assumption, crash, empty run |
| adb `am instrument` | Added on merge of `v0110/adb`, routed to `run_instrumentation` |
| Fixture project | Present (JUnit, Espresso, failing, crashing tests) |
| UiAutomation / UiAutomator | Refused with `UNSUPPORTED_ANDROID_API` and missing list |
| Compose fixture | Not built: local cache lacks `ui-test-junit4` and `ui-test-manifest` |
| Live runs | **NOT RUN** (live-run gate file absent) |
| Narrow unit tests | 39 passed across services, adb, binder-peer, docs, modules |
| Layout and whitespace checks | Clean |

## What was done

1. **Audit of the 3 existing commits.**
   - Verified from `AndroidJUnitRunner.onCreate` bytecode that the stock runner
     calls `start()`, and the instrumented bind path carries
     `instrumentationName`, watcher node, and UiAutomation node.
   - Confirmed `Plan::resolve`, `Report`, `StartError`, watcher text, and
     process-death result (`shortMsg=Process crashed.`, code `0`) match AOSP
     `ActivityManagerService` and `am` `TextStatusReporter`.
   - Confirmed Espresso input injection goes through
     `IInputManager.injectInputEvent` and `WAIT_FOR_FINISHED`; IME close and
     the no-IME no-op path exist; animation `off` reaches the launch options.
2. **Generated MCP docs.** Regenerated the tool table with
   `cargo run -p acos-mcp --example gen-tools-docs`; added `acos_test` to the
   server tool list and prose in `docs/MCP.md`.
3. **Exact-text tests.** Added `the_am_instrument_text_is_exact_for_each_outcome`
   and extended the existing pass test to assert exact `raw` and `pretty` text
   for pass, fail, ignored, assumption, crash, and empty run.
4. **Merged `v0110/adb`.** Resolved the `launch.rs` conflict so a launch keeps
   the intent-aware activity seed while an instrumented launch still starts with
   no activity.
5. **adb `am instrument`.** Added `am instrument` routing in
   `crates/acos-cli/src/adb/am.rs` to the one `run_instrumentation` seam.
   Supports `-w`, `-r`, repeatable `-e key value`,
   `--no-window-animation` / `--no_window_animation`, `--user 0|current|cur`,
   `--abi x86_64`, and stock no-op flags. Refuses `-m`, `-f`, `-p`,
   `--instrument-sdk-sandbox`, unknown options, and a missing `-w`.
   Resolves the test and target APKs from the device package store, checks
   signatures with the AOSP order, prints `report.raw` with `-r` and
   `report.pretty` without it, and returns stock exit codes (0 for completed
   runs including failed/crashed tests, 1 for a refused start or time limit).
6. **Docs and integration tests.** Added connectedAndroidTest commands and
   limits to `docs/ADB.md` (marked NOT RUN), and added
   `crates/acos-cli/tests/instrumentation.rs` for the fixture passing run and
   failing/crashing twins.
7. **Report.** This file.

## Tests run

All Cargo commands used the light-build lock, guarded limits, and worktree
`.cache/target`.

| Command | Result |
|---|---|
| `cargo test -j 4 -p acos-services --test instrumentation` | 6 passed |
| `cargo test -j 4 -p acos-cli --bin acos -- adb::` | 21 passed (431 filtered) |
| `cargo test -j 4 -p acos-binder-peer --test instrumentation` | 5 passed |
| `cargo test -j 4 -p acos-mcp --test docs --test documentation_args` | 5 passed |
| `cargo test -j 4 -p acos-services --test modules_doc` | 2 passed |
| `cargo test --no-run -j 4 -p acos-cli --test instrumentation` | compiled |
| `cargo test -j 4 -p acos-mcp --test guide` | 6 passed, 8 failed: release `acos` binary not built |
| `tools/verify/check-layout.sh` | clean |
| `git diff --check` | clean |

The `guide` tests require `cargo build --release -p acos-cli`, which was not run
under the host build rule.

## NOT RUN: live commands

Live runs were blocked while the live-run gate file was absent. Fixture APKs
were not launched on ART.

```bash
# Fixture sources only; APKs are build output.
tools/build/build-instrumented-tests.sh

# acos test: passing and negative twins
tools/art-runtime/run-exclusive.sh --task W-TEST -- \
  tools/guard/guarded.sh --mem 12G --time 300 -- \
  .cache/target/debug/acos test --json --timeout 180 \
  --app fixtures/build/apps/testlab.apk \
  --test fixtures/build/apps/testlab-android-test.apk \
  -e class dev.acos.fixtures.testlab.GreeterTest \
  --artifacts .cache/w-test/greeter

tools/art-runtime/run-exclusive.sh --task W-TEST -- \
  tools/guard/guarded.sh --mem 12G --time 300 -- \
  .cache/target/debug/acos test --json --timeout 180 \
  --app fixtures/build/apps/testlab.apk \
  --test fixtures/build/apps/testlab-android-test.apk \
  -e class 'dev.acos.fixtures.testlab.NegativeTest#wrongLogicFails' \
  --artifacts .cache/w-test/failing

tools/art-runtime/run-exclusive.sh --task W-TEST -- \
  tools/guard/guarded.sh --mem 12G --time 300 -- \
  .cache/target/debug/acos test --json --timeout 180 \
  --app fixtures/build/apps/testlab.apk \
  --test fixtures/build/apps/testlab-android-test.apk \
  -e class 'dev.acos.fixtures.testlab.NegativeTest#crashOnTheMainThread' \
  --artifacts .cache/w-test/crashing

# adb endpoint with a private server port only
export ANDROID_ADB_SERVER_PORT=5152
.cache/target/debug/acos serve --adb --json &
adb install -r -t fixtures/build/apps/testlab.apk
adb install -r -t fixtures/build/apps/testlab-android-test.apk
adb shell am instrument -w -r \
  -e class dev.acos.fixtures.testlab.GreeterTest \
  dev.acos.fixtures.testlab.test/androidx.test.runner.AndroidJUnitRunner
adb shell am instrument -w -r \
  -e class 'dev.acos.fixtures.testlab.NegativeTest#wrongLogicFails' \
  dev.acos.fixtures.testlab.test/androidx.test.runner.AndroidJUnitRunner
adb shell am instrument -w -r \
  -e class 'dev.acos.fixtures.testlab.NegativeTest#crashOnTheMainThread' \
  dev.acos.fixtures.testlab.test/androidx.test.runner.AndroidJUnitRunner

# Live integration test (requires fixture APKs and built acos-art)
cargo test -j 4 -p acos-cli --test instrumentation
```

## Files changed

- `crates/acos-cli/src/adb/am.rs`
- `crates/acos-cli/src/adb/package.rs`
- `crates/acos-services/src/instrumentation.rs`
- `crates/acos-services/tests/instrumentation.rs`
- `crates/acos-cli/tests/instrumentation.rs`
- `docs/ADB.md`
- `docs/MCP.md`
- `results/handoff/W-TEST/REPORT.md`

Also merged `v0110/adb` (`e802de14b`) into the branch.

## What remains and risks

- Live proof of JUnit, Espresso click/type/scroll/soft-keyboard close, animation
  off, failing test, crashing test, timeout, and adb `am instrument` output is
  pending the live-run gate.
- Compose test rule idling and semantics were not exercised; the local cache
  has no Compose test libraries, and no Compose-specific fixture was added.
- `am instrument` without `-w` is refused instead of starting detached work.
  Protobuf output (`-m`, `-f`), profiling (`-p`), and SDK sandbox are refused
  by name.
- adb `am instrument` launches through the `acos test` seam, so it does not share
  the adb device session's app data with the test Session.
- Expected metric impact: zero when unused (no listener, thread, or guest class
  load). `am instrument` spawns one `acos-art instrument` run only when called.
