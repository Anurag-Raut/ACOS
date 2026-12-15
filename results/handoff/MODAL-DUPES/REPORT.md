# MODAL-DUPES: modal nodes duplicated across windows (A5)

## Summary

| Item | Result |
|---|---|
| Bug | RN `Modal` nodes walked under both `main` and the dialog window; `acos_tap {"text":"Close"}` failed `AMBIGUOUS_SELECTOR` with 2 matches |
| Root cause | Guest `appendViewJson` followed `ViewGroup.getChildAt()` of `ReactModalHostView`, which forwards to the dialog's real root view, then walked the same nodes again from the dialog window |
| Fix | Skip a `ViewGroup` child whose real `getParent()` is not that group (`LaunchMain.java`); virtual accessibility-provider traversal unchanged |
| Before (RefApp Support modal) | `node_count: 49` (31 visible main + 9 dialog, with dialog nodes repeated under `main`); raw tree 351 main + 31 dialog; `tap Close` → `AMBIGUOUS_SELECTOR`, candidates `n28_` (`main`) and `n9_` (`window-2#1`) |
| After (same repro) | `node_count: 40` (31 main + 9 `window-2#1`); raw tree 328 main + 31 dialog; `tap Close` passes, resolves only `n9_` in `window-2#1` |
| Tests | New fixture `modal-forward` + positive `scenarios/modal-forward.yaml` + negative `scenarios/negative/modal-forward-wrong.yaml` (`ASSERTION_FAILED`); unit + doc tests + regressions + `refapp-support` pass |
| Not done | No text/bounds dedupe and no hiding of lower windows (by design: only skip children owned by another parent) |

## Root cause and fix

`ReactModalHostView` (RN 0.81.4) overrides `getChildCount()`/`getChildAt()` to forward to
`dialogRootViewGroup`, which is parented in the Dialog window. Walking `main` reached that
forwarded child even though its real parent is the dialog root, then the dialog window walked the
same nodes again.

In `crates/acos-art/guest/java/dev/acos/art/LaunchMain.java` `appendViewJson`, a child is now
kept only when `child.getParent() == g`; other children are skipped before consuming budget.
AOSP `ViewGroup.addTransientView` sets the transient view's parent to the group, and RN
`ReactViewGroup`/`ReactRootView` do not override `getChildAt`, so legitimate children remain.
`AccessibilityNodeProvider` virtual descendants (`AccessibilityNodeInfo`) are still appended.

## Fixture and scenarios

- `fixtures/apps/modal-forward`: `ForwardingGroup` forwards `getChildCount`/`getChildAt` to an
  `AlertDialog` content `LinearLayout` (RN `ReactModalHostView` shape); dialog has a `Close` button.
- `scenarios/modal-forward.yaml`: launches, opens dialog, asserts `Modal body`/`Close`, taps
  `Close` by text (must be unambiguous), asserts status `Closed` and dialog gone.
- `scenarios/negative/modal-forward-wrong.yaml`: same flow, deliberately wrong text assertion;
  expects `fail` + `ASSERTION_FAILED` (old bug would report `AMBIGUOUS_SELECTOR`).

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
| `scenarios/modal-forward.yaml` | pass |
| `scenarios/negative/modal-forward-wrong.yaml` | fail with `ASSERTION_FAILED` (expected) |
| `scenarios/refapp-support.yaml` | pass |
| `back-layers`, `layer0-overlay-stack`, `a11y-probe`, `a11y-overlay-basic` | pass |
| `p11-dialog`, `w15-dialog-menu`, `w15-dialogs-menus`, `w27-dialog-window`, `w54-dialog-pixels` | pass |
| `mproc3-two-process` | pass |
| `tools/verify/check-layout.sh` | pass |
