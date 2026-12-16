# V091-W2-COMPACT — compact tree interactive nodes + gralloc handle check + warm harness exe filter

## Summary

| Item | Status | Key result |
|---|---|---|
| Compact tree keeps interactive nodes, merges labels, no duplicate rows | Done | Visible `clickable`/`long_clickable`/`scrollable` nodes kept; first contained/descendant label hoisted into `text`/`content_desc`; source label absorbed; compact tree growth minimal (see table) |
| Selector `text:` taps reach clickable parent bounds | Done | Merged labels only come from bounds contained in the interactive node, so the child label's centre always lies inside the clickable parent; new fixture scenario verifies the tap changes the parent's state |
| gralloc handle validation | Done | `gralloc0_valid_handle` now `fstat`s fd, requires `stride > 0`, checked size math, and `handle_bytes <= st_size`; native test covers negative stride, oversized handle and overflow |
| `d2_warm.py` product detection | Done | Uses `/proc/<pid>/exe` basename prefixes (`acos*`, `dalvikvm*`, `bwrap*`, `pasta*`, `chrome*`, `app_process*`) and cgroup identity instead of `comm` (`Name:`) prefix; unit tested |
| Real-app compat `--only Breezy,Gaten,Jerboa,Tusky` | Pass | All 4 `works`; Breezy Weather 6.2.2 `works` (was `launched`, no tappable targets) |

## Compact tree size (before → after, simulated from full tree artifacts with the old/new filters)

| Screen | Nodes | Clickable rows | Nodes JSON bytes | `--text` bytes |
|---|---|---|---|---|
| counter (`out/counter/tree/2.json`) | 4 → 4 | 1 → 1 | 1348 → 1348 (0) | 320 → 320 (0) |
| gaten-home (`out/gaten-home/tree/10.json`) | 35 → 36 | 14 → 15 | 9906 → 10083 (+177, +1.8%) | 1618 → 1654 (+36) |
| Breezy Weather first-run Locations (`tree/1.json`) | 6 → 6 | 0 → 4 | 1768 → 1758 (-10, -0.6%) | 354 → 388 (+34) |
| Jerboa onboarding (`tree/4.json`) | 4 → 4 | 1 → 1 | 1357 → 1357 (0) | 421 → 421 (0) |

Breezy's four clickable rows now carry labels from their contained labelled nodes; the old tree had the same count of labelled leaf rows but `clickable:false`, which is why the size is flat while tappable targets go 0 → 4.

## Verification

| Check | Result |
|---|---|
| `cargo test -p acos-protocol -p acos-cli -p acos-mcp` (all targets) | Pass; `sandbox_s8::hostile_live_run_is_gated_and_recorded_separately` needs `ACOS_ALLOW_ART_SKIP=1` on a non-hostile host (counted skip, passes with env; unrelated to this change) |
| `cargo test -p acos-art --test gralloc_shim_native` | Pass (6/6) |
| `python3 -m unittest discover tools/bench` | Pass (71/71) |
| `tools/verify/check-layout.sh` | Pass |
| `scenarios/compact-tree-interactive.yaml` | Pass |
| `scenarios/negative/compact-tree-interactive-wrong.yaml` | Fail as expected: `ASSERTION_FAILED` |
| `counter`, `gaten-home`, `a11y-probe`, `tap-duplicate-bounds`, `covered-screens`, `text-clear`, `hw-bitmap-draw` | Pass (hw-bitmap-draw passed after rebuilding stale copied `hw-bitmap-probe.apk`) |
| Compat `--only Breezy,Gaten,Jerboa,Tusky` | Gaten `works` 16 nodes/2 taps; Jerboa `works` 18/2; Breezy `works` 22/2; Tusky `works` 6/2 |
| `before merge origin/release/0.9.0` | Merged cleanly (no conflicts) |

## Notes

- No protocol schema change: compact rows keep the existing `text`/`content_desc` fields; `long_clickable` is copied when present, and generated `docs/MCP.md` was regenerated from descriptors.
- Labels are only merged when the source node is non-interactive and its bounds are contained in the interactive node; a nested interactive child is never absorbed.
- The shared `/home/Qui/Projects/acos/.cache/art/sysroot` was not modified.
