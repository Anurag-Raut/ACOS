# Media Slice M3a — Feasibility Spike Report: In-process Stock APEX Codec2 & Extractor Bridge

- **Branch**: `spike/media-m3a-swcodec-bridge` (from `4845327c6`)
- **Decision**: **GO** for `M4` / `M5` in-process stock APEX Codec2 + Extractor adapter (`libacos_media.so`, zero `/dev/hwbinder`, zero extra per-session daemons)
- **Prerequisite / blocker fixes surfaced empirically for `M3b` & `M4`**:
  1. Fix `crates/acos-art/shim/artshim.c::sb_fmt` format specifier width/flags parsing (`%#x`, etc.) — caused `SIGSEGV` (`fault_addr=0xd2001800` in thread `CodecLooper`) when `CCodec` logged `ignoring local param %s (%#x) as it is already %s`.
  2. Complete `M3b` `android.media.AudioSystem` JNI registration in `LaunchMain` — Java `MediaCodecList(ALL_CODECS)` triggers `AudioCapabilities.applyLevelLimits()` -> `AudioSystem.<clinit>()` -> `UnsatisfiedLinkError` on `AudioSystem.native_getMaxChannelCount()`.
  3. Add `GraphicBufferAllocator::allocateRawHandle` and `HAL_PIXEL_FORMAT_YV12` (`0x32315659`) support to `crates/acos-art/shim/gralloc_shim.c` (plus YV12/I420 decode in `crates/acos-services/src/surface_client.rs`).
  4. Fast-fail or serve `media.metrics` and `media.resource_manager` (or interpose `ResourceManagerServiceProxy`) — otherwise `ServiceManagerCppClient::waitForService` blocks ~5 s per missing service (`media.metrics` caused a 5,010 ms delay in `MediaExtractor`).

---

## 1. Executive Summary

We empirically verified on real ACOS `bwrap` (`seccomp` `insns=83` + `Landlock` ABI `10`) and real `dalvikvm64` (`acos launch --engine art`) that Android 14 stock APEX software codecs (`/apex/com.android.media.swcodec/lib64/libcodec2_soft_*.so`) and stock media extractors (`/apex/com.android.media/lib64/extractors/*.so`) execute **in-process** inside the unprivileged Guest App Process:

- **Direct C++ in-process C2 & Extractors inside `bwrap` (`probe_decode`, exit 0)**:
  - `libwavextractor.so` (`GETEXTRACTORDEF`): sniffed `/data/task/sine.wav` (`conf=0.30`), 1 track (`audio/raw`, `44100 Hz`, `1 ch`), read `17,640` bytes (`pts_us=0`).
  - `libmp4extractor.so` (`GETEXTRACTORDEF`): sniffed `/data/task/sample.mp4` (`conf=0.40`), 2 tracks (`video/avc` `64x64`, `audio/mp4a-latm` `44100 Hz`, `1 ch`), read `1,430` bytes (`pts_us=0`). (`+788 KiB` `VmRSS` for extractors)
  - `c2.android.aac.decoder` (`libcodec2_soft_aacdec.so::CreateCodec2Factory`): decoded CSD + 6 ADTS frames in `1,201 µs` wall time, producing `2,048` bytes / `1,024` PCM samples per frame (`peak=6168`, `rms=3190.9`). (`+2,016 KiB` `VmRSS`)
  - `c2.android.avc.decoder` (`libcodec2_soft_avcdec.so::CreateCodec2Factory` with `allocateRawHandle` + `YV12` shim): decoded H.264 IDR frame in `1,795 µs` wall time (`128x64` graphic block, 3 planes, `yMin=0`, `yMax=245`, `yAvg=61.8`). (`+848 KiB` `VmRSS`)
