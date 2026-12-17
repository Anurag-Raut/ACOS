# ACOS Architecture Explorer — Status & Maintenance Guide

`docs/explorer/explorer.html` is ONE hand-maintained, self-contained offline file (zero external CDNs/scripts, no generator, no build step, no server).
Structure: header comment, `<style>`, 3-pane Obsidian-style Architecture Explorer markup, `<script type="application/json" id="app-data">` (DATA), and one `<script>` containing the `<canvas>` 2D hierarchical Tree + optional Force graph engine, flow animator, and reading-pane renderer. Opens directly via `file://`.

## Current Snapshot (ACOS `v0.9.0`)
- **Zero file/crate/symbol bloat:** Keeps lightweight, non-drillable `repo_refs` (`Where it lives in code`) only as quiet monospace pointers inside Component/Concept notes and Flow stages — no raw `.rs` file trees or symbol dumps.
- **3-level conceptual hierarchy (`Tree` default, `Force` optional):**
  - `L0 · System`: 8 active Domains across 4 labeled architectural layers (`Layer 1 · Entry & Contract` → `Layer 2 · Prepare & Verify` → `Layer 3 · Session & Guest` → `Layer 4 · OS Bridge & Host-Shared`) with optional `Flat Components`, `Show Frozen (Rust VM)`, and `Show Deferred` toggles in `⚙`.
  - `L1 · Domain`: In **Tree** mode, a dashed `"Inside: <Domain>"` boundary holding its Components top-to-bottom, with external 1-hop Upstream/Downstream context outside the boundary; scoped **Force** views show the internal Components and omit external neighbors.
  - `L2 · Component`: In **Tree** mode, a dashed `"Inside: <Component>"` boundary holding its 3–5 internal Sub-Concepts arranged as a topological mini-flow with `leads to` edges, clickable ADR pills along the bottom, and external 1-hop Upstream/Downstream Components outside; scoped **Force** views show the internal Sub-Concepts and ADRs and omit external neighbors.
- **Minimalist Obsidian-style workspace:** Dark-first theme (default) + Light theme toggle (`localStorage`), collapsible & drag-resizable left Concepts sidebar (`▸ Architecture`, `▸ Guided Flows`, `▸ Decisions (ADRs)`, `▸ Glossary` — all collapsed by default, `Hide Frozen (Rust VM)` checked by default), and structured Markdown reading pane with collapsed `<details>` drawers by default + `Expand all / Collapse all`.
- **Verified knowledge base (`v0.8.1`):**
  - 10 domains (8 active + 1 frozen + 1 deferred), 21 components (19 active + 1 frozen + 1 planned), 80 sub-concepts (`concepts[]`, 3–5 per component), 32 directional relationships
  - 23 real ADRs (`DECISIONS.md`, `docs/internals/decisions.md`, and `legacy/docs/DECISION_ART_RUNTIME.md`)
  - 7 interactive Guided Flows (`agent-path`, `agent-loop`, `host-shared-services`, `capability-prompts-hot-attach`, `scenario-verifier`, `binder-ipc`, `apk-ingest`) with animated data pulses & bottom step bar
  - 81 canonical Glossary terms aligned with `docs/internals/glossary.md`, backed by the declarative YAML scenarios in `scenarios/` (covering `core` + 31 attachable modules = 32 total: `media.playback` + `acos-shm`, `started_services` in `service_start.rs`, cross-app `accessibility` + `TYPE_ACCESSIBILITY_OVERLAY`, `multiwindow` split & freeform, ART scenario/`acos view` rotation, `intents.open_url`, `PickerProvider`, `gms_probed`, and `system.jobs` / `system.battery`; v0.8.0 adds `acos_files`, `acos_record`, dark theme (`set_theme` / `uiMode`), covered-screen occlusion (including React Native cover proof), honest `WebSettings`, bounded lean replies, `acos_reset` task scope, and CLI parity)

## Maintenance Rules for Future Agents
1. Keep `docs/explorer/explorer.html` completely self-contained (zero external CDNs/scripts, zero build tools or generator scripts left in the repo).
2. Keep the explorer **concept-first** (`L0 System → L1 Domain → L2 Component → Sub-Concepts`) — do not re-introduce raw `.rs` file trees or symbol dumps into the graph or sidebar.
3. Verify 100% of `repo_refs` paths, `flows[].source` paths, and `implementation_detail.excerpt` code pointers/lines against real files on disk, resolving every path from the current checkout root.
4. Use canonical terminology (`Host`, `Host-Shared Service`, `Session`, `Session Controller`, `Guest App Process`, `Lazy System App`, `Module`, `Settle`, `Fidelity`, `Verdict`) and keep `frozen-vm` / `rust-vm` marked `frozen` and `deferred` / `arm64-transport` marked `planned`.
5. Ensure `<script type="application/json" id="app-data">` remains valid JSON with zero literal `</script>` inside it, and validate extracted JS with `node --check`.
6. Do NOT modify Rust/C/Java runtime sources when updating explorer docs unless explicitly requested.
