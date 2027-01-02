# V012-SWIFTSHADER: pinned SwiftShader Vulkan ICD

Branch `v0120/swiftshader`. One task per PR policy: all work is in this
branch. No push.

## Summary

| Item | Result |
|---|---|
| New build script | `tools/fetch/build-swiftshader-icd.sh` builds, verifies and strips `vulkan.pastel.so` for Android 14 `x86_64` from pinned SwiftShader and AOSP 14 headers. |
| Staging order | `--gles-icd` / `ACOS_GLES_ICD` -> `.cache/swiftshader/vulkan.pastel.so` -> pinned prebuilt URL (empty) -> build script. |
| Private path | Removed `$HOME/.cache/acvm/...` and `ACOS_GLES_ICD_DIR` from `tools/fetch/art-sysroot.sh`. |
| Repair path | `art-sysroot.sh` prints `GL provider not staged` and `repair:` in its final summary. `acos doctor` shows `gles: none` with `fix: tools/fetch/art-sysroot.sh --out <sysroot>`. |
| Driver outputs | `HMI`, `vk_icdGetInstanceProcAddr`, `vk_icdGetPhysicalDeviceProcAddr`, `vk_icdNegotiateLoaderICDInterfaceVersion`; strings `VK_ANDROID_native_buffer`, `VK_ANDROID_external_memory_android_hardware_buffer`. |
| Scenarios | 23/23 same verdict (17 positive, 6 negative); 16 positive pass both, `gles-mesa-host` fails both, 6 negative non-pass both. One pre-existing flake documented below. |
| 10 real apps | 10/10 works with old and new ICD; 10/10 screenshots byte-identical (1080x2400 PNG). |
| Metrics | Per-frame GLES work and RSS are equal or slightly better. Two losses above 5%: ICD file size +24.2%, first `eglInitialize` +29.1% median. |
| From zero | Fresh `.cache/sysroot-zero` in 897 MiB; provider staged from the built ICD; 3/3 apps work; `HOME` empty. |
| Tests and checks | `acos-cli` 649 passed / 36 ignored / 0 failed; `acos-gles-provider` 23 passed; docs checks 21 passed; `check-layout.sh` ok. |
| Build time | Clean build at `-j 8`: 233 s total with cached downloads (231 s compile); cold first compile 259 s. |

## Changes

| File | Change |
|---|---|
| `tools/fetch/build-swiftshader-icd.sh` | New script: pinned archive download, extracted-tree digest check, pinned AOSP headers, CMake patch, NDK build, strip, symbol and string checks. |
| `tools/fetch/art-sysroot.sh` | New ICD resolution order, optional prebuilt URL/SHA-256 constants (empty), repair text in final summary, private cache path removed, provider label updated. |
| `crates/acos-cli/src/doctor.rs` | `gles: none` warning keeps the exact sysroot-specific repair command. |
| `crates/acos-gles-provider/src/lib.rs` | Missing-provider detail names `art-sysroot.sh` and `build-swiftshader-icd.sh`. |
| `docs/INSTALL.md`, `README.md`, `docs/AGENT_GUIDE.md`, `THIRD_PARTY_NOTICES.md`, `tools/README.md` | Prerequisites, build/staging order, repair command, licence notes, fetch folder entry. |
| `results/handoff/V012-SWIFTSHADER/REPORT.md` | This report. |

## Build script

- Upstream source: `https://swiftshader.googlesource.com/SwiftShader`, commit
  `bbe6452b420c5ddc4b0fd421b0a3ce271262f4ca` (`2024-02-21`, Android 14 era).
- Archive URL:
  `https://swiftshader.googlesource.com/SwiftShader/+archive/bbe6452b420c5ddc4b0fd421b0a3ce271262f4ca.tar.gz`
  (94 MiB).
- The Gitiles archive is not byte-stable (tar mtime is the download time).
  The script verifies the extracted tree instead:
  `tar --sort=name --mtime='@0' --owner=0 --group=0 --numeric-owner -cf - . | sha256sum`
  must equal
  `b8f361a0fcd3132073947bcdaa4dc23ac911b21c60d5472b217fb4fbd6bb2da7`.
- No submodules are fetched. The needed `third_party/` trees are regular files
  in the archive; tests, benchmarks, glslang and the debugger are off.
- AOSP headers: tag `android-14.0.0_r75`, 13 files downloaded from
  `android.googlesource.com` with per-file SHA-256 in the script:
  `hardware/{hardware,gralloc,gralloc1,fb}.h`, `hardware/hwvulkan.h`,
  `vndk/hardware_buffer.h`, `vulkan/vk_android_native_buffer.h`,
  `android/{hardware_buffer,data_space,api-level}.h`,
  `cutils/native_handle.h`, `sync/sync.h`, `ndk/sync.h`.
