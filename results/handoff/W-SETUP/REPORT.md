# W-SETUP report

Branch: `v0110/first-run`. Base: `e8133a263` (`v0110/webview-hybrid`).
Commits: `716b61b9c`, `9b8819744`, `a20226ffb`, `78cd0022b`.

## Summary

| Area | Result | Key evidence |
| --- | --- | --- |
| 1. Locale-independent guest Java | Done | `javac -encoding UTF-8` on every runtime `javac` call. Clean `env -i HOME=...` run with empty build cache passed (`backend=acos-native`, `fidelity=art-reference`, 24 steps). |
| 2. First WebView engine download | Done | Download runs before the guest starts, prints progress on stderr, fails with retryable `WEBVIEW_ENGINE_UNAVAILABLE` naming URL and reason; `acos doctor --fetch-webview` and `webview_engine` check added. |
| 3. First-run docs walkthrough | Done | Clean-HOME install, `doctor`, install of sample APK, `verify`, `launch`, observe/tap/screenshot/logs/view/destroy all pass. Fixed four doc/CLI mismatches. |
| Extra: WebView pump cost | Done | `PUMP_MAX_STABLE` reduced from 8 to 2. Static page frames 18 → 6; total CPU about 0.36 s → 0.29 s; animation and Tuta Calendar still pass. |

## 1. Locale-independent guest Java

Every runtime `javac` invocation now passes `-encoding UTF-8` (`crates/acos-art/src/app.rs`, `launch.rs`, `session.rs`, and the hot-attach test helper). A clean-environment verification with a private `HOME` and empty build cache passed all 24 steps; prior behaviour failed as `GUEST_EXITED` in a non-UTF-8 locale.

## 2. First WebView engine download

- `EngineCache::download` streams `curl` output with `--silent --show-error`, polls the temporary file, and prints `acos-webview: engine download:` lines (`fetching`, MiB progress, `complete`). Failures include the URL and curl's reason; checksum, unzip and probe errors also name the URL.
- `EngineCache` now stores its URL and pinned SHA-256. The default pin is unchanged. A private test seam (`ACOS_WEBVIEW_ENGINE_URL`) overrides only the URL; the pinned SHA-256 still verifies bytes.
- `WebViewEngineUnavailable` / `WEBVIEW_ENGINE_UNAVAILABLE` added to `acos-protocol` (class `host_guard`, status `blocked`, retryable). Schemas regenerated.
- Launch prefetch runs in `acos-art` before any guest starts when `webview: real` is attached and the gate is enabled. The CLI also prefetches when the scenario explicitly requests `webview: real`. Failure returns the structured error and session exit with `retryable=true`.
- `acos doctor --fetch-webview` downloads and verifies early; `acos doctor` always reports `webview_engine` (`ok` or `warn` with cache, URL and fetch command). Docs updated in `docs/INSTALL.md` and `docs/ERROR_CODES.md`.

Live tests:

- Local HTTP 404 with private cache: exit 1, error names URL and reason; `acos verify` returned `code=WEBVIEW_ENGINE_UNAVAILABLE`, `class=host_guard`, `status=blocked`, `retryable=true`, with `details.cache` and `details.fetch_command`.
- One real download via `acos doctor --fetch-webview` into a private cache: exit 0, 12 progress lines, complete at 122.0 MiB in 12.1 s; engine verified; subsequent `doctor --json` reports `webview_engine: ok` with version and SHA-256.
- Positive scenario with that verified cache and rebuilt provider: `scenarios/webview-animation.yaml` passes.

## 3. First-run docs walkthrough

Clean private `HOME`, private prefix, release binaries from `.cache/target/release`.

Passed: `tools/release/install.sh --from-target ... --register-mcp`, `acos doctor` (healthy), `acos verify scenarios/counter.yaml`, `acos launch ... --keep --json`, `observe --tree`, `tap --id inc`, `observe --screenshot <absolute path>`, `logs --tag AcosCounter --min-priority I --json`, `view --once --json`, `view` (printed URL), `session destroy --json`.