- **Real ART (`dalvikvm64` via `acos launch --engine art`) with `probe2.apk` (`M3aJava`)**:
  - `RegisterCodecServices()` + `android::Codec2Client` local in-process hooks eliminated `hwservicemanager` `/dev/hwbinder` failures and enumerated **31** `c2.android.*` components via `GetCodec2PlatformComponentStore()->listComponents()` with no HIDL daemon.
  - Java `android.media.MediaExtractor` (`media.stagefright.extractremote=false` + `MediaExtractorFactory::LoadExtractors()` hook) demuxed `R.raw.sample` (`MPEG4Extractor`, 2 tracks: `video/avc`, `audio/mp4a-latm`, `readSampleData bytes=1430 pts=0`).
  - Java `android.media.MediaCodec.createDecoderByType("audio/mp4a-latm")` -> `configure` -> `start` -> `queueInputBuffer` -> `dequeueOutputBuffer` -> `stop` -> `release` ran end-to-end in `103 ms` (`got=7` output callbacks, real decoded PCM `bytes=2048 peak=6168 rms=3191`, `BufferPoolAccessor2.0: allocs: 9, 44% recycled`, `C2SoftAacDec: Reconfiguring decoder: 0->44100 Hz, 0->1 channels`).

---

## 2. Sysroot & ELF Symbol Findings

Inspected `/home/Qui/Projects/acos/.cache/art/sysroot/system/apex/com.android.media.swcodec/`, `/home/Qui/Projects/acos/.cache/art/sysroot/system/apex/com.android.media/`, and `/home/Qui/Projects/acos/.cache/art/sysroot/system/lib64/`.

Note: in the extracted sysroot layout, APEX trees live under `/system/apex/com.android.media.swcodec/` and `/system/apex/com.android.media/`, and several shared libs in `com.android.media.swcodec/lib64/` (`libc++.so`, `libbase.so`, `libcutils.so`, `libutils.so`, `libstagefright_flacdec.so`) are symlinks into `/apex/sharedlibs/lib64/<name>/<hash>/...` (which `bwrap` maps from `com.google.mainline.primary.libs`).

### 2.1 Key Exported Symbols Verified via `nm -D`

- **`/apex/com.android.media.swcodec/lib64/libcodec2_soft_{aacdec,avcdec,...}.so`**:
  - `CreateCodec2Factory` (`libcodec2_soft_aacdec.so` `0xf80c0`, `libcodec2_soft_avcdec.so` `0x8b440`)
  - `DestroyCodec2Factory` (`libcodec2_soft_aacdec.so` `0xf81d0`, `libcodec2_soft_avcdec.so` `0x8b4d0`)
- **`/apex/com.android.media/lib64/extractors/lib{mp4,wav,aac,amr,flac,midi,mkv,mp3,mpeg2,ogg}extractor.so`** (all 10 extractors present):
  - `GETEXTRACTORDEF` (`libmp4extractor.so` `0x4a610`, `libwavextractor.so` `0x8350`)
- **`/apex/com.android.media.swcodec/lib64/libmedia_codecserviceregistrant.so`**:
  - `RegisterCodecServices` (`0xb210`): calls `GetCodec2PlatformComponentStore()`, constructs `android::hardware::media::c2::V1_2::utils::ComponentStore`, and registers it as `"software"`.
- **`libcodec2_vndk.so`** (present in both `/system/lib64/` and `/apex/com.android.media.swcodec/lib64/`):
  - `_ZN7android31GetCodec2PlatformComponentStoreEv` (`GetCodec2PlatformComponentStore()`)
  - `_ZN7android32SetPreferredCodec2ComponentStoreENSt3__110shared_ptrI16C2ComponentStoreEE` (`SetPreferredCodec2ComponentStore(...)`)
  - `_ZN7android32GetPreferredCodec2ComponentStoreEv`
  - `_ZN7android18GetCodec2BlockPoolEmNSt3__110shared_ptrIK11C2ComponentEEPNS1_I11C2BlockPoolEE`
  - `_ZN7android17GetCodec2PoolMaskEv`
  - `_ZN7android29GetPreferredLinearAllocatorIdEi`
  - `_ZN7android31GetCodec2PlatformAllocatorStoreEv`
- **`/apex/com.android.media.swcodec/lib64/libcodec2_hidl@1.2.so`**:
  - `_ZN7android8hardware5media2c24V1_25utils14ComponentStoreC1ERKNSt3__110shared_ptrI16C2ComponentStoreEE`
  - `_ZN7android8hardware5media2c24V1_25utils14ComponentStore15getConfigurableEv`
  - `_ZN7android8hardware5media2c24V1_25utils14ComponentStore18createInputSurfaceE...`