- Build: Android NDK `27.1.12297006`, CMake 4.4.4, Ninja 1.13.2, clang 18.0.2
  for `x86_64-linux-android34`, API 34, `Release`, static libc++,
  `-Wl,-Bsymbolic -Wl,--pack-dyn-relocs=relr`, Android platform extensions on,
  ASTC and device memory report on, WSI XCB/Wayland off.
- The script checks for `cmake`, `ninja`, `curl`, `tar`, `base64`, `sha256sum`,
  `patch`, `strings`, the NDK toolchain, `clang++`, `llvm-strip` and `llvm-nm`.
  If a tool is missing it lists every missing item and exits 1. Tested with a
  PATH without build tools: it listed all missing tools and exited 1.
- Output: `.cache/swiftshader/vulkan.pastel.so`,
  29,038,288 bytes,
  SHA-256 `dc172507f904d86917b6ed507c8d032bfaa3811cc2660e33dc2459cf8e3ef831`.
  ELF64 x86-64, SONAME `vulkan.pastel.so`, NEEDED `liblog`, `libnativewindow`,
  `libsync`, `libandroid`, `libm`, `libdl`, `libc`; no HIDL mapper.
- Output and downloads stay in `.cache/swiftshader/`. The script removes the
  ~5 GB build tree on success and keeps the source tree for incremental runs.
  `--force` rebuilds from source; `--jobs N` sets parallelism.

## Staging and repair

`tools/fetch/art-sysroot.sh` uses this order:

1. `--gles-icd PATH` or `$ACOS_GLES_ICD` when the file exists.
2. `.cache/swiftshader/vulkan.pastel.so`.
3. `GLES_ICD_PREBUILT_URL` and `GLES_ICD_PREBUILT_SHA256` in one place in the
   script (both empty today, so this step is skipped).
4. `tools/fetch/build-swiftshader-icd.sh`.

If the ICD cannot be built, staging continues without the provider and the
final summary prints:

```
[art-sysroot] GL provider not staged: the SwiftShader ICD could not be built
[art-sysroot] repair: install the missing tools listed above, then run: tools/fetch/build-swiftshader-icd.sh && tools/fetch/art-sysroot.sh --out <sysroot>
```

The last two lines are printed after `done:`. The failure path was tested by
hiding the built file and forcing the build step to fail: the script exited 0
with the repair lines above. With the built file restored, the same command
staged the provider and `acos doctor` reported
`gles: angle-swiftshader`.

Without a provider, `acos doctor` prints:

```
[warn] gles               none (...)
       fix: Run `tools/fetch/art-sysroot.sh --out <sysroot>` to stage the software GL provider (it builds the SwiftShader ICD with tools/fetch/build-swiftshader-icd.sh if needed).
```

## Proof: scenarios

Private sysroot copies were used for the old and new arms; the shared sysroot
was not changed. The old ICD was SHA-256
`7af4f7c905c72b28405e6deebc06e78ce692b6bc79f086f445d26b01c7cef3b9`
(23,380,960 bytes). The new ICD was the built file above.

Comparison key: verdict `status`, passed/total step count, failed step
index/kind/status/error code.

| Scenario | Kind | Old | New | Same |
|---|---|---|---|---|
| `egl-probe` | positive | pass 2/2 | pass 2/2 | yes |
| `gles-software` | positive | pass 3/3 | pass 3/3 | yes |
| `hw-bitmap-draw` | positive | pass 26/26 | pass 26/26 | yes |
| `a11y-screenshot-wrap` | positive | pass 3/3 | pass 3/3 | yes |
| `camera-rebind-same-surface` | positive | pass 6/6 | pass 6/6 | yes |
| `covered-screens-surface` | positive | pass 2/2 | pass 2/2 | yes |
| `gles-mesa-host` | positive | fail 1/2 (assert_log, ASSERTION_FAILED) | fail 1/2 (assert_log, ASSERTION_FAILED) | yes |
| `media-codec-video-surface-real` | positive | pass 8/8 | pass 8/8 | yes |
| `media-surfacetexture-gles` | positive | pass 5/5 | pass 5/5 | yes |
| `media-textureview-real` | positive | pass 16/16 | pass 16/16 | yes |
| `render-node-edges` | positive | pass 5/5 | pass 5/5 | yes |
| `render-node-plain` | positive | pass 5/5 | pass 5/5 | yes |
| `render-node-rotate` | positive | pass 10/10 | pass 10/10 | yes |
| `render-node-tiles` | positive | pass 21/21 | pass 21/21 | yes |
| `render-node-widgets` | positive | pass 36/36 | pass 36/36 | yes |
| `render-node-windows` | positive | pass 5/5 | pass 5/5 | yes |
| `traversal-surface-swap` | positive | pass 7/7 | pass 7/7 | yes |
| `media-textureview-pixels-wrong` | negative | fail 6/7 (assert_region, ASSERTION_FAILED) | fail 6/7 (assert_region, ASSERTION_FAILED) | yes |
| `media-textureview-wrong` | negative | fail 4/5 (assert_text, ASSERTION_FAILED) | fail 4/5 (assert_text, ASSERTION_FAILED) | yes |
| `render-node-spinner` | negative | timeout 3/4 (tap, TIMEOUT) | timeout 3/4 (tap, TIMEOUT) | yes |
| `render-node-tiles-wrong` | negative | fail 4/5 (assert_region, ASSERTION_FAILED) | fail 4/5 (assert_region, ASSERTION_FAILED) | yes |
| `traversal-surface-swap-wrong` | negative | fail 3/4 (assert_text, ASSERTION_FAILED) | fail 3/4 (assert_text, ASSERTION_FAILED) | yes |
| `hw-bitmap-draw-wrong` | negative | fail 5/6 (assert_region, ASSERTION_FAILED) | fail 5/6 (assert_region, ASSERTION_FAILED) | yes |

