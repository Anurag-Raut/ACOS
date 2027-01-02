#!/usr/bin/env bash
#
# Build the SwiftShader Vulkan ICD (`vulkan.pastel.so`) for Android 14
# (API 34, x86_64 bionic) from pinned upstream source, the pinned Android SDK
# NDK, and pinned AOSP 14 headers. Output and downloads stay under
# `.cache/swiftshader/`; nothing is published or installed outside the repo.
#
# Usage: tools/fetch/build-swiftshader-icd.sh [--force] [--jobs N]

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
CACHE="${RAYDO_SWIFTSHADER_CACHE:-$ROOT/.cache/swiftshader}"
OUT="$CACHE/vulkan.pastel.so"
FORCE=0
JOBS="${CARGO_BUILD_JOBS:-8}"

log() { printf '[swiftshader] %s\n' "$*"; }
die() { printf '[swiftshader] error: %s\n' "$*" >&2; exit 1; }

while [ $# -gt 0 ]; do
    case "$1" in
        --force) FORCE=1; shift ;;
        --jobs) JOBS="$2"; shift 2 ;;
        -h|--help) sed -n '2,9p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) die "unknown option $1 (try --help)" ;;
    esac
done

SWIFTSHADER_COMMIT=bbe6452b420c5ddc4b0fd421b0a3ce271262f4ca
SWIFTSHADER_URL="https://swiftshader.googlesource.com/SwiftShader/+archive/${SWIFTSHADER_COMMIT}.tar.gz"
SWIFTSHADER_TREE_SHA256=b8f361a0fcd3132073947bcdaa4dc23ac911b21c60d5472b217fb4fbd6bb2da7
AOSP_TAG=android-14.0.0_r75

NDK="${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:-${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}}/ndk/27.1.12297006}}"
HOST_TOOLS="$NDK/toolchains/llvm/prebuilt/linux-x86_64"
TOOLCHAIN="$NDK/build/cmake/android.toolchain.cmake"

if [ "$FORCE" -eq 0 ] && [ -f "$OUT" ]; then
    log "up to date: $OUT ($(stat -c %s "$OUT") bytes, sha256 $(sha256sum "$OUT" | cut -d' ' -f1))"
    log "pass --force to rebuild"
    exit 0
fi

missing=()
for t in cmake ninja curl tar base64 sha256sum patch strings; do
    command -v "$t" >/dev/null 2>&1 || missing+=("$t")
done
[ -f "$TOOLCHAIN" ] || missing+=("Android NDK 27.1.12297006 (set ANDROID_NDK_HOME; looked in $NDK)")
[ -x "$HOST_TOOLS/bin/clang++" ] || missing+=("NDK clang++ in $HOST_TOOLS/bin")
[ -x "$HOST_TOOLS/bin/llvm-strip" ] || missing+=("NDK llvm-strip in $HOST_TOOLS/bin")
[ -x "$HOST_TOOLS/bin/llvm-nm" ] || missing+=("NDK llvm-nm in $HOST_TOOLS/bin")
if [ "${#missing[@]}" -gt 0 ]; then
    printf '[swiftshader] error: missing required tool(s):\n' >&2
    for m in "${missing[@]}"; do printf '  - %s\n' "$m" >&2; done
    exit 1
fi

mkdir -p "$CACHE/download" "$CACHE/headers" "$CACHE/gen"
log "tools: $(cmake --version | head -1), ninja $(ninja --version), $( "$HOST_TOOLS/bin/clang++" --version | head -1)"

START=$SECONDS

ARCHIVE="$CACHE/download/SwiftShader-${SWIFTSHADER_COMMIT}.tar.gz"
if [ ! -f "$ARCHIVE" ]; then
    log "downloading SwiftShader ${SWIFTSHADER_COMMIT} ($SWIFTSHADER_URL)"
    curl -fsSL --retry 3 -o "$ARCHIVE.part" "$SWIFTSHADER_URL" || {
        rm -f "$ARCHIVE.part"
        die "download failed: $SWIFTSHADER_URL"
    }
    mv "$ARCHIVE.part" "$ARCHIVE"
fi
log "SwiftShader archive present: $ARCHIVE"

