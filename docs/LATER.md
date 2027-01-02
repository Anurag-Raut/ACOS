# Think-later list

These items are unscheduled. Validate the expected benefit before implementation.

## Fix long MCP replies in multi-step tasks

**Done (v0.12.0).** Lean launch and handled action replies trim redundant default/diagnostic fields by default (preserving full diagnostics on `verbose: true` or any failure/unhandled/unsettled action), `raydo_observe_tree` supports `query`, `clickable_only`, and `include_bounds: false` (adding `role` while preserving pagination and truncation flags), `raydo_tap` supports `clickable_only: true` to pick a unique enabled button over a same-text title without silent ambiguity, and `tools/bench/agent_efficiency.py` enforces a sequence-level byte/token ceiling (`mcp_sequence_total_bytes < 12288`, `mcp_sequence_total_tokens < 3072`).

**Observed cost.** One launch, three taps and one tree read returned about 21,750 characters of JSON before client formatting.
Each tap returned about 2,700 characters. The target alone used 728–749 characters.
The script paged through the tree and printed labels, clickability and bounds.
It selected a title instead of a button with the same label. It also pressed Back until the app closed when a search hint changed.
These were script errors. The trace does not prove that reply length caused them.

### Proposed fix and acceptance tests

1. Reproduce the flow on a neutral fixture. Compare existing [compact replies](AGENT_GUIDE.md#v080-migration-lean-replies), filtered CLI output and the proposed MCP replies.
2. Offer a short action result with success, handling, settle status, relevant changes and errors. Keep full evidence and diagnostics available on demand.
3. Let agents request matching controls or selected fields. Return label, role, enabled and clickable state, and a usable selector. Include bounds when requested. Preserve pagination and truncation flags.
4. Test a title and button with identical labels. Select the unique enabled button when requested. If multiple controls qualify, report ambiguity without tapping.
5. Check for stable screen markers such as navigation tabs even when hints change. An incomplete tree cannot establish absence. Verify the flow stops safely on an unknown screen.
6. Repeat the same sequence on two builds. Require matching outcomes, fewer total agent-visible tokens and no extra calls. Check a deliberate failure and access to full diagnostics.
7. Record per-call bytes, total tokens and call counts in the [agent efficiency benchmark](../tools/bench/agent_efficiency.py). Set a regression limit for the whole sequence. Preserve existing client contracts.

## Graphics (owner, 2026-11-18)
- **GPU-backed AHardwareBuffer on the real-GPU path (`mesa-host`)** — ~1–1.5 weeks. Lets screenshots and HARDWARE bitmaps work on the AMD/Intel GPU path (Mesa cannot import Raydo's memfd gralloc handles today). Seam: Mesa's `IMapper::getService` -> staged passthrough mapper + a GPU mode in `gralloc_shim.c`. Evidence: `results/handoff/GPUSPIKE/README.md` (branch `gpuspike`).
- **GPU-drawn (hwui hardware) app windows** — ~5–6 weeks. HARDWARE bitmaps, `TextureView` and `RenderNode`s with their effects already draw on the CPU with the framework overlay, so this is now a speed question only; can run on SwiftShader or the real GPU. Conflicts with the 2026-11-12 compositor rule and weakens bit-exact frames; needs owner approval and a measured bottleneck. Cheaper interim for HARDWARE bitmaps in Views: copy-to-CPU patch in the software canvas (days; GLSPIKE4 option B).

## Session Controller

Keep one Session Controller process per Session. Do not pursue a Host-wide controller or shared worker pool.
Each Session still needs private permissions, activity and window state, and Binder handles.
Linux already shares executable pages. No measured savings justify the added isolation and scheduling complexity.