Notes:

- `gles-mesa-host` needs the reserved `mesa-host` provider from the host GPU
  track. It is not staged in the default sysroot, so the scenario fails its
  `provider=mesa` log assertion on both arms. The failure is identical.
- `traversal-surface-swap` is timing-flaky on both arms with the same failure
  shape: step 3 `tap` timeout (`settle content: ... window ... has no frame ...
  832 proven traversal(s) / 8011 ms`). Observed old 1 pass / 4 runs; new 2 pass
  / 5 runs. It passed on both arms in the retained parity runs. The failure
  reproduces with the old ICD as well, so it is not caused by the new driver.
- All scenario APKs, including `render-node-probe.apk` and
  `traversal-probe.apk`, were built from the worktree fixtures.

## Proof: 10 real apps

Runner: `tools/compat/run-app-set.py --keep-scratch --timeout 180` with private
sysroot copies and separate boot-image caches. All 10 APKs were local and
passed manifest SHA-256 checks.

| App | Framework | Old result | New result | Screenshot old vs new |
|---|---|---|---|---|
| Aves 1.15.14 | Flutter | works | works | byte-identical (SHA-256 `4c40662f3278`) |
| FluffyChat 2.11.6 | Flutter | works | works | byte-identical (SHA-256 `a2818daabbab`) |
| Organic Maps 2026.12.02-5-FDroid | Maps (native) | works | works | byte-identical (SHA-256 `75131c1f81d0`) |
| Tirailleur 1.2.1 | Flutter | works | works | byte-identical (SHA-256 `cccb78812310`) |
| Binary Puzzle 1.0.2 | Flutter | works | works | byte-identical (SHA-256 `720cd5cb1183`) |
| Nonogram 1.0.10 | Flutter | works | works | byte-identical (SHA-256 `ee247b551e0e`) |
| Kinetic Kids 0.4.7 | Flutter | works | works | byte-identical (SHA-256 `70ec357b1090`) |
| Colorgram 1.0.5 | Flutter | works | works | byte-identical (SHA-256 `51c13e6fcb70`) |
| Openreads 2.13.0 | Flutter | works | works | byte-identical (SHA-256 `bbc759f796a3`) |
| Pappus Travel Planner 1.19.0 | Flutter | works | works | byte-identical (SHA-256 `8668d44154b3`) |

Summary: old 10/10 works, new 10/10 works, 10/10 screenshots identical bytes
(1080x2400 PNG). Screenshot SHA-256 values are abbreviated to 12 hex digits.

## Proof: speed, memory and size

Method: 5 runs of `scenarios/egl-probe.yaml` per arm, exclusive task lock,
private sysroot copies, medians across runs. First `eglInitialize` is from the
`default: eglInitialize` log line; per-frame values are the scenario's
`bench:` lines (`n=400` for clear/readback, `n=88` for alu24); RSS is the
session cgroup `peak=` value from `art-frames/session-exit.json`. Values in
parentheses are means across the 5 runs.

| Metric | Old ICD | New ICD | Change (new vs old) | Loss > 5% |
|---|---|---|---|---|
| ICD file size | 23,380,960 B | 29,038,288 B | +24.2% | yes |
| First `eglInitialize` | 4,174 us (4,821) | 5,388 us (6,060) | +29.1% median (+25.7% mean) | yes |
| `clear` mean / p50 | 0.000 / 0.000 ms | 0.000-0.001 / 0.000 ms | no measurable change | no |
| `alu24` mean | 16.775 ms (16.741) | 16.603 ms (16.559) | -1.0% (faster) | no |
| `alu24` p50 | 16.746 ms | 16.633 ms | -0.7% (faster) | no |
| `readback_1080x2400` mean | 1.312 ms (1.330) | 1.251 ms (1.332) | -4.6% median (mean equal due to one outlier) | no |
| `readback_1080x2400` p50 | 1.284 ms | 1.211 ms | -5.7% (faster) | no |
| RSS peak | 134 MiB (132-142, mean 135) | 133 MiB (129-137, mean 133) | -0.7% | no |

