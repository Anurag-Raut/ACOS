# V012-HOT-RELOAD: see a code change in the running app

`acos session reload --session <id> --apk <new.apk>` puts a new build of a Java,
Kotlin or Compose app into the live Session. MCP has the same operation
(`acos_service_ctl {module: app, op: reload}`), and so has a scenario
(`service_ctl` step).

## Summary

| Question | Answer |
|---|---|
| Changed method body, added method, field or class | Swapped, same process, state kept |
| Changed string, layout or asset | Swapped, visible activity recreated |
| Changed manifest, native library, removed member, static initializer | `app_restarted` with the reason, app data kept |
| Other package or signer | Refused, the app does not change |
| Command until the new text is on screen (20 runs) | Median 214 ms, maximum 262 ms (target < 1 s) |
| 20 reloads in one Session | No crash, same process, PSS 124 → 134 MiB and flat |
| Start cost without a reload (10 interleaved starts) | 306 ms before, 307.5 ms after; PSS 125.1 and 125.2 MiB |
| New launch flag, new default, weaker sandbox | None |
| Live view | Stays live on a swap; opens the new guest after a restart |

## How it works

1. The Session Controller compares the two APKs by content: the manifest, native
   libraries, files, and each class without its DEX index numbers.
2. It writes the new APK, one DEX file per changed class and the agent into the
   app's `code_cache`.
3. The guest makes ART debuggable for the first reload. It does this with a short
   method trace, so the Session needs no launch flag. ART then redefines all
   changed classes in one step.
4. The guest changes the resource paths as Android does for a replaced package,
   and recreates the visible activities. Stopped ones follow when they return.
5. If any step refuses, the app starts again with the new APK, and `reason` has
   the text from the compare or from ART.

The decision and its trade-offs are in ADR-0035 (`DECISIONS.md`).

## Acceptance

| # | Check | Result |
|---|---|---|
| 1 | Fixture builds | `fixtures/apps/hot-reload`, seven APKs from `tools/build/build-apps.sh`. The Compose app is **not** in the repository, see Limits |
| 2a | `scenarios/hot-reload-body.yaml` | pass |
| 2b | `scenarios/hot-reload-members.yaml` | pass |
| 2c | `scenarios/hot-reload-resources.yaml` | pass |
| 2d | `scenarios/hot-reload-all.yaml` (also `no_change`) | pass |
| 2e | `scenarios/hot-reload-restart.yaml` | pass |
| 2 | `negative/hot-reload-restart-not-swapped.yaml` | ASSERTION_FAILED at `/mode`, as intended |
| 2 | `negative/hot-reload-old-text.yaml` | ASSERTION_FAILED on the text, as intended |
| 3 | `scenarios/hot-reload-refused.yaml` | pass (`SIGNATURE_MISMATCH`, `PACKAGE_MISMATCH`) |
| 4 | 20 reloads | see below |
| 5 | Time until the new text | see below |
| 6 | Live view | see below |
| 7 | Compare tests | 4 tests in `crates/acos-art/src/hot_reload.rs` |

The scenarios prove the same process with a static field, and the kept state with
a saved instance value, a preference and typed text.

## Numbers

Release build, one Session, animations on.

| Measurement | Result |
|---|---|
| First reload of a Session, code (guest swap / total) | 100–140 ms / 240–285 ms |
| Later reload, code or resources (guest swap / total) | 40–70 ms / 173–205 ms |
| 20 reloads, Java fixture, code and resources in turn: command until the settled tree | median 214 ms, maximum 262 ms |
| 20 reloads, Compose app (27 MB APK) | median 222 ms, maximum 295 ms |
| Restart fallback | 350–430 ms |
| Compare of a 227 MB APK with itself | 129 ms |
| PSS over 20 reloads, Java fixture | 124.1 → 132.7 → 134.2 MiB |
| 45 reloads, Compose app | private memory 37 → 45 MiB; mapped APK pages move between 197 and 302 MiB, ART's collector frees them |

ART keeps the DEX data of each redefined class. After 256 MiB of it, the next
reload starts the app again, so the memory has a limit.

**Live view.** A client of the frame stream got new frames in the same connection
for a code swap and a resource swap. After a restart the hub reported a new guest
number and closed the stream with `SESSION_REPLACED`; a new request gave frames
at once. This is the same path as `acos session reset`, and the page follows it.
The check used the HTTP streams, not a browser.

**ARM apps.** The fixture with an `arm64-v8a` library runs translated and swaps
too. These processes come from a zygote and refused the agent at first; the agent
now sets ART's own JDWP permission before it attaches.

## Limits

- The repository has no Kotlin or Gradle build, so the Compose app was made
  outside it. Three builds of it were checked by hand: a changed text and an added
  composable swapped with `rememberSaveable` state kept; a removed one started the
  app again with the reason. No scenario in the repository covers Compose.
- `Application.onCreate` and static initializers do not run again.
- A Kotlin edit that removes a lambda removes a method, so it starts the app again.
- A swap needs the app in the foreground. If another app or a system dialog is
  on top, the app starts again.
- A Session with split APKs is refused.
- After the first swap the process runs in ART's debuggable mode. Do not measure
  app speed there.
- The opt-in Host Zygote (`ACOS_ART_ZYGOTE=on`) was **not** tested: the shared
  boot image on this Host is too old for it.
- `acos session reset` after a swap starts the new APK.

## Tests

Crate tests on the feature branch: `acos-protocol` 186, `acos-verify` 292,
`acos-mcp` 204, `acos-cli` 631 and `acos-art` 460 passed. The failures were missing
prerequisites of that checkout (testlab APKs, corpus APK, `net-echo-server.apk`,
live hostile run) and one `shared_mount` test that passed in the next run.
