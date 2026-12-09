# HELLO-VIEWS-NFF: `hello-views` failed with `NO_FRESH_FRAME` after a key action

## Symptom

`scenarios/hello-views.yaml` failed 3/3 on `origin/main` (`68d3d5b3a`). Step 23 is the first
Back (`key: back`, `settle: content`) after the two rotations. Its tree request answered:

```
{"cmd":"tree","code":"NO_FRESH_FRAME","error":"C1 has stored no buffer yet"}   (context "key", infra_timeout, retryable)
```

The step's own evidence says why: `handled_evidence.source = host_window_removed`
(`published: 2, acked: 0`). The window was gone. Nothing is drawn after the last window of
a task is removed, so the content settle (which binds the settled tree to pixels) had no
frame to bind and `NO_FRESH_FRAME` was the honest answer.

## Not a frame-store regression

The C1 frame store, `acos-wm`, `launch.rs` and the key-to-tree flow are unchanged in
behaviour and honest. The first Back finished the app's task because the soft input was no
longer up. The scenario assumed it was.

## Bisect

The scenario file has not changed since `9a5a7c653` (MERGE040C backsettle, 2026-11-18), so
the scenario is the same at every point below (main's copy was used for every probe).

| commit | result |
|---|---|
| `7dd03e50d` (parent of REFAPPBACK3, with the later FLAKEFIX `acos-art` changes applied so the old tree runs on today's shared sysroot) | **pass**, 28 steps |
| `a427e5198` REFAPPBACK3 (same FLAKEFIX patch) | **fail**, `NO_FRESH_FRAME` at step 23 |
| `v0.4.0`, `v0.4.1`, `v0.6.3`, `v0.6.4`, `origin/main` | **fail**, same step, same error |

So the breaking commit is `a427e5198` "REFAPPBACK3: hide stale soft input on non-editor
window focus change (AOSP ImeVisibilityStateComputer)", 2026-11-19. It first shipped in
v0.4.0. The tags v0.6.3 and v0.6.4 were already red; this is not a v0.6.4..main regression
(multiwindow, media M4a, jobs and battery commits are not involved).

(The old tags only build with a one-line `#[allow(invalid_runtime_symbol_definitions)]` in
the frozen `acos-native-loader` crate on today's toolchain; it was applied locally for the
bisect and is not part of this change.)

## Cause

`hello-views` types into `input`, rotates to landscape and back, then expects the soft input
to be up so that the first Back is taken by the IME and the second finishes the task.

Each rotation recreates the Activity. The launcher log shows, at the first recreate:

```
ACOSIME startInput hid the soft input (reason=HIDE_UNSPECIFIED_WINDOW window=0x100000018
        flags=0xf softInputMode=0x120 windowFlags=0x80810100)
```

`softInputMode 0x120` is `SOFT_INPUT_STATE_UNSPECIFIED` plus `adjustPan` (the layout has no
scroll container, so `ViewRootImpl` resolves UNSPECIFIED to PAN, not RESIZE). AOSP's
`ImeVisibilityStateComputer.computeState` hides the soft input for a newly focused window
in that case, and REFAPPBACK3 implemented that rule (it was needed so a RefApp overlay
window's Back is not swallowed by a stale keyboard). It is the correct Android behaviour.
Before REFAPPBACK3 ACOS ignored window focus changes, so the keyboard stayed up through the
rotations and the scenario passed by accident.

With the keyboard gone, the first Back reaches the Activity and finishes the task. The
`settle: content` rule then asks for a tree bound to pixels, and there are none, so
`NO_FRESH_FRAME` is raised. That check stays strict: with no window there really is no
frame, and the `back: {}` step (strict, `window-gone`) is the step that is allowed to bind
on an empty forest.

## Same cause, second scenario

`scenarios/multi-activity.yaml` and `scenarios/negative/multi-wrong-after-back.yaml` spent a
first `key: back` on the keyboard for the same reason. They fail the same way on `main`:
`SecondActivity` taking focus (no focused editor, UNSPECIFIED/PAN) hides the keyboard
(`startInput hid the soft input ... window=0x100000019`), so the first Back finishes
`SecondActivity` and the next Back finishes `MainActivity`. multi-activity failed its
lifecycle `assert_log` on `main` for that reason.

## Fix (scenarios only; the engine is correct)

* `hello-views`: after the second rotation, `tap` the restored, focused `input`. That calls
  `showSoftInput` (`ACOSIME showSoftInput ... shown=true`), so the IME is up again and the
  documented layer order holds: the first Back hides the keyboard (`back-down hid the soft
  input`), the second finishes the task (`window-gone`). A new `assert_text` (`clicks: 2`)
  right after the keyboard Back proves the Activity is still alive. (If that Back ever
  finishes the task again, the `key` step itself stops the run with `NO_FRESH_FRAME`
  before this assertion runs; that error's class is tracked separately.) (No
  `bounds` there: `settle: content` is not geometry evidence, and the checker says so.)
* `multi-activity` and `negative/multi-wrong-after-back`: drop the `key: back` that was
  meant for the keyboard; one `back` does what the scenario is about. Comments updated.

Nothing was loosened: no assertion was removed or weakened, `expectation` is unchanged
(`pass`, `pass`, `fail`), and the `NO_FRESH_FRAME` path is untouched.

The regression test is the scenario itself, which is what failed: `hello-views` now carries
the re-open tap and the post-Back `assert_text`; `negative/multi-wrong-after-back` still
fails strictly on the right assertion (`expected text exactly "Goodbye", got "Hello"`).

## Results

Run with `acos verify <scenario> --engine art` on the worktree build (debug), fixtures
rebuilt with `tools/build/build-apps.sh`.

| run | before | after |
|---|---|---|
| `hello-views` | 3/3 fail (`NO_FRESH_FRAME`, step 23) | **5/5 pass**, 30 steps |
| `multi-activity` | fail (log assertion) | pass |
| `negative/multi-wrong-after-back` | fails, for the wrong reason (task finished) | fails on `assert_text` "Goodbye" vs "Hello" (as designed) |
| other scenarios | | pass: counter, form-validation, egl-probe, camera-probe, media-off-honest, multiwindow-split, multiwindow-freeform, multiwindow-two-activity, back-layers, back-layers-ime, multi-activity-finish, multi-activity-late-finish, w38-multi-activity, rot1-rotate, v1-hello-views, v1-recreate, w17-hello-views-hint |

`cargo test --no-fail-fast -p acos-art -p acos-wm -p acos-services -p acos-cli -p acos-protocol
-p acos-verify` (guarded, run-exclusive): all targets pass except the following. No Rust
source changed in this PR, so none of them can come from it.

* `acos-cli --test sandbox_s8` needs the opt-in `ACOS_S8_LIVE_HOSTILE=1`, and
  `acos-protocol --test scenarios` needs `camerax-probe.apk`, which needs network
  (`tools/fetch/fetch-camerax-deps.sh`). With `ACOS_ALLOW_ART_SKIP=1` that target passes, including
  `every_checked_in_scenario_parses_and_validates` over the edited scenarios.
* `acos-art --test cleanup`: `guest_cannot_overwrite_boot_art_or_the_classpath` fails
  deterministically in this worktree (a shared canary input's md5 changes during the run); it does
  not use scenarios or the code touched here. `leak_scan_is_scoped_to_this_tests_own_processes`
  failed once and passed on rerun (host load from other runs). Neither is investigated here.
* Missing-fixture failures (`negative_verify`, `run_dex`, `apk_facts_cache`) pass after
  `build-fixtures.sh`, `build-negative-apps.sh`, `build-dogfood-apps.sh`.

Doc checks: `cargo test -p acos-mcp --test docs --test guide --test documentation_args` pass;
`tools/verify/check-layout.sh` ok.

## Observation (not changed here)

When a `settle: content` input finishes the whole task, the step reports
`NO_FRESH_FRAME` as `infra_timeout`, `retryable`. Retrying cannot help, so the class is
misleading, and the step could say "the task finished" instead. It is left alone: changing it
is a contract decision, and this change is about the scenarios' stale IME assumption.
