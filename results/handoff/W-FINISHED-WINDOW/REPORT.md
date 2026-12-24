# W-FINISHED-WINDOW: finished activity window and finish handoff

## Summary

| Item | Result |
|---|---|
| Branch | `v0110/finished-window`, base `v0110/integration` (`c7c5e1c9c`), local commit `ba2dc578f` plus the follow-up commit |
| Original MMEX regression | Fixed by `ba2dc578f`: the guest accepts a host foreground chain only when the chain starts at the resumed token. MMEX CLOSE: **10 of 10** runs show `GeneralSettingsActivity` only, with no visible Tutorial text/node |
| Result ordering | `finish()` with a result, caller starts another Activity in `onActivityResult`: **pass** (`finish-result`); negative twin pinned `ELEMENT_NOT_FOUND` |
| `finishAffinity()` | Served end to end; same-affinity group tears down top to bottom, different affinity below stays live: **pass** (`finish-affinity`); twin pinned `ELEMENT_NOT_FOUND` |
| Stopped, not finished, covered Activity | Hidden from visible tree, state kept: **pass** (`finish-covered-state`, counter=1 after Back); twin pinned `ELEMENT_OFFSCREEN` |
| Existing finish handoffs | `finish-start` (`finish()` then `startActivity()`), `finish-superseded` (`startActivity()` then `finish()`), `finish-cleared-previous`, and 3 existing twins: **6 pass, 6 pinned fail**, all match YAML |
| Required live scenario set | **80 of 80** (names `task-start`, `flags`, `pending`, `notif`, `sysui`, `multiwindow`, `mproc`, `pip`, `window`, `dialog`, `opaque`, plus 6 new finish scenarios): **53 pass, 27 negative pinned fail, 0 differences, 0 false pass**. `webview-windows-off` hit the known unrelated launch-watcher `FORTIFY` SIGABRT once; rerun **pass** |
| Unit tests | `sysui4_result_ordering`: **5 passed**; `finish_affinity`: **1 passed**; `acos-art` guard driver: **1 passed** |
| Compat app set | 7 selected: **6 works** (Material Files, Element X, Element Classic, Money Manager Ex, Markor, KDE Connect); Twire **degraded `BLANK_WEBVIEW`** (uniform setup text rectangle) |
| Checks | `tools/verify/check-layout.sh`: ok; `git diff --check`: clean |
| Not run | Full 574-scenario suite, emulator/phone parity, private app offline run, isolated metrics, full workspace `cargo test` |
| Cost when unused | Zero new threads, processes, or guest classes on ordinary starts/resumes. New host work runs only in `activity_paused` for a finished record and in `finishActivityAffinity`; new guest binder query and map entry only for result/affinity finish paths |

## Root causes and fixes

### 1. Finished Tutorial window stayed visible after MMEX CLOSE

`LaunchMain.adoptHostForeground` accepted a host foreground chain when the caller was not at the chain head. The finished `TutorialActivity` token adopted the chain headed by the new `GeneralSettingsActivity` and was treated as foreground.

`ba2dc578f` adds `hostChainStartsAt(token, chain)` and rejects any chain whose first token is not `token`. The driver unit test checks the finished token, the live token, a chain with a live token below, and an empty chain.

MMEX live proof: 10 fresh launches, tap CLOSE, observe tree. All 10 have `GeneralSettingsActivity` active, `main` focused, 11 visible GeneralSettings nodes, and no visible Tutorial text; the Tutorial window is present only as a non-focused window with no visible nodes.

### 2. Result delivered after the finisher was destroyed; caller resumed too early

When a result-returning Activity finished, the host delivered the result only at destroy. The guest also resumed the caller itself before the host result arrived. AOSP sends `ActivityResultItem` + `ResumeActivityItem` when the finisher pauses, and the finisher stops/destroys after the caller handles the result.

- Host (`crates/acos-services/src/atms.rs`): `activity_paused` calls `deliver_result(token)` when the record is finished. `deliver_result` runs once and is not repeated at destroy.
- Guest (`crates/acos-art/guest/java/dev/acos/art/LaunchMain.java`): `launchLocalActivity(intent, requester, requestCode)` stores the caller in `sFinishResultCaller`. `runFinishSequence` skips local resume for that caller, waits for the host-delivered result to resume the caller, then stops and destroys the finisher.
- New test `a_finished_activity_delivers_its_result_when_it_pauses` in `sysui4_result_ordering.rs` fails if the pause-time delivery is removed.

Observed live order: `Result.onPause`, `Splash.onActivityResult 5 -1 result=42`, `Splash.onResume`, `Home.onCreate/onStart/onResume`, `Result.onStop`, `Result.onDestroy`.

### 3. `finishActivityAffinity()` did not finish the same-affinity group

