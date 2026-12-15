# V081-CLIENTAPP — P1 + P2 (review fixes)

## Summary

| Item | Result |
|---|---|
| Branch | `feat/v081-clientapp` |
| Base | `64e4da05c` (`main`) |
| P1 | Secondary ART processes join the primary relay netns through a token-authenticated `Request::Join` |
| P2 | `acos_launch` applies `display` to ART sessions; plain `WIDTHxHEIGHT` is accepted with default insets |
| Real ART P1 allow | `perm-dialog-network-real` passed (14/14 steps, includes rendered dialog pixel assertion) |
| Real ART P1 deny | `perm-dialog-network-real-deny` passed (14/14 steps) |
| Real ART P1 negative | `negative-perm-dialog-network-real-wrong` failed with `ASSERTION_FAILED` at step 6 as expected |
| Netns sharing test | `joined_secondary_shares_primary_network_namespace` passed (same `/proc/<pid>/ns/net` inode) |
| Real ART P2 | `acos_launch`/`observe` harness passed 28/28 checks |
| Hygiene | `SILENT-SKIP SITES: 0`; `check-layout: ok` |

## Changes

### P1 — authenticated secondary netns join

- `crates/acos-netd-ctl/src/proto.rs`: removed the old `join` field from `Request::Spawn`; added `#[serde(deny_unknown_fields)]` on `Request` and a distinct `Request::Join { session, target, join_token, argv, stdout, stderr, ready_timeout_s, die_with_relay, fds, owner_pid, cgroup }`; added `ErrorCode::Unauthorized`, `Reply.join_token`, `Reply.joined_target`, and `SessionInfo.joined_target` (tokens are never included in `SessionInfo`).
- `crates/acos-netd/src/supervisor.rs`: primary spawn generates a 32-byte hex token from `/dev/urandom`, stores it only in the supervisor session, and returns it in the spawn reply; `Request::Join` checks it in constant time and fails with `Unauthorized`; joined execution runs through a hidden `acos-netd joined-exec --netns-fd N --sync-fd N -- CMD...` wrapper that waits on a parent barrier, calls `setns(CLONE_NEWNET)`, closes the descriptors, and `exec()`s the target; the parent places the wrapper in the cgroup, releases the barrier only after attach, and kills the whole process group on failure or teardown; joined session status copies the primary target's `offline`, `delay_ms`, `loss_pct`, and `host_ports`.
- `crates/acos-netd/src/lib.rs`: control socket peers must match the supervisor's effective uid strictly (no root bypass); every accepted control connection is checked; `recvmsg` uses `MSG_CMSG_CLOEXEC`; dispatched `Spawn` returns the token and `Join` returns the joined target confirmation.
- `crates/acos-netd/src/main.rs`: `run --token-file PATH` writes the token atomically with mode `0600`; `join TARGET --token TOKEN -- CMD...` sends the join request; added hidden `joined-exec` entry point.
- `crates/acos-netd-ctl/src/client.rs`: added `spawn_stdio_with_token` (fails closed on a missing token) and `spawn_join_stdio` requiring matching `joined_target` confirmation in both the reply and session info.
- `crates/acos-art/src/launch.rs`, `lib.rs`, `session.rs`, `spike_net.rs`: `Sandbox` carries the join token/token file; primary relay wraps with `--token-file`; secondary relay wraps with `--token`; `SecondaryShared` loads and caches the primary token file with retry and fails closed if unavailable; join wrapping applies only when `network:real` is enabled.
- `crates/acos-art/src/zygote_prod.rs`: `ZygoteKey` includes `status_inset` and `nav_inset`, both included in the directory hash and JSON key.
- `crates/acos-cli/src/engine/zygote_host.rs`: keeper environment forwards exact `ACOS_ART_*`, `ACOSLAUNCH_*`, and `ACOS_DISPLAY_OVERRIDE` geometry; key directory names remain path-safe for the socket-length budget.
- `crates/acos-netd/tests/join_netns.rs`: live integration test spawning a primary and a joined secondary through the supervisor and asserting the joined `/proc/<pid>/ns/net` inode equals the primary's (and differs from the test process and a wrong-token join is rejected `Unauthorized`).

### P2 — ART launch display override and isolation

