# V081-CLIENTAPP — P1 + P2

## Summary

| Item | Result |
|---|---|
| Branch | `feat/v081-clientapp` |
| Base | `64e4da05c` (`main`) |
| P1 | Secondary ART processes join the primary relay network namespace via `acos-netd join` |
| P2 | `acos_launch` applies `display` to ART sessions; plain `WIDTHxHEIGHT` is accepted |
| Real ART P1 | `perm-dialog-network-real` passed (13/13 steps) |
| Real ART P2 | Launch with `--display 1125x2436` produced PNG IHDR `1125x2436` |
| Negative check | `--display 1125` rejected with `INVALID_ARGUMENT`, `details.field = display`, exit 1 |
| Layout / hygiene | `check-layout: ok`; `SILENT-SKIP SITES: 0` |

## Changes

### P1 — secondary processes join the primary relay netns

- `crates/acos-netd-ctl/src/proto.rs`: added optional `join` target to `Request::Spawn`.
- `crates/acos-netd-ctl/src/client.rs`: added `spawn_join_stdio`; existing spawn requests send `join: None`.
- `crates/acos-netd/src/main.rs`: added `acos-netd join TARGET -- CMD...`, with per-caller session name `TARGET#PID`, stdio fd forwarding, `wait_exit`, and detach.
- `crates/acos-netd/src/supervisor.rs`: joined spawn validates a live non-joined primary target, opens `/proc/<pid>/ns/net`, spawns with `setns(CLONE_NEWNET)` in `pre_exec`, preserves stdio/cgroup/owner_pid, clones the target `SessionNet`, skips veth/rules/host-port attach, records `joined_to`; detach tears down joined children first and skips veth/rules for joined children; offline/delay/explicit host-port targets reject joined sessions; relay-wide host-port updates exclude joined sessions.
- `crates/acos-art/src/spike_net.rs`: added `relay_join_wrap`.
- `crates/acos-art/src/lib.rs`: `Sandbox` gained `net_join_session`; relay arm wraps bwrap with `acos-netd join <target> -- bwrap ...` when joining.
- `crates/acos-art/src/launch.rs`: `SecondaryShared` carries the primary session id and applies `net_join_session` only when `network:real` is active; added unit test `secondary_command_joins_primary_network_only_when_network_is_real`.

### P2 — ART launch display override

- `crates/acos-services/src/display.rs`: `DisplayOverride::parse_result` accepts `WIDTHxHEIGHT` or `WIDTHxHEIGHT@DPI[/STATUS[/NAV]]`; validates width/height `1..=8192`, density `72..=1000`, non-negative insets, and `status + nav < height`; plain size defaults to density 420 and zero insets. Added parse accept/reject unit tests.
- `crates/acos-cli/src/engine/art.rs`: `ArtSession` stores `display_override`; passes geometry args and `ACOS_DISPLAY_OVERRIDE`/`ACOSLAUNCH_*` to the launcher; threads override through reset, deferred start, and zygote key.
- `crates/acos-cli/src/engine/serve.rs`: `launch_art` parses/validates `display` (`INVALID_ARGUMENT` details `field: display`), passes it to ART, rejects changing display on a live session, and keeps prior env fallback when absent.
- `crates/acos-cli/src/launch.rs`: CLI validates `--display` via `parse_result`, preserves `--density` precedence, and emits a structured `INVALID_ARGUMENT` before env/daemon mutation.
- `crates/acos-cli/src/verify.rs`: passes `display_override: None` for verify sessions.
- `crates/acos-mcp/src/session_backend.rs` and `crates/acos-mcp/src/descriptors.rs`: use `parse_result` and updated `display` description.
- `docs/AGENT_GUIDE.md`: updated `acos_launch` display behavior and error contract.
- `scenarios/perm-dialog-network-real.yaml`: real ART permission dialog scenario with `system.permissions:real` + `network:real` and `needs_env: [pasta]`.

## Verification

All build/test commands used `source tools/dev/agent-env.sh` and `export CARGO_TARGET_DIR="$PWD/.cache/target"`; builds/tests were wrapped with `tools/guard/guarded.sh` and heavy ART runs with `tools/art-runtime/run-exclusive.sh`.

| Command | Result |
|---|---|
| `tools/guard/guarded.sh --mem 8G --time 900 -- cargo build --offline -p acos-cli -p acos-art -p acos-netd` | Finished, exit 0 |
| `cargo test --offline -p acos-art --lib` | 282 passed; 0 failed; 1 ignored |
| `cargo test --offline -p acos-cli --bin acos` | 416 passed; 0 failed |
| `cargo test --offline -p acos-protocol` | 170 passed across lib + integration suites; 0 failed |
| `cargo test --offline -p acos-services --lib` | 445 passed; 0 failed (includes `parse_accepts_plain_and_density_specs`, `parse_rejects_invalid_specs`) |
| `cargo test --offline -p acos-services --test modules_doc` | 2 passed; 0 failed |
| `cargo test --offline -p acos-netd --lib` | 1 passed; 0 failed |
| `cargo test --offline -p acos-netd-ctl` | 11 passed; 0 failed |
| `ACOS_BIN="$PWD/.cache/target/debug/acos" cargo test --offline -p acos-mcp --lib --test docs --test guide --test documentation_args` | 112 + 1 + 4 + 14 passed; 0 failed |
| `tools/art-runtime/run-exclusive.sh --task V081-P1 -- tools/guard/guarded.sh --mem 8G --time 600 -- "$PWD/.cache/target/debug/acos" verify --scenario scenarios/perm-dialog-network-real.yaml --artifacts .cache/v081-p1 --overwrite --json` | `pass`; 13/13 steps passed |
| Real ART P2: `acos launch --engine art --display 1125x2436 --json fixtures/build/apps/hello-views.apk` then `acos session observe --session s_cli --screenshot /tmp/opencode/v081/p2.png --json` | both `pass`; observe frame `width=1125 height=2436`; PNG signature valid, IHDR `(1125, 2436)` |
| Real ART negative: `acos launch --engine art --display 1125 --json fixtures/build/apps/hello-views.apk` | exit 1; status `error`; code `INVALID_ARGUMENT`; details `{"field":"display","value":"1125"}` |
| `cargo run --offline -p acos-mcp --example gen-tools-docs` | generated table matched `docs/MCP.md` (no file change needed) |
| `ACOS_LAYOUT_BASE=origin/main bash tools/verify/check-layout.sh` | `check-layout: ok` |
| `bash tools/verify/audit-silent-skips.sh` | `SILENT-SKIP SITES: 0` |

## Notes

- Fixture APKs were reused via the ignored `fixtures/build` symlink; the eight missing fixture APKs required by the checked-in scenario parse test were built with `ACOS_APP_ONLY=... tools/build/build-apps.sh`. No build artifacts were committed.
- `cargo fmt --all -- --check` is not clean in the base repository; changed-code blocks were kept consistent with surrounding style without reformatting unrelated files.