fetch_aosp_header() {
    local url="$1" dest="$CACHE/headers/$2" sha="$3"
    if [ -f "$dest" ] && printf '%s  %s\n' "$sha" "$dest" | sha256sum -c - >/dev/null 2>&1; then
        return 0
    fi
    mkdir -p "$(dirname "$dest")"
    curl -fsSL --retry 3 "https://android.googlesource.com/platform/${url}?format=TEXT" \
        | base64 -d > "$dest.part" || { rm -f "$dest.part"; die "header download failed: $url"; }
    printf '%s  %s\n' "$sha" "$dest.part" | sha256sum -c - >/dev/null 2>&1 \
        || { rm -f "$dest.part"; die "sha256 mismatch for header $url"; }
    mv "$dest.part" "$dest"
}

while read -r project path dest sha; do
    fetch_aosp_header "$project/+/refs/tags/${AOSP_TAG}/${path}" "$dest" "$sha"
done <<EOF
hardware/libhardware include_all/hardware/hardware.h hardware/hardware.h 05cc2f0108d6c87e36384380559943d34acd104e3c2ade9aeba4415cfb23aee8
hardware/libhardware include_all/hardware/gralloc.h hardware/gralloc.h bd4610235a828b30c8d850be07e51375744ba2f6133f16cd7e10d7fe618806e6
hardware/libhardware include_all/hardware/gralloc1.h hardware/gralloc1.h 8ab14c0636574935414fc1a58630f94491304b88f7157e7bfa80c9324d3ce297
hardware/libhardware include_all/hardware/fb.h hardware/fb.h 2b23a40596f20c85d59dda0bd68869be87019043f99f6360a0bcc2814353870f
frameworks/native vulkan/include/hardware/hwvulkan.h hardware/hwvulkan.h c719f035ed301690d5688bf3378dde99ec398c4ceec1e5dce0983b4496a930e2
frameworks/native libs/nativewindow/include/vndk/hardware_buffer.h vndk/hardware_buffer.h 1aa7ff7f91dd67e1536b90ed63c57a232e7f0f5a3a16ab42b51645a590240dd6
frameworks/native vulkan/include/vulkan/vk_android_native_buffer.h vulkan/vk_android_native_buffer.h e7197e608685f77aa671a12d9669f48285a1d4c03cdac721ca62338ec339e844
frameworks/native libs/nativewindow/include/android/hardware_buffer.h android/hardware_buffer.h 6be4cfe954a02ec0466754633639c3cf89bac2b6d4e893add4ac84d330b1d074
frameworks/native libs/nativewindow/include/android/data_space.h android/data_space.h 75e7d509baf6b12e609b70757f451939db2b66cb3281069eafeb19ffe406177b
system/core libcutils/include/cutils/native_handle.h cutils/native_handle.h af0277ffd3756c4c1047071742c362ef1b3f036552eefad98980266fc4660e9c
system/core libsync/include/android/sync.h sync/sync.h 60c71f10d73ae44c2c446064800e7275065f2d5babb70c9a8e34c3718dd520cf
system/core libsync/include/ndk/sync.h ndk/sync.h aca9fbefc5eb2d170451555b191bd9b15b13440aac9ec09a631c9b8bda025c28
bionic libc/include/android/api-level.h android/api-level.h e67c92375076d6097971b63e62d1b88e6f932228df14353437534e04192f5c4f
EOF
log "AOSP headers verified: $AOSP_TAG"

PATCH_FILE="$CACHE/swiftshader-android.patch"
cat > "$PATCH_FILE" <<'PATCH'
--- a/CMakeLists.txt
+++ b/CMakeLists.txt
@@ -31,7 +31,7 @@
     set(LINUX TRUE)
 elseif(CMAKE_SYSTEM_NAME MATCHES "Android")
     set(ANDROID TRUE)
-    set(CMAKE_CXX_FLAGS "-DANDROID_NDK_BUILD")
+    set(CMAKE_CXX_FLAGS "${CMAKE_CXX_FLAGS} -DANDROID_NDK_BUILD")
 elseif(WIN32)
 elseif(APPLE)
 elseif(FUCHSIA)
@@ -747,6 +747,8 @@
 
 if(WIN32)
     set(OS_LIBS odbc32 odbccp32 WS2_32 dxguid)
+elseif(ANDROID)
+    set(OS_LIBS log nativewindow sync)
 elseif(LINUX)
     set(OS_LIBS dl pthread)
     if(SWIFTSHADER_BUILD_WSI_WAYLAND)
@@ -804,7 +806,9 @@
     target_compile_definitions(vk_base INTERFACE "ENABLE_VK_DEBUGGER")
 endif()
 
