# AGENTS.md

Guidance for AI coding agents and contributors working in the Raydo repository.

## How Raydo works

Raydo is an agent-first Android application execution and verification runtime on Linux (API 34, x86_64). Instead of booting a full Android VM per test, Raydo runs real stock Google ART (`dalvikvm64`), `framework.jar`, `libandroid_runtime`, `libhwui` (CPU Skia), and app native `.so` libraries directly inside an unprivileged Linux `bwrap` sandbox, intercepts `/dev/binder` in userspace via `artshim.so` (`LD_PRELOAD`), and routes every Android system service call over a Unix socket to a lightweight per-session Rust **Session Controller** (`raydo-services` + `raydo-wm`). Heavy, cross-session infrastructure—read-only framework/DEX/font pages, real internet egress (`raydo-netd` + `pasta`), and headless Chromium WebView (`raydo-webview`)—runs **once per Host** and is shared safely across concurrent **Sessions**.

Read [`docs/internals/overview.md`](docs/internals/overview.md) and [`docs/internals/glossary.md`](docs/internals/glossary.md) before changing runtime, service, module, or sandbox code.

## Canonical terminology

Use these exact terms across code, docs, and commit messages (see [`docs/internals/glossary.md`](docs/internals/glossary.md)):

| Term | Meaning |
|---|---|
| **Host** | The single Linux machine running Raydo (**always 1 per machine**). Hosts the shared read-only page pool and shared Host daemons (`raydo-netd`, `raydo-webview`, optional Host Zygote). |
| **Session** | One isolated virtual Android device (private `/data`, `bwrap` namespaces, seccomp/Landlock, optional netns/`veth`, isolated Chromium `BrowserContext`). Many Sessions run in parallel on one Host. |
| **Session Controller** | The per-session Rust daemon (`raydo-services` + `raydo-wm` + `raydo-art` launcher) that answers Binder transactions, composites windows, and speaks CLI/MCP. **Do not call this "the host" or "Rust host"**—reserve **Host** strictly for the Linux machine. |
| **Guest App Process** | One Android PID (`dalvikvm64` + `framework.jar` + app DEX/native `.so`) inside a Session's sandbox. A Session starts with its primary app process and lazily spawns system apps (`permissioncontroller`, `systemui`, `webview`) only when needed. |

## Where code lives

### Active ART, Session, and Host crates

| Crate | Responsibility |
|---|---|
| `crates/raydo-art` | ART launcher, `bwrap` mini-Android sysroot, `artshim.c` userspace `/dev/binder` LD_PRELOAD shim, `LaunchMain.java` guest harness, production Zygote (`zygote_prod`), live view producer |
| `crates/raydo-services` | Per-session Rust Android system services (`core` + 38 attachable modules, `ModuleRegistry::standard()`, AMS/ATMS/PMS/WMS/IME/Content/Settings/Permissions/Notifications/Sensors/Location/etc.) |
| `crates/raydo-wm` | C1 software compositor, window z-order layers, insets (`report` default), frame capture |
| `crates/raydo-binder-peer` | Userspace Binder protocol bridge (`BC_*`/`BR_*` peer) between guest `artshim.so` and Session Controller |
| `crates/raydo-parcel` / `crates/raydo-aidl` | Android Binder `Parcel` wire codec and AIDL definitions |
| `crates/raydo-netd` / `crates/raydo-netd-ctl` | Host-shared network relay daemon (1 `pasta` + relay netns per Host, per-session netns + `veth`, netfilter ACLs, `dnsproxyd`) |
| `crates/raydo-webview` | Host-shared WebView broker (1 `chrome-headless-shell` per Host in its own systemd scope, per-session `BrowserContext`, fair `beginFrame` queue in `src/fair.rs`) |
| `crates/raydo-gles` / `crates/raydo-gles-provider` | Software GLES2/EGL substrate (`angle-swiftshader` read-only `.so` + Rust GLES path) |
| `crates/raydo-sandbox` / `crates/raydo-seccomp-guard` | Fail-closed confinement (user/mount/pid/net namespaces, seccomp, Landlock, rlimits); cannot be disabled via env vars |
| `crates/raydo-cli` | `raydo` CLI (`launch`, `verify`, `observe`, `tap`, `view`, `doctor`, `bench`, `serve`) |
| `crates/raydo-mcp` | MCP server (`raydo-mcp`), closed tool schemas, embedded `docs/AGENT_GUIDE.md`, session lifecycle |
| `crates/raydo-protocol` | Typed V1 JSON/MCP request/response/verdict/error contracts and generated JSON Schemas |
| `crates/raydo-verify` | Scenario parser and verifier |
| `crates/raydo-apk` / `crates/raydo-dex` | Static APK (ZIP, AXML, `resources.arsc`, signing) and DEX 035–039 parsers |
| `crates/raydo-sfgeom` / `crates/raydo-sqlite` / `crates/raydo-test-support` | AOSP SurfaceFlinger geometry helpers, vendored SQLite boundary, shared test utilities |
| `crates/raydo-shm` | The one `unsafe` seam for `raydo-services` (`forbid(unsafe_code)`): a futex wake on a shared memfd control block, so a blocking `AudioTrack.write` makes progress |

