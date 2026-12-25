# V0111 — the open agent feedback of 2026-12-24, and the keyboard rules

Branch `release/0.11.1`, on top of v0.11.0 (`1e9860c14`). What changed for a user: [`results/release/v0.11.1-NOTES.md`](../../release/v0.11.1-NOTES.md).

## Feedback problems

| Problem | Root cause | Proof |
|---|---|---|
| WebView in a card has height 0, no visual state callback, image not intercepted | The provider had no content size, no `postVisualStateCallback` and no main request data | `webview-card`, `webview-fit` |
| A second WebView does not open | A redraw request ran on the connection thread; its exception closed the connection | `webview-card` (3 WebViews) |
| Missing WebView API | See the table in `docs/AGENT_GUIDE.md` | `webview-api`, `webview-dialogs`, `webview-keys` |
| One Session per CLI | `launch` had no Session name | `acos launch --session` |
| Custom `XDG_RUNTIME_DIR` fails | `systemd-run --user` needs the runtime folder of the login | live run, `acos-sandbox` tests |
| Memory error with a wrong hint | The launcher's refusal was read as an app exit | `failure.rs` test |
| Night mode change restarts an AppCompat activity | `ActivityInfo` had no `configChanges` | `theme-local-night` |

## Found by the full run

| Problem | Fix |
|---|---|
| A page that starts a new document while the old one finishes could block the WebView for 30 s | The event thread gives up on page calls when a new document or a dialog waits |
| `windowSoftInputMode` ignored, no automatic keyboard, dialogs under the keyboard | The decision table of `ImeVisibilityStateComputer` (android14-release) and the IME insets of `WindowLayout` |
| An activity in a second app restarts on rotation although it handles `orientation` | Fixed by the `ActivityInfo` change; `orientation-restore` expected the old result |
| The installer leaves a signing key beside the system apps | The provider is built in a work folder |

## Results

| Check | Result |
|---|---|
| Crate tests | `acos-webview` 234, `acos-services` 1802, `acos-wm` 126, `acos-binder-peer` 97, `acos-art` 456, `acos-cli` 630 pass |
| Full run (`workability.sh --tier 2`) | 683 checks: 385 pass, 261 fail for their pinned reason, 1 declared unsupported, 36 fail, **0 false passes** |
| Installer | Clean install, upgrade and a missing `javac` tested with a private prefix |

The 36 failures: 32 scenarios and 1 test group need a private app with another package name; `gles-mesa-host` is known since v0.10.0; `hw-bitmap-draw` called a fall in memory a leak (test fixed, 8 of 8 pass); `net-speed` depends on the load of the Host (4 of 4 pass alone).

## Known test failure

`acos-runtime` `parcelable_java`: `Notification (with a PendingIntent)` fails since `f5ca104e3`, also in v0.11.0. The Rust codec is equal to AOSP (`Parcel::finishFlattenBinder` writes 4 bytes of stability after each binder). The frozen Rust VM, which is the Java side of this test, leaves them out. ART apps do not use that VM.