- **`/system/lib64/libcodec2_client.so`**:
  - Does **not** expose `SetPreferredCodec2ComponentStore` directly (`libcodec2_vndk.so` owns that). Exposes the static/member service discovery surface used by `libstagefright.so` and `libsfplugin_ccodec.so`:
    - `Codec2Client::GetServiceNames()` (`_ZN7android12Codec2Client15GetServiceNamesEv`)
    - `Codec2Client::_CreateFromIndex(size_t)` (`_ZN7android12Codec2Client16_CreateFromIndexEm`)
    - `Codec2Client::CreateFromService(char const*, bool)` (`_ZN7android12Codec2Client17CreateFromServiceEPKcb`)
    - `Codec2Client::CreateFromAllServices()` (`_ZN7android12Codec2Client21CreateFromAllServicesEv`)
    - `Codec2Client::ForAllServices(...)` (`_ZN7android12Codec2Client14ForAllServicesE...`)
    - `Codec2Client::ListComponents()` (`_ZN7android12Codec2Client14ListComponentsEv`)
    - `Codec2Client::CreateComponentByName(...)` (`_ZN7android12Codec2Client21CreateComponentByNameE...`)
    - `Codec2Client::CreateInterfaceByName(...)` (`_ZN7android12Codec2Client21CreateInterfaceByNameE...`)
    - `Codec2Client::CreateInputSurface(char const*)` (`_ZN7android12Codec2Client18CreateInputSurfaceEPKc`)
    - `Codec2Client::Codec2Client(sp<V1_0::IComponentStore> const&, sp<IConfigurable> const&, size_t)` (`_ZN7android12Codec2ClientC1ERKNS_2spINS_8hardware5media2c24V1_015IComponentStoreEEERKNS1_INS5_13IConfigurableEEEm`)
    - `Codec2Client::getServiceName() const` (`_ZNK7android12Codec2Client14getServiceNameEv`)
- **`/system/lib64/libstagefright.so`**:
  - `MediaCodecList::getInstance()` / `MediaCodecList::getLocalInstance()`
  - `MediaExtractorFactory::LoadExtractors()` (`_ZN7android21MediaExtractorFactory14LoadExtractorsEv`)
  - `MediaExtractorFactory::CreateFromService(...)` / `RegisterExtractors(...)`
  - `MediaCodec::ResourceManagerServiceProxy::*` (10 member methods, resolved via `@plt` inside `libstagefright.so`)
- **`libmedia_codecserviceregistrant.so`** is **not** in `/system/lib64/` — it lives in `/apex/com.android.media.swcodec/lib64/`.

### 2.2 Critical Hook Detail: `Codec2Client::getServiceName()` Inlines `CacheServiceNames()`

`objdump -d` on `/system/lib64/libcodec2_client.so` at `Codec2Client::getServiceName() const` (`0x137c0`) showed:
- `0x137f4: call 13830` — a direct PC-relative call to inlined `CacheServiceNames()` rather than calling `GetServiceNames()@plt`.
- Consequence: merely interposing `GetServiceNames()` is insufficient; `Codec2Client::ListComponents()` (and static entrypoints) must be interposed directly in the global `LD_PRELOAD` library, querying `GetCodec2PlatformComponentStore()->listComponents()` and stamping `owner = "software"`.

---

## 3. Linker Namespace, `dlopen`, and `LD_PRELOAD` Findings in `bwrap`

### 3.1 APEX Dependencies Not in `/system/lib64/`

Across `/system/apex/com.android.media.swcodec/lib64/*.so`, the 9 `DT_NEEDED` libraries missing from `/system/lib64/` are:
- `libcodec2_hidl@1.0.so`
- `libcodec2_hidl@1.1.so`
- `libcodec2_hidl@1.2.so`
- `libcodec2_soft_common.so`
- `libopus.so`
- `libstagefright_bufferqueue_helper_novndk.so`
- `libstagefright_enc_common.so`
- `libstagefright_flacdec.so` (symlink into `/apex/sharedlibs/lib64/...`)
- `libvpx.so`

### 3.2 Empirical `dlopen` Matrix inside ACOS `bwrap` (`seccomp` + `Landlock`)

