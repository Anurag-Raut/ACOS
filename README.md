<div align="center">

# Raydo

**An agent-native Android execution and verification runtime on Linux.**

Run real Android APKs (API 34, `x86_64` plus stock `arm64-v8a` translation) on the real Android Runtime (ART) in milliseconds — without booting a VM, guest kernel, or emulator per session.

[![Release](https://img.shields.io/github/v/tag/Anurag-Raut/ACOS?label=version&sort=semver&style=flat-square)](https://github.com/Anurag-Raut/ACOS/tags)
[![Platform](https://img.shields.io/badge/platform-Linux%20x86__64%20%C2%B7%20API%2034-blue?style=flat-square)](docs/INSTALL.md)
[![Rust](https://img.shields.io/badge/rust-1.90%2B-orange?style=flat-square)](Cargo.toml)
[![MCP](https://img.shields.io/badge/MCP-stdio%20server-6e40c9?style=flat-square)](docs/MCP.md)
[![License](https://img.shields.io/badge/license-Apache--2.0-green?style=flat-square)](LICENSE)

[Quickstart](#quickstart) •
[Benchmarks](#benchmarks) •
[Architecture](#how-it-works) •
[MCP & Agents](#using-raydo-with-ai-agents-mcp) •
[Modules](#attachable-service-modules) •
[Docs](#documentation)

</div>

---

AI coding agents need fast, deterministic, parallel Android execution to build and verify mobile apps. Booting a full QEMU Android emulator takes tens of seconds and ~3.5 GiB of RAM per instance — making parallel agent loops impractical on a single machine.

**Raydo** runs the Android app process on **the real Android 14 binaries from Google's Android SDK system image** (`dalvikvm64`, `framework.jar`, `libandroid_runtime`, CPU Skia `libhwui`, and Bionic) together with the app's own native `.so` libraries. It replaces everything behind `/dev/binder` with a lightweight, per-session Rust **Session Controller**. Heavy cross-session infrastructure runs **once per Host**, letting 20+ isolated Android Sessions run concurrently in under **1 GiB of RAM**.

## Why Raydo?

- **Real ART, zero VM overhead** — Executes the Android 14 (API 34) binaries from your installed SDK `google_apis` system image inside unprivileged Linux `bwrap` namespaces with seccomp and Landlock. No QEMU, no `/dev/kvm`, no kernel modules, and no root.
- **Built for parallel agents** — Amortizes read-only framework pages (~190 MiB once), real internet egress (`raydo-netd`), and headless Chromium WebView (`raydo-webview`) once per **Host**, scaling to **20 parallel Sessions in 0.63–0.91 GiB total RAM**.
- **Honest verification, zero false passes** — Closed-schema MCP tools, content-aware settle guarantees, structured `ErrorCode`s, explicit module fidelity labels (`real` / `scripted` / `stub`), and auditable `verdict.json` evidence bundles.
- **Pay-for-what-you-use system services** — Boots with a minimal `core` bundle plus **37 opt-in attachable modules** (an `off` module costs `0 ms` / `0 MiB`; a launch attaches only what the app manifest asks for) spanning networking, WebView, Camera2/CameraX, Audio, Multi-window, WorkManager/JobScheduler, Permissions, Notifications, Sensors, Location, Keystore, and more.
- **Live interactive view** — Inspect or drive any live Session in a local browser with `raydo view` (full-res interactive control for live sessions; watch-only for `raydo verify`; single-atomic-load zero overhead when nobody is watching).

---

## Benchmarks

Raydo vs. stock Android Emulator (API 34 `x86_64` `google_apis`, 2048 MiB / 4 vCPU, KVM + SwiftShader):

| Metric | Stock Android Emulator | Raydo | Improvement |
|---|---:|---:|---:|
| Cold boot → first app frame | 13,632 ms | **4,079 ms** | **3.3× faster** |
| Warm launch → settled UI tree (strict / fast) | 5,005 ms | **301 ms** / **147 ms** | **16.6×** (34× fast) |
| Install → APK ready | 1,359 ms | **10 ms** | **136× faster** |
| UI tree read (strict / fast) | 1,928 ms | **41.7 ms** / **0.63 ms** | **46× faster** |
| Fresh PNG screenshot | 527 ms | **12.1 ms** | **43× faster** |
| Tap → settled (strict / fast) | 1,931 ms | **948 ms** / **24.8 ms** | **2.0×** (78× fast) |
| Memory per Session (N=1 PSS) | 3,578 MiB | **241 MiB** | **14.8× lighter** |
| Memory per Session (multi-N PSS) | 3,454 MiB *(N=4)* | **55.6 MiB** *(N=10)* | **62× lighter** |
| Total RAM for 20 parallel Sessions | ~64.5 GiB *(OOM)* | **0.91 GiB** Exec / **0.63 GiB** Zygote | **70×–102× lighter** |
| Idle CPU (N=1 / N=10, % of 1 core) | 13.1% / *N/A* | **0.22%** / **1.96%** | **~60× lower** |
| Throughput (verified tasks / GiB-min) | 2.54 *(N=4)* | **62.84** *(N=10)* | **24.7× higher** |
| Isolation & privileges | KVM VM (`/dev/kvm`) | Unprivileged `bwrap` + seccomp + Landlock | No root / no VM |

<sub>
Sources: <a href="results/metrics/README.md"><code>results/metrics/README.md</code></a> (Raydo measured on <code>v0.4.1</code> RELGATE6/RELGATE5 — 12/12 emulator-gate metrics better, 0 worse; <code>v0.6.3</code>–<code>v0.6.4</code> inherit this baseline with the <code>0 ms / 0 MiB</code> off-path invariant verified), <a href="BENCHMARKS.md"><code>BENCHMARKS.md</code></a> §13.4, and <code>DENSITY20</code> in <a href="docs/internals/overview.md"><code>docs/internals/overview.md</code></a>.
</sub>

---

## How It Works

Raydo makes a clean architectural cut at `/dev/binder`. Inside each **Session**, an unprivileged `bwrap` sandbox runs stock `dalvikvm64` with `artshim.so` (`LD_PRELOAD`), which intercepts `/dev/binder` (`open`/`ioctl`/`mmap`) in userspace and tunnels transactions over a Unix socket to a per-session Rust **Session Controller** (`raydo-services` + C1 software compositor `raydo-wm`). Read-only system-image artifacts and heavy infrastructure live once on the **Host** and are safely shared across concurrent Sessions.

```mermaid
flowchart TB
  subgraph Host["Linux Host (1 per machine)"]
    subgraph Shared["Host-Shared Layer (allocated once, shared across all Sessions)"]
      RO["Read-Only Framework Page Pool (~190 MiB once)\nframework.jar, boot-framework.art/.oat, libart, libhwui, fonts"]
      NETD["raydo-netd (~26 MiB once, first app with INTERNET)\n1 pasta + relay netns, per-session netns/veth ACLs"]
      WV["raydo-webview (~130-140 MiB lazy once, opt-in)\n1 chrome-headless-shell, isolated BrowserContext + fair queue"]
      GLES["angle-swiftshader RO .so (0 MiB when unused)\nCPU OpenGL ES 3.1 inside guest"]
    end

    subgraph S1["Session 1 (isolated virtual device)"]
      SC1["Session Controller (~4.5 MiB)\nacos-services + raydo-wm (C1) + raydo-binder-peer"]
      APP1["Guest App Process (~37 MiB Exec / ~23 MiB Zygote)\nbwrap + seccomp + Landlock · dalvikvm64 + artshim.so + APK"]
      APP1 <-->|"Unix socket (userspace /dev/binder)"| SC1
    end

    subgraph S2["Session N (isolated virtual device)"]
      SC2["Session Controller (~4.5 MiB)\nacos-services + raydo-wm (C1) + raydo-binder-peer"]
      APP2["Guest App Process (~37 MiB Exec / ~23 MiB Zygote)\nbwrap + seccomp + Landlock · dalvikvm64 + artshim.so + APK"]
      APP2 <-->|"Unix socket (userspace /dev/binder)"| SC2
    end

    RO -. "lock-free page cache mmap" .-> APP1
    RO -. "lock-free page cache mmap" .-> APP2
    SC1 <--> NETD
    SC2 <--> NETD
    SC1 <--> WV
    SC2 <--> WV
  end
```

Explore the interactive, offline concept map in [`docs/explorer/explorer.html`](docs/explorer/explorer.html) or read the full breakdown in [`docs/internals/overview.md`](docs/internals/overview.md).

---

## Quickstart

### Prerequisites

- **OS:** Linux `x86_64` with unprivileged user namespaces (`bwrap`), `systemd-run` (for user memory cgroups)
- **Toolchain:** Rust `1.90+`, JDK 17+ (`java`/`javac`)
- **Android SDK & NDK:** API 34 system image (`system-images;android-34;google_apis;x86_64`), `platforms/android-34`, `build-tools` (`aapt2`, `d8`), and NDK `27.1.12297006` (`x86_64-linux-android34-clang`); `cmake`, `ninja`, `curl`, `patch`, `tar` and standard coreutils build the SwiftShader software GL ICD on first use
- **For internet and WebView:** pinned static `pasta` for `network: real` (attached by default for an app that declares `INTERNET`; without `pasta` the app starts offline) and `chrome-headless-shell` for `webview: real` (see [`docs/INSTALL.md`](docs/INSTALL.md))

> **Licence boundary:** Raydo does not include Android system files. You install the `google_apis` system image under [Google's Android SDK terms](https://developer.android.com/studio/terms), and Raydo extracts it on your machine. Do not redistribute the image, the extracted `.cache/` files, or an Raydo install prefix: `tools/release/install.sh` copies the extracted files into the prefix.
>
> **Chrome download:** the first use of `webview: real` downloads the pinned `chrome-headless-shell` (Chrome for Testing) from Google. [Google Chrome terms](https://www.google.com/chrome/terms/) apply. Raydo does not redistribute it.
>
> **SwiftShader build:** `tools/fetch/art-sysroot.sh` builds the software GL ICD (`vulkan.pastel.so`) from pinned SwiftShader source (Apache-2.0), the Android NDK and pinned AOSP 14 headers when needed (`tools/fetch/build-swiftshader-icd.sh`, about 5 minutes). The build stays in `.cache/swiftshader/`; Raydo does not redistribute the binary.

### 1. Extract the API-34 runtime & install

Clone the repository, extract the API-34 runtime from your installed SDK system image (boot classpath, sysroot, fonts, and WebView provider), build/install to `~/.local` with MCP registration, and run preflight checks:

```bash
git clone https://github.com/Anurag-Raut/ACOS.git
cd Raydo
tools/fetch/extract-bootclasspath.sh
tools/fetch/art-sysroot.sh
tools/release/install.sh --prefix ~/.local --register-mcp
export PATH="$HOME/.local/bin:$PATH"
raydo doctor
```

<details>
<summary>Running directly from a source checkout (contributors & development)</summary>

Enable the shared `sccache` compiler cache, build the CLI and MCP server inside the Host RAM guard, build sample fixture APKs, and verify a fixture scenario:

```bash
source tools/dev/agent-env.sh
export CARGO_TARGET_DIR="$PWD/.cache/target"
tools/guard/guarded.sh --mem 4G --time 900 -- \
  cargo build --release -p raydo-cli -p raydo-mcp
tools/build/build-apps.sh
"$CARGO_TARGET_DIR/release/raydo" doctor --json
tools/guard/guarded.sh --mem 4G --time 300 -- \
  "$CARGO_TARGET_DIR/release/raydo" verify scenarios/counter.yaml --json
```

See [`docs/DEV_WORKFLOW.md`](docs/DEV_WORKFLOW.md) for the full contributor setup.

</details>

### 2. Run a declarative YAML verification scenario

Raydo scenarios verify real UI state, pixel captures, lifecycle logs, and module behavior in one reproducible run (excerpt from [`scenarios/counter.yaml`](scenarios/counter.yaml)):

```yaml
version: 1
name: counter
app: fixtures/build/apps/counter.apk
api_level: 34
steps:
  - launch: { activity: dev.acos.fixtures.counter/.MainActivity, clear_state: true }
  - wait_for: { selector: { id: count }, timeout_ms: 5000 }
  - assert_text: { selector: { id: count }, text: { exact: "0" } }
  - tap: { selector: { id: inc } }
  - assert_text: { selector: { id: count }, text: { exact: "1" } }
  - assert_log: { tag: RaydoCounter, patterns: ['^increment value=1$'] }
  - capture: { name: after-inc1, format: png, fresh: true }
```

```bash
# build the fixture APK this scenario uses (fresh clones have no fixtures/build)
RAYDO_APP_ONLY="counter" tools/build/build-apps.sh
raydo verify scenarios/counter.yaml --artifacts out/counter --json
```

Every run produces a structured `verdict.json`, per-step JSON records, and referenced PNG captures.

### 3. Drive an interactive Session & watch live

Start a persistent real-ART Session in the background daemon, inspect the UI tree, interact, capture screenshots, watch live in your browser (`127.0.0.1` + token), and tear down when done:

```bash
raydo launch fixtures/build/apps/counter.apk --engine art --keep --json
raydo observe --tree --json
raydo tap --id inc --json
raydo observe --screenshot "$PWD/out/after-tap.png" --json
raydo logs --tag RaydoCounter --min-priority I --json
raydo view                       # Ctrl+C to stop viewing
raydo session destroy --json
```

---

## Using Raydo with AI Agents (MCP)

`raydo-mcp` is a stdio [Model Context Protocol](https://modelcontextprotocol.io) server backed by real ART sessions by default. Agents use a closed-schema tool loop:

```text
raydo_doctor → raydo_inspect → raydo_launch → raydo_observe_tree → raydo_tap / raydo_text / raydo_key → raydo_logs → raydo_verify → raydo_destroy
```

### Register with Claude Code (one command)

```bash
tools/release/register-mcp.sh
```

### Generic MCP client config (Cursor, Claude Desktop, Cline, etc.)

```json
{
  "mcpServers": {
    "raydo": {
      "command": "/home/you/.local/bin/raydo-mcp",
      "args": [],
      "env": {
        "RAYDO_BIN": "/home/you/.local/bin/raydo",
        "RAYDO_ALLOWED_ROOTS": "/home/you"
      }
    }
  }
}
```

Key design properties for agents:
- **Closed schemas** — Unknown arguments are rejected (`INVALID_ARGUMENT`), never silently ignored.
- **Built-in self-guidance** — Agents can call `raydo_help` (or `raydo guide` on CLI) to fetch the embedded operating manual and error-code playbook on demand.
- **Path confinement** — All APK/scenario paths must be absolute and canonicalize inside `RAYDO_ALLOWED_ROOTS`.
- **Honest verdicts** — `status: "pass"` requires execution plus on-disk evidence; missing APIs return structured `UNSUPPORTED_ANDROID_API` naming the exact module and attach call.

See [`docs/AGENT_GUIDE.md`](docs/AGENT_GUIDE.md), [`docs/AGENT_QUICKSTART.md`](docs/AGENT_QUICKSTART.md), and [`docs/MCP.md`](docs/MCP.md).

---

## Attachable Service Modules

Every system service outside the always-on `core` bundle is an opt-in **Module** registered in `ModuleRegistry::standard()`. Modules default to `off` (`0 ms` boot / `0 MiB` RAM) and declare their attach timing (`at-launch` or `hot`) and fidelity profile (`real`, `scripted`, or `stub`).

| Category | Modules |
|---|---|
| **Core (always on)** | `core` *(AMS, ATMS, PMS, WMS, IME, Content, Settings, Clipboard, Display, SurfaceFlinger seam)* |
| **Network & Web** | `network` *(`real`, Host-shared `raydo-netd` + `pasta`, offline/delay/loss/hostport controls)*, `webview` *(`real`, Host-shared `raydo-webview` + `chrome-headless-shell`)*, `net.wifi`, `net.telephony` |
| **System UI & Windowing** | `system.permissions` *(`real` + lazy `permissioncontroller`)*, `system.notifications` *(`real` + lazy `systemui` shade & `PendingIntent`s)*, `multiwindow` *(`real` split-screen & freeform)*, `accessibility` *(`real`)*, `system.launcher` *(`real`)*, `system.launcherapps`, `system.widgets`, `system.settings` *(`real`)*, `system.time` *(per-session zone and clock offset)* |
| **Media & Hardware** | `hw.camera` *(Camera2 & AndroidX CameraX 1.3.4, scripted frame injection)*, `media.playback` *(APEX Codec2/Extractor/MediaPlayer, AudioTrack PCM, microphone silence/WAV, MediaRecorder, Surface/GLES video)*, `media.session`, `sensors`, `location` *(fixes, tracks, geocoder)*, `hw.bluetooth`, `hw.biometric`, `feedback.vibrator`, `hw.midi`, `hw.usb` |
| **Background & Security** | `system.jobs` *(JobScheduler, AlarmManager, WorkManager 2.9.1)*, `system.battery` *(sticky broadcasts & power/storage state)*, `security.keystore` *(software `AndroidKeyStore` JCA)* |
| **Honest Off-by-Default** | `gms` *(optional scripted FCM / opt-in offline microG)*, `system.dropbox`, `hw.nfc`, `system.wallpaper`, `system.print`, `system.search`, `system.usage`, `system.dpm`, `system.role`, `geo.country` |

Launch auto-attaches `system.permissions`, `webview`, `system.settings`, `accessibility` (Flutter introspection) and `network` (`real`) when the APK needs them; an explicit `services` spec (including `off`) always wins. Attach modules at launch (`--service network:real --service hw.camera:scripted`) or live on a running Session (`raydo_services`), and drive them via `raydo_service_ctl` or scenario `service_ctl:` steps. Full generated reference: [`docs/MODULES.md`](docs/MODULES.md).

---

## Support Matrix & Honest Limits

| Area | Status | Notes |
|---|---|---|
| **Java / Kotlin Android Views** | Supported | Reference path on stock API-34 ART (`art-reference`). |
| **NDK / JNI (`x86_64`)** | Supported | Runs real `.so` binaries inside the guest sandbox. |
| **React Native** | Supported | Runs natively on real ART; includes Metro `dev_server` scenario step & Fast Refresh. |
| **WebView / CameraX / WorkManager** | Supported | Host-shared Chromium WebView, CameraX 1.3.4, and WorkManager 2.9.1 verified end-to-end. |
| **OpenGL ES 3.1 (EGL)** | Supported (CPU) | `angle-swiftshader` CPU Vulkan ICD on by default (`0 MiB` when unused). |
| **ARM-only APKs** | Supported (stock translator) | Runs `arm64-v8a`-only APKs through Google's `libndk_translation.so` from the user's API-34 SDK image; Raydo never ships or copies it. `x86_64` wins when present, 32-bit-only packages are refused with `UNSUPPORTED_ABI`, and results report `abi` and `translated`. |
| **Google Play Services (GMS)** | Absent by default | Answers like a phone without GMS (never faked); probes reported via `gms_probed`. Optional labelled `gms` module (`off`, `stub`, `scripted`, `microg`). |
| **Hardware Bitmaps in Views** | Supported in Views; app-owned canvases keep the stock throw | The software window overlay draws `Bitmap.Config.HARDWARE` views from a cached `ARGB_8888` CPU copy; app-owned `new Canvas(bitmap)`, SurfaceView/TextureView producer surfaces and `View.draw(new Canvas(bmp))` still throw `IllegalArgumentException: Software rendering doesn't support hardware bitmaps`. Read back to `ARGB_8888` when drawing into your own canvas. |
| **RenderNodes, blur & Compose layers** | Supported in windows; app-owned canvases keep the stock throw | A window that draws a `RenderNode`, a `RenderEffect` or a raised Compose layer is replayed on the CPU with the image's own `libhwui`. With an unknown `libhwui` build, the stock exception stays and Raydo reports `RENDER_EFFECT_LOST`. |
| **Flutter** | Supported (since v0.9.0) | Real Flutter apps render pixels on ART; Flutter semantics appear when `AccessibilityBridge` is active (APK bundling `lib/x86_64/libflutter.so` or `lib/arm64-v8a/libflutter.so` auto-attaches `accessibility` introspection). Widgets without semantics stay absent. Flutter hot reload is not included. |
| **Hot reload (Java/Kotlin/Compose)** | Supported | `raydo session reload` swaps changed classes in the live process (median 214 ms) and resources via `PACKAGE_REPLACED`; changed manifest, native library or removed member restarts the app with data kept. Split-APK sessions are refused and the first swap makes the process debuggable. |

See [`docs/AGENT_GUIDE.md`](docs/AGENT_GUIDE.md) (`limits`) and [`docs/ERROR_CODES.md`](docs/ERROR_CODES.md) for the complete contract.

---

## Security & Host Safety

- **Fail-closed confinement** — Guest processes execute inside unprivileged `bwrap` namespaces (user/mount/pid/net), seccomp-bpf filters, Landlock filesystem rules, and per-session memory cgroups. Confinement **cannot be disabled via environment variables** ([`docs/SECURITY.md`](docs/SECURITY.md)).
- **Network isolation** — `AF_INET`/`AF_INET6` is blocked by seccomp unless `network` is attached. An app that declares `android.permission.INTERNET` gets `network: real` automatically at launch when the Host can give a network; pass `network: off` to keep it offline. When `network` is attached, netfilter ACLs block host loopback, RFC1918, link-local, and CGNAT ranges unless explicitly opted in (`hostport`).
- **Host RAM safety (ADR-0018)** — Heavy builds, test suites, and parallel runs are wrapped in `tools/guard/guarded.sh` (with `tools/guard/ramguard.sh` for parallel waves) to enforce an 85% target / 90% ceiling on Host RAM.

```bash
tools/guard/guarded.sh --mem 4G --time 900 -- cargo test -p raydo-services
tools/guard/guarded.sh --mem 4G --time 900 -- cargo clippy --workspace -- -D warnings
```

---

## Documentation

[`docs/README.md`](docs/README.md) is the single source of truth for all current Raydo documentation.

| Document | Purpose |
|---|---|
| [`docs/internals/overview.md`](docs/internals/overview.md) | Architecture: Binder cut, Host vs. Session split, concurrency model, and scaling |
| [`docs/explorer/explorer.html`](docs/explorer/explorer.html) | Interactive single-file architecture explorer (open locally in any browser) |
| [`docs/internals/glossary.md`](docs/internals/glossary.md) | Canonical vocabulary (**Host**, **Session**, **Session Controller**, **Module**, **Settle**) |
| [`docs/internals/decisions.md`](docs/internals/decisions.md) | Curated active ADRs (full append-only log in [`DECISIONS.md`](DECISIONS.md)) |
| [`docs/INSTALL.md`](docs/INSTALL.md) | Installation, `RAYDO_HOME`, boot image extraction, `pasta`, and WebView provider |
| [`docs/AGENT_GUIDE.md`](docs/AGENT_GUIDE.md) | Complete operating guide for AI agents (also served via `raydo_help` / `raydo guide`) |
| [`docs/AGENT_QUICKSTART.md`](docs/AGENT_QUICKSTART.md) | Step-by-step launch → observe → act → verify walkthrough |
| [`docs/MCP.md`](docs/MCP.md) | MCP server setup, path confinement, and closed-schema tool reference |
| [`docs/MODULES.md`](docs/MODULES.md) | Generated registry of `core` and all 38 attachable modules & controls |
| [`docs/LIVE_VIEW.md`](docs/LIVE_VIEW.md) | Live stream protocol v1 and interactive `raydo view` browser hub |
| [`docs/SECURITY.md`](docs/SECURITY.md) | Confinement invariants and auditable `RAYDO_*` knobs |
| [`results/metrics/README.md`](results/metrics/README.md) | Per-release metrics ledger and emulator comparison |
| [`AGENTS.md`](AGENTS.md) | Contributor & coding-agent entrypoint (crate map, commit policy, verification rules) |
| [`legacy/docs/README.md`](legacy/docs/README.md) | Frozen historical archive (pre-ART Rust VM track) |

---

## Contributing

Read [`AGENTS.md`](AGENTS.md) and [`docs/DEV_WORKFLOW.md`](docs/DEV_WORKFLOW.md) before opening a PR. Before pushing, verify doc contracts and repo layout:

```bash
tools/verify/check-layout.sh
tools/guard/guarded.sh --mem 4G --time 600 -- cargo test -p raydo-mcp --test docs --test guide --test documentation_args
tools/guard/guarded.sh --mem 4G --time 600 -- cargo test -p raydo-services --test modules_doc
```

## License

Raydo source code is licensed under the **Apache License 2.0** (see [`LICENSE`](LICENSE) and [`NOTICE`](NOTICE)). [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) lists the Rust dependencies and all external components.

The Apache License does not cover these components, which you install or download separately:

- **Android SDK system image:** Google's Android SDK terms apply. Do not redistribute extracted files or an Raydo install prefix.
- **`chrome-headless-shell`:** Google Chrome terms apply.
- **SwiftShader:** the software GL Vulkan ICD is built locally from pinned Apache-2.0 source during `tools/fetch/art-sysroot.sh`; the source archive and build stay in `.cache/swiftshader/`.
- **`pasta`:** an optional, separate and unlinked executable under `GPL-2.0-or-later`.

See [`docs/INSTALL.md`](docs/INSTALL.md) for details.

## Trademarks

Android, Google, Google Play, Chrome, and Pixel are trademarks of Google LLC. Raydo is an independent project. It is not affiliated with, endorsed by, or sponsored by Google LLC. Raydo uses these names only to describe compatibility and the components that it works with. Other names are trademarks of their respective owners.
