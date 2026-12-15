# MODAL-DUPES: modal nodes duplicated across windows (A5)

## Summary

| Item | Result |
|---|---|
| Bug | RN `Modal` nodes walked under both `main` and the dialog window; live `acos_tap {"text":"Close"}` failed `AMBIGUOUS_SELECTOR` with 2 matches |
| Root cause | Guest `appendViewJson` followed `ViewGroup.getChildAt()` of `ReactModalHostView`, which forwards to the dialog's real root view, then walked the same nodes again from the dialog window |
| Fix | Shared `ViewChildren.childAt` helper keeps `getParent() == group` as fast path, otherwise keeps the child only if the group is an ancestor; applied to `LaunchMain` (`appendViewJson`, `checkViewAnimations`, `walkViews`/`probeInputTree`), `AppMain` (`dumpNode`, `downgradeRipples`), `SessionMain` (`downgradeStateListAnimators`). Same-window wrappers forwarding to an internal child container keep their children; other-window/detached forwarded children are skipped. Virtual accessibility-provider traversal unchanged. |
| Budget nit | `appendViewJson` resolves/skips forwarded or null children before the node budget check |
| Before (RefApp Support modal) | live `node_count: 49` (31 main + 9 dialog visible, with dialog nodes repeated under `main`); raw tree 351 main + 31 dialog; `tap Close` → `AMBIGUOUS_SELECTOR`, candidates `n28_` (`main`) and `n9_` (`window-2#1`) |
| After (same repro) | `node_count: 40` (31 main + 9 `window-2#1`); raw tree 328 main + 31 dialog; `tap Close` passes, resolves only `n9_` in `window-2#1` |
| Automated proof | New ignored live-channel test `crates/acos-cli/tests/modal_forward.rs` (`forwarded_dialog_children_appear_once_under_dialog_window`): passes with fix, fails without ancestor check (2 Close nodes instead of 1) |
| Negative twin | `scenarios/negative/modal-forward-wrong.yaml` is a real wrong text claim on the dialog button (`ASSERTION_FAILED`); scenarios cannot assert selector uniqueness because `acos verify` takes the first match |
| Not done | No text/bounds dedupe and no hiding of lower windows (by design: only skip children whose parent chain lacks the walking group) |

## Root cause and fix

`ReactModalHostView` (RN 0.81.4) overrides `getChildCount()`/`getChildAt()` to forward to
`dialogRootViewGroup`, which is parented in the Dialog window. Walking `main` reached that
forwarded child even though its real parent is the dialog root, then the dialog window walked the
same nodes again. `acos verify` scenarios take the first match and therefore did not surface the
duplicate; the live `acos serve` channel did (`AMBIGUOUS_SELECTOR`).

`crates/acos-art/guest/java/dev/acos/art/ViewChildren.java` is the one shared helper used by every
guest `ViewGroup.getChildAt` walker. It returns `null` for null/forwarded children whose parent
chain does not include the walked view group. AOSP `ViewGroup.addTransientView` sets the transient
view's parent to the group, and a same-window wrapper forwarding to an internal child added with
`super.addView` has the walked group in the ancestor chain, so both are kept. A child forwarded from
another window or a detached root is skipped. `appendViewJson` skips those children before checking
or decrementing the node budget, so truncation is not set falsely.

## Fixture and scenarios

- `fixtures/apps/modal-forward`: `ForwardingGroup` forwards `getChildCount`/`getChildAt` to an
  `AlertDialog` content `LinearLayout` (RN `ReactModalHostView` shape); `WrapperGroup` forwards to a
  same-window internal `FrameLayout` child added with `super.addView` and shows `Wrapped label`.
  The dialog has a `Close` button.
- `scenarios/modal-forward.yaml`: launches, asserts `Wrapped label` under the Activity window, opens
  the dialog, asserts `Modal body`/`Close`, taps `Close` by text, asserts status `Closed` and dialog
  gone. The scenario path does not assert uniqueness; the live-channel test does.
- `scenarios/negative/modal-forward-wrong.yaml`: same flow with a deliberately wrong text
  expectation on `Close`; expects `fail` + `ASSERTION_FAILED`.
- `crates/acos-cli/tests/modal_forward.rs`: launches `modal-forward.apk` over `acos serve` and
  asserts exactly one `Close` node, zero dialog nodes (`Close`/`Modal body`) under `main`, the
  same-window `Wrapped label` present under `main`, and `acos_tap {"text":"Close"}` succeeds on the
  dialog window node.

## RefApp A5 repro (MCP, built debug binaries)

Before: `acos_tap {"content_desc":"Support RefApp"}` then `acos_observe_tree`:
`windows: 2`, `node_count: 49`; raw tree `main` 351 nodes + `window-2#1` 31 nodes;
`acos_tap {"text":"Close"}` → `AMBIGUOUS_SELECTOR`, `count: 2`, candidates `n28_` (`main`) and
`n9_` (`window-2#1`), both `[813,1484][918,1537]`.

After fix: same calls → `windows: 2`, `node_count: 40`; raw tree `main` 328 nodes + `window-2#1`
31 nodes; `Close` only under `window-2#1` (`n9_`); `acos_tap {"text":"Close"}` → `status: pass`,
tapped `n9_` at `(865,1510)`, modal dismissed (`changes.removed` 32 dialog nodes).

## Verification

| Suite | Result |
|---|---|
| `cargo test -p acos-art` | pass (271 unit + 3 cam_sink + 9 cleanup; cleanup needed shared dexprogs symlink) |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | pass |
| `cargo test -p acos-services --test modules_doc` | pass |
| `cargo test -p acos-cli --test modal_forward -- --ignored` | pass with fix; fails without ancestor check (`left: 2, right: 1`) |
| `scenarios/modal-forward.yaml` | pass |
| `scenarios/negative/modal-forward-wrong.yaml` | fail with `ASSERTION_FAILED` (expected) |
| `scenarios/refapp-support.yaml` | pass |
| `back-layers`, `layer0-overlay-stack`, `a11y-probe`, `a11y-overlay-basic` | pass |
| `p11-dialog`, `w15-dialog-menu`, `w15-dialogs-menus`, `w27-dialog-window`, `w54-dialog-pixels` | pass |
| `mproc3-two-process` | pass |
| `tools/verify/check-layout.sh` | pass |

## Running the live regression test

`crates/acos-cli/tests/modal_forward.rs` is `#[ignore]` because it needs real ART:

1. `ACOS_APP_ONLY=modal-forward tools/build/build-apps.sh` (builds `fixtures/build/apps/modal-forward.apk`).
2. `cargo build -p acos-cli -p acos-art` (the test uses the `acos-art` next to `acos`, or `ACOS_ART_BIN`; it fails
   loudly if neither exists).
3. `env -u TMPDIR tools/art-runtime/run-exclusive.sh --task modal-forward -- tools/guard/guarded.sh --mem 12G --time 600 -- cargo test -p acos-cli --test modal_forward -- --ignored`