1. **Default C binary in `bwrap` (no APEX `LD_LIBRARY_PATH`, `(default)` namespace)**:
   - `dlopen("libstagefright.so")`, `dlopen("libcodec2_client.so")`, `dlopen("libsfplugin_ccodec.so")`, `dlopen("libmediandk.so")`, `dlopen("/apex/com.android.media.swcodec/lib64/libcodec2_vndk.so")`, `dlopen("/apex/com.android.media/lib64/extractors/lib{mp4,wav}extractor.so")` -> **`OK`**.
   - `dlopen("/apex/com.android.media.swcodec/lib64/libcodec2_soft_{aacdec,avcdec}.so")` -> **`FAIL`**: `library "libcodec2_soft_common.so" not found: needed by ... in namespace (default)`.
   - `dlopen("/apex/com.android.media.swcodec/lib64/libcodec2_hidl@1.2.so")` -> **`FAIL`**: `library "libcodec2_hidl@1.0.so" not found`.
   - `dlopen("/apex/com.android.media.swcodec/lib64/libmedia_codecserviceregistrant.so")` -> **`FAIL`**: `library "libcodec2_hidl@1.1.so" not found`.
2. **Pre-`dlopen(..., RTLD_NOW | RTLD_GLOBAL)` without changing `LD_LIBRARY_PATH` (`test_rtld` inside `bwrap`)**:
   - Loading `/apex/com.android.media.swcodec/lib64/{libc++.so, libcodec2_soft_common.so, libsfplugin_ccodec_utils.so, libcodec2_vndk.so, libcodec2.so}` (and in full ART bridge also `libstagefright_bufferqueue_helper_novndk.so`, `libstagefright_enc_common.so`, `libstagefright_amrnb_common.so`, `libstagefright_flacdec.so`, `libopus.so`, `libvpx.so`, `libcodec2_hidl@1.{0,1,2}.so`) with `RTLD_NOW | RTLD_GLOBAL` causes subsequent `dlopen("/apex/com.android.media.swcodec/lib64/libcodec2_soft_aacdec.so", RTLD_NOW)` to return **`OK`** (`err=ok`) without editing `LD_LIBRARY_PATH` or `ld.config.txt`.
3. **Extractor namespace lookup (`test_exns` inside `bwrap`)**:
   - `android_get_exported_namespace("com_android_media")` via `libdl_android.so` returns a valid namespace pointer (`0x7fcd8596d510`), and `android_dlopen_ext("/apex/com.android.media/lib64/extractors/lib{mp4,wav}extractor.so", RTLD_NOW | RTLD_LOCAL, &info)` succeeds (`err=ok`).
4. **Top-level `LD_PRELOAD` requirement in ART (`dalvikvm64`)**:
   - Placing bridge symbols only as `DT_NEEDED` of an `LD_PRELOAD`ed library (`libacoshw.so`) does **not** put those symbols into bionic's top-level `LD_PRELOAD` interposition scope (requests still routed into stock `Codec2Client::getServiceName()`, aborting on missing `hwservicemanager`).
   - Compiling/linking the bridge directly into a **top-level `LD_PRELOAD` shared object** (`/data/shim/libacos_media.so` in `M4`) is required for symbol interposition over `libstagefright.so` / `libcodec2_client.so` / `libcodec2_hidl@1.2.so` / `libcutils.so`.
5. **Relative plugin path rewrite (`dlopen`)**:
   - Stock `C2PlatformComponentStore` calls `dlopen("libcodec2_soft_*.so")` as bare filenames; under ART app namespaces this fails unless either `/apex/com.android.media.swcodec/lib64` is reachable or `dlopen()` rewrites bare `libcodec2_soft_*.so` prefixes to `/apex/com.android.media.swcodec/lib64/libcodec2_soft_*.so` after preloading the APEX deps `RTLD_GLOBAL`.

### 3.3 C++ ABI Constraint (NDK Clang vs AOSP Sysroot `libc++.so`)

- Android 14 sysroot `libc++.so` uses inline namespace `std::__1` (`_ZNSt3__1...`) with hardening off, whereas NDK Clang defaults to `std::__ndk1`.
- Native shims compiled against AOSP sysroot C++ libraries must override `<__config_site>` (`_LIBCPP_ABI_NAMESPACE __1`), pass `-D_LIBCPP_HARDENING_MODE=_LIBCPP_HARDENING_MODE_NONE -nostdlib++`, and link directly against sysroot `libc++.so`. Once aligned, `std::shared_ptr`, `std::vector`, `std::function`, and `android::sp<T>`/`RefBase` (`incStrong` at vtable offset `-0x18`) interoperate cleanly with `libstagefright.so` and `libcodec2_vndk.so`.