-if(WIN32)
+if(ANDROID)
+    target_compile_definitions(vk_base INTERFACE "VK_USE_PLATFORM_ANDROID_KHR")
+elseif(WIN32)
     target_compile_definitions(vk_base INTERFACE "VK_USE_PLATFORM_WIN32_KHR")
 elseif(LINUX)
     if(SWIFTSHADER_BUILD_WSI_XCB)
--- a/src/Vulkan/CMakeLists.txt
+++ b/src/Vulkan/CMakeLists.txt
@@ -147,6 +147,13 @@
     )
 endif()
 
+if(ANDROID)
+    list(APPEND VULKAN_SRC_FILES
+        VkDeviceMemoryExternalAndroid.cpp
+        VkDeviceMemoryExternalAndroid.hpp
+    )
+endif()
+
 set(VULKAN_LINKER_FLAGS "")
 if(FUCHSIA)
     # On Fuchsia, the Vulkan ICD is loaded into a process sandbox that doesn't
@@ -158,6 +165,13 @@
     ${VULKAN_SRC_FILES}
 )
 
+if(ANDROID)
+    set_target_properties(vk_swiftshader PROPERTIES
+        PREFIX ""
+        OUTPUT_NAME "vulkan.pastel"
+    )
+endif()
+
 set_target_properties(vk_swiftshader PROPERTIES
     POSITION_INDEPENDENT_CODE 1
     FOLDER "SwiftShader VK"
@@ -201,7 +215,12 @@
         $<$<BOOL:${SWIFTSHADER_ENABLE_VULKAN_DEBUGGER}>:cppdap>
 )
 
-set_shared_library_export_map(vk_swiftshader ${CMAKE_CURRENT_SOURCE_DIR})
+if(ANDROID)
+    set_property(TARGET vk_swiftshader APPEND_STRING PROPERTY LINK_FLAGS " -Wl,--version-script=${CMAKE_CURRENT_SOURCE_DIR}/android_vk_swiftshader.lds")
+    set_property(TARGET vk_swiftshader APPEND_STRING PROPERTY LINK_DEPENDS "${CMAKE_CURRENT_SOURCE_DIR}/android_vk_swiftshader.lds;")
+else()
+    set_shared_library_export_map(vk_swiftshader ${CMAKE_CURRENT_SOURCE_DIR})
+endif()
 
 # The name of the application-facing library. Usually this would be the Vulkan Loader,
 # which then loads the Installable Client Driver (ICD), see:
@@ -211,6 +230,8 @@
 # debugging. ${VULKAN_API_LIBRARY_NAME} is the name of this drop-in API library.
 if(WIN32)
     set(VULKAN_API_LIBRARY_NAME "vulkan-1.dll")
+elseif(ANDROID)
+    set(VULKAN_API_LIBRARY_NAME "vulkan.pastel.so")
 elseif(LINUX)
     set(VULKAN_API_LIBRARY_NAME "libvulkan.so.1")
 elseif(APPLE)
PATCH

SRC="$CACHE/src"
BUILD="$CACHE/build"
GEN="$CACHE/gen"
STAMP="$SRC/.raydo-swiftshader-stamp"
WANT_STAMP="$SWIFTSHADER_COMMIT patch-1"
if [ "$FORCE" -eq 1 ] || [ ! -f "$STAMP" ] || [ "$(cat "$STAMP" 2>/dev/null)" != "$WANT_STAMP" ]; then
    rm -rf "$SRC" "$BUILD" "$GEN"
    mkdir -p "$SRC" "$GEN"
    tar -xzf "$ARCHIVE" -C "$SRC" || die "failed to extract $ARCHIVE"
    got_tree="$(cd "$SRC" && tar --sort=name --mtime='@0' --owner=0 --group=0 --numeric-owner -cf - . | sha256sum | cut -d' ' -f1)"
    [ "$got_tree" = "$SWIFTSHADER_TREE_SHA256" ] || {
        rm -rf "$SRC"
        die "SwiftShader source checksum mismatch: expected $SWIFTSHADER_TREE_SHA256, got $got_tree"
    }
    mkdir -p "$SRC/.git/hooks"
    : > "$SRC/.git/hooks/commit-msg"
    patch -p1 -d "$SRC" --batch --forward < "$PATCH_FILE" >/dev/null || die "failed to apply the Android build patch"
    printf '%s\n' "$WANT_STAMP" > "$STAMP"
fi