Reported regressions above 5%:

1. **ICD file size +24.2%** (23.4 MB -> 29.0 MB). The new binary uses SwiftShader
   at the pinned 2024 commit with LLVM 16 and static libc++; the old copy was
   built with LLVM 10 and older SwiftShader. RELR packing and stripping are
   already applied. `.text` alone is 27.4 MB vs 21.2 MB. Closing this gap needs
   a different upstream commit or toolchain, not a build flag.
2. **First `eglInitialize` +29.1% median** (4.17 ms -> 5.39 ms; +1.2 ms absolute).
   The new ICD is ~24% larger and initializes LLVM 16. Later per-frame work is
   not slower.

## Proof: run from zero

Fresh private sysroot at `.cache/sysroot-zero`, created with:

```bash
env -u ACOS_HOME -u ACOS_ART_SYSROOT -u ACOS_GLES_ICD -u ACOS_GUEST_GLES \
  HOME="$PWD/.cache/empty-home" \
  ANDROID_HOME=/path/to/Android/Sdk \
  CARGO_TARGET_DIR="$PWD/.cache/target" \
  tools/guard/guarded.sh --mem 12G --time 1200 -- \
  tools/fetch/art-sysroot.sh --out "$PWD/.cache/sysroot-zero"
```

Note: `CARGO_TARGET_DIR` let `art-sysroot.sh` reuse the debug `acos-art` binary
built from this tree; no toolchain or cache under `$HOME` was used. The earlier
attempt without `CARGO_TARGET_DIR` failed only because `cargo` through rustup
had no toolchain under the empty `HOME`.

Result: exit 0, `done: .../.cache/sysroot-zero (897M)`, provider staged from
`.cache/swiftshader/vulkan.pastel.so` (SHA-256 `dc172507...`), empty `HOME`
remained empty. Three apps started with this sysroot:

| App | Result |
|---|---|
| Aves 1.15.14 | works |
| FluffyChat 2.11.6 | works |
| Organic Maps 2026.12.02-5-FDroid | works |

The repair command was tested separately: with the provider removed from the
sysroot and the built file present, `art-sysroot.sh --out` staged the provider
again and `acos doctor` changed from `gles: none` with the fix line to
`gles: angle-swiftshader`.

## Private path scan

Scanned `tools/fetch`, `tools/release`, `tools/build`, `tools/gms`,
`tools/probes`, `tools/dev` and `tools/verify` for absolute home paths,
`$HOME/.cache`, `acvm`, `mem-r1` and worktree names.

- Removed from `tools/fetch/art-sysroot.sh`: `$HOME/.cache/acvm/mem-r1/img/vulkan.pastel.so`,
  `ACOS_GLES_ICD_DIR` and `gles_icd_candidates`.
- Remaining hit: `tools/build/make-large-apk.py:120` has a generic default SDK
  placeholder (`ANDROID_HOME` default string), not a path from this computer.
  Left unchanged.
- No other private paths were found in fetch or install scripts.

## Tests and checks

- `cargo test -p acos-cli`: 649 passed, 36 ignored, 0 failed. This run used
  `ACOS_VIEW_TEST_DIR` with a short path (the deep worktree path plus one test
  socket exceeded `sun_path`), `ACOS_NETD_BIN` pointing at the built
  `acos-netd`, and `ACOS_ALLOW_ART_SKIP=1` for the opt-in `sandbox_s8` test that
  needs a live hostile-run environment. The first run without those settings
  failed only in those environment-dependent tests.
- `cargo test -p acos-gles-provider`: 23 passed, 0 failed.
- `cargo test -p acos-mcp --test docs --test guide --test documentation_args`
  and `cargo test -p acos-services --test modules_doc`: 21 passed, 0 failed.
- `tools/verify/check-layout.sh`: ok (run after the commits).
- Release build of all five binaries:
  `cargo build --release -p acos-cli -p acos-art -p acos-mcp -p acos-netd -p acos-webview`,
  exit 0.

## Open points

- File size (+24.2%) and first `eglInitialize` (+29.1%) are above the 5% loss
  line and are reported above. No attempt was made to change the pinned
  SwiftShader commit or replace static libc++ to shrink the binary.
- `gles-mesa-host` is still unavailable on this host (reserved GPU-track
  provider); old and new arms fail the same way.
- `traversal-surface-swap` has a pre-existing timing flake on both arms.
- The optional prebuilt URL/SHA-256 pair is wired but empty; no binary is
  published or uploaded.
- Gitiles archive bytes are not reproducible across downloads; the extracted
  tree digest is the pinned content check.
