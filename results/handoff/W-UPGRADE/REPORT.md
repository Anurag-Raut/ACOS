# W-UPGRADE report

## Summary

| Area | Result |
| --- | --- |
| Fresh install | Pass: 11.3 s, overlay v3, LZ4 format 2 rebuilt, media bridge built (317 ms), boot image built (3.8 s), 1.7 GB, doctor healthy |
| Fresh installed scenarios | Pass: counter, first/warm sound, TextureView, cold/warm WebView |
| Upgrade v0.10.0 -> v0.11.0 | Pass: v2 jar to v3, LZ4 format 2 rebuild, new boot image, new and old versions both start |
| Interrupted installs | Pass: copy, provider, LZ4, boot, and media stages leave v0.10.0 current and working |
| Stock/old jar diagnostics | Pass: doctor, verify, and `build-framework-overlay.sh` exit 3 report the missing v3 overlay |
| First sound timing | Improved: first sound 2479 ms, equal to warm sound 2503 ms; media shim cache file unchanged |
| Tests | 5 `acos-art` unit tests, 1 `acos` doctor test, 83 installer checks: all pass |

## Release upgrade steps

Run from the release checkout. Stop sessions that use the prefix first.

```bash
cargo build --release --offline -j 8 \
  -p acos-cli -p acos-art -p acos-mcp -p acos-netd -p acos-webview
tools/release/install.sh --prefix ~/.local --from-target target --version 0.11.0
~/.local/bin/acos doctor
~/.local/bin/acos verify scenarios/counter.yaml --artifacts out/upgrade-counter
```

`--version 0.11.0` selects the 0.11.0 release directory while the workspace
version is still 0.10.0. If the release checkout already has workspace version
0.11.0, omit `--version`. The installer validates overlay v3, rebuilds an old
LZ4 boot image, prebuilds the media bridge, swaps the directory atomically, and
updates `current` only after the swap.

To roll back after the upgrade:

```bash
ln -s 0.10.0 ~/.local/share/acos/.current.tmp
mv -Tf ~/.local/share/acos/.current.tmp ~/.local/share/acos/current
```

## Fresh install

`tools/fetch/extract-bootclasspath.sh` makes `.cache/boot/android-34`;
`tools/fetch/art-sysroot.sh` extracts `.cache/art/sysroot` and applies
`tools/build/build-framework-overlay.sh` for the v3 framework overlay. The
installer copies those trees and the guest sources, validates the v3 marker,
builds the WebView provider if the image lacks it, rebuilds a format-2 LZ4 boot
image, prebuilds `libacos_media.so` into `.cache/art/build-cache`, and builds the
shared boot image. The boot image is never shipped; it is built for the Host.

Final fresh install from the release build into `.cache/fresh4`:

- install wall time 11,345 ms
- framework overlay v3, WebView provider built at install (74,131 bytes)
- LZ4 boot image rebuilt (format 2)
- media bridge built in 317 ms (`libacos_media.so`, 71,576 bytes)
- shared boot image built in 3,756 ms (`fixed-f9f6f85c4fda563c`)
- size 1.7 GB, 3,194 files; `acos doctor` healthy, 0 failures

Installed-only scenarios, fresh prefix:

| Scenario | Shell wall | Verdict wall | Session start | Result |
| --- | --- | --- | --- | --- |
| `counter.yaml` | 7,483 ms | 4,357 ms | 2,756 ms | pass |
| `media-first-use-audio-track.yaml` | 2,479 ms | 1,971 ms | 144 ms | pass |
| same sound scenario again | 2,503 ms | 1,964 ms | 169 ms | pass |
| `media-textureview-real.yaml` | 4,724 ms | 4,188 ms | 167 ms | pass |
| `webview-nav.yaml` cold | 17,825 ms | 2,129 ms | 310 ms | pass |
| `webview-nav.yaml` warm | 2,678 ms | 2,130 ms | 174 ms | pass |

The cold WebView run downloaded the pinned 122.0 MiB engine in 13.4 s; the
verdict wall time excludes the download. The first sound run reused the media
bridge cache entry from install: its mtime did not change and no second
`libacos_media.so` cache entry appeared. Before this change, the first sound
compiled the bridge on demand (2,967 ms first vs 2,491 ms warm); now first and
warm sound match.

