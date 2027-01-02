# Installing Raydo

Raydo runs from a checkout **or** from an install root. An install is a copy of
the runtime trees plus the binaries; with `RAYDO_HOME` set, every runtime path
resolves under that root and no checkout is needed (or touched).

## Before you install: external components and licences

The Raydo source code is licensed under Apache-2.0 ([`LICENSE`](../LICENSE)). That
licence does not cover the components below. See
[`THIRD_PARTY_NOTICES.md`](../THIRD_PARTY_NOTICES.md) for the full list.

### Android SDK system image (required)

Raydo does not include or download Android system files. It uses ART, the
framework, native libraries, overlays and fonts from the emulator image
`system-images/android-34/google_apis/x86_64` in the Android SDK. This is a
Google-built "Google APIs" image. It is not a plain AOSP build: it contains Google
APEX modules and Google and Pixel configuration overlays.

1. Read the [Android SDK License Agreement](https://developer.android.com/studio/terms).
   It limits use, modification and reverse engineering as well as redistribution.
   Decide whether your use complies.
2. Install the image with the SDK tools, and accept the licence there:

   ```bash
   sdkmanager "system-images;android-34;google_apis;x86_64" "platforms;android-34" "build-tools;35.0.0"
   ```

3. Extract the files that Raydo needs. Both scripts read the installed image
   offline and write to the ignored `.cache/` directory. `art-sysroot.sh` also
   downloads pinned SwiftShader source if the software GL ICD is not built:

   ```bash
   tools/fetch/extract-bootclasspath.sh   # writes .cache/boot/android-34
   tools/fetch/art-sysroot.sh             # writes .cache/art/sysroot
   ```

   The second script also patches the extracted copy of `framework.jar` with a
   small Raydo overlay (`tools/build/build-framework-overlay.sh`) and generates a
   boot image. It stages the SwiftShader software GL ICD; see the next section.
   It does not change the installed SDK image.

### SwiftShader Vulkan ICD (software GL, built locally)

Software GL (`angle-swiftshader`, on by default) is ANGLE on the SwiftShader
CPU Vulkan ICD. ANGLE comes from the SDK image (`vendor.img`). The ICD is not
in the image. `tools/fetch/art-sysroot.sh` selects the ICD in this order:

1. `--gles-icd PATH` or `$RAYDO_GLES_ICD`
2. the built file `.cache/swiftshader/vulkan.pastel.so`
3. the pinned prebuilt URL in `tools/fetch/art-sysroot.sh` (empty today)
4. `tools/fetch/build-swiftshader-icd.sh`

The build script downloads pinned SwiftShader source (commit
`bbe6452b420c5ddc4b0fd421b0a3ce271262f4ca`) and pinned AOSP 14 headers
(`android-14.0.0_r75`) into `.cache/swiftshader/`. It builds `vulkan.pastel.so`
for Android 14 `x86_64` with the NDK, verifies the expected symbols, strips the
file, and writes `.cache/swiftshader/vulkan.pastel.so`. It needs `cmake`,
`ninja`, `curl`, `tar`, `base64`, `sha256sum`, `patch`, `strings` and Android
NDK `27.1.12297006` (`ANDROID_NDK_HOME` overrides the default under
`$ANDROID_HOME/ndk`). The first build takes about 5 minutes (`--jobs N`,
default 8). If a tool is missing, the script lists it and exits. Keep the build
under `.cache/`; do not publish the binary. SwiftShader is Apache-2.0.

If the provider cannot be staged, `tools/fetch/art-sysroot.sh` prints `GL
provider not staged` and a `repair:` command in its final summary. `raydo
doctor` reports `gles: none` with the exact `tools/fetch/art-sysroot.sh --out
<path>` repair command. The guest then runs without GL, and apps still launch.

### ARM64-v8a translation (stock SDK image content)

Raydo can run APKs that ship only `lib/arm64-v8a/` native code. It uses the stock
ARM native bridge that the API-34 `google_apis` `x86_64` system image already
contains: `system/lib64/libndk_translation.so`, its
`libndk_translation_proxy_*.so` libraries, `system/lib64/arm64` and
`system/etc/cpuinfo.arm64.txt`. This feature is on by default when the extracted
sysroot has all of those files; no environment variable is needed. The
translator is part of the user's own SDK image and is never part of Raydo, its
release archive or any install prefix. If a component is missing, Raydo refuses
an arm64-only app with `UNSUPPORTED_ABI` and names the missing path. Normal
`x86_64` apps never load the translator.

**Do not redistribute the extracted files.** This includes
`.cache/art/sysroot`, `.cache/boot/android-34` and the boot images that Raydo
generates from them. `tools/release/install.sh` copies these files into
`<prefix>/share/raydo/<version>/`, so an install prefix is for your own machine
only. Do not publish a prefix as an archive, a package, a container image or a
release asset.

### `chrome-headless-shell` (only for `webview: real`)

Raydo does not include Chrome. When a Session first uses `webview: real`,
`raydo-webview` runs `curl` to download the pinned Chrome for Testing build
before the guest starts and shows progress on stderr (about 122 MiB; it does
not ask for confirmation). To fetch and verify it early, run:

```bash
raydo doctor --fetch-webview
```

The first launch waits for the download. If the download or checksum check
fails, the launch refuses before any guest starts with
`WEBVIEW_ENGINE_UNAVAILABLE` (retryable); the error names the URL and the
reason.

| Item | Value |
| --- | --- |
| Version | `157.0.8103.78` (`linux64`) |
| URL | `https://storage.googleapis.com/chrome-for-testing-public/157.0.8103.78/linux64/chrome-headless-shell-linux64.zip` |
| SHA-256 | `f90329720fb61e5a76da9b6b509b6ad12a484c9c5df0359403e935177c6d153a` |
| Cache | `$RAYDO_WEBVIEW_CACHE`, else `<root>/.cache/webview` |

The binary identifies itself as Google Chrome, and the
[Google Chrome terms](https://www.google.com/chrome/terms/) apply. If you do not
accept them, do not attach `webview: real`; the module is `off` by default. The
WebView engine tests, which run only with `RAYDO_WEBVIEW_TEST=1`, can start the
same download. To prevent the download, put the verified zip at
`<cache>/engine/chrome-headless-shell-linux64.zip` first. Do not redistribute the
browser or its cache. `raydo doctor` reports the engine cache as `webview_engine`
(`ok`, or `warn` with the fetch command when missing).

## Install

```bash
tools/release/install.sh --prefix ~/.local
# build the five release binaries and install the workspace version (idempotent; ~1.7 GB)
```

```bash
cargo build --release -p raydo-cli -p raydo-art -p raydo-mcp -p raydo-netd -p raydo-webview
tools/release/install.sh --prefix ~/.local --from-target target
# reuse binaries already built in <dir>/release
```

The installer writes the `raydo` and `raydo-mcp` wrappers to `<prefix>/bin`; add
that directory to `PATH` to call them by name.

Options: `--prefix DIR` (default `$RAYDO_PREFIX`, else `~/.local`), `--version V`
(default: workspace version in `Cargo.toml`), `--from-target DIR`, `--pasta PATH`, `--force`,
`--register-mcp`, `--strip`, `--symbols-dir DIR`, `--no-boot-image`. It prints the install size and the next steps. The installer needs
no root and downloads nothing. The installed prefix contains Android SDK files, so
do not redistribute it. `--force` is
required only when the version directory already exists and was not left by this
installer for that version.

`--strip` (default off) removes the symbol tables from the **installed** copies
of the five binaries (about 16 MiB on disk; no RAM change). The built binaries
stay untouched. Panic messages, source locations and the `HOST_PANIC` envelope
are compiled-in strings, so they do not change. `RUST_BACKTRACE` and `perf` lose
Rust function names. Add `--symbols-dir DIR` to keep each unstripped binary as
`DIR/<sha256>/<name>`; `MANIFEST.txt` records those SHA-256 values. Keep `DIR`
outside Git and outside the install. The `binary_size_bytes.*` metrics measure
the built binaries, not the stripped copies.

The installer builds the shared ART boot image with `raydo-art warm-boot-image`
(about 4 s and 173 MiB), so the first launch does not pay for it. The image is
always built on this Host and never shipped: its cache key holds the file times
of the installed sysroot. It lands in
`<version>/.cache/raydo/art/boot-images`, and a later install of the same version
reports `hit`. If the build fails, the installer prints a warning and
completes; the first launch then builds the image. `--no-boot-image` skips the
step. If you launch with `RAYDO_CACHE_DIR`, `RAYDO_BOOT_IMAGE_CACHE` or
`RAYDO_ART_BOOT_IMAGE`, the launch uses that setting and not this image.

The installer also validates the sysroot and prebuilds low-latency launch assets:

* the framework jar must carry the v4 overlay (`raydo-framework-overlay/v4`). An
  older or stock `framework.jar` stops the install before the swap and tells you
  to run `tools/fetch/art-sysroot.sh --force` and reinstall. `raydo doctor` and
  `raydo verify` report the same missing v4 overlay on an installed tree.
  `tools/build/build-framework-overlay.sh --in <jar>` exits 3 when its input jar
  has an older overlay; it prints the command to restore the stock jar.
* a sysroot LZ4 boot image without `format 2` is rebuilt during the install. A
  failed rebuild stops the install before the swap.
* the media bridge (`libacos_media.so`) is compiled into
  `<version>/.cache/art/build-cache`, so the first audio use does not compile
  it. If the prebuild fails (for example without the NDK), the installer warns
  and completes; the first media use then builds the bridge.

`--register-mcp` (default off) registers the **installed wrappers** with Claude
Code at user scope by calling `tools/release/register-mcp.sh --prefix <prefix>`;
run that script directly to print the command first (`--dry-run`) or to
re-register after moving the prefix. Other MCP clients get the equivalent
`mcpServers` JSON from the same script. See `docs/MCP.md` §1, including the
`RAYDO_ALLOWED_ROOTS` path allow-list an agent in another repository needs.

## What lands where

```
<prefix>/bin/raydo                 wrapper: exports RAYDO_HOME, execs the binary
<prefix>/bin/raydo-mcp             wrapper (same)
<prefix>/share/raydo/current -> <version>
<prefix>/share/raydo/<version>/
  bin/{raydo,raydo-art,raydo-mcp,raydo-netd,raydo-webview}
  libexec/pasta                   the pinned static transport (ADR-0030)
  share/doc/raydo/pasta/           COPYING (GPL-2.0-or-later), BSD-3-Clause.txt, SOURCE.md
  VERSION, MANIFEST.txt
  .cache/art/sysroot/             ART sysroot, the framework (~860 MB)
  .cache/boot/android-34/         fonts, static overlays, BOOTCLASSPATH (~250 MB)
    system-apps/                  the system app packages the image ships
      com.android.webview.apk     the Raydo WebView provider (ADR-0031)
  crates/raydo-art/guest/java/     guest sources, compiled at run time
  research/art-feasibility/a-dalvikvm/bootclasspath.txt   (legacy fallback)
```

The relative layout is deliberately the checkout's: the code has one rule
(`raydo_art::repo_root()` = `$RAYDO_HOME` else the checkout), so an install is a
copy, not a second code path.

Internal symlinks inside those trees are preserved (some are dangling in the
source extraction too); the installer fails closed if the copied tree contains a
link that resolves outside the install root.

### The WebView provider ships in the image

`webview: real` (ADR-0029/ADR-0031) is the only module that installs a **system
app**: the framework's `WebViewFactory` loads a provider package, and Raydo's
provider is `com.android.webview`. That APK is part of the image, so a fresh
install needs no separate build step:

* the image build, `tools/fetch/extract-bootclasspath.sh`, builds the provider with
  `tools/build/build-webview-provider.sh` and stages it at
  `.cache/boot/android-34/system-apps/com.android.webview.apk`, listing it in the
  image's `manifest.json` under `system_apps`. An image built before
  `system-apps/` existed is upgraded in place by the same script (no
  re-extraction); `--system-apps-only` forces just that step;
* the installer copies it with the rest of the image, and if the source image
  does not have it, the installer builds it into the install root (the one build
  implementation is `tools/build/build-webview-provider.sh`); its report says which
  path it used;
* the `webview` module resolves the provider as `config.provider_apk` →
  `RAYDO_WEBVIEW_PROVIDER_APK` → the image's copy → the fixture build
  (`fixtures/build/apps/webview-provider.apk`, what `tools/build/build-apps.sh`
  produces for a bare checkout), and its `status` control op names the file it
  used — a wrong or missing provider is visible in the reply, never a WebView
  that paints nothing.

### The network module's transport: `libexec/pasta`

ADR-0030's `network` module (`network:real`) runs a session's traffic through one
**static `pasta` build of a pinned tag** per host, and the tag is not a
detail: it is the transport the relay's boundary, host-port opt-in and
online/offline controls were measured on. So the binary has one documented home
and one lookup rule (`crates/raydo-netd-ctl/src/pasta.rs`):

| order | location |
| --- | --- |
| 1 | `$RAYDO_NET_PASTA` — an explicit path (a spike, a locally built binary) |
| 2 | `<root>/libexec/pasta` — `$RAYDO_HOME` when installed, else the checkout root |
| 3 | `$RAYDO_PREFIX/share/raydo/current/libexec/pasta` |
| 4 | `pasta` on `PATH` |

An install carries its own copy: `tools/release/install.sh` copies the binary it
finds (`--pasta PATH`, `$RAYDO_NET_PASTA`, `<repo>/libexec/pasta`, or `pasta` on
`PATH`) to `<prefix>/share/raydo/<version>/libexec/pasta`, after checking the
tag it reports and the sha256 recorded in
`research/spike-net/artifacts/passt-build.txt` (tag `2026_10_02.cba3570`,
sha256 `314c37e8…edf60`). A binary that is not that build is **not** installed:
the installer prints the recipe and the install keeps working without a network.

Building it yourself is four commands (no root, no downloads beyond the source):

```bash
git clone --depth 1 -b 2026_10_02.cba3570 https://passt.top/passt pasta-src
make -C pasta-src static VERSION=2026_10_02.cba3570
sha256sum pasta-src/pasta   # must be 314c37e878bd6ffe43200735800d5efd4859d81d46b0450358a103c36c0edf60
install -m 755 pasta-src/pasta "$RAYDO_HOME/libexec/pasta"    # or: install.sh --pasta …
```

`pasta` is GPL-2.0-or-later (its own `LICENSES/` ship with the source); it is a
separate executable, never linked into Raydo. Whenever `tools/release/install.sh`
copies `libexec/pasta`, it also installs the verbatim upstream licence text at
`share/doc/raydo/pasta/COPYING` (and `BSD-3-Clause.txt`) plus a
source notice at `share/doc/raydo/pasta/SOURCE.md`, and lists them in
`MANIFEST.txt`. The notice names the public upstream repository, tag and commit of
the corresponding source. If you give the binary to someone else, you must meet
the GPL-2.0 section 3 source conditions yourself.

Who reports it:

* `raydo doctor` prints `pasta: <version> (<path> [<source>])` when it resolves,
  and `pasta: missing (searched: …)` otherwise — a `warn`, because the default
  network profile is `off` and nothing else needs it;
* `raydo-netd pasta [--json]` prints the same resolution and exits 1 when it is
  missing, so a script (the scenario runners) resolves a scenario's
  `needs_env: [pasta]` with the product's own rule;
* the relay's `status` names both the version it found and the expected tag
  (`cargo`/`PASTA_TAG`), so a wrong binary is visible, never silently used;
* `tools/verify/run-matrix.sh` skips a `needs_env: [pasta]` scenario (and says so in
  `skipped_needs_env`) instead of turning it into a red row that is not the
  scenario's fault.

### Mutable state

Created on demand, always under the same root — never in the checkout, never in
the current directory:

| path | what |
| --- | --- |
| `<RAYDO_HOME>/.cache/art/data` | the guest `/data` skeleton, app data, per-run roots |
| `<RAYDO_HOME>/.cache/art/build-cache` | content-addressed build cache (guest DEX, shims) |
| `<RAYDO_HOME>/.cache/art-sock` | short socket dirs when `/run/user/<uid>` is unavailable |
| `<RAYDO_HOME>/.cache/sessions` | native-engine session roots |
| `<RAYDO_HOME>/.cache/raydo/art/boot-images` | the H13b cached shared boot image |

`raydo serve` and every `raydo verify` keep their artifacts where you point
`--artifacts`.

An in-place update of the same version keeps existing mutable caches under the
version root. It moves entries that the new staging tree does not carry and
merges `build-cache` entries by key.

## Run

```bash
raydo doctor                     # preflight: is this host able to run Raydo?
raydo inspect app.apk            # or: raydo inspect base.apk split1.apk ... / app.apks
raydo verify --engine art --scenario my-scenario.yaml --artifacts out/my-run
```

`raydo doctor` reports which tools are needed at **run time** and which are only
for building fixtures:

* runtime: `bwrap`, `systemd-run` (memory cgroup), the Android SDK's `aapt2` and
  `d8`, `android.jar` (`platforms/android-34`), `java`/`javac`, and the NDK's
  `x86_64-linux-android34-clang` (the JNI shims are compiled on a cold launch);
* the `network` module's `real` profile only: the pinned `pasta` (above);
  without it `doctor` says `pasta: missing`, the module refuses to attach with
  `NETWORK_UNAVAILABLE`, and the `needs_env: [pasta]` scenarios are skipped;
* fixtures only: `zipalign`, `apksigner`, `keytool`, `tools/build/apk_append.py`.

With `RAYDO_HOME` set, doctor checks the install itself (root, `VERSION`, sysroot,
fonts, overlays, guest sources, `raydo-art`, `install_webview`, writable state)
and stops treating a missing checkout as a failure. The MCP server follows the
same rule: its runtime paths (boot-classpath cache, engine/RN driver assets)
resolve under `RAYDO_HOME` exactly like the CLI's, so an installed server launched
from another repository reads the installed tree and never a checkout.

## Environment

| variable | meaning |
| --- | --- |
| `RAYDO_HOME` | install root; unset = the checkout (the pre-REL1a behaviour) |
| `RAYDO_ROOT` | force the checkout root when `RAYDO_HOME` is unset |
| `RAYDO_ART_SYSROOT`, `RAYDO_ART_DATA` | override the sysroot / writable `/data` |
| `RAYDO_ART_BUILD_CACHE` | build-cache dir, or `off` to bypass it |
| `RAYDO_ART_BIN` | explicit `raydo-art` binary |
| `RAYDO_BOOT_IMAGE_CACHE`, `RAYDO_CACHE_DIR` | override the boot-image cache root |
| `RAYDO_BOOT_DIR` | explicit boot cache (`/system` files for the native engine) |
| `RAYDO_SESSION_ROOT` | explicit native-engine session root |
| `RAYDO_FONT_DIR` | explicit font dir (the checkout's dev-path seam) |
| `RAYDO_GLES_ICD` | explicit SwiftShader ICD path for `tools/fetch/art-sysroot.sh` |
| `RAYDO_SWIFTSHADER_CACHE` | SwiftShader download/build cache (default `.cache/swiftshader`) |
| `ANDROID_HOME` / `ANDROID_SDK_ROOT`, `ANDROID_NDK_HOME` | SDK / NDK for the run-time compiles |

An explicit `RAYDO_HOME` always wins over the wrapper's default, so one install
can drive another tree.

## Upgrade

`current` is a symlink to the installed version directory. Each wrapper resolves
`current` at start, so a running process keeps its versioned `RAYDO_HOME`, and a
switch affects the next start. An explicit `RAYDO_HOME` always wins.

Stop sessions that use the prefix before the upgrade. Build all five release
binaries from the release commit, then install the new version directory:

```bash
cargo build --release -p raydo-cli -p raydo-art -p raydo-mcp -p raydo-netd -p raydo-webview
tools/release/install.sh --prefix ~/.local --from-target target --version 0.11.1
```

Use `--version` when the workspace version differs from the release version.
The installer writes into a hidden staging directory
(`<prefix>/share/raydo/.<version>.staging.<pid>`), validates the framework
overlay, rebuilds an old LZ4 boot image, prebuilds the media bridge, and swaps
the version directory into place. It keeps existing version directories and
updates `current` only after the swap. If an install fails or is interrupted
before the swap, the previous version stays current and works. You can remove a
stale `.staging.<pid>` directory from an interrupted install.

Check the new version:

```bash
~/.local/bin/raydo doctor
~/.local/bin/raydo verify scenarios/counter.yaml --artifacts out/upgrade-counter
```

To return to the previous version, point `current` at it atomically:

```bash
ln -s 0.10.0 ~/.local/share/raydo/.current.tmp
mv -Tf ~/.local/share/raydo/.current.tmp ~/.local/share/raydo/current
```

The next wrapper start uses 0.10.0. The new version directory stays in place.

## Uninstall

```bash
rm -rf <prefix>/share/raydo/<version> <prefix>/bin/raydo <prefix>/bin/raydo-mcp
rm -rf <prefix>/share/raydo          # only when no other version is left
```

Nothing is installed outside the prefix, and nothing in the source tree is
touched, so that is the whole uninstall.