- Host (`atms.rs`): `finish_activity_affinity` marks the token and activities below it in the task top-to-bottom while their manifest task affinity equals the target affinity, and stops at the first different affinity.
- Peer (`crates/acos-binder-peer/src/peer.rs`): new `acos.launch` transaction code 6 returns whether the host recorded a token as finished.
- Guest (`LaunchMain.java`): on host `finishActivityAffinity`, collects host-finished activities, sorts them top-down, marks them finished, suppresses ordinary finish watchers, and runs the finish sequence for the group. A new `acos-affinity-finish` daemon thread is created only on this path.
- Fixture (`fixtures/apps/finish-start`): `AffinityActivity` and `AffinityChildActivity` share task affinity `dev.acos.fixtures.finishstart.affinity`; `SplashActivity` keeps the default affinity so existing `finish-cleared-previous` behavior is unchanged.

Observed live order: `AffinityChild.onPause`, `Splash.onRestart/onStart/onResume`, `AffinityChild.onStop/onDestroy`, `Affinity.onDestroy`; no duplicate stop.

### 4. Stopped, not finished, covered Activity

`CoveredActivity` covers `SplashActivity`, which stops without finishing. While covered, only Covered nodes are visible and Splash nodes are hidden; Back resumes Splash with its counter preserved (`counter=1`). The negative twin expects `ELEMENT_OFFSCREEN` for Splash's title while covered.

## Fixtures and scenarios

| File | Purpose |
|---|---|
| `scenarios/finish-result.yaml` | Result handoff order and absent finished Result title |
| `scenarios/negative/finish-result-wrong.yaml` | Finished Result title must be absent (`ELEMENT_NOT_FOUND`) |
| `scenarios/finish-covered-state.yaml` | Stopped covered state hidden, state preserved across Back |
| `scenarios/negative/finish-covered-state-wrong.yaml` | Covered Splash title must be `ELEMENT_OFFSCREEN` |
| `scenarios/finish-affinity.yaml` | Same-affinity group destroyed, Splash resumed |
| `scenarios/negative/finish-affinity-wrong.yaml` | Destroyed AffinityChild title must be `ELEMENT_NOT_FOUND` |
| `fixtures/apps/finish-start` | Added `ResultActivity`, `CoveredActivity`, `AffinityActivity`, `AffinityChildActivity`, Splash buttons/counter/logs, manifest affinities |

## Details of live runs

### Finish handoff scenarios

Final run after fixture rebuild: **12 of 12** matched YAML: 6 pass and 6 negative pinned failures:

- Pass: `finish-affinity`, `finish-cleared-previous`, `finish-covered-state`, `finish-result`, `finish-start`, `finish-superseded`.
- Negative twins: `finish-affinity-wrong` (`ELEMENT_NOT_FOUND`), `finish-cleared-previous-wrong` (`ELEMENT_NOT_FOUND`), `finish-covered-state-wrong` (`ELEMENT_OFFSCREEN`), `finish-result-wrong` (`ELEMENT_NOT_FOUND`), `finish-start-wrong-home` (`ASSERTION_FAILED`), `finish-superseded-wrong` (`ELEMENT_OFFSCREEN`).

### Required keyword set

The initial batch run had one non-matching result: `webview-windows-off` died with `FORTIFY: pthread_mutex_lock called on a destroyed mutex` in `acos-launch-wat`, the known unrelated launch-watcher SIGABRT. Its rerun passed. All 80 unique scenarios gave the result their YAML declares (53 pass, 27 negative pinned failures, no false pass).

### Compat app set

Command: `run-app-set.py --only "Money Manager,Markor,Element,Material Files,KDE Connect,Twire"`.

- Works: Material Files 1.7.5, Element X 26.12.0, Element Classic 1.6.62, Money Manager Ex 5.5.15, Markor 2026.10.0, KDE Connect 1.37.6.
- Twire 2.12.3: `degraded`, `BLANK_WEBVIEW` (setup text rectangle uniform, 0 ink px). A standalone retry did not start because another worktree held a 20 GiB ART reservation and host `MemAvailable` was 16 GiB, below the shared-slot admission requirement.

## Tests run

| Command | Result |
|---|---|
| `cargo test --release -p acos-services --test sysui4_result_ordering --test finish_affinity` | **5 passed + 1 passed** |
| `cargo test --release -p acos-art --lib launch_main_adopts_host_foreground_only_when_chain_starts_at_token` | **1 passed**, 370 filtered out |
| `tools/verify/check-layout.sh` | ok (`check-private: ok`, `check-layout: ok`) |
| `git diff --check` | clean |

No existing scenario assertion was changed. No documentation contract changed; generated docs were not regenerated.

## Remaining

- None for this slice.
- Twire compat retry remains open due to shared-slot availability; its failure is not on the finish/result path.
- Full scenario suite and release gates are for the integration lead.