Fixes in `README.md` and `docs/INSTALL.md`:

1. Quickstart now builds the sample fixture APK (`ACOS_APP_ONLY="counter" tools/build/build-apps.sh`); a fresh clone has no `fixtures/build/apps/counter.apk`, which failed with `APK_IO`.
2. Quickstart adds `<prefix>/bin` to `PATH`; `INSTALL.md` states where the wrappers land.
3. Screenshot command uses an absolute path; relative paths resolve under the session artifact directory, not the current directory, so `out/after-tap.png` was not written in the checkout.
4. `acos logs` quickstart adds `--min-priority I`; the default `W` filter hid the `AcosCounter` `I` records and returned zero matches. `acos view` notes Ctrl+C to stop.

## Extra check: WebView frame pump cost

Baseline provider had `PUMP_MAX_STABLE=8`. Each static page load pulled 18 frames total (two 9-frame bursts: one before the page load, one after), with CLI+guest CPU about 0.30–0.32 s and broker/chrome CPU about 0.04–0.06 s per `webview-cost-normal` run.

`PUMP_MAX_STABLE=1` is unsafe: `webview-animation` fails with `anim stuck` after 3 frames because one duplicate frame occurs between animation paints. `PUMP_MAX_STABLE=2` is the smallest passing value and tolerates one duplicate frame.

`webview-cost-normal` (3 runs after change): 6 frames total (3 after load start), CLI+guest CPU 0.26–0.27 s, broker CPU 0.01–0.04 s, total about 0.29 s; wall about 1.30 s versus 1.43 s baseline.

`webview-animation` (3 runs after change): 19 frames, total CPU 0.38–0.40 s (same as baseline 0.38–0.40 s), all pass.

Live validation after the change:

- `webview-*` positives: 32/32 pass.
- `negative/webview-*`: 30/30 fail as expected (27 `ASSERTION_FAILED`, 3 `APP_CRASHED`).
- Tuta Calendar via `tools/compat/run-app-set.py`: 5/5 `works`, 20-node tree, 2 taps OK; launch 563–919 ms, first frame 329–357 ms.
- `python3 tools/build/gen-webview-provider.py --check`: pass.

## Tests run

- `cargo test --release -p acos-webview --lib`: 128 passed (including new local HTTP download positive/negative unit tests).
- `UPDATE_SCHEMA=1 cargo test --release -p acos-protocol --test schemas`: pass.
- `cargo test --release -p acos-protocol`: 147 unit tests passed; `tests/scenarios.rs::every_checked_in_scenario_parses_and_validates` fails on existing `scenarios/wifi-first-use.yaml` (`service_ctl` module not attached), unrelated to this diff.
- `cargo test --release -p acos-cli failure::tests`: 13 passed.
- `cargo test --release -p acos-cli --bin acos doctor::tests`: 4 passed.
- `cargo test --release -p acos-mcp --test docs --test guide --test documentation_args`: 1 + 14 + 4 passed.
- `cargo test --release -p acos-services --test modules_doc`: 2 passed.
- `tools/verify/check-layout.sh` and `git diff --check`: clean.

## Not run / risks

- Full workspace test suite and full `scenarios/` matrix were not run. Lead command for the relevant suite: `tools/verify/workability.sh --tier 2 --profile release --no-build --only 'webview-*'`.
- `PUMP_MAX_STABLE=2` keeps only one duplicate-frame tolerance; `PUMP_MAX_STABLE=1` was measured failing. Under heavier host load, two consecutive identical frames could still stop the pump early.
- The download is still `curl` based and synchronous before guest launch; slow or failed networks now fail with one retryable code rather than `GUEST_EXITED`.
- `ACOS_WEBVIEW_ENGINE_URL` changes only the download URL; checksum pinning is unchanged. It exists as a test/mirror seam and is not named in user docs.
- Clean-HOME install reused already extracted API-34 runtime trees; extraction scripts were not re-run.
