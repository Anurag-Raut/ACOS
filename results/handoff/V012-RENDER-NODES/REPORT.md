# V012-RENDER-NODES: draw RenderNodes in software windows

A window that draws a `RenderNode`, a `RenderEffect` or a raised Compose layer
now looks as on the API 34 emulator. ACOS records the window and replays it on
the CPU with the image's own `libhwui` (option D2 of
`results/handoff/V012-RENDER-STUDY/REPORT.md`, decision ADR-0036).

## Summary

| # | Condition | Result |
|---|---|---|
| 1 | No cost for other windows | Met. 30 interleaved starts, new daemon for each: median 162 ms before and after, 33.0 MB before and after, same PNG bytes |
| 2 | Known `libhwui` builds only | Met. One table row; an unknown build ID keeps the stock exception |
| 3 | Spinner and `TextureView` in a replayed window | Met. Pixel scenarios pass |
| 4 | App-owned `new Canvas(bitmap)` | Met. Stock exception, checked in `render-node-plain` |
| 5 | Honest settle | Met. A visible spinner gives `TIMEOUT`; without it the same page settles |
| 6 | Report what is not drawn | Met. `RENDER_EFFECT_LOST` in launch and observation, `render_effect_lost` in the verdict |
| 7 | Untested cases | Met, see "Cases" |
| 8 | Frame times | Met. Jargon full-window scroll: median 2.9 ms software, 2.3 ms replay |

Poop Log and Jargon pass their long-use tasks three times in a row on the final
build, also with overscroll. The known differences from the emulator are in
"Known gaps".

## Commits

| Commit | Content |
|---|---|
| `1c9b1f1e5` | Overlay v4, `window_replay.c`, blur edges, View fixture |
| `d673fbf6f` | Fix: the Binder peer closes the descriptors of a handled frame |
| `42b372267` | Report of windows with lost effects |
| `1d8ca59d9` | Compose fixture, pixel scenarios |
| `1cf5a74dd` | Fix: a content settle that runs out of time is a `TIMEOUT`, not `INTERNAL` |
| `4ebbeb21d` | Display size read once per window size |
| `fae63722a` | Docs, ADR-0036, rotation scenario, `acos doctor` names overlay v4 |

The report is in a commit of its own.

## Pixels against the emulator

Channel difference from 0 to 255 on the same pages.

| Page | Largest | Pixels above 8 |
|---|---|---|
| Widgets | 5 | 0 % |
| 12 View cases (Tiles) | 65 | above 32: 0.013 % |
| 9 blur edge cases (Edges) | 37 | 0.005 % |
| Compose 1.7.8 and 1.9.0 (position, blur, shadow) | 34 | 0.026 % |

The popup and the dialog have the same content. They are about 33 px lower or
higher, because the two devices have other system bar heights.

## Cases (condition 7)

For the last seven rows of this table, a local build that is not committed switched **every**
window to replay. All 438 scenarios of the repository then ran.

| Case | Result |
|---|---|
| Dialog, popup | Pass, `render-node-widgets` |
| `GraphicsLayer.toImageBitmap` | Pass in both Compose versions |
| `PixelCopy` | Pass, also after a rotation |
| 200 windows opened and closed | Pass 12 of 12, native heap +168 KB |
| WebView | All WebView scenarios of the repository pass |
| Flutter | Same PNG bytes as the base build, x86_64 and arm64 |
| ARM-only app | `arm64-hello-jni`, `arm64-proxy`, `arm64-split-lab` pass |
| Rotation | `rot1-rotate`, `requested-orientation-rotate` and the new `render-node-rotate` pass |
| Hot reload | Body, members, resources, all and restart pass |
| Split APK | `split-lab`, `split-lab-dir` pass |
| React Native | `rn-hello-arm64` starts and settles |

386 scenarios passed at once. The other 52:

| Count | Reason |
|---|---|
| 15 | Pass alone. They failed under parallel load, on a busy port or without a built fixture |
| 16 | Negative scenarios, which must not pass |
| 16 | Fail in the same way on the base build without this change |
| 4 | Compare a pixel hash. The only differences are the shadows of raised views, which the emulator also draws |
| 1 | `render-node-plain`, which must fail there: it checks that a plain window does not change. It is the test for condition 1 |

## Frame times

| Window | Time per frame |
|---|---|
| Jargon scroll, software (before) | median 2.9 ms, p90 3.5 ms |
| Jargon scroll, replay | median 2.3 ms, p90 2.5 ms |
| Overscroll stretch in replay | about 264 ms, 4 frames in one Jargon run |

Normal scroll is far above 20 frames per second, so no more work was done.

## Two faults that were there before

- **Descriptor leak.** The Binder peer kept every descriptor of a handled frame,
  so each window buffer stayed in memory. 200 windows used 1181 MB. They use
  70 MB now.
- **Wrong error class.** A content wait whose last traversal had no sample gave
  `INTERNAL`. It gives `TIMEOUT` now.

## Tests

| Suite | Passed | Failed | Ignored |
|---|---|---|---|
| `acos-services` | 1890 | 0 | 3 |
| `acos-wm` | 129 | 0 | 0 |
| `acos-art` | 477 | 1, passes alone | 1 |
| `acos-cli` | 649 | 0 | 33 |
| `acos-mcp` (with the doc tests) | 204 | 0 | 2 |
| `acos-protocol` and `acos-verify` | 478 | 0 | 0 |
| `acos-binder-peer` | 99 | 0 | 0 |

- `guest_cannot_change_the_lan_drop_rules` failed once with four other suites in
  parallel. It then passed alone two times.
- The suites need a short temporary directory on `tmpfs`. With a long path or a
  disk path, some tests fail on the socket path limit or on the mount type.
- Set 2 long use: 28 of 30 apps pass in the first run. Rune failed once under
  load, then passed twice. Transportr is not stable: 9 of 16 runs fail, and 4 of
  13 on the base build with the same symptom (the tree is read before the
  permission window is there).
- `tools/tests/test-install-strip.sh` fails, also on the base commit: its fake
  repository has no `build-webview-provider.sh`. The v4 part of the installer
  has therefore only the unit tests of `acos-art` and `acos doctor` as proof.

## Known gaps

1. A window without a trigger does not draw the shadow of a raised view or the
   overscroll stretch. This was so before. Drawing them needs the replay for
   almost every window, which condition 1 does not allow.
2. Force dark is not applied in any window.
3. `Canvas.drawMesh`, and `Canvas.drawPicture` with a `RenderNode` in the
   picture, throw the stock exception in a window without a trigger.
4. Another SDK image needs a new table row (`docs/IMAGE_ABI_NOTEBOOK.md`).

An existing sysroot must be built again with
`tools/fetch/art-sysroot.sh --force`. ACOS names this command and does not start
an app with an older one.