---

## 4. Empirical Decode, Demux, and Real ART Results

### 4.1 Direct C++ In-Process Spike inside `bwrap` (`probe_decode`)

Environment: `seccomp` (`guard=active insns=83`), `Landlock` (`abi=10 rules=11 skipped=4`), `debug.stagefright.c2-poolmask=655360` (`(1<<17)|(1<<19)` -> `C2AllocatorBlob` / `allocatorId=19` using `memfd_create` instead of `/dev/dma_heap` / ION, which fails in `bwrap`).

| Component / Stage | Measured Output | Latency (`wall_us`) | `VmRSS` After (`KiB`) | `VmRSS` Delta (`KiB`) |
|---|---|---|---|---|
| Baseline (`probe_decode` startup) | `rss_init_kb=25436` | — | `25,436` | — |
| `libwavextractor.so` + `libmp4extractor.so` | WAV 1 track (`audio/raw` `44100` Hz `1 ch`, `17640` B); MP4 2 tracks (`video/avc` `64x64`, `audio/mp4a-latm` `44100` Hz `1 ch`, `1430` B) | — | `26,224` | `+788` |
| `c2.android.aac.decoder` (CSD + 6 ADTS frames) | `work_items=7`, 6 PCM frames (`2048` B / `1024` samples each; frame 2 `peak=6168`, `rms=3190.9`; frames 3–6 `peak=4101..4170`, `rms=2839.7..2889.8`), clean `stop`/`release`/`DestroyCodec2Factory` | `1,201` | `28,240` | `+2,016` |
| `c2.android.avc.decoder` (1 H.264 IDR frame) | `work_items=1`, `result=0 graphic 128x64 planes=3 yMin=0 yMax=245 yAvg=61.8` (`HAL_PIXEL_FORMAT_YV12`) | `1,795` | `29,088` | `+848` |

Total `VmRSS` increase for both extractors + AAC decoder + AVC decoder in-process: **`+3,652 KiB` (~3.6 MiB)**.

### 4.2 Real `dalvikvm64` (`acos launch --engine art`, `probe2.apk`)

With in-process `Codec2Client`, `V1_2::IComponentStore::registerAsService`, `ResourceManagerServiceProxy`, `MediaExtractorFactory::Create` (`LoadExtractors()`), `dlopen("libcodec2_soft_*")` rewrite, and property overrides (`debug.stagefright.c2-poolmask=655360`, `media.stagefright.extractremote=false`) compiled directly into top-level `LD_PRELOAD`:

1. **`Codec2ServiceRegistrant` + `Codec2InfoBuilder` (`logd-final.jsonl`)**:
   - `Creating software Codec2 service...` -> `Preferred Codec2 store is defaulted to "software".` -> `Software Codec2 service created and registered.`
   - `Codec2InfoBuilder` parsed `/apex/com.android.media.swcodec/etc/media_codecs.xml`, added **31** `c2.android.*` codecs (`ListComponents count=31`) in ~`5 ms` (`seq 67..115`, `ts_ms` `1796540891155..1796540891160`) with zero `/dev/hwbinder` transactions.
2. **`android.media.MediaCodecList(ALL_CODECS)`**:
   - Native C++ codec list enumeration succeeded (`31` components), then Java `MediaCodecList.getNewCodecInfoAt()` -> `AudioCapabilities.applyLevelLimits()` -> `AudioSystem.<clinit>()` threw `UnsatisfiedLinkError: No implementation found for int android.media.AudioSystem.native_getMaxChannelCount()` (`MainActivity.java:55`).
   - Confirms `M3b`'s `AudioSystem` JNI registration is a hard prerequisite for Java `MediaCodecList.getCodecInfos()` (required by ExoPlayer/Media3 codec selection).
3. **`android.media.MediaExtractor`**:
   - Opened `/data/app/probe2.apk` `R.raw.sample` via `setDataSource(FileDescriptor, offset, length)` (`creating media extractor in calling process`), instantiated `MPEG4Extractor`, reported **2 tracks** (`video/avc`, `audio/mp4a-latm`), `readSampleData bytes=1430 pts=0`.
   - **Observed trap**: `MediaExtractorFactory` triggered `ServiceManagerCppClient: Waiting for service 'media.metrics' on '/dev/binder'...` at `ts_ms=1796540891164` -> timed out at `1796540896174` (`+5,010 ms`) before continuing cleanly (`readSampleData ms=2`).