- `crates/acos-services/src/display.rs`: `parse_result` defaults omitted density/insets to `420`/`128`/`63` for plain and partial specs; added `DisplayOverride::validate()` enforcing width/height `1..=8192`, density `72..=1000`, non-negative insets, and `status + nav < height`.
- `crates/acos-cli/src/launch.rs`: removed process-env mutation of `ACOS_DISPLAY_OVERRIDE`; `--density` uses checked range conversion; malformed or out-of-range `--display`/`--density` returns structured `INVALID_ARGUMENT` with `details.field` set to `display` or `density` before any daemon/session mutation.
- `crates/acos-cli/src/engine/art.rs`: display override geometry is passed explicitly to the launcher; the no-override branch removes inherited `ACOS_DISPLAY_OVERRIDE` instead of leaking an old value; zygote key includes inset values.
- `crates/acos-cli/src/serve.rs`: auto-started daemon removes inherited `ACOS_DISPLAY_OVERRIDE`.
- `docs/AGENT_GUIDE.md`: documents display ranges, defaults, and the `INVALID_ARGUMENT` field contract.

### Tests and scenarios

- `scenarios/perm-dialog-network-real.yaml`: allow path plus rendered-dialog `assert_region` pixel check.
- `scenarios/perm-dialog-network-real-deny.yaml`: deny path returning `CAMERA=-1 LOCATION=-1` with the same rendered-dialog pixel check.
- `scenarios/negative/perm-dialog-network-real-wrong.yaml`: negative control that taps deny and asserts the allow result, failing with `ASSERTION_FAILED`.

## Verification

All build/test commands used `source tools/dev/agent-env.sh` and `export CARGO_TARGET_DIR="$PWD/.cache/target"`; builds/tests were wrapped with `tools/guard/guarded.sh` and heavy ART runs with `tools/art-runtime/run-exclusive.sh`. P1 real ART runs used an isolated `ACOS_NETD_STATE` directory so a fresh candidate supervisor served `Request::Join`.

| Command | Result |
|---|---|
| `cargo build --offline -p acos-cli -p acos-art -p acos-netd` | Finished, exit 0 |
| `cargo test --offline -p acos-art --lib` | 282 passed; 0 failed; 1 ignored |
| `cargo test --offline -p acos-cli --bin acos` | 416 passed; 0 failed |
| `cargo test --offline -p acos-protocol` | 170 passed across lib and integration suites; 0 failed |
| `cargo test --offline -p acos-services --lib display` | 9 passed; 0 failed |
| `cargo test --offline -p acos-services --test modules_doc` | 2 passed; 0 failed |
| `cargo test --offline -p acos-netd --lib` | 4 passed; 0 failed |
| `cargo test --offline -p acos-netd-ctl` | 17 passed; 0 failed |
| `cargo test --offline -p acos-netd --test join_netns` | 1 passed; 0 failed |
| `ACOS_BIN="$PWD/.cache/target/debug/acos" cargo test --offline -p acos-mcp --lib --test docs --test guide --test documentation_args` | 112 + 1 + 14 + 4 passed; 0 failed |
| Real ART P1 allow: `acos verify --scenario scenarios/perm-dialog-network-real.yaml` | `pass`; 14/14 steps |
| Real ART P1 deny: `acos verify --scenario scenarios/perm-dialog-network-real-deny.yaml` | `pass`; 14/14 steps |
| Real ART P1 negative: `acos verify --scenario scenarios/negative/perm-dialog-network-real-wrong.yaml` | `fail` with `ASSERTION_FAILED` at step 6 as expected |
| Display regression harness: `ACOS_BIN=... ACOS_ART_BIN=... APK=... run.sh candidate-r2` | `PASS (28/28 checks passed)` |
| `bash tools/verify/audit-silent-skips.sh` | `SILENT-SKIP SITES: 0` |
| `ACOS_LAYOUT_BASE=origin/main bash tools/verify/check-layout.sh` | `check-layout: ok` |

## Notes

- The fixture build symlink `fixtures/build` was recreated locally to run the checked-in scenario tests; it remains ignored and no build artifacts are committed.
- `cargo fmt --all -- --check` is not clean in the base repository; changed-code blocks were kept consistent with surrounding style without reformatting unrelated files.