### Frozen legacy crates (do not add features)

`crates/raydo-vm`, `crates/raydo-runtime`, `crates/raydo-render`, `crates/raydo-jni`, `crates/raydo-native-loader`, `crates/raydo-framework-natives`, `crates/raydo-arm64` belong to the frozen pre-ART Rust-VM track. Keep them compiling, but do not build new product features on them.

## Documentation

- **`docs/` is the single source of truth** for current architecture, contracts, and maintainer guides. Start from [`docs/README.md`](docs/README.md).
- **`docs/internals/`** holds current architecture ([`overview.md`](docs/internals/overview.md)), canonical terminology ([`glossary.md`](docs/internals/glossary.md)), active decisions ([`decisions.md`](docs/internals/decisions.md)), and architecture diagrams. Put cross-component constraints, ownership boundaries, concurrency rules, and non-obvious traps here—not PR diaries or feature catalogs.
- **Update [`docs/explorer/explorer.html`](docs/explorer/explorer.html) when Raydo architecture changes** (new or changed domains, components, Host-shared daemons, Session Controller subsystems, attachable modules, or ADRs). Keep it concept-level (`L0 → L1 → L2`, no file or symbol dumps), single-file offline HTML (zero external CDNs/scripts, zero literal `</script>` inside `#app-data`), with every `repo_refs` path verified on disk (see [`docs/explorer/TODO.md`](docs/explorer/TODO.md)).
- **`legacy/docs/` is a frozen historical archive** (pre-ART Rust-VM designs, old ACVM inventory, dated planning snapshots). Never follow `legacy/docs/` for new implementation work.
- **Per-release metrics live in [`results/metrics/`](results/metrics/README.md).** Every release adds `results/metrics/vX.Y.Z.md` and a column in `results/metrics/README.md` (exact sources only; label inherited, unmeasured numbers as such).
- **Rewrite in place.** When architecture, module behavior, or workflows change, update the relevant doc in `docs/` directly. Do not create new dated snapshot files (`PLAN_YYYY-MM-DD.md`, `MORNING-*.md`, etc.) or duplicate architecture summaries across root files.
- **Never hand-edit generated docs.** Regenerate them from code:
  - `cargo run -p raydo-services --example gen-modules-docs > docs/MODULES.md` (verified by `crates/raydo-services/tests/modules_doc.rs`)
  - `cargo run -p raydo-mcp --example gen-tools-docs` for `docs/MCP.md` (verified by `crates/raydo-mcp/tests/docs.rs`)
  - `python3 tools/build/gen-window-layer-table.py` for `docs/WINDOW_LAYERS.md`
- **Every `docs/*.md` tool call example is schema-tested.** `crates/raydo-mcp/tests/documentation_args.rs` scans top-level `docs/*.md` and rejects any documented `raydo_*` argument not accepted by the closed MCP schema.

## What may be committed

Commit what the product needs to build, run and be understood. Nothing else.