4. **`android.media.MediaCodec` (`audio/mp4a-latm`)**:
   - Instantiated `c2.android.aac.decoder` (`BufferPoolAccessor2.0: allocs: 9, 44% recycled`, input `poolID 17` / `allocatorID 19`, output `poolID 18`).
   - Decoded CSD + 6 ADTS frames and drained EOS in **`103 ms`** (`PRE_AVC: AAC total_ms=103 got=7`):
     - `out[0]` `bytes=2048 peak=21 rms=5`
     - `out[1]` `bytes=2048 peak=6168 rms=3191`
     - `out[2]` `bytes=2048 peak=4154 rms=2889`
     - `out[3]` `bytes=2048 peak=4107 rms=2840`
     - `out[4]` `bytes=2048 peak=4101 rms=2866`
     - `out[5]` `bytes=2048 peak=4170 rms=2890`
     - `out[6]` `bytes=0 peak=0 rms=0` (`BUFFER_FLAG_END_OF_STREAM`)
5. **AVC decode failure mode in ART (shim bug, not Codec2 failure)**:
   - Calling `MediaCodec.createDecoderByType("video/avc")` allocated `c2.android.avc.decoder`, then `CodecLooper` crashed with `SIGSEGV` (`fault_addr 0xd2001800`) inside `/data/shim/libartshim.so (sb_fmt+830)` (`native-crash.txt`).
   - Root cause in `crates/acos-art/shim/artshim.c::sb_fmt`: `sb_fmt` does not parse print format flags/widths/precision (`#`, `0`, `-`, width, `.prec`) before checking the conversion specifier, so `CCodec`'s log `ignoring local param %s (%#x) as it is already %s` failed to consume the `uint32_t` (`0xd2001800`) for `%#x` and passed `0xd2001800` as the `const char*` argument to the next `%s`.

---

## 5. Additional Traps & Required Shims Discovered

1. **`C2AllocatorGralloc` -> `GraphicBufferAllocator::allocateRawHandle` + `YV12`**:
   - Stock `C2SoftAvcDec` allocates output buffers via `GraphicBufferAllocator::allocateRawHandle(...)` (missing in `crates/acos-art/shim/gralloc_shim.c`) and hardcodes `HAL_PIXEL_FORMAT_YV12` (`0x32315659`), even when configured with `YCBCR_420_888` (`0x23`).
   - `gralloc_shim.c` (`libacoshw.so`) must export `_ZN7android22GraphicBufferAllocator17allocateRawHandleEjjijmPPK13native_handlePjNSt3__112basic_stringIcNS6_11char_traitsIcEENS6_9allocatorIcEEEE`, accept `HAL_PIXEL_FORMAT_YV12` (1 byte/px Y plane + Y-Cr-Cb stride/plane layout), and support it in `do_lock_ycbcr`.
2. **`debug.stagefright.c2-poolmask=655360`**:
   - Stock default mask selects `DMABUFHEAP` (`allocatorId=18`), failing inside `bwrap` with `DMABUFHEAPS: No ion heap of name system exists`. Setting `debug.stagefright.c2-poolmask=655360` selects `C2PlatformAllocatorStore::GRALLOC | BLOB` (`memfd_create`).
3. **`MediaCodec::ResourceManagerServiceProxy`**:
   - `MediaCodec` construction calls `ResourceManagerServiceProxy::init()`, waiting 5 s on `media.resource_manager` over `/dev/binder`, then later dereferences `mService == nullptr` inside `notifyClientCreated()`. Either register a lightweight `media.resource_manager` service in `acos-services` or interpose its 10 `@plt` methods in `libacos_media.so`.
4. **Missing Binder service 5 s timeouts (`media.metrics`, `media.resource_manager`)**:
   - `ServiceManagerCppClient::waitForService` blocks ~5 s per unregistered service (`media.metrics` timed out after `5,010 ms` during `MediaExtractor`; `media.resource_manager` times out without `ResourceManagerServiceProxy` stubs). Expose fast-fail or lightweight `acos-services` stubs for `media.metrics` / `media.resource_manager` (and keep `media.stagefright.extractremote=false` so `media.extractor` is bypassed in-process).

