# V090 Fix 3 — branch `v090/fix3`

Base: `origin/release/0.9.0` @ `82ca2ace3`.

## Summary

| Item | Change | Tests |
|---|---|---|
| 1 | Host Zygote + `network: real` refuses with `UNSUPPORTED_CONFIGURATION` before any guest starts; engine pre-check prevents the production keeper contract path from collapsing the refusal into `ZYGOTE_DEAD`; zygote inet-blob branch removed and unit matrix corrected | `zygote_network_refusal_matrix`, `seccomp_inet_blob_matrix`, `zygote_online_keeps_deny_blob`; manual production-zygote `net-network-real` run gives `unsupported` |
| 2 | Fake guest in `sandbox_s8.rs` answers fresh input traversals with a rising `probe_seq` and honours `min_probe_seq`; same fix applied to the 3 `verify_engine_art.rs` fakes broken by the same W3 check | `sandbox_s8` 6 pass (+1 env-gated skip with `ACOS_ALLOW_ART_SKIP=1`); `verify_engine_art` 4 pass |

## Item 1 detail

- Added protocol error code `UNSUPPORTED_CONFIGURATION` (`ErrorCode::UnsupportedConfiguration`, class/status `unsupported`, retryable `false`) in `crates/acos-protocol/src/error.rs`, mapped in `crates/acos-cli/src/failure.rs`, and regenerated the four checked-in schemas (`UPDATE_SCHEMA=1 cargo test -p acos-protocol --test schemas`).
- `crates/acos-art/src/launch.rs`: `zygote_network_refusal(zygote_seam, network_enabled)` and `ZYGOTE_NETWORK_REFUSAL_MESSAGE`. In `launch_session`, after module attach and before any guest/sandbox starts, a zygote seam (`ACOS_ZYGOTE_SESSION` or `ACOS_ZYGOTE_APP`) with `spike_net::enabled()` returns a structured `Outcome::Unsupported` / `code: UNSUPPORTED_CONFIGURATION` and an interactive `ready` refusal with message:
  `` `network: real` is not supported under the persistent Host Zygote (`ACOS_ART_ZYGOTE=on`); run without the zygote ``.
- `crates/acos-cli/src/engine/art.rs`: `start_inner` (used by launch and reset) refuses the same configuration before booting the keeper when `ACOS_ART_ZYGOTE=on` and the session requests `network: real`, so a production-zygote `verify` reports `unsupported` rather than `ZYGOTE_DEAD`.
- `bind_guest_seccomp` no longer mounts the inet blob under the `zygote_app` seam; the offline/zygote path keeps the deny blob. Unit matrix updated accordingly.
- Docs: `docs/AGENT_GUIDE.md` (limits + errors row) and `docs/internals/decisions.md` (ADR-0029 line) now state the refusal and no longer claim the zygote gives `network: real` internet.

Manual production-zygote run:

```
env -u TMPDIR tools/art-runtime/run-exclusive.sh --task fix3-zygote-net-real \
  -- tools/guard/guarded.sh --mem 8G --time 400 -- \
  env ACOS_ART_ZYGOTE=on ACOS_ART_ZYGOTE_BUILD=/home/Qui/Projects/acos/.cache/z3-build \
      ACOS_ART_BOOT_IMAGE=lz4 \
      ACOS_NET_PASTA=/home/Qui/Projects/acos/.cache/pasta-pinned/pasta \
      .cache/target/debug/acos verify --engine art scenarios/net-network-real.yaml
```

```
verify: unsupported (ok=false, backend=acos-native, fidelity=static-analysis)
  error: UNSUPPORTED_CONFIGURATION: `network: real` is not supported under the persistent Host Zygote (`ACOS_ART_ZYGOTE=on`); run without the zygote
  artifacts: out/net-network-real
verify: UNSUPPORTED_CONFIGURATION (unsupported): `network: real` is not supported under the persistent Host Zygote (`ACOS_ART_ZYGOTE=on`); run without the zygote [class=unsupported, retryable=false]
```

## Item 2 detail

- `crates/acos-cli/tests/sandbox_s8.rs`: fake session now keeps a monotonic `probe_seq`, includes it on every frame/reply, and advances it above any request `min_probe_seq`. No production check was changed.
- `crates/acos-cli/tests/verify_engine_art.rs`: same fake-guest protocol update; full `cargo test -p acos-cli` exposed these 3 tests with the same W3 `input_resolution_unproven` failure, so they were fixed the same way.

## Verification

| Check | Result |
|---|---|
| `cargo test -p acos-protocol` | pass |
| `cargo test -p acos-services` | pass |
| `cargo test -p acos-mcp` | pass |
| `cargo test -p acos-art --lib -- --test-threads=1` | pass (288 passed; 1 ignored) |
| `cargo test -p acos-art --tests -- --test-threads=1` | pass (19 targets) |
| `cargo test -p acos-cli --no-fail-fast` | 37/38 targets pass; only `sandbox_s8::hostile_live_run_is_gated_and_recorded_separately` fails its missing env prerequisite (`ACOS_S8_LIVE_HOSTILE=1`), env-gated by design |
| `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-cli --test sandbox_s8` | 7 passed, 1 counted skip (hostile live run) |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | pass |
| `cargo test -p acos-services --test modules_doc` | pass |
| Scenarios: `counter`, `net-network-real` (with `ACOS_NET_PASTA`), `net-loopback-offline`, `a11y-probe`, `tap-duplicate-bounds` | all `verify: pass` |
| `tools/verify/check-layout.sh` | pass before push |