- **Yes:** source code, build scripts, test code, scenarios, fixture app **sources**, docs, and **one `.md` report per task** under `results/` (e.g. `results/handoff/<TASK>/REPORT.md`, release notes, gate READMEs).
- **No binaries or images.** Generate them at build or test time instead (example: the camera test frames come from `raydo_services::modules::camera::write_test_frames`, written to `fixtures/build/` by `tools/build/build-apps.sh`). APKs, jars, `.so`, zips and fonts are build output.
- **No run output.** `repro.sh`, `artifacts/` folders, `verdict.json`, logcat/log/JSON/TXT captures, frames, screenshots and generated benchmark tables stay local. Summarise what matters in the task's `.md` report, quote the key numbers, and archive raw evidence outside git.
- **No one-off scripts under `results/`.** If a script is worth keeping, it belongs in `tools/<topic>/` with a README line.
- **No private data.** Use neutral or relative paths, `example.com` addresses, and fixture app names. Tests that need the unpublished RefApp build skip loudly without `RAYDO_REFAPP_DIR`.
- **Exceptions** need a maintainer's approval and a line in `tools/verify/layout-allow.txt`.

`tools/verify/check-layout.sh` enforces this for every file a branch adds (rule 6), and the `repo layout` GitHub check runs it on every PR. It also runs `tools/verify/check-private.py`, which rejects home paths, email addresses, and names from the untracked `~/.config/acos/private-names.txt`. `tools/verify/public-exclude.txt` lists the folders that stay out of the public snapshot. Run the check before you push.

The hooks in `.githooks/` run the same check on every commit, commit message and push, and scan staged changes for secrets with `gitleaks`. `source tools/dev/agent-env.sh` turns them on for all worktrees of the clone. If a hook stops you, remove the private data. Never use `--no-verify`. Commit with your GitHub noreply address.

## Working rules & verification

0. **One feature, one PR (maintainer rule).** Implement each feature end to end in a single PR; do not split it into multi-PR slices. Record each release's metrics under `results/metrics/` (see Documentation).

1. **AOSP-first reuse ladder ([`docs/ENGINEERING_POLICY.md`](docs/ENGINEERING_POLICY.md)):** Reuse stock AOSP binaries and libraries by default. Before guessing Android wire formats or behavior, read the local read-only AOSP reference checkout ([`docs/AOSP_REFERENCE.md`](docs/AOSP_REFERENCE.md)) and [`docs/IMAGE_ABI_NOTEBOOK.md`](docs/IMAGE_ABI_NOTEBOOK.md).
2. **Honesty invariants (zero false passes):**
   - Never fabricate a `pass` when a step timed out, an API is missing, or a frame did not settle.
   - Unattached services must answer with structured `UNSUPPORTED_ANDROID_API` (or Android's honest missing-service path), never silent fake success.
   - Keep verdicts, fidelity labels, and settle records exact (ADR-0032).
3. **Host safety (ADR-0018):** Never exceed 90% Host RAM (target ≤ 85%). Wrap heavy builds, tests, and guest runs with `tools/guard/guarded.sh --mem <limit> --time <secs> -- <cmd>`. Never use `sudo` or privileged containers. One exception: the isolated metrics runner `tools/bench/isolated/run.sh` may use `docker run --privileged`, with pinned CPUs and fixed memory, so every metrics run is repeatable and free of host noise. Use it only for metrics.
4. **Shared compiler cache (`sccache`):** Before building in any worktree, run:
   ```bash
   source tools/dev/agent-env.sh
   export CARGO_TARGET_DIR="$PWD/.cache/target"
   ```
   Clean up temporary `.cache/target` directories when finished to preserve disk space. See [`docs/DEV_WORKFLOW.md`](docs/DEV_WORKFLOW.md#14-shared-compiler-cache-sccache--source-toolsagent-envsh-first).
5. **Doc & contract checks after doc or API edits:**
   ```bash
   cargo test -p raydo-mcp --test docs --test guide --test documentation_args
   cargo test -p raydo-services --test modules_doc
   ```