## Upgrade from v0.10.0

A read-only copy of the v0.10.0 install was placed under `.cache/upg`. The old
version started `counter.yaml` with `status=pass`. The installer then installed
0.11.0 over that prefix in 11,277 ms:

- old framework jar carried `acos-framework-overlay/v2`; new install validated
  `acos-framework-overlay/v3`
- old LZ4 manifest had no `format 2`; the installer rebuilt it as format 2
- old boot image `fixed-23fa9a60cb9805b3` was not used; the new install built
  `fixed-f9f6f85c4fda563c` in 3,757 ms
- media bridge built in 322 ms
- new 0.11.0 `counter.yaml`: pass (5,188 ms shell, 4,339 ms verdict)
- new 0.11.0 first sound: pass (2,471 ms shell, 1,954 ms verdict), cache file mtime unchanged
- switching `current` to 0.10.0: old `counter.yaml` pass (5,025 ms shell, 4,329 ms verdict)
- switching `current` back to 0.11.0: both version directories remain

## Interrupted upgrades

Installer kills at the copy, WebView provider build, LZ4 rebuild, and boot warm
steps left `current -> 0.10.0` and the old `counter.yaml` passing. A final kill
during the new media prebuild step also left `current -> 0.10.0` and the old
`counter.yaml` passing. Each kill left only a hidden
`.<version>.staging.<pid>` directory; removing that directory returns the prefix
to its pre-install state.

## Stock and old framework jar diagnostics

- `tools/build/build-framework-overlay.sh --in <v0.10.0 framework.jar>` exits 3
  and prints: restore the stock `framework.jar` with `tools/fetch/art-sysroot.sh`
  and run again.
- With a stock `framework.jar` in an installed 0.11.0 tree, `acos doctor` fails
  `install_framework_overlay` with `missing framework overlay v3` and the fix.
- `acos verify` on the same tree fails before the guest starts and names the
  stock `framework.jar` and missing overlay v3.

## Tests

- `acos-art` unit tests, 5 passed:
  `boot_image::tests::a_format_2_lz4_image_is_accepted`,
  `boot_image::tests::an_old_or_missing_lz4_image_is_refused`,
  `tests::framework_overlay_older_and_stock_are_refused`,
  `tests::framework_overlay_v3_is_accepted`,
  `tests::sandbox_commands_relax_the_launcher_data_limit`
- `acos-cli` doctor test, 1 passed:
  `doctor::tests::install_framework_overlay_check_accepts_v3_only`
- `bash tools/tests/test-install-strip.sh`: 83 checks passed, including media
  prebuild success and warning twin, old/new overlay refusal, LZ4 rebuild, and
  build-cache merge on in-place update.

Changed existing assertion: `result '$cache' claims no image` in
`tools/tests/test-install-strip.sh` now checks `^boot image: (built|hit) in`.
The old pattern matched the new `media bridge: built in` line and rejected a
valid warning run.

## Docs and scope

`docs/INSTALL.md` now documents v3 overlay checks, LZ4 rebuild, media prebuild,
atomic staging, wrapper `current` resolution, cache preservation, and the exact
upgrade and rollback steps. No generated docs, MCP schemas, or architecture
diagrams changed.

## Not run

- Full workspace test suite and full release regression.
- Generated-doc contract tests (`acos-mcp` docs tests, `acos-services`
  modules_doc): no generated docs or MCP schemas changed.
- No push and no PR.

## Remaining and risks

- The workspace version remains 0.10.0; installs use `--version 0.11.0` until a
  release bump changes it.
- The media prebuild needs the NDK. Without it, install warns and the first media
  use builds the bridge; this is reported, not hidden.
- Live tests used a short `ACOS_ART_DATA` symlink because long test-prefix paths
  exceed the Unix socket path limit. This is unchanged by this task.
- Cost when media is unused: the installer spends about 0.3 s building
  `libacos_media.so` (71 KB cached); no runtime thread, process, guest class
  load, or memory is added.