cat > "$GEN/commit.h" <<'EOF'
#define SWIFTSHADER_COMMIT_HASH "bbe6452b420c"
#define SWIFTSHADER_COMMIT_HASH_SIZE 12
#define SWIFTSHADER_COMMIT_DATE "2024-02-21 13:10:41 -0800"
#define SWIFTSHADER_VERSION_STRING    \
MACRO_STRINGIFY(MAJOR_VERSION) "."  \
MACRO_STRINGIFY(MINOR_VERSION) "."  \
MACRO_STRINGIFY(PATCH_VERSION) "."  \
SWIFTSHADER_COMMIT_HASH
EOF

CXX_FLAGS="-I$CACHE/headers -I$SRC/include/Android -I$GEN -I$SRC/include"
CXX_FLAGS="$CXX_FLAGS -DVK_USE_PLATFORM_ANDROID_KHR -DSWIFTSHADER_ENABLE_ASTC -DSWIFTSHADER_DEVICE_MEMORY_REPORT"
CXX_FLAGS="$CXX_FLAGS -DSWIFTSHADER_EXTERNAL_MEMORY_ANDROID_HARDWARE_BUFFER -DLOG_TAG=\\\"swiftshader\\\""
CXX_FLAGS="$CXX_FLAGS -DREACTOR_ANONYMOUS_MMAP_NAME=swiftshader_jit -D_GNU_SOURCE -D__STDC_LIMIT_MACROS"
CXX_FLAGS="$CXX_FLAGS -D__STDC_CONSTANT_MACROS -D__STDC_FORMAT_MACROS"

log "configuring SwiftShader for Android x86_64 API 34"
cmake -S "$SRC" -B "$BUILD" -G Ninja \
    -DCMAKE_TOOLCHAIN_FILE="$TOOLCHAIN" \
    -DANDROID_ABI=x86_64 \
    -DANDROID_PLATFORM=android-34 \
    -DANDROID_ALLOW_UNDEFINED_SYMBOLS=ON \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_POLICY_VERSION_MINIMUM=3.5 \
    -DCMAKE_CXX_FLAGS="$CXX_FLAGS" \
    -DCMAKE_SHARED_LINKER_FLAGS="-Wl,-Bsymbolic -Wl,--pack-dyn-relocs=relr" \
    -DSWIFTSHADER_BUILD_TESTS=OFF \
    -DSWIFTSHADER_BUILD_BENCHMARKS=OFF \
    -DSWIFTSHADER_LLVM_VERSION=16.0 \
    -DSWIFTSHADER_WARNINGS_AS_ERRORS=OFF \
    -DSWIFTSHADER_BUILD_WSI_XCB=OFF \
    -DSWIFTSHADER_BUILD_WSI_WAYLAND=OFF \
    > "$CACHE/configure.log" 2>&1 || { tail -30 "$CACHE/configure.log" >&2; die "cmake configure failed (log: $CACHE/configure.log)"; }

log "building SwiftShader (ninja -j $JOBS; first build takes about 5 minutes)"
BUILD_START=$SECONDS
ninja -C "$BUILD" vk_swiftshader -j "$JOBS" > "$CACHE/build.log" 2>&1 \
    || { tail -40 "$CACHE/build.log" >&2; die "ninja build failed (log: $CACHE/build.log)"; }
log "compile finished in $((SECONDS - BUILD_START))s"

TMP="$OUT.tmp"
cp "$BUILD/vulkan.pastel.so" "$TMP"
"$HOST_TOOLS/bin/llvm-strip" --strip-unneeded "$TMP"

exported="$("$HOST_TOOLS/bin/llvm-nm" -D --defined-only "$TMP")"
for sym in HMI vk_icdGetInstanceProcAddr vk_icdNegotiateLoaderICDInterfaceVersion; do
    grep -w "$sym" >/dev/null <<<"$exported" || { rm -f "$TMP"; die "built ICD does not export $sym"; }
done
strings "$TMP" | grep -Fx VK_ANDROID_native_buffer >/dev/null || { rm -f "$TMP"; die "built ICD lacks VK_ANDROID_native_buffer"; }
strings "$TMP" | grep -Fx VK_ANDROID_external_memory_android_hardware_buffer >/dev/null \
    || { rm -f "$TMP"; die "built ICD lacks VK_ANDROID_external_memory_android_hardware_buffer"; }

chmod 0644 "$TMP"
mv "$TMP" "$OUT"
rm -rf "$BUILD"
log "built $OUT in $((SECONDS - START))s total: $(stat -c %s "$OUT") bytes, sha256 $(sha256sum "$OUT" | cut -d' ' -f1)"
