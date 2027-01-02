# Raydo error codes (one table)

Canonical taxonomy: `crates/raydo-protocol/src/error.rs` (`ErrorCode`); the JSON
Schemas under `crates/raydo-protocol/schema/` are generated from it. Codes are
additive: never renamed or reused for a different meaning. Every code means
"this did not work"; only a real pass returns `ok: true` / exit 0.

**Exit status** is the process status when the code is the top-level failure:

- `1` — `raydo launch/observe/tap/verify/...` prints an `ok:false` envelope (or a
  text error) and fails; a non-pass verdict is never 0.
- `70` — `raydo run-dex` / `raydo-vm` error envelope (`UNSUPPORTED_*` or
  `VM_INTERNAL`). The same code reached through `launch`/`verify` is `1`.
- `2` — `raydo-art` harness error (`raydo-art: <CODE>: <detail>`), and CLI usage
  errors. MCP has no process exit: the JSON-RPC result carries `ok:false` and
  the protocol status (`unsupported`, `blocked`, `fail`, `timeout`, `error`).

**ABI rule (ADR-0018 W59-A / E1, amended by ADR-0034).** The device ABI list is
`x86_64,arm64-v8a` when the runtime sysroot has the stock ARM translation
bridge (`libndk_translation.so`, its proxies, `system/lib64/arm64`,
`system/etc/cpuinfo.arm64.txt`), otherwise `x86_64`. An APK that ships native
code but no directory for that list is `UNSUPPORTED_ABI` on every route (CLI
gate, daemon RN backend, Flutter session). When an arm64-only APK is refused
because a translator component is missing, `details.arm64_missing` and the hint
name the missing path. `WRONG_ABI` is only the loader-level condition for a
single ELF whose `e_machine` the in-process loader cannot map.

**The ART path gates it before the guest (ABIGATE).** `raydo-art` decides the
package ABI from the APK index and refuses *before* the image, props, logd or any
guest process exists, so the envelope is `UNSUPPORTED_ABI` with
`status: unsupported` — never `GUEST_EXITED` and never `INTERNAL`. The same gate
covers `raydo launch/verify --engine art`, `raydo serve` sessions and
`raydo_launch`/`raydo_verify` over MCP. `error.details` carries
`apk_abis: ["arm64-v8a", ...]`, `host_abi: "x86_64"`,
`supported_abis: ["x86_64", "arm64-v8a"]`, `libs_sample:
["lib/arm64-v8a/libfoo.so", ...]` (a bounded, sorted sample of what the APK does
ship) and, when a translator component is missing, `arm64_missing:
"system/lib64/libndk_translation.so"` (or the first missing proxy/arm64/cpuinfo
path). The translator is stock content of the user's SDK image and never part of
Raydo.

The rule is AOSP's, not ours: `PackageManager` decides **per package**.
`NativeLibraryHelper.findSupportedAbi` keeps the ABI directory whose index in the
device's supported list is lowest, returns `NO_NATIVE_LIBRARIES` for an APK with
no `lib/`, and `INSTALL_FAILED_NO_MATCHING_ABIS` for `lib/` with no match;
`iterateOverNativeFiles` then extracts only that ABI
(`frameworks/base/core/jni/com_android_internal_content_NativeLibraryHelper.cpp`).
Consequences Raydo reproduces deliberately:

* a pure-Java APK (no `lib/`) always launches — there is no ABI question;
* an APK with both `lib/x86_64/` and `lib/arm64-v8a/` launches as an x86_64
  package and only `lib/x86_64/*` is installed;
* an APK with `lib/x86_64/liba.so` **and** an arm64-only `libb.so` also launches:
  the package has an x86_64 directory, `liba.so` loads, and the first
  `dlopen("libb.so")` fails with the app's own `UnsatisfiedLinkError`. That is an
  app-packaging bug the platform reproduces, not an install gate, so it is never
  reported as `UNSUPPORTED_ABI`.