---

## 6. Go / No-Go Blueprint for `M4` and `M5`

### Verdict: **GO** (In-process `libacos_media.so` bridge, Option C in `docs/MEDIA_PLAN.md`)

- **Memory overhead**: ~`3.7 MiB` `VmRSS` for extractors + AAC + AVC decoders when used; **0 MiB / 0 ms** when `media.playback` is not attached.
- **RO `.so` pages**: APEX `.so` files stay read-only bind-mounted into every `bwrap` Session and share host page cache automatically across concurrent Sessions.
- **Isolation**: Decoders and extractors remain confined per Session under existing `seccomp` + `Landlock` rules with zero extra processes and zero `/dev/hwbinder` transport.

### Concrete Work Split

1. **Immediate prerequisite (`M3b` / shared shim fixes)**:
   - Fix `crates/acos-art/shim/artshim.c::sb_fmt` to parse flags/width/precision (`#`, `0`, `-`, `+`, space, width digits, `.precision`, `l`/`ll`/`z`) and float specifiers safely.
   - Complete `M3b` `android.media.AudioSystem` JNI registration in `LaunchMain` so `MediaCodecList(ALL_CODECS)` succeeds cleanly.
   - Extend `crates/acos-services` / `ServiceManager` fast-fail or stub registration for `media.metrics` and `media.resource_manager` so `MediaExtractor` and `MediaCodec` never incur 5 s `waitForService` stalls.
2. **`M4` (`media.playback` Video + Codec2/Extractor Native Bridge)**:
   - Build `crates/acos-art/shim/acos_media_shim.cpp` (`libacos_media.so`), compiled against sysroot `libc++.so` with `std::__1` and preloaded at top-level `LD_PRELOAD` **only** when `media.playback` is attached (preserving `0 MiB` overhead when `off`).
   - Include in `libacos_media.so`:
     - Lazy `ensure_registered()` preloading the 9 APEX-only `swcodec` deps (`RTLD_GLOBAL`), invoking `RegisterCodecServices()`, and caching the local `android::hardware::media::c2::V1_2::utils::ComponentStore` + `IConfigurable` + `Codec2Client`.
     - `Codec2Client` hooks (`GetServiceNames`, `_CreateFromIndex`, `CreateFromService`, `CreateFromAllServices`, `ForAllServices`, `ListComponents` via `GetCodec2PlatformComponentStore()->listComponents()`, `CreateComponentByName`, `CreateInterfaceByName`, `CreateInputSurface`, `getServiceName`).
     - `MediaCodecList::getInstance()` -> `getLocalInstance()` and `MediaExtractorFactory::Create` lazy `LoadExtractors()` hook.
     - `dlopen` prefix rewrite for bare `libcodec2_soft_*.so` -> `/apex/com.android.media.swcodec/lib64/libcodec2_soft_*.so`.
     - Default properties `debug.stagefright.c2-poolmask=655360` and `media.stagefright.extractremote=false` (plus `ResourceManagerServiceProxy` stubs if `media.resource_manager` is not backed by `acos-services`).
   - Update `crates/acos-art/shim/gralloc_shim.c` (`libacoshw.so`) with `GraphicBufferAllocator::allocateRawHandle` and `HAL_PIXEL_FORMAT_YV12` (`0x32315659`).
   - Update `crates/acos-services/src/surface_client.rs` to convert `HAL_PIXEL_FORMAT_YCBCR_420_888` (`0x23`) and `HAL_PIXEL_FORMAT_YV12` (`0x32315659`) buffers to RGBA in C1 capture/compositing.
   - Verify end-to-end on real ART (`dalvikvm64`): Java `MediaCodecList`, `MediaExtractor`, `MediaCodec` (`audio/mp4a-latm` + `video/avc` both `ByteBuffer` and `Surface` modes) and `MediaPlayer` / `ExoPlayer` rendering to `SurfaceView` / `TextureView`.
3. **`M5` (Deterministic Media Verifiers + Profile Modes)**:
   - Keep `media.playback` profiles (`real`, `stub`, `scripted`, `off`) modular using the `M4` `libacos_media.so` bridge as the `real` execution backend.
   - Expose deterministic PCM (`peak`, `rms`, `frames_written`) and video-frame hash/settle evidence without altering stock decoder paths.