| Code | Meaning | Component | Exit |
|---|---|---|---|
| `UNSUPPORTED_ANDROID_API` | The native engine lacks a required `android.*` API or behaviour. | raydo-vm | 70 / 1 |
| `UNSUPPORTED_ACTIVITY_NOT_RESIZABLE` | `multiwindow.enter_split` or `multiwindow.enter_freeform` named (or would resize) an activity whose manifest declares `android:resizeableActivity="false"` (directly or through an `activity-alias`); AOSP never puts it in split screen or freeform, so nothing moves and the activity stays full-screen. The message names `<pkg>/<class>`. | raydo-services (`multiwindow`) | 1 |
| `UNSUPPORTED_JAVA_API` | The native engine lacks a required Java/library API. | raydo-vm | 70 / 1 |
| `UNSUPPORTED_BYTECODE` | A Dalvik opcode or bytecode feature is not implemented. | raydo-vm | 70 / 1 |
| `UNSUPPORTED_NATIVE_SYMBOL` | A required native (ELF/Bionic/JNI) symbol is not implemented. | raydo-native-loader / raydo-vm | 70 / 1 |
| `NEEDS_REAL_DEVICE` | The behaviour needs a real device, OEM service or hardware target. | engine / CLI | 1 |
| `REQUIRES_GMS` | The app requires licensed Google Mobile Services. | engine / CLI | 1 |
| `WRONG_ABI` | One ELF's `e_machine`/class is not what the loader can map (per-library; not an APK ABI inventory miss). | raydo-native-loader | 70 / 1 |
| `UNSUPPORTED_ABI` | The APK ships native code, but none for the device ABI list (`x86_64` or, when the sysroot has the stock translator, `arm64-v8a`), or an arm64-only APK was refused because a translator component is missing. Names the available ABIs and missing translator component; on the ART path it is decided **before** any guest starts and `details` carries `apk_abis`, `host_abi`, `supported_abis`, `libs_sample` and optional `arm64_missing`. | raydo-apk / raydo-services / raydo-art / raydo-cli / raydo-runtime / raydo-jni / raydo-mcp | 1 |
| `SYSTEM_APK_MISSING` | A `real` service module's declared system app APK (e.g. `com.android.permissioncontroller` or `com.android.webview`) is not staged on the host. Refused before any guest starts; message and `details` name the module, package, missing file and staging command (`RAYDO_PERMISSION_CONTROLLER_APK`, `RAYDO_WEBVIEW_PROVIDER_APK`, or module `config`). | raydo-services / raydo-art / raydo-cli / raydo-mcp | 1 |
| `WEBVIEW_ENGINE_UNAVAILABLE` | The pinned WebView engine (`chrome-headless-shell`) could not be downloaded or verified before a `webview: real` session started. Refused before any guest starts; retryable host condition (class `host_guard`, status `blocked`). The message names the download URL and the reason; `raydo doctor --fetch-webview` downloads and verifies it early, and a first launch downloads it with progress before the guest starts. | raydo-webview / raydo-art / raydo-cli / raydo-mcp | 1 |
| `UNSUPPORTED_CONFIGURATION` | The requested session configuration cannot run on this host: `network: real` under the opt-in persistent Host Zygote (`RAYDO_ART_ZYGOTE=on`), whose keeper has no session network. Refused before any guest starts; run without the zygote. | raydo-art / raydo-cli / raydo-mcp | 1 |
| `NO_DISPLAY` | Capture/observe was requested on a headless session. | raydo-runtime / MCP | 1 |
| `NO_TEXT` | Text/semantics were requested but the chosen route cannot provide them. | raydo-runtime / MCP | 1 |
| `UNSUPPORTED_RELOCATION` | A native relocation kind is not implemented by the loader. | raydo-native-loader | 70 / 1 |
| `RENDER_UNSUPPORTED_OP` | The renderer hit an operation it cannot draw faithfully. | raydo-render | 1 |
| `UNSUPPORTED_BACKEND` | The requested backend does not exist in this build. | raydo-cli / MCP | 1 |
| `UNSUPPORTED_RN` | The APK is not structurally a React Native APK (no RN/Hermes runtime or no JS bundle). | raydo-runtime / raydo-mcp | 1 |
| `UNSUPPORTED_RN_SETUP` | A React Native session failed before the bridge mounted. | raydo-runtime / raydo-mcp | 1 |
| `UNSUPPORTED_RN_DRIVER` | The React Native Java driver failed to mount or drive the bridge. | raydo-runtime / raydo-mcp | 1 |
| `UNSUPPORTED_RN_NO_RENDERER` | React Native bridge has no native view managers, so it cannot produce a pixel frame (`observe --frame`). | raydo-runtime / raydo-mcp | 1 |
| `UNSUPPORTED_RN_KEY` | Key input is not wired through the React Native bridge. | raydo-runtime | 1 |
| `UNSUPPORTED_RN_TEXT` | Text input is not wired through the React Native bridge. | raydo-runtime | 1 |
| `UNSUPPORTED_RN_NO_TARGET` | A `tap --text`/`--testID` selector matched no node in the RN tree. | raydo-runtime | 1 |
| `NO_FRESH_FRAME` | No frame satisfying the request (freshness / sequencing) exists. When the missing frame follows an input whose delivered window the host removed (the app's last window is gone, `handled_evidence.source: host_window_removed`), the error is class `assertion` with `retryable: false`, `details.task_finished: true` and a hint that nothing is drawn after the task finished; the code and the failing status are unchanged. | raydo-runtime / raydo-render | 1 |
| `UNVERIFIED_FIDELITY` | Evidence cannot be tied to the required fidelity level. | raydo-verify | 1 |
| `APK_NOT_ZIP` | The input is not a readable zip/APK container. | raydo-apk | 1 |
| `APK_NO_MANIFEST` | The container is a zip but has no `AndroidManifest.xml`. | raydo-apk | 1 |
| `APK_IO` | I/O failure while reading the APK from disk. | raydo-apk | 1 |
| `APK_ENTRY` | A zip entry could not be read or decompressed. | raydo-apk | 1 |
| `APK_SIGNING_MALFORMED` | The APK Signing Block is present but malformed. | raydo-apk | 1 |
| `AXML_MALFORMED` | The binary `AndroidManifest.xml` (AXML) is malformed. | raydo-apk | 1 |
| `ARSC_MALFORMED` | The `resources.arsc` resource table is malformed. | raydo-apk | 1 |
| `DEX_BAD_MAGIC` | DEX magic is not `dex\n`. | raydo-dex | 70 / 1 |
| `DEX_UNSUPPORTED_VERSION` | DEX version is not supported. | raydo-dex | 70 / 1 |
| `DEX_BAD_CHECKSUM` | DEX Adler-32 checksum does not match. | raydo-dex | 70 / 1 |
| `DEX_BAD_SIGNATURE` | DEX SHA-1 signature does not match. | raydo-dex | 70 / 1 |
| `DEX_TRUNCATED` | DEX is truncated relative to its header/map. | raydo-dex | 70 / 1 |
| `DEX_BAD_ENDIAN` | DEX endian tag is invalid. | raydo-dex | 70 / 1 |
| `DEX_INDEX_OUT_OF_RANGE` | A DEX index is out of range. | raydo-dex | 70 / 1 |
| `DEX_BAD_INSTRUCTION` | A DEX instruction is malformed. | raydo-dex | 70 / 1 |
| `DEX_UNUSED_OPCODE` | A DEX opcode is defined as unused. | raydo-dex | 70 / 1 |
| `DEX_BAD_LEB128` | A DEX LEB128 value is malformed. | raydo-dex | 70 / 1 |
| `DEX_BAD_MUTF8` | A DEX MUTF-8 string is malformed. | raydo-dex | 70 / 1 |
| `DEX_BAD_ENCODED_VALUE` | A DEX encoded value is malformed. | raydo-dex | 70 / 1 |
| `DEX_BAD_CLASS_DATA` | A DEX class data item is malformed. | raydo-dex | 70 / 1 |
| `DEX_BAD_CODE_ITEM` | A DEX code item is malformed. | raydo-dex | 70 / 1 |
| `DEX_BAD_DEBUG_INFO` | DEX debug info is malformed. | raydo-dex | 70 / 1 |
| `DEX_BAD_ANNOTATION` | A DEX annotation is malformed. | raydo-dex | 70 / 1 |
| `DEX_BAD_MAP` | The DEX map is malformed. | raydo-dex | 70 / 1 |
| `DEX_BAD_HEADER` | The DEX header is malformed. | raydo-dex | 70 / 1 |
| `DEX_VERIFY_FAILED` | DEX structural or bytecode verification failed. | raydo-dex | 70 / 1 |
| `DEX_OVERFLOW` | Integer overflow while parsing a DEX structure. | raydo-dex | 70 / 1 |
| `DEX_LOAD_ERROR` | A DEX file could not be loaded into the VM. | raydo-vm | 70 / 1 |
| `ELF_MALFORMED` | An ELF native library is malformed. | raydo-native-loader | 70 / 1 |
| `NATIVE_DEP_NOT_FOUND` | A native dependency is missing. | raydo-native-loader | 70 / 1 |
| `NATIVE_INIT_FAILED` | A native library initializer failed. | raydo-native-loader | 70 / 1 |
| `NATIVE_IO_ERROR` | Native I/O failed. | raydo-native-loader | 70 / 1 |
| `NATIVE_SYMBOL_NOT_FOUND` | A required native symbol was not found. | raydo-native-loader | 70 / 1 |
| `NATIVE_INVALID_ARGUMENT` | A native-loader argument is invalid. | raydo-native-loader | 70 / 1 |
| `VM_INTERNAL` | A VM invariant or implementation bug (never user input). | raydo-vm | 70 / 1 |
| `JAVA_EXCEPTION` | A live Java exception escaped the entry point. | raydo-vm | 70 / 1 |
| `APP_CRASHED` | The app process crashed (uncaught exception / native signal / abort). On the ART path `session-exit.json` crash facts take precedence over the raw exit code: `guest_crash_detail` (`LOOPER_THREW`, `ART_CRASH`, `GUEST_ERROR`), `native_crash`, or a crash `guest_signal` (SIGSEGV/SIGABRT/SIGILL/SIGFPE/SIGBUS) classify as `APP_CRASHED` (class `app_crash`, status `crash`). A `native_crash` record carries the faulting thread, the full backtrace and bionic's `abort_message` when set. `error.message` names the exception class and message; `error.details.crash` carries one copy of `exception`, `message`, `stack`, `root_cause`, `error.details.session_exit` carries the exit facts without duplicate stacks, and `error.details.session_exit_path` points to the full exit record on disk. A crash during `wait_for` fails fast as `APP_CRASHED`, not `TIMEOUT`. After death `raydo_logs` serves the persisted `logs/logcat.txt` plus the crash record with `live: false` and `crash`. | raydo-vm / raydo-runtime / raydo-art / raydo-cli | 1 / crash |
| `APP_NOT_RESPONDING` | The app is not responding (ANR / main-thread stall). | raydo-runtime | 1 |
| `STOPPED_BY_DEBUGGER` | A debugger is attached; the app did not answer; it may be stopped at a breakpoint. `raydo serve --adb` returns this instead of `TIMEOUT`/`APP_NOT_RESPONDING` when an adb request times out while a debugger is attached; resume or detach the debugger and retry. Status `blocked`, class `harness`, retryable. | raydo-cli (`adb`) | 1 / blocked |
| `ASSERTION_FAILED` (SE2 `content_settle_pixel`) | A pixel/frame assertion (`assert_screenshot`, `assert_region`) was bound to a frame settled only by `settle: content`. The step fails closed: details carry `reason: "content_settle_pixel"`, `pixel_evidence: false`, `step_kind` and the content `settle` record (`mode`, `window_ms`, `traversals`, `signature`). Content stability says nothing about pixels; a strict capture rebinds the frame. |
| `ASSERTION_FAILED` (SE2b `content_settle_geometry`) | An assertion that names a rectangle — its own `bounds` or `selector.bounds`, for `assert_text`/`assert_visible`/`assert_not_visible`/`assert_state` — was bound to a frame settled only by `settle: content`. The content signature deliberately does not hash geometry (an animating view's rect drifts ~1 px per traversal), so a bounds claim fails closed: `details.reason: "content_settle_geometry"`, `geometry_evidence: false`, `bounds_claim.{assertion,selector}`, `step_kind`, the content `settle` record and `signature_geometry_fields`. Assert without a rectangle, or settle strictly. (Steps that *resolve* a target — `wait_for`/`tap`/`type` — are not refused: they match on a traversal they take themselves.) |
| `ASSERTION_FAILED` | An assertion ran and did not hold. Also used by SE1's opt-in `expect_change` on an input step (`tap`/`swipe`/`long_press`/`type`/`key`): the action was delivered and the strict settle completed, but the settled frame is pixel-identical to the pre-action frame, so the step proved no visual change. The error carries `details.reason = "expect_change"`, `details.pixels_changed = false`, `details.step_kind`, and the `details.before`/`details.after` frame refs (`frame_seq` + `frames/<seq>.png` when captured). | raydo-verify / raydo-cli | 1 |
| `ELEMENT_NOT_FOUND` | A selector matched no node (the tree was complete). | raydo-runtime / raydo-verify | 1 |
| `ELEMENT_OFFSCREEN` | A selector matched only nodes that are **not visible to the user**: present in the tree (attached, `VISIBLE`) but off screen or clipped away by an ancestor scroll/pager/hidden window, so its clipped visible rect is empty. `wait_for`/`assert_text`/`assert_visible`/`tap` match user-visible nodes by default, so this is a failure, never a pass; the error details carry the node's `bounds` and (empty) `visible_bounds`. Scroll it into view first (or use `selector.include_invisible` for a deliberate diagnostic). | raydo-verify / raydo-cli | 1 |
| `AMBIGUOUS_SELECTOR` | A live-channel selector (`raydo_tap`, `raydo_assert`, `raydo_action`'s tap, and the CLI `tap` that forwards to the daemon) matched **several** user-visible nodes, so the verb refuses to pick one silently. `error.details` carries `field`, `value`, `count` and `candidates` (each with `id`, `text`, `content_desc`, `class`, `bounds`). Narrow the selector (`id`, `content_desc`, `bounds`) or pass `index`. Never a pass; nothing was tapped or asserted. | raydo-cli / MCP | 1 |
| `TREE_TRUNCATED` | A selector matched nothing in a tree the probe reported as truncated (`UiTree.truncated`, any window). Non-pass, non-retryable; the hint names the node budget. Never `ELEMENT_NOT_FOUND`. | raydo-verify / raydo-cli | 1 |
| `END_OF_LIST` | A bounded `scroll_until` search reached the end of the list: **two consumed swipes in a row** moved nothing (the settled tree before and after each is identical), so the selector cannot be reached by scrolling further. Non-pass; `details.end_of_list: true`, `details.unchanged_gestures: 2`, `details.attempts` (fewer than `details.max_attempts`), `details.selector`, `details.last_frame_seq` and `details.last_tree_texts` say where the list stopped. A gesture the app did not consume never produces this code (it is `ELEMENT_NOT_FOUND` with `details.gesture_consumed: false`), and neither does a single unchanged observation, so a list that is still loading is not mistaken for an end. Distinct from `ELEMENT_NOT_FOUND`, which means every attempt was used and the list may still have content. | raydo-verify / raydo-cli | 1 |
| `INPUT_NOT_HANDLED` | An input step (`tap`/`type`/`key`/`back`/`swipe`) declared `expect_handled: true` — "the app must consume this gesture" — and the app window acknowledged every published event `finishInputEvent(handled) = false`: the input was delivered and nothing consumed it. Non-pass, error class `assertion`; `details.reason: "expect_handled"`, `details.handled: false`, `details.published`/`details.acked`, `details.target` (what the point hit) and `details.settle`. Distinct from `ASSERTION_FAILED`: the settle completed and the step is honest about the delivery, the claim about the flow is what failed. When the guest acks no complete set of events the claim cannot be verified and the step is `UNSUPPORTED_ASSERTION` instead. Also returned by typing (`raydo_text`, `raydo_action` type, CLI `session text`, scenario `type`) when the tree names no focused node and the complete, non-empty ack list has every ack `handled: false`: `details.reason: "no_focused_field"`, `details.acks[]` (seq/handled/latency_us), `details.focused_node` (the focused node or null), `details.no_focused_editor` (`true` when `InputConnection.commitText` reported no editable field even if a non-editable view holds focus), `details.target`/`details.settle` when present, and a hint to tap the field first. Partially handled input is not this error. Empty `text` on `raydo_text` is `INVALID_ARGUMENT`. | raydo-verify / raydo-cli | 1 |
| `STALE_REF` | A UI node reference is no longer valid. | raydo-runtime | 1 |
| `INSUFFICIENT_HOST_EVIDENCE` | A guest-asserted channel was asked to justify a pass on an untrusted APK run: the UI tree (`UNTRUSTED_TREE_ASSERTION`), the guest log (`UNTRUSTED_LOG_ASSERTION`, an `assert_log` step), or crash reports. Fail closed and require host-observed evidence. The run itself is allowed (untrusted is an explicit opt-in); only the evidence class is refused. | raydo-cli / raydo-verify | 1 |
| `UNSUPPORTED_ASSERTION` (SE2 `content_settle_unhonored`) | A step asked for `settle: content` but the backend returned no content settle record, so the requested rule was never applied. Fails closed (never downgraded to strict/fast): `details.reason: "content_settle_unhonored"`, `details.step_kind`, and the record actually returned in the diff's `actual`. |
| `UNSUPPORTED_ASSERTION` | The requested assertion kind has no implementation in this build (for example `assert_region.text_ocr` with no OCR engine). Also SE1's `expect_change` on a backend/settle rule that reports no measured `settle.pixels_changed`: the pixel claim cannot be tied to evidence, so the step is `unsupported`, never a pass. | raydo-verify | 1 |
| `SESSION_NOT_FOUND` | The requested session does not exist (or was already destroyed). | raydo-runtime / MCP | 1 |
| `SESSION_BUSY` | The session is busy with another request. | raydo-runtime / MCP | 1 |
| `ISOLATION_UNAVAILABLE` | The requested isolation level is not implemented for this app. | raydo-runtime / raydo-sandbox | 1 |
| `CONFINEMENT_UNAVAILABLE` | The process could not enter its confinement sandbox; native code is refused (fail closed). | raydo-sandbox / raydo-cli / raydo-native-loader | 1 |
| `LANDLOCK_UNAVAILABLE` | The Landlock filesystem layer could not be assembled or proven on a kernel that supports it (fail closed). Distinct from `SECCOMP_UNAVAILABLE`. | raydo-art / raydo-sandbox | 2 |
| `ISOLATION_UNSATISFIED` | The requested isolation level is advertised but its guarantees are unmet. | raydo-runtime / raydo-sandbox | 1 |
| `RAM_GUARD` | A memory admission/guard rule was triggered. | raydo-runtime / raydo-art | 1 / 2 |
| `RAM_ABORT` | Execution was aborted by the RAM guard. | raydo-runtime / raydo-art | 1 / 2 |
| `TIMEOUT` (settle `content`) | `settle: content` could not see the tree content signature unchanged for the window (>= 300 ms across >= 2 traversals) inside the step's timeout. Details carry `reason: "content-not-stable"`, the last `settle` record (`window_ms`, `traversals`, `signature`, `bound:"content-timeout"`). The screen's text/nodes/bounds/state kept changing — an animating value (a countdown, a progress percentage) is never content-stable, and a timeout is never a pass. |
| `TIMEOUT` (live channel `settle_timeout`) | A live-channel input (`raydo_tap`/`raydo_text`/`raydo_key`/`raydo_swipe`/`raydo_action`) was delivered but its action frame did not settle inside the deadline. The reply is never a plain `pass`: `status: "timeout"`, `ok: false`, `error.code: "TIMEOUT"`, `error.details.reason: "settle_timeout"`, the normalised `error.details.settle` record, and the delivered facts (`accepted`, `state_changed`, `frame`, `changes`, `timing`) in both `error.details.delivery` and `result`; `details.handled`, `details.state_changed`, `details.first_change_ms` and `details.acks` are also present at the top level of `details`. The hint says the input landed and suggests re-observing or `settle: "content"`. A scenario step with the same condition is `status: "timeout"` with error class `infra_timeout` (never `status: "pass"` beside a warning). | raydo-cli / raydo-verify | 1 |
| `TIMEOUT` | The operation exceeded its wall/CPU budget. `wait_for` also uses it when its live-tree condition is never satisfied by `timeout_ms`; the failure details carry `timeout_ms`, `elapsed_ms`, `polls`, and `last_frame_seq`. | raydo-runtime / raydo-art / raydo-verify | 1 / 2 |
| `RESOURCE_LIMIT` | A declared resource budget was exhausted. | raydo-runtime / raydo-art | 1 / 2 |
| `UNTRUSTED_APK_NOT_CERTIFIED` | Reserved for a **certification downgrade**. An explicit `--untrusted` / `trust: untrusted` is allowed today (sandbox verdict CERTIFIED-WITH-LIMITS, product policy `docs/SANDBOX_CERTIFICATION.md` §8.8), so this code is unreachable in a normal build. It is produced by `trust::untrusted_gate` only when the const flag `trust::CERTIFICATION` is `Certification::NotCertified`; `RAYDO_ALLOW_UNTRUSTED_FOR_TESTS=1` is an accepted but redundant alias and no longer bypasses anything. | raydo-cli | 1 |
| `INVALID_SCENARIO` | The scenario is structurally or semantically invalid. Also the launch gate: a `launch.activity` the APK does not declare is a scenario error (status `error`), never `ASSERTION_FAILED` — the app never ran, so it is not an app verdict. The component is expanded exactly as Android does (`pkg/.Cls` -> `pkg.Cls` per `ComponentName.unflattenFromString`; `pkg/Cls`, `.Cls` and a bare `Cls` per `PackageParser.buildClassName`), and `error.details` carries `requested`, `resolved`, `declared_activities` and `launcher_activity`. | raydo-verify | 1 |
| `INVALID_ARGUMENT` | A request argument is invalid. Resource budgets (`base.budget.wall_ms`, `memory_mib`, `cpu_ms`) and `settle_timeout_ms` must be positive integers: `0`, negative and non-integer values are rejected by name before any backend or guest starts (`details.field`, `details.reason`) instead of expiring immediately or being silently ignored. | raydo-cli / MCP | 1 |
| `UNSAFE_PATH` | An artifact path was rejected (escape, absolute path, symlink, ...). | raydo-cli / raydo-protocol | 1 |
| `ZIP_SLIP` | A native-library entry name attempts to escape its target directory. | raydo-apk | 1 |
| `ARTIFACTS_INVALID` | The artifacts directory is incomplete or contradicts its verdict. A dead-guest `raydo_logs` whose persisted `logs/logcat.txt` is missing, unreadable or invalid returns this structured diagnostic (`details.reason`: `logcat_missing` / `logcat_unreadable` / `logcat_invalid`) instead of claiming an empty log buffer. | raydo-verify / raydo-cli | 1 |
| `RENDER_BAD_HANDLE` | A render handle is invalid or already released. | raydo-render | 1 |
| `RENDER_FONT_NOT_FOUND` | A required font could not be found. | raydo-render | 1 |
| `RENDER_INVALID_ARGUMENT` | A renderer argument is invalid. | raydo-render | 1 |
| `RENDER_SIZE` | A render surface has invalid dimensions. | raydo-render | 1 |
| `RENDER_DECODE` | An image could not be decoded. | raydo-render | 1 |
| `RENDER_IO` | Renderer I/O failed. | raydo-render | 1 |
| `RENDER_STRICT` | Strict rendering mode escalated an otherwise-recordable fidelity loss. | raydo-render | 1 |
| `HOST_DISK_FULL` | The host scratch filesystem refused a write (ENOSPC/EDQUOT) or has less free space than `RAYDO_ART_MIN_DISK_MB`. Class `host_guard`, **retryable**: free space under `.cache/` (old frames/run data) or move `--artifacts`/`RAYDO_ART_DATA`, then retry. | raydo-art / raydo-cli / raydo-verify | 1 / 2 |
| `HOST_PANIC` | An Raydo harness process panicked. Class `harness`, not retryable; `error.details.session_exit` carries the panic message and the stage when the producer recorded one. The CLI catches the panic, emits this envelope on stderr and exits 1 (never 101 with empty stderr). | raydo-art / raydo-cli | 1 / 2 |
| `HOST_MEMORY_LIMIT` | A host memory ceiling was hit (launcher watchdog, cgroup limit, memcg OOM). Class `host_guard`, **retryable** after reducing N/concurrency or freeing memory. | raydo-art / raydo-cli | 1 / 2 |
| `HOST_MEMORY_LOW` | No ART session was started: admitting it would leave `MemAvailable` below 10% of `MemTotal` (`MemAvailable` − the session's memory budget < 10% of `MemTotal`). Class `host_guard`, **retryable**; `error.details` carries `mem_available_mib`, `mem_total_mib`, `requested_mib`, `min_free_mib`, `min_free_percent`, `budget_env`. Nothing is queued and no guest, cgroup or artifact directory is created — free memory (destroy a session, clear scratch) and call again. `RAYDO_MEMORY_GUARD=off` disables the admission check on a lab host; it never disables the per-session cgroup ceiling (`RAYDO_ART_MEM_MAX`, default 2 GiB). Distinct from `HOST_MEMORY_LIMIT`, which is a ceiling hit *during* a run. | raydo-cli / raydo-mcp | 1 / blocked |
| `SECCOMP_UNAVAILABLE` | The guest seccomp filter could not be built, installed or proven (`OK guard=active` absent). Class `unsupported`, not retryable; guest code is refused (fail closed). Distinct from `LANDLOCK_UNAVAILABLE`. | raydo-art / raydo-cli | 1 / 2 |
| `GUEST_EXITED` | The guest process ended before the requested lifecycle stage and the record carries no app-crash or signal evidence. Class `harness` (needs triage), not retryable. `error.details.session_exit` carries `guest_exit`, `guest_signal`, `stage` and the guest's own `RAYDOLAUNCH` crash line; a SIGSYS/exit-126 with a guard `ERR` re-classifies to `SECCOMP_UNAVAILABLE`, while a crash record (`guest_crash_detail`, `native_crash`) or crash signal re-classifies to `APP_CRASHED`. A clean or unexplained exit stays `GUEST_EXITED`. | raydo-art / raydo-cli | 1 / 2 |
| `JS_ERROR` | METRO4: the React Native app reported a JS error (redbox / LogBox / `ExceptionsManager`). Class `app_crash`, status `fail`, not retryable. `error.details.js_error` carries `name`, `message`, `frames[{file,line,column,fn}]`, `component_stack`, `kind` (`fatal`/`soft`/`transform`), `source` (`log`/`ui`), `log_tail`, `symbolicated` and `symbolication_reason`. | raydo-verify | 1 / fail |
| `BUNDLE_UNREACHABLE` | METRO4: the React Native debug app could not fetch its JS bundle from the dev server (`Could not connect to development server`, `Unable to load script`, `catalyst_reload_error`, `ECONNREFUSED`). No JS ran, so it is never `JS_ERROR`. Class `host_guard`, status `blocked`, retryable once Metro answers `/status`. `error.details.bundle_unreachable` carries `url` and `error`. | raydo-verify | 1 / blocked |
| `DAEMON_VERSION_MISMATCH` | The `raydo serve` daemon (or the MCP server's private daemon) was built from **different code** than the caller: crate version, build id (git sha + source digest) or the bytes at the same executable path differ. Class `harness`, not retryable *against that daemon*. The client never forwards a request to it: an idle auto-started daemon is stopped and replaced, a daemon holding sessions (or an operator-started one) is left alone and the client runs a build-private daemon on `$RAYDO_RUNTIME_DIR/build-<build_id>/session.sock`. `error.details` (and the matching stderr warning) carries `code`, `rule` (`protocol`/`version`/`build`/`binary`), `client` and `daemon` identities (`version`, `git_sha`, `build_id`, `exe`, `exe_len`, `exe_hash`, `pid`, `auto_started`). `raydo doctor` prints both. | raydo-cli / raydo-mcp | 1 / error |
| `INTERNAL` | Raydo itself failed (distinct from an app crash). Class `harness`. Only genuine harness defects and unregistered producer codes (the hint names the code). | raydo-cli / harness | 1 |

## Codes outside the protocol enum

`raydo-art` (real-ART harness) and `raydo-arm64` have their own error enums and
emit these strings in `raydo-art: <CODE>: ...` form. They are stable, but not
part of `raydo-protocol::ErrorCode` yet; a consumer that branches on them must
match the string. `raydo-art` exits 2 for all of them.

| Code | Meaning | Component | Exit |
|---|---|---|---|
| `MEMORY_CGROUP_UNAVAILABLE` | The fail-closed memory/pids cgroup could not be created. | raydo-art | 2 |
| `UNSUPPORTED_SYSCALL` | The guest guard observed a denied syscall during a run (structured run result; the protocol code is `SECCOMP_UNAVAILABLE`). | raydo-art | 1 |
| `ARM64_UNAVAILABLE` | The arm64 qemu transport (qemu, bionic sysroot, or guard) could not be assembled. | raydo-arm64 | 1 |

## Failure class and the ART code mapping (W46)

`ProtocolError` carries `class` next to `code`/`retryable`/`hint`. The class is
derived from the code (`ErrorCode::class()`), always serialized, and restored
from the code on deserialization, so a code can never serialize with the wrong
owner. The one exception is `NO_FRESH_FRAME` with `details.task_finished: true`
(the input removed the app's last window): it is class `assertion` with
`retryable: false`, on construction and on deserialization. Values:

| `class` | Owner | Examples |
|---|---|---|
| `assertion` | The check or the app's observed behaviour | `ASSERTION_FAILED`, `ELEMENT_NOT_FOUND`, `ELEMENT_OFFSCREEN`, `AMBIGUOUS_SELECTOR`, `TREE_TRUNCATED` |
| `app_crash` | The app process | `APP_CRASHED`, `JAVA_EXCEPTION`, `APP_NOT_RESPONDING` |
| `unsupported` | A capability the engine/host cannot provide (never a pass) | every `UNSUPPORTED_*`, `SECCOMP_UNAVAILABLE`, `LANDLOCK_UNAVAILABLE` |
| `harness` | The Raydo harness itself, or a failure that still needs triage | `INTERNAL`, `HOST_PANIC`, `GUEST_EXITED`, `STOPPED_BY_DEBUGGER` |
| `infra_timeout` | A wall/CPU/log deadline | `TIMEOUT`, `NO_FRESH_FRAME` (except after the app's last window closed: that one is `assertion`, `retryable: false`) |
| `host_guard` | A host resource guard | `HOST_DISK_FULL`, `HOST_MEMORY_LIMIT`, `HOST_MEMORY_LOW`, `RAM_GUARD`, `RESOURCE_LIMIT` |

`raydo-cli` maps every launch/reply code from `raydo-art` and every fact in
`<artifacts>/art-frames/session-exit.json` (`art_code`, `stage`, `guest_exit`,
`guest_signal`, `guest_crash`, `guest_crash_detail`, `native_crash`, `cgroup`,
`disk_free_bytes`, `panic`) through one table (`crates/raydo-cli/src/failure.rs`).
Crash and signal facts are inspected before the raw exit code: a guest crash
record or crash signal is `APP_CRASHED` (class `app_crash`, status `crash`)
with the exception class and message in the text and the stack in
`details.crash`, while a clean or unexplained exit falls back to `GUEST_EXITED`. A lost session is classified
from the record before the generic `INTERNAL: session exited` is used; an art
code that is not in the table becomes `INTERNAL` **with a hint naming that
code** (a named harness gap). `session-exit.json` is surfaced in `verdict.json`
and `engine.json` (`session_exit`), and `error.details.session_exit` /
`error.details.crash` are present on a classified crash/exit failure.

### Engine capability notes (W22)

* `UNSUPPORTED_BACKEND` for the ART engine now names only the capabilities that
  are genuinely absent: `environment` (`set_*` steps) and `input.rotate`. Logs,
  reset, key/back, `type_text` (including `clear: true`) and crash reports are
  implemented; a missing one is still a named capability, never a fallback.
* Every `verify` verdict and envelope carries `trust` (`trusted` / `untrusted`,
  or `unresolved` when the scenario's `trust:` value is invalid),
  `certification: "certified-with-limits"`, `certification_limits`
  (`{"doc": "docs/SANDBOX_CERTIFICATION.md", "section": "§8.7"}`) and
  `certification_policy` (§8.8). Step artifacts carry `trust` and
  `certification` as well.
* `assert_log` on the ART engine reads the guest's own logd sink
  (`logd`/logcat). Its provenance is **guest-asserted**, recorded as
  `steps[].provenance.logs = "guest-asserted"`; an untrusted run refuses the
  channel with `INSUFFICIENT_HOST_EVIDENCE`. A record's `seq` is the entry's
  absolute logd ordinal (+ a session offset that survives `reset`).
* `assert_log.timeout_ms` waits for the line in real time (poll, backing off to
  100 ms) and is the `wait_log` semantic; on deadline the assertion fails, never
  passes.
* `reset` on the ART engine is host-observed: the engine stops the guest and
  relaunches the same APK in a fresh `raydo-art` process with an empty app-data
  directory (fresh process, fresh Activity, cleared state). It never taps the
  app's own Reset control, and the engine's frame/log sequences stay monotonic
  across the relaunch so post-reset evidence is provably newer.

Adding a new code: add the `ErrorCode` variant + `as_str` + hint + `class()` +
`ALL_ERROR_CODES` (and `default_status`/`retryable` if not the defaults),
regenerate the schemas (`UPDATE_SCHEMA=1 cargo test -p raydo-protocol
schemas_are_up_to_date`), add one row here, and (for an `raydo-art` code) add the
string to the explicit table in `crates/raydo-cli/src/failure.rs` and to
`EXISTING_CRATE_CODES` so the coverage test enforces it.
