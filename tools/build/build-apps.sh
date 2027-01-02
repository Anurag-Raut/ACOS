#!/usr/bin/env bash
#
# Build the Raydo real-APK fixtures without Gradle.
#
# Toolchain: aapt2 + javac + d8 + zipalign + apksigner from the Android SDK;
# NDK clang for hello-jni. A throwaway debug keystore is generated under
# fixtures/build/apps/ (never committed).
#
# Outputs (all signed + zipaligned, verified with `apksigner verify` and
# `aapt2 dump badging`):
#   fixtures/build/apps/hello-views.apk
#   fixtures/build/apps/hello-jni.apk
#   fixtures/build/apps/counter.apk
#   fixtures/build/apps/todo-list.apk
#   fixtures/build/apps/multi-activity.apk
#   fixtures/build/apps/finish-start.apk
#   fixtures/build/apps/form-validation.apk
#   fixtures/build/apps/svg-viewbox.apk
#   fixtures/build/apps/offscreen-pager.apk
#   fixtures/build/apps/insets-probe.apk
#   fixtures/build/apps/multi-package-probe.apk
#   fixtures/build/apps/sensor-probe.apk   (MODSENS: native sensorservice feed)
#   fixtures/build/apps/notif-perm-probe.apk (MODNOTIF5: notifications + POST_NOTIFICATIONS gate)
#   fixtures/build/apps/permissioncontroller.apk (SYSUI1: the permission-controller system app)
#   fixtures/build/apps/perm-probe.apk   (SYSUI1: requestPermissions -> the dialog)
#   fixtures/build/apps/net-check.apk  (NET3/NET4: the relay fetch fixture)
#   fixtures/build/apps/systemui.apk   (SYSUI2: the notification shade system app)
#   fixtures/build/apps/launcher.apk   (LAUNCHER2: minimal HOME launcher system app)
#   fixtures/build/apps/settings.apk   (LAUNCHER2: minimal Settings stub system app)
#   fixtures/build/apps/settings-probe.apk (LAUNCHER2: Settings intent probe)
#   fixtures/build/apps/hot-reload-*.apk (one app in several builds for `raydo session reload`)
#   fixtures/build/apps/jobs-probe.apk (JOBS: JobScheduler/AlarmManager state, framework-only)
#   fixtures/build/apps/storage-probe.apk / storage-second.apk (W-STORAGE: MediaStore, shared storage, all-files)
#   fixtures/build/apps/picker-probe.apk (W-STORAGE: PICK_IMAGES capture, tree picker select)
#   fixtures/build/apps/device-id-probe.apk (V012-LAST-GAPS item 6: Build.getSerial unprivileged)
#   fixtures/build/apps/traversal-probe.apk (V012-LAST-GAPS items 3/4: first traversal visibility, surface replacement)
#   fixtures/build/apps/delayed-draw-probe.apk (V012-LAST-GAPS item 3: app-postponed pre-draw)
#   fixtures/build/apps/guest-free-probe.apk (V012-LAST-GAPS item 2: translated guest free callback)
#   fixtures/build/apps/app-language.apk (locale manager app locale changes)
#
#
# `tools/verify/run-matrix.sh` calls this script with RAYDO_APP_ONLY for any scenario
# APK under fixtures/build/apps that is missing, so a stale fixtures/build can
# never turn a correct matrix row into `APK_IO` (v0.3.0 gate finding F3).
# Installation on a device is attempted only if one is already attached; no
# emulator is ever started here.
set -euo pipefail

SDK="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}}"
BUILD_TOOLS_VERSION="${BUILD_TOOLS_VERSION:-35.0.0}"
BT="$SDK/build-tools/$BUILD_TOOLS_VERSION"
ANDROID_JAR="$SDK/platforms/android-34/android.jar"
AAPT2="$BT/aapt2"
D8="$BT/d8"
ZIPALIGN="$BT/zipalign"
APKSIGNER="$BT/apksigner"
NDK="${ANDROID_NDK_HOME:-$SDK/ndk/27.1.12297006}"
NDK_BIN="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin"
# Public NDK seams used by the native fixtures. Stock bionic resolves an app
# `.so`'s undefined symbols only from the global group plus its own DT_NEEDED
# local group (bionic/linker/linker.cpp: `SymbolLookupList(global_group,
# local_group)`), so a library that calls `AAssetManager_*`/`AndroidBitmap_*`/
# `ANativeWindow_*` without the matching `-l` flag fails on a real device with
# `cannot locate symbol` even though the app namespace is allowed to load the
# library. The NDK sysroot's `<api>/lib{android,jnigraphics,nativewindow}.so`
# are ABI stubs: they contribute the correct DT_SONAME/DT_NEEDED entry to the
# APK's library and the API-34 image supplies the real implementations at
# runtime (docs/IMAGE_ABI_NOTEBOOK.md, W20/W21).
NATIVE_PUBLIC_LIBS="-landroid -ljnigraphics -lnativewindow"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

# Run the whole build under the host memory/time guard (ADR-0018).
if [ -z "${RAYDO_GUARDED:-}" ]; then
    exec "$ROOT/tools/guard/guarded.sh" --mem 6G --time 1800 -- \
        env RAYDO_GUARDED=1 "$0" "$@"
fi

APPS_DIR="$ROOT/fixtures/apps"
BUILD_DIR="$ROOT/fixtures/build/apps"
APPEND_PY="$ROOT/tools/build/apk_append.py"
KEYSTORE_PY="$ROOT/tools/build/gen-debug-keystore.py"
KEYSTORE="$BUILD_DIR/debug.p12"
KEY_ALIAS="androiddebugkey"
KEY_PASS="android"

die() { echo "build-apps: error: $*" >&2; exit 1; }

command -v javac >/dev/null 2>&1 || die "javac not found on PATH"
command -v python3 >/dev/null 2>&1 || die "python3 not found on PATH"
for t in "$AAPT2" "$D8" "$ZIPALIGN" "$APKSIGNER"; do
    [ -x "$t" ] || die "missing tool: $t (set ANDROID_HOME / BUILD_TOOLS_VERSION)"
done
[ -f "$ANDROID_JAR" ] || die "android.jar not found: $ANDROID_JAR"
[ -f "$APPEND_PY" ] || die "helper not found: $APPEND_PY"

mkdir -p "$BUILD_DIR"

[ -f "$KEYSTORE_PY" ] || die "helper not found: $KEYSTORE_PY"
command -v openssl >/dev/null 2>&1 || die "openssl not found on PATH"
python3 "$KEYSTORE_PY" "$KEYSTORE" "$KEY_ALIAS" "$KEY_PASS" \
    || die "failed to create $KEYSTORE"

# build_apk <name> <src_java_root> [<extra_dir>:<arcname> ...]
#   Compiles resources + java + dex, appends extra payload, aligns and signs.
build_apk() {
    local name="$1"; shift
    # ROT8b: RAYDO_BUILD_ONLY=<app> rebuilds a single fixture (other APKs keep
    # their bytes).
    if [ -n "${RAYDO_BUILD_ONLY:-}" ] && [ "$name" != "$RAYDO_BUILD_ONLY" ]; then return 0; fi
    local app_dir="$APPS_DIR/${APP_SRC_NAME:-$name}"
    local work="$BUILD_DIR/$name"
    local out="$BUILD_DIR/$name.apk"
    # W7: a fixture may need a different SDK. `insets-probe` is targetSdk 35
    # (Android 15 edge-to-edge default); everything else stays on the frozen
    # API-34 profile its baselines were captured on.
    local target_sdk="${APP_TARGET_SDK:-34}"
    local android_jar="$SDK/platforms/android-$target_sdk/android.jar"
    [ -f "$android_jar" ] || die "android.jar not found: $android_jar"

    rm -rf "$work"
    mkdir -p "$work/compiled" "$work/gen" "$work/classes" "$work/dex"

    echo "build-apps: [$name] compiling resources"
    "$AAPT2" compile --dir "$app_dir/res" -o "$work/compiled.zip"

    echo "build-apps: [$name] linking resources + manifest"
    local extra_res_args=()
    if [ -n "${APP_EXTRA_RES:-}" ]; then
        for z in $APP_EXTRA_RES; do extra_res_args+=(-R "$z"); done
    fi
    local extra_pkg_args=()
    if [ -n "${APP_EXTRA_PACKAGES:-}" ]; then
        extra_pkg_args+=(--extra-packages "$APP_EXTRA_PACKAGES")
    fi
    "$AAPT2" link \
        -o "$work/base.apk" \
        -I "$android_jar" \
        --manifest "$app_dir/AndroidManifest.xml" \
        -R "$work/compiled.zip" \
        "${extra_res_args[@]}" \
        "${extra_pkg_args[@]}" \
        --java "$work/gen" \
        --min-sdk-version 26 \
        --target-sdk-version "$target_sdk" \
        --auto-add-overlay

    echo "build-apps: [$name] compiling java"
    # The Raydo guest sources are a *runtime* classpath: `dev.acos.art.*` (the
    # session's LaunchMain providers, e.g. `SoftwareKeyStore`) is compiled into
    # the boot dex at launch, never shipped in the APK. A fixture that calls one
    # (keystore-probe) therefore needs them on the javac sourcepath, exactly as
    # `tools/keystore-k5b/run.sh` compiles them beside the probe. `-implicit:none`
    # type-checks against those sources without emitting classes, so the APK's
    # dex never carries a second copy of a class the guest dex already owns.
    # Kept generic so the next guest-harness fixture does not rediscover this.
    local javac_cp="$android_jar"
    if [ -n "${APP_EXTRA_JAR:-}" ]; then javac_cp="$javac_cp:$APP_EXTRA_JAR"; fi
    # shellcheck disable=SC2046
    javac --release 11 -encoding UTF-8 -cp "$javac_cp" \
        -sourcepath "$ROOT/crates/raydo-art/guest/java" -implicit:none \
        -d "$work/classes" \
        $(find "$app_dir/src" "$work/gen" -name '*.java')

    echo "build-apps: [$name] dexing"
    local d8_inputs=($(find "$work/classes" -name '*.class'))
    if [ -n "${APP_EXTRA_JAR:-}" ]; then d8_inputs+=("$APP_EXTRA_JAR"); fi
    "$D8" --lib "$android_jar" --min-api 26 --output "$work/dex" \
        "${d8_inputs[@]}"

    python3 "$APPEND_PY" "$work/base.apk" "$work/dex/classes.dex" "$@"

    echo "build-apps: [$name] aligning"
    rm -f "$out" "$work/aligned.apk"
    "$ZIPALIGN" -f 4 "$work/base.apk" "$work/aligned.apk"

    echo "build-apps: [$name] signing"
    "$APKSIGNER" sign \
        --ks "$KEYSTORE" \
        --ks-pass "pass:$KEY_PASS" \
        --key-pass "pass:$KEY_PASS" \
        --ks-key-alias "$KEY_ALIAS" \
        --v1-signing-enabled true \
        --v2-signing-enabled true \
        --v3-signing-enabled true \
        --out "$out" \
        "$work/aligned.apk"

    echo "build-apps: [$name] verifying"
    "$APKSIGNER" verify --verbose "$out" >/dev/null
    "$APKSIGNER" verify --print-certs "$out" | sed 's/^/    /'
    echo "build-apps: [$name] badging:"
    "$AAPT2" dump badging "$out" | sed -n '1,20s/^/    /p'
    echo "build-apps: [$name] -> $out ($(stat -c '%s' "$out") bytes)"
}

# --- webview-provider (ADR-0031) --------------------------------------------
#
# The provider APK has exactly **one** build implementation,
# `tools/build/build-webview-provider.sh`: the image build
# (`tools/fetch/extract-bootclasspath.sh`) calls the same script to ship it under
# `<image>/system-apps/com.android.webview.apk`, so a fresh install needs no
# separate step and the two outputs can never drift apart.
build_provider_apk() {
    local name="$1"
    "$ROOT/tools/build/build-webview-provider.sh" --out "$BUILD_DIR/$name.apk"
}

build_media_playback_probe() {
    local targeted="${1:-}"
    local media_dir="$ROOT/fixtures/build/media/media-playback-probe"
    local rc=0
    "$ROOT/tools/build/gen-media-fixtures.sh" "$media_dir" || rc=$?
    if [ "$rc" -eq 0 ]; then
        build_apk media-playback-probe "$media_dir:assets"
    elif [ "$rc" -eq 3 ] && [ -z "$targeted" ]; then
        echo "build-apps: [media-playback-probe] ffmpeg missing: building without media assets (off/scripted probes only)" >&2
        build_apk media-playback-probe
    else
        echo "build-apps: [media-playback-probe] media fixture generation failed (exit $rc); the real-profile scenarios need the generated assets, so no APK was built" >&2
        exit 1
    fi
}

build_time_probe() {
    local jni_work="$BUILD_DIR/time-probe-jni"
    rm -rf "$jni_work"
    mkdir -p "$jni_work/x86_64" "$jni_work/arm64-v8a"
    echo "build-apps: [time-probe] compiling native libs"
    "$NDK_BIN/x86_64-linux-android26-clang" -shared -fPIC -O2 \
        -o "$jni_work/x86_64/libtimeprobe.so" "$APPS_DIR/time-probe/jni/timeprobe.c"
    "$NDK_BIN/aarch64-linux-android26-clang" -shared -fPIC -O2 \
        -o "$jni_work/arm64-v8a/libtimeprobe.so" "$APPS_DIR/time-probe/jni/timeprobe.c"
    build_apk time-probe "$jni_work:lib"
}

# hot-reload: one app in several builds for `raydo session reload`. `base` is
# what a session starts with; each other build is `base` with some files
# replaced, `all` is `members` and `resources` together.
build_hot_reload() {
    local apps="$APPS_DIR" sources="$BUILD_DIR/hot-reload-src" build
    rm -rf "$sources"
    for build in base body members resources all manifest; do
        mkdir -p "$sources/hot-reload-$build"
        cp -r "$apps/hot-reload/base/." "$sources/hot-reload-$build/"
        case "$build" in
            base) ;;
            all)
                cp -r "$apps/hot-reload/members/." "$apps/hot-reload/resources/." \
                    "$sources/hot-reload-$build/"
                ;;
            *) cp -r "$apps/hot-reload/$build/." "$sources/hot-reload-$build/" ;;
        esac
        APPS_DIR="$sources" build_apk "hot-reload-$build"
    done
    if [ -n "${RAYDO_BUILD_ONLY:-}" ]; then return 0; fi
    local other="$BUILD_DIR/hot-reload-other.p12"
    [ -f "$other" ] || keytool -genkeypair -keystore "$other" -storetype PKCS12 \
        -alias "$KEY_ALIAS" -storepass "$KEY_PASS" -keyalg RSA -keysize 2048 \
        -validity 3650 -dname "CN=Other Debug" || die "failed to create $other"
    "$APKSIGNER" sign \
        --ks "$other" \
        --ks-pass "pass:$KEY_PASS" --ks-key-alias "$KEY_ALIAS" \
        --out "$BUILD_DIR/hot-reload-other-signer.apk" "$BUILD_DIR/hot-reload-body.apk"
}

build_split_lab() {
    if [ -n "${RAYDO_BUILD_ONLY:-}" ] && [ "split-lab" != "$RAYDO_BUILD_ONLY" ]; then return 0; fi
    local app_dir="$APPS_DIR/split-lab"
    local work="$BUILD_DIR/split-lab-work"
    local out_dir="$BUILD_DIR/split-lab"
    local other_ks="$BUILD_DIR/debug-other.p12"

    rm -rf "$work" "$out_dir"
    mkdir -p "$work/base/gen" "$work/base/classes" "$work/base/dex" \
        "$work/feature/gen" "$work/feature/classes" "$work/feature/dex" \
        "$work/jni_x86_64/x86_64" "$work/jni_arm64/arm64-v8a" \
        "$out_dir/dir"

    if [ ! -f "$other_ks" ]; then
        openssl req -new -x509 -newkey rsa:2048 -nodes \
            -keyout "$work/other.key" -out "$work/other.crt" \
            -subj "/CN=Other Debug/O=Android/C=US" -set_serial 2 -days 3650 \
            -sha256 >/dev/null 2>&1 \
            || die "failed to generate other key"
        openssl pkcs12 -export \
            -inkey "$work/other.key" -in "$work/other.crt" \
            -name "otherkey" -passout "pass:$KEY_PASS" \
            -out "$other_ks" >/dev/null 2>&1 \
            || die "failed to create $other_ks"
    fi

    sign_split_apk() {
        local in_apk="$1"
        local out_apk="$2"
        local ks="${3:-$KEYSTORE}"
        local alias="${4:-$KEY_ALIAS}"
        local aligned="${in_apk%.apk}.aligned.apk"
        "$ZIPALIGN" -f 4 "$in_apk" "$aligned"
        "$APKSIGNER" sign \
            --ks "$ks" \
            --ks-pass "pass:$KEY_PASS" \
            --key-pass "pass:$KEY_PASS" \
            --ks-key-alias "$alias" \
            --v1-signing-enabled true \
            --v2-signing-enabled true \
            --v3-signing-enabled true \
            --out "$out_apk" \
            "$aligned"
    }

    echo "build-apps: [split-lab] building base APK"
    "$AAPT2" compile --dir "$app_dir/base/res" -o "$work/base/res.zip"
    "$AAPT2" link \
        -o "$work/base/unsigned.apk" \
        -I "$ANDROID_JAR" \
        --manifest "$app_dir/base/AndroidManifest.xml" \
        -R "$work/base/res.zip" \
        --emit-ids "$work/base/ids.txt" \
        --java "$work/base/gen" \
        --min-sdk-version 26 \
        --target-sdk-version 34 \
        --auto-add-overlay

    javac --release 11 -encoding UTF-8 -cp "$ANDROID_JAR" \
        -d "$work/base/classes" \
        $(find "$app_dir/base/src" "$work/base/gen" -name '*.java')
    "$D8" --lib "$ANDROID_JAR" --min-api 26 --output "$work/base/dex" \
        $(find "$work/base/classes" -name '*.class')
    python3 "$APPEND_PY" "$work/base/unsigned.apk" "$work/base/dex/classes.dex"
    sign_split_apk "$work/base/unsigned.apk" "$out_dir/base.apk"

    echo "build-apps: [split-lab] building isolatedSplits base APK"
    "$AAPT2" link \
        -o "$work/base/unsigned-isolated.apk" \
        -I "$ANDROID_JAR" \
        --manifest "$app_dir/base/AndroidManifest.isolated.xml" \
        -R "$work/base/res.zip" \
        --stable-ids "$work/base/ids.txt" \
        --min-sdk-version 26 \
        --target-sdk-version 34 \
        --auto-add-overlay
    python3 "$APPEND_PY" "$work/base/unsigned-isolated.apk" "$work/base/dex/classes.dex"
    sign_split_apk "$work/base/unsigned-isolated.apk" "$out_dir/base_isolated.apk"

    echo "build-apps: [split-lab] building resource splits"
    for spec in \
        "split_res:split_config.res.apk:$app_dir/split_res/assets" \
        "split_res_v2:split_config.alt_res.apk:$app_dir/split_res_v2/assets" \
        "split_xxhdpi:split_config.xxhdpi.apk:" \
        "split_xhdpi:split_config.xhdpi.apk:" \
        "split_en:split_config.en.apk:" \
        "split_fr:split_config.fr.apk:"; do
        IFS=':' read -r subdir apk_name assets_dir <<< "$spec"
        "$AAPT2" compile --dir "$app_dir/$subdir/res" -o "$work/$subdir.res.zip"
        local aapt_args=(
            -o "$work/$subdir.unsigned.apk"
            -I "$ANDROID_JAR"
            -I "$out_dir/base.apk"
            --manifest "$app_dir/$subdir/AndroidManifest.xml"
            -R "$work/$subdir.res.zip"
            --stable-ids "$work/base/ids.txt"
            --no-resource-removal
            --min-sdk-version 26
            --target-sdk-version 34
            --auto-add-overlay
        )
        if [ -n "$assets_dir" ]; then
            aapt_args+=(-A "$assets_dir")
        fi
        "$AAPT2" link "${aapt_args[@]}"
        sign_split_apk "$work/$subdir.unsigned.apk" "$out_dir/$apk_name"
    done

    echo "build-apps: [split-lab] building native splits (x86_64 + arm64-v8a + armeabi-v7a)"
    mkdir -p "$work/jni_arm32/armeabi-v7a"
    "$NDK_BIN/x86_64-linux-android26-clang" -shared -fPIC -O2 \
        -o "$work/jni_x86_64/x86_64/libsplitjni.so" "$app_dir/jni/splitjni.c"
    "$NDK_BIN/aarch64-linux-android26-clang" -shared -fPIC -O2 \
        -o "$work/jni_arm64/arm64-v8a/libsplitjni.so" "$app_dir/jni/splitjni.c"
    "$NDK_BIN/armv7a-linux-androideabi26-clang" -shared -fPIC -O2 \
        -o "$work/jni_arm32/armeabi-v7a/libsplitjni.so" "$app_dir/jni/splitjni.c"

    "$AAPT2" link \
        -o "$work/abi_x86_64.unsigned.apk" \
        -I "$ANDROID_JAR" \
        --manifest "$app_dir/split_abi_x86_64/AndroidManifest.xml" \
        --min-sdk-version 26 \
        --target-sdk-version 34
    python3 "$APPEND_PY" "$work/abi_x86_64.unsigned.apk" "$work/jni_x86_64:lib"
    sign_split_apk "$work/abi_x86_64.unsigned.apk" "$out_dir/split_config.x86_64.apk"

    "$AAPT2" link \
        -o "$work/abi_arm64.unsigned.apk" \
        -I "$ANDROID_JAR" \
        --manifest "$app_dir/split_abi_arm64/AndroidManifest.xml" \
        --min-sdk-version 26 \
        --target-sdk-version 34
    python3 "$APPEND_PY" "$work/abi_arm64.unsigned.apk" "$work/jni_arm64:lib"
    sign_split_apk "$work/abi_arm64.unsigned.apk" "$out_dir/split_config.arm64_v8a.apk"

    sed 's/config.arm64_v8a/config.armeabi_v7a/g' \
        "$app_dir/split_abi_arm64/AndroidManifest.xml" > "$work/abi_arm32.AndroidManifest.xml"
    "$AAPT2" link \
        -o "$work/abi_arm32.unsigned.apk" \
        -I "$ANDROID_JAR" \
        --manifest "$work/abi_arm32.AndroidManifest.xml" \
        --min-sdk-version 26 \
        --target-sdk-version 34
    python3 "$APPEND_PY" "$work/abi_arm32.unsigned.apk" "$work/jni_arm32:lib"
    sign_split_apk "$work/abi_arm32.unsigned.apk" "$out_dir/split_config.armeabi_v7a.apk"

    echo "build-apps: [split-lab] building feature split with Activity + DEX"
    "$AAPT2" compile --dir "$app_dir/split_feature/res" -o "$work/feature/res.zip"
    "$AAPT2" link \
        -o "$work/feature/unsigned.apk" \
        -I "$ANDROID_JAR" \
        -I "$out_dir/base.apk" \
        --manifest "$app_dir/split_feature/AndroidManifest.xml" \
        -R "$work/feature/res.zip" \
        --package-id 0x80 \
        --custom-package dev.acos.fixtures.splitlab.feature \
        --java "$work/feature/gen" \
        --min-sdk-version 26 \
        --target-sdk-version 34 \
        --auto-add-overlay
    javac --release 11 -encoding UTF-8 -cp "$ANDROID_JAR:$work/base/classes" \
        -d "$work/feature/classes" \
        $(find "$app_dir/split_feature/src" "$work/feature/gen" -name '*.java')
    "$D8" --lib "$ANDROID_JAR" --classpath "$work/base/classes" \
        --min-api 26 --output "$work/feature/dex" \
        $(find "$work/feature/classes" -name '*.class')
    python3 "$APPEND_PY" "$work/feature/unsigned.apk" "$work/feature/dex/classes.dex"
    sign_split_apk "$work/feature/unsigned.apk" "$out_dir/split_feature.apk"

    echo "build-apps: [split-lab] building negative test artifacts and .apks bundle"
    sign_split_apk "$work/split_res.unsigned.apk" "$out_dir/split_wrong_signer.apk" "$other_ks" "otherkey"
    "$AAPT2" link \
        -o "$work/wrong_version.unsigned.apk" \
        -I "$ANDROID_JAR" \
        -I "$out_dir/base.apk" \
        --manifest "$app_dir/split_wrong_version/AndroidManifest.xml" \
        -R "$work/split_res.res.zip" \
        --stable-ids "$work/base/ids.txt" \
        --min-sdk-version 26 \
        --target-sdk-version 34 \
        --auto-add-overlay
    sign_split_apk "$work/wrong_version.unsigned.apk" "$out_dir/split_wrong_version.apk"
    cp "$out_dir/split_config.res.apk" "$out_dir/split_dup_res.apk"

    cp "$out_dir/base.apk" \
       "$out_dir/split_config.res.apk" \
       "$out_dir/split_config.x86_64.apk" \
       "$out_dir/split_feature.apk" \
       "$out_dir/dir/"

    python3 - "$out_dir" <<'PY'
import os, sys, zipfile

out_dir = sys.argv[1]
bundle = os.path.join(out_dir, "split-lab.apks")
entries = [
    ("splits/base-master.apk", "base.apk"),
    ("splits/base-config.res.apk", "split_config.res.apk"),
    ("splits/base-config.x86_64.apk", "split_config.x86_64.apk"),
    ("splits/base-config.arm64_v8a.apk", "split_config.arm64_v8a.apk"),
    ("splits/base-config.xxhdpi.apk", "split_config.xxhdpi.apk"),
    ("splits/base-config.xhdpi.apk", "split_config.xhdpi.apk"),
    ("splits/base-config.en.apk", "split_config.en.apk"),
    ("splits/base-config.fr.apk", "split_config.fr.apk"),
    ("splits/feature-master.apk", "split_feature.apk"),
]
with zipfile.ZipFile(bundle, "w", compression=zipfile.ZIP_STORED) as zf:
    for arc, fname in entries:
        zf.write(os.path.join(out_dir, fname), arc)

bad = os.path.join(out_dir, "malicious-traversal.apks")
with zipfile.ZipFile(bad, "w", compression=zipfile.ZIP_STORED) as zf:
    zf.writestr("../escape.apk", b"not-an-apk")
PY
    echo "build-apps: [split-lab] -> $out_dir"
}

build_hello_jni() {
    local jni_work="$BUILD_DIR/hello-jni-jni"
    local jni_arm64="$BUILD_DIR/hello-jni-arm64-jni"
    local jni_arm32="$BUILD_DIR/hello-jni-arm32-jni"
    rm -rf "$jni_work" "$jni_arm64" "$jni_arm32"
    mkdir -p "$jni_work/x86_64" "$jni_work/arm64-v8a" "$jni_arm64/arm64-v8a" "$jni_arm32/armeabi-v7a"
    echo "build-apps: [hello-jni] compiling native libs"
    "$NDK_BIN/x86_64-linux-android26-clang" -shared -fPIC -O2 \
        -o "$jni_work/x86_64/libhellojni.so" "$APPS_DIR/hello-jni/jni/hello-jni.c"
    "$NDK_BIN/aarch64-linux-android26-clang" -shared -fPIC -O2 \
        -o "$jni_work/arm64-v8a/libhellojni.so" "$APPS_DIR/hello-jni/jni/hello-jni.c"
    cp "$jni_work/arm64-v8a/libhellojni.so" "$jni_arm64/arm64-v8a/libhellojni.so"
    "$NDK_BIN/armv7a-linux-androideabi26-clang" -shared -fPIC -O2 \
        -o "$jni_arm32/armeabi-v7a/libhellojni.so" "$APPS_DIR/hello-jni/jni/hello-jni.c"
    build_apk hello-jni "$jni_work:lib"
    APP_SRC_NAME=hello-jni build_apk hello-jni-arm64 "$jni_arm64:lib"
    APP_SRC_NAME=hello-jni build_apk hello-jni-arm32 "$jni_arm32:lib"
}

build_arm64_probe() {
    local work="$BUILD_DIR/arm64-probe-jni"
    rm -rf "$work"
    mkdir -p "$work/arm64-v8a"
    echo "build-apps: [arm64-probe] compiling native libs"
    "$NDK_BIN/aarch64-linux-android26-clang" -shared -fPIC -O2 \
        -lEGL -lGLESv2 -lOpenSLES -laaudio -lcamera2ndk -lmediandk -llog -landroid -lnativewindow -lm \
        -o "$work/arm64-v8a/libarm64probe.so" "$APPS_DIR/arm64-probe/jni/arm64probe.c"
    build_apk arm64-probe "$work:lib"
}

build_guest_free_probe() {
    local work="$BUILD_DIR/guest-free-probe-jni"
    rm -rf "$work"
    mkdir -p "$work/arm64-v8a"
    echo "build-apps: [guest-free-probe] compiling native libs"
    "$NDK_BIN/aarch64-linux-android26-clang" -shared -fPIC -O2 \
        -o "$work/arm64-v8a/libguestfree.so" "$APPS_DIR/guest-free-probe/jni/guestfree.c"
    build_apk guest-free-probe "$work:lib"
}

build_proc_b() {
    local jni_x86="$BUILD_DIR/proc-b-jni"
    local jni_arm="$BUILD_DIR/proc-b-arm64-jni"
    rm -rf "$jni_x86" "$jni_arm"
    mkdir -p "$jni_x86/x86_64" "$jni_arm/arm64-v8a"
    echo "build-apps: [proc-b] compiling native libs"
    "$NDK_BIN/x86_64-linux-android26-clang" -shared -fPIC -O2 \
        -o "$jni_x86/x86_64/libprocb.so" "$APPS_DIR/proc-b/jni/procb.c"
    "$NDK_BIN/aarch64-linux-android26-clang" -shared -fPIC -O2 \
        -o "$jni_arm/arm64-v8a/libprocb.so" "$APPS_DIR/proc-b/jni/procb.c"
    build_apk proc-b "$jni_x86:lib"
    APP_SRC_NAME=proc-b build_apk proc-b-arm64 "$jni_arm:lib"
}

build_drag_recyclerview() {
    if [ -n "${RAYDO_BUILD_ONLY:-}" ] && [ "drag-recyclerview" != "$RAYDO_BUILD_ONLY" ]; then return 0; fi
    local ax="$BUILD_DIR/drag-recyclerview-androidx"
    rm -rf "$ax"
    mkdir -p "$ax"
    python3 "$ROOT/tools/build/recyclerview_androidx.py" "$ax" \
        --gradle-cache "${ANDROIDX_GRADLE_CACHE:-$HOME/.gradle/caches/modules-2/files-2.1}" \
        || die "recyclerview AndroidX resolution failed"
    "$AAPT2" compile --dir "$ax/res-recyclerview" -o "$ax/res-recyclerview.zip"
    "$AAPT2" compile --dir "$ax/res-core" -o "$ax/res-core.zip"
    APP_EXTRA_JAR="$ax/androidx.jar" \
    APP_EXTRA_RES="$ax/res-recyclerview.zip $ax/res-core.zip" \
    APP_EXTRA_PACKAGES="androidx.recyclerview:androidx.core" \
    build_apk drag-recyclerview
}

# K5b: `RAYDO_APP_ONLY="a b"` builds just the named fixtures, so one app can be
# iterated without rebuilding the whole corpus.
build_pkg_installer_fixtures() {
    if [ -n "${RAYDO_BUILD_ONLY:-}" ] && [ "pkg-installer-probe" != "$RAYDO_BUILD_ONLY" ] && [ "pkg-installer-noperm" != "$RAYDO_BUILD_ONLY" ] && [ "pkg-store" != "$RAYDO_BUILD_ONLY" ]; then return 0; fi
    local target_dir="$APPS_DIR/pkg-target"
    local work="$BUILD_DIR/pkg-installer-work"
    local assets_dir="$work/assets"
    local other_ks="$BUILD_DIR/pkg-installer-other.p12"

    rm -rf "$work"
    mkdir -p "$work/v1/gen" "$work/v1/classes" "$work/v1/dex" \
        "$work/v2/gen" "$work/v2/classes" "$work/v2/dex" \
        "$work/v3/gen" "$work/v3/classes" "$work/v3/dex" \
        "$work/split/gen" "$assets_dir"

    if [ ! -f "$other_ks" ]; then
        keytool -genkeypair -keystore "$other_ks" -storetype PKCS12 \
            -storepass "$KEY_PASS" -keypass "$KEY_PASS" -alias "$KEY_ALIAS" \
            -keyalg RSA -keysize 2048 -validity 3650 -dname "CN=Other Debug" \
            >/dev/null 2>&1 || die "failed to create $other_ks"
    fi

    _build_target_variant() {
        local vdir="$1"
        local vcode="$2"
        local vname="$3"
        local ks="$4"
        local out_apk="$5"
        local extra_link=("${@:6}")
        "$AAPT2" compile --dir "$target_dir/res" -o "$vdir/res.zip"
        "$AAPT2" link \
            -o "$vdir/unsigned.apk" \
            -I "$ANDROID_JAR" \
            --manifest "$target_dir/AndroidManifest.xml" \
            -R "$vdir/res.zip" \
            --version-code "$vcode" \
            --version-name "$vname" \
            --replace-version \
            --java "$vdir/gen" \
            --min-sdk-version 26 \
            --target-sdk-version 34 \
            --auto-add-overlay \
            "${extra_link[@]}"
        javac --release 11 -encoding UTF-8 -cp "$ANDROID_JAR" \
            -d "$vdir/classes" \
            $(find "$target_dir/src" "$vdir/gen" -name '*.java')
        "$D8" --min-api 26 --lib "$ANDROID_JAR" --output "$vdir/dex" \
            $(find "$vdir/classes" -name '*.class')
        cp "$vdir/unsigned.apk" "$vdir/with-dex.apk"
        python3 "$APPEND_PY" "$vdir/with-dex.apk" \
            "$vdir/dex/classes.dex:classes.dex"
        "$ZIPALIGN" -f 4 "$vdir/with-dex.apk" "$vdir/aligned.apk"
        "$APKSIGNER" sign --ks "$ks" --ks-pass "pass:$KEY_PASS" \
            --ks-key-alias "$KEY_ALIAS" --v1-signing-enabled true \
            --v2-signing-enabled true --v3-signing-enabled true \
            --out "$out_apk" "$vdir/aligned.apk"
    }

    _build_target_variant "$work/v1" 1 "1.0" "$KEYSTORE" "$assets_dir/pkg-target-v1.apk"
    _build_target_variant "$work/v2" 2 "2.0" "$KEYSTORE" "$assets_dir/pkg-target-v2.apk"
    _build_target_variant "$work/v2" 2 "2.0-badkey" "$other_ks" "$assets_dir/pkg-target-badkey.apk"
    _build_target_variant "$work/v3" 3 "3.0-split" "$KEYSTORE" "$assets_dir/pkg-target-split-base.apk" \
        --emit-ids "$work/v3/ids.txt"

    "$AAPT2" compile --dir "$target_dir/split/res" -o "$work/split/res.zip"
    "$AAPT2" link \
        -o "$work/split/unsigned.apk" \
        -I "$ANDROID_JAR" \
        -I "$work/v3/unsigned.apk" \
        --manifest "$target_dir/split/AndroidManifest.xml" \
        -R "$work/split/res.zip" \
        --stable-ids "$work/v3/ids.txt" \
        --no-resource-removal \
        --version-code 3 \
        --version-name "3.0-split" \
        --min-sdk-version 26 \
        --target-sdk-version 34 \
        --auto-add-overlay
    "$ZIPALIGN" -f 4 "$work/split/unsigned.apk" "$work/split/aligned.apk"
    "$APKSIGNER" sign --ks "$KEYSTORE" --ks-pass "pass:$KEY_PASS" \
        --ks-key-alias "$KEY_ALIAS" --v1-signing-enabled true \
        --v2-signing-enabled true --v3-signing-enabled true \
        --out "$assets_dir/pkg-target-split-feat.apk" "$work/split/aligned.apk"

    python3 - "$assets_dir/pkg-target-v1.apk" "$assets_dir/pkg-target-tampered.apk" <<'PY'
import struct, sys

def u32(buf, off):
    return struct.unpack_from("<I", buf, off)[0]

def u64(buf, off):
    return struct.unpack_from("<Q", buf, off)[0]

def lp(buf, off):
    n = u32(buf, off)
    return off + 4, off + 4 + n

src, dst = sys.argv[1], sys.argv[2]
data = bytearray(open(src, "rb").read())
eocd = data.rfind(b"PK\x05\x06")
cd_offset = u32(data, eocd + 16)
magic_at = cd_offset - 16
assert bytes(data[magic_at:magic_at + 16]) == b"APK Sig Block 42"
size2 = u64(data, magic_at - 8)
block_start = magic_at + 8 - size2
pos = block_start + 8
pairs_end = magic_at - 8
sig_off = None
while pos < pairs_end:
    pair_len = u64(data, pos)
    pid = u32(data, pos + 8)
    value = pos + 12
    if pid in (0x7109871a, 0xf05368c0):
        signers_at, signers_end = lp(data, value)
        if pid == 0xf05368c0:
            signer_at, signer_end = lp(data, signers_at)
            signed_at, signed_end = lp(data, signer_at)
            _min = u32(data, signed_end)
            _max = u32(data, signed_end + 4)
            sigs_at, sigs_end = lp(data, signed_end + 8)
            rec_at, rec_end = lp(data, sigs_at)
            sig_at, sig_end = lp(data, rec_at + 4)
            sig_off = sig_end - 1
            break
    pos += 8 + pair_len
assert sig_off is not None, "no signing signature to tamper"
data[sig_off] ^= 0xff
open(dst, "wb").write(data)
PY

    python3 - "$work/v1/with-dex.apk" "$work/bad-package.apk" "$work/split/unsigned.apk" "$work/bad-split.apk" <<'PY'
import sys, zipfile

def patch(src, dst, old, new):
    assert len(old) == len(new)
    old_bytes = old.encode("utf-16-le")
    new_bytes = new.encode("utf-16-le")
    with zipfile.ZipFile(src) as zin, zipfile.ZipFile(dst, "w") as zout:
        for info in zin.infolist():
            data = zin.read(info.filename)
            if info.filename == "AndroidManifest.xml":
                assert data.count(old_bytes) == 1
                data = data.replace(old_bytes, new_bytes)
            entry = zipfile.ZipInfo(info.filename, date_time=info.date_time)
            entry.compress_type = info.compress_type
            entry.external_attr = info.external_attr
            zout.writestr(entry, data)

patch(sys.argv[1], sys.argv[2], "dev.acos.fixtures.pkgtarget", "../pkg-escape-root-abcdefgh")
patch(sys.argv[3], sys.argv[4], "feat", "../x")
PY
    "$ZIPALIGN" -f 4 "$work/bad-package.apk" "$work/bad-package-aligned.apk"
    "$APKSIGNER" sign --ks "$KEYSTORE" --ks-pass "pass:$KEY_PASS" \
        --ks-key-alias "$KEY_ALIAS" --v1-signing-enabled true \
        --v2-signing-enabled true --v3-signing-enabled true \
        --out "$assets_dir/pkg-target-bad-package.apk" "$work/bad-package-aligned.apk"
    "$ZIPALIGN" -f 4 "$work/bad-split.apk" "$work/bad-split-aligned.apk"
    "$APKSIGNER" sign --ks "$KEYSTORE" --ks-pass "pass:$KEY_PASS" \
        --ks-key-alias "$KEY_ALIAS" --v1-signing-enabled true \
        --v2-signing-enabled true --v3-signing-enabled true \
        --out "$assets_dir/pkg-target-bad-split.apk" "$work/bad-split-aligned.apk"

    cp "$assets_dir/pkg-target-v1.apk" "$BUILD_DIR/pkg-target-v1.apk"
    build_apk pkg-installer-probe "$assets_dir:assets"
    build_apk pkg-installer-noperm "$assets_dir/pkg-target-v1.apk:assets/pkg-target-v1.apk"
    build_apk pkg-store "$assets_dir/pkg-target-v1.apk:assets/pkg-target-v1.apk"
}

if [ -n "${RAYDO_APP_ONLY:-}" ]; then
    for app in $RAYDO_APP_ONLY; do
        if [ "$app" = "webview-provider" ]; then
            build_provider_apk "$app"
        elif [ "$app" = "webview-probe" ]; then
            # WV6: the probe serves its page from its own APK assets through
            # the broker's request interception.
            build_apk "$app" "$APPS_DIR/webview-probe/assets:assets"
        elif [ "$app" = "media-playback-probe" ]; then
            build_media_playback_probe targeted
        elif [ "$app" = "camerax-probe" ]; then
            "$ROOT/tools/build/build-camerax-probe.sh"
        elif [ "$app" = "drag-recyclerview" ]; then
            build_drag_recyclerview
        elif [ "$app" = "appcompat-locale-probe" ]; then
            "$ROOT/tools/build/build-appcompat-probe.sh"
        elif [ "$app" = "compose-layer-probe" ]; then
            "$ROOT/tools/build/build-compose-layer-probe.sh"
        elif [ "$app" = "compose-instrumented" ]; then
            "$ROOT/tools/build/build-compose-instrumented.sh"
        elif [ "$app" = "time-probe" ]; then
            build_time_probe
        elif [ "$app" = "split-lab" ]; then
            build_split_lab
        elif [ "$app" = "pkg-installer-probe" ] || [ "$app" = "pkg-installer-noperm" ] || [ "$app" = "pkg-store" ]; then
            build_pkg_installer_fixtures
        elif [[ "$app" == hot-reload* ]]; then
            build_hot_reload
        elif [ "$app" = "hello-jni" ] || [ "$app" = "hello-jni-arm64" ] || [ "$app" = "hello-jni-arm32" ]; then
            build_hello_jni
        elif [ "$app" = "arm64-probe" ]; then
            build_arm64_probe
        elif [ "$app" = "guest-free-probe" ]; then
            build_guest_free_probe
        elif [ "$app" = "proc-b" ] || [ "$app" = "proc-b-arm64" ]; then
            build_proc_b
        else
            build_apk "$app"
        fi
    done
    echo "build-apps: done (RAYDO_APP_ONLY=$RAYDO_APP_ONLY) -> $BUILD_DIR"
    exit 0
fi

# --- webview-provider (ADR-0031: the host-Chromium WebView provider) --------
build_provider_apk webview-provider

# --- hello-views -------------------------------------------------------------
build_apk hello-views

# --- hello-jni ---------------------------------------------------------------
build_hello_jni

# --- time-probe --------------------------------------------------------------
build_time_probe

# --- native-hello ------------------------------------------------------------
# Java Application calls a bundled libnativehello.so from onCreate (String,
# APK asset via AAssetManager, Bitmap via AndroidBitmap_lockPixels).
NATIVE_JNI_WORK="$BUILD_DIR/native-hello-jni"
rm -rf "$NATIVE_JNI_WORK"
mkdir -p "$NATIVE_JNI_WORK/x86_64" "$NATIVE_JNI_WORK/arm64-v8a"
echo "build-apps: [native-hello] compiling native libs"
# shellcheck disable=SC2086
"$NDK_BIN/x86_64-linux-android26-clang" -shared -fPIC -O2 $NATIVE_PUBLIC_LIBS \
    -o "$NATIVE_JNI_WORK/x86_64/libnativehello.so" "$APPS_DIR/native-hello/jni/nativehello.c"
# shellcheck disable=SC2086
"$NDK_BIN/aarch64-linux-android26-clang" -shared -fPIC -O2 $NATIVE_PUBLIC_LIBS \
    -o "$NATIVE_JNI_WORK/arm64-v8a/libnativehello.so" "$APPS_DIR/native-hello/jni/nativehello.c"
build_apk native-hello "$NATIVE_JNI_WORK:lib" "$APPS_DIR/native-hello/assets:assets"

# --- arm64-probe -------------------------------------------------------------
build_arm64_probe

# --- guest-free-probe --------------------------------------------------------
build_guest_free_probe

# --- native-hostile ----------------------------------------------------------
# Bundled library that attempts denied syscalls; used to assert the ADR-0022
# confinement layers (execve, /etc/passwd, AF_INET, out-of-dir write, ptrace).
HOSTILE_JNI_WORK="$BUILD_DIR/native-hostile-jni"
rm -rf "$HOSTILE_JNI_WORK"
mkdir -p "$HOSTILE_JNI_WORK/x86_64" "$HOSTILE_JNI_WORK/arm64-v8a"
echo "build-apps: [native-hostile] compiling native libs"
"$NDK_BIN/x86_64-linux-android26-clang" -shared -fPIC -O2 \
    -o "$HOSTILE_JNI_WORK/x86_64/libhostile.so" "$APPS_DIR/native-hostile/jni/hostile.c"
"$NDK_BIN/aarch64-linux-android26-clang" -shared -fPIC -O2 \
    -o "$HOSTILE_JNI_WORK/arm64-v8a/libhostile.so" "$APPS_DIR/native-hostile/jni/hostile.c"
build_apk native-hostile "$HOSTILE_JNI_WORK:lib"

# --- framework-only fixture apps (no AndroidX, no native libs) ---------------
# Each is a plain android.app.Activity app exercising one Android subsystem:
# counter (view state + onSaveInstanceState), todo-list (ListView + input +
# SharedPreferences), multi-activity (Intent extras + back stack +
# onSaveInstanceState), form-validation (EditText validation + Toast +
# AlertDialog) and settle-lab (P11: animations, delayed/chained updates,
# dialogs, Activity transition, ListView scroll, infinite progress,
# LayoutTransition, rapid taps).
# offscreen-pager is the tree-visibility fixture (GR2 W4): a two-page
# HorizontalScrollView whose second page is warm-mounted one display width off
# screen, with text that must be reported `visible:false` until you scroll.
# ONE list, the union of every side (MERGE040A, MERGE040B). The pre-merge tree
# carried two `for app in` headers here (a MERGE030 artifact): the second one
# (with looper-wake) shadowed the first, so sensor-probe and notif-perm-probe
# were silently never built; SCENHYG and PROCUID each found the other half of
# the same artifact — the pair of `done`-less headers left this loop
# unterminated, so the whole script died before *any* fixture of the tree could
# be built (nothing below this point: a11y-probe, tail-probe, location-probe,
# proc-a/b, scroll-list, back-layers, tap-targets, touch-probe, net-check,
# keystore-probe, webview-probe, insets-probe, …). sysui3a's side added the
# SYSUI system apps, launchextras its launch-extras-probe. Deleting any list
# loses fixtures, so the merged list is the union and there is exactly one loop.
#
# looper-wake is the LOOPERWAKE fixture: an idle Activity changed from a
# non-main thread (plain Thread + runOnUiThread, HandlerThread + main Handler,
# and View.postInvalidate from a plain thread). Nothing here needs input, so a
# scenario can prove the main looper is woken by the post itself.
# sensor-probe (MODSENS), notif-perm-probe (MODNOTIF5),
# permissioncontroller + perm-probe (SYSUI1), systemui (SYSUI2),
# launch-extras-probe (LAUNCHEXTRAS), opaque-extras-probe (app-defined extras), jobs-probe (JOBS: JobScheduler/AlarmManager).
for app in counter render-node-probe tree-cap widget-gallery todo-list multi-activity two-activity pip-probe finish-start form-validation settle-lab anim-hw-probe \
           hw-bitmap-probe thread-heavy svg-viewbox offscreen-pager looper-wake sensor-probe \
           notif-perm-probe permissioncontroller perm-probe systemui livepicker \
           launcher settings settings-probe launch-extras-probe opaque-extras-probe jobs-probe crash-button \
           theme-probe theme-config-probe emu-config-probe prefs-seed storage-probe storage-second \
           storage-bench picker-probe device-id-probe traversal-probe delayed-draw-probe app-language \
           drag-views wallpaper-probe media-projection-probe; do
    build_apk "$app"
done
build_drag_recyclerview

# multi-package-probe (MPROC1) is the multi-package session fixture: it asks
# `PackageManager` about a second installed package (`dev.acos.fixtures.counter`)
# and builds that package's Context/resources. It needs no second APK at build
# time; the session installs `counter.apk` with `--extra-apk`.
build_apk multi-package-probe

# intent-probe (MPROC1 step 2) drives the two intents a device routes to another
# app: an implicit ACTION_SEND text share (`startActivity`) and an
# ACTION_GET_CONTENT image pick (`startActivityForResult`, requestCode 42).
build_apk intent-probe

# start-flags-probe (W-CALLS item 4) calls startActivityIfNeeded on its own
# component and starts a second activity with the four URI grant flags.
build_apk start-flags-probe

# task-start-probe logs the lifecycle order of the starts that choose a task or
# an instance (CLEAR_TOP, NEW_TASK, launch modes) and of PendingIntent.send.
build_apk task-start-probe

# pms-parcel is the REL3P fixture: it calls
# getPackageInfo(own package, GET_SIGNATURES|GET_META_DATA|GET_PERMISSIONS =
# 0x100024c0) and shows the signature / requested-permission counts the
# framework decoded from the Raydo PMS reply. It is the app-visible check that
# `PackageInfo.writeToParcel`'s String8 arrays are encoded as String8.
build_apk pms-parcel
build_apk compat-calls-probe
# a11y-probe is the ADR-0029 accessibility-module fixture: reads the real
# AccessibilityManager state (enabled + installed/enabled lists) and sends a
# real event through IAccessibilityManager.sendAccessibilityEvent.
build_apk a11y-probe
build_apk a11y-bubble
build_apk a11y-target
# a11y-names-probe (PARITYFIX F1): one view per React Native accessibility shape
# (hint + label EditText, text-only, text + description, labelled container,
# delegate-composed description) so the published accessible name is pinned to
# AccessibilityNodeInfo's.
build_apk a11y-names-probe
# http-legacy-probe/http-legacy-missing (CTS item 1): `<uses-library>` resolves
# org.apache.http.legacy into ApplicationInfo.sharedLibraryInfos/Files and the
# class loader; the negative fixture declares no library and must not see it.
build_apk http-legacy-probe
build_apk http-legacy-missing
# egl-probe (GLSPIKE4): raw EGL14/EGL15 diagnostic against the guest GLES provider.
build_apk egl-probe

# tail-probe is the long-tail module fixture (ADR-0029): one tab per module
# (telephony, biometric, bluetooth, vibrator) printing what the framework's own
# clients answered. Built at targetSdk 34 like the module scenario corpus.
build_apk tail-probe

# clip-probe is the MODFILL fixture for the two `core` services that had no
# proof scenario: `ClipboardManager` (set/get plus the primary-clip-changed
# listener) and `AutofillManager` (isEnabled/hasEnabledAutofillServices, the
# explicit requestAutofill, and the field text afterwards).
build_apk clip-probe

# wifi-probe / media-probe are the MODFILL fixtures for the `net.wifi` and
# `media.session` modules: a real WifiManager/ConnectivityManager client and a
# real MediaSession/MediaController app.
build_apk wifi-probe
build_apk media-probe
# media-playback-probe plays real H.264/AAC/WAV media. The assets are generated
# at build time (ffmpeg, tools/build/gen-media-fixtures.sh), never committed;
# without ffmpeg the APK is built with no assets and its media scenarios fail.
build_media_playback_probe

# audio-effect-probe uses audio effects on the session of a playing AudioTrack.
build_apk audio-effect-probe

# audio-record-probe records from the Raydo microphone source and shows level and frequency.
build_apk audio-record-probe

# location-probe is the MODLOC fixture: it shows `getLastKnownLocation`, live
# updates from a scripted track and the geocoder state on screen, so a scenario
# can assert what the app really received (fixtures/apps/location-probe).
build_apk location-probe

# camera-probe is the CAMERA2 Slice 1 fixture: queries CameraManager
# (getCameraIdList, getCameraCharacteristics + StreamConfigurationMap, unknown
# id, openCamera permission/refusal) and tests the `hw.camera` off tombstone.
build_apk camera-probe
# Scripted-camera test frames (`camera-scripted` scenarios): generated, never committed.
cargo run --offline -q --manifest-path "$ROOT/Cargo.toml" -p raydo-services --example gen_camera_frames -- "$ROOT/fixtures/build/camera"
if [ "${RAYDO_BUILD_ONLY:-}" = "camerax-probe" ]; then
    "$ROOT/tools/build/build-camerax-probe.sh"
elif [ -z "${RAYDO_BUILD_ONLY:-}" ] && [ -d "$ROOT/.cache/maven-camerax" ]; then
    "$ROOT/tools/build/build-camerax-probe.sh"
elif [ -z "${RAYDO_BUILD_ONLY:-}" ]; then
    echo "build-apps: skipping camerax-probe (.cache/maven-camerax not present; run tools/fetch/fetch-camerax-deps.sh)"
fi
if [ "${RAYDO_BUILD_ONLY:-}" = "appcompat-locale-probe" ]; then
    "$ROOT/tools/build/build-appcompat-probe.sh"
elif [ -z "${RAYDO_BUILD_ONLY:-}" ] && [ -d "$ROOT/.cache/maven-appcompat" ]; then
    "$ROOT/tools/build/build-appcompat-probe.sh"
elif [ -z "${RAYDO_BUILD_ONLY:-}" ]; then
    echo "build-apps: skipping appcompat-locale-probe (.cache/maven-appcompat not present; run tools/fetch/fetch-appcompat-deps.sh)"
fi
if [ "${RAYDO_BUILD_ONLY:-}" = "compose-layer-probe" ]; then
    "$ROOT/tools/build/build-compose-layer-probe.sh"
elif [ -z "${RAYDO_BUILD_ONLY:-}" ] && [ -d "$ROOT/.cache/maven-compose" ]; then
    "$ROOT/tools/build/build-compose-layer-probe.sh"
elif [ -z "${RAYDO_BUILD_ONLY:-}" ]; then
    echo "build-apps: skipping compose-layer-probe (.cache/maven-compose not present; run tools/build/build-compose-layer-probe.sh)"
fi
if [ "${RAYDO_BUILD_ONLY:-}" = "compose-instrumented" ]; then
    "$ROOT/tools/build/build-compose-instrumented.sh"
elif [ -z "${RAYDO_BUILD_ONLY:-}" ] && [ -d "$ROOT/.cache/maven-compose-instrumented" ]; then
    "$ROOT/tools/build/build-compose-instrumented.sh"
elif [ -z "${RAYDO_BUILD_ONLY:-}" ]; then
    echo "build-apps: skipping compose-instrumented (.cache/maven-compose-instrumented not present; run tools/build/build-compose-instrumented.sh)"
fi
# MPROC4: the two-process pair (proc-a starts/binds components of proc-b).
build_apk proc-a
build_proc_b
# scroll-list is the REL3S swipe/scroll fixture: a ListView of 100 rows
# ("Row 0".."Row 99"). A real swipe on it moves the list, so a test can prove
# row 0 left the viewport and a later row arrived, and `until` can search for
# a deep row.
build_apk scroll-list
# back-layers is the REL3K2 Back-ordering fixture: an AlertDialog and an
# EditText (whose focus raises the soft input) are the two layers above the
# Activity. `scenarios/back-layers.yaml` asserts which layer consumed Back.
build_apk back-layers
# slow-first-frame opens an Activity whose first draw takes 400 ms, below an
# application overlay: the settle must wait for that window's own frame.
build_apk slow-first-frame
build_apk modal-forward
# tap-targets is the REL3E input-handling fixture: a non-clickable label whose
# clickable switch sits beside it (a tap there is a press the app never
# consumes: `finishInputEvent(handled) = false`) and a clickable button that
# changes state (handled = true). See fixtures/apps/tap-targets/res/layout/main.xml.
build_apk tap-targets
build_apk covered-screens

# touch-probe is the TOUCHDISP fixture: a non-clickable custom View whose
# OnTouchListener returns false and posts a setText 100 ms later, a
# GestureDetector on a non-clickable View, and a screen-filling root whose own
# OnTouchListener proves the ViewGroup fallback path. See
# fixtures/apps/touch-probe/res/layout/main.xml.
build_apk touch-probe

# feedback-lab is the feedback-check fixture: stdout/stderr, a fading overlay,
# swipe rows, a scrolling dialog, a screen change and a second Activity.
build_apk feedback-lab

# keystore-probe is the K5b AndroidKeyStore fixture: fidelity assertions plus
# the cross-session reach probe. One launcher activity; the mode comes from
# RAYDO_ART_KEYPROBE_MODE (see results/compat/K5.md).
# --- net-check ---------------------------------------------------------------
# SPIKE-NET fixture: apps that need the real network. HttpURLConnection GET of
# https://example.com; the status code (or the exception class) goes into a
# TextView, plus the ConnectivityManager report.
build_apk net-check
build_apk net-speed-probe
build_apk net-loopback-probe
build_apk net-no-internet-probe
build_apk net-echo-server
build_apk battery-off-probe

# --- keystore-probe ----------------------------------------------------------
build_apk keystore-probe

# --- account-probe -----------------------------------------------------------
# Real AbstractAccountAuthenticator declared through the AccountAuthenticator
# metadata XML: owner account flows and bound authenticator callbacks.
build_apk account-probe

# --- gms-probe ---------------------------------------------------------------
# Google Play services "honest absent" probe (docs/PLAY_SERVICES_PLAN.md S2):
# framework calls only, no GMS jar. Shows `name => result` lines for the calls a
# Play Services client makes with GMS absent, plus controls on its own service,
# receiver and signing certificate.
build_apk gms-probe
# gms-fcm-probe is the framework-only FCM token probe: binds the synthetic
# com.google.android.gms REGISTER service and exercises IMessenger token, token
# change and delete replies.
build_apk gms-fcm-probe

# SPIKE-WV (ADR-0031 gate, research/spike-wv/): webview-probe creates a real
# android.webkit.WebView and reports the exact outcome (uid, hasSystemFeature,
# provider discovery, load, JS) into its UI tree and logcat tag WVProbe.
build_apk webview-probe "$APPS_DIR/webview-probe/assets:assets"
build_apk webview-settings-probe
# WebView calls and callbacks (scenarios/webview-api*.yaml).
build_apk webview-api-probe

# widget-probe is the W-WIDGET fixture: AppWidgetProvider lifecycle, configure
# activity, RemoteViewsService collection and RemoteCollectionItems adapter.
build_apk widget-probe

# insets-probe is the W7 window-model fixture: an edge-to-edge Activity that
# prints the frame and the reported system-bar insets. It is the only fixture
# built at targetSdk 35, the Android 15 edge-to-edge default.
APP_TARGET_SDK=35 build_apk insets-probe

build_apk bg-invalidate

build_split_lab

build_pkg_installer_fixtures

build_hot_reload

# --- optional device smoke test ---------------------------------------------
# Opt-in only (2026-11-12): a physical phone may be attached (the owner's own
# device). Never install anything unless the caller names the target explicitly:
#   RAYDO_DEVICE_SMOKE=1 ANDROID_SERIAL=<emulator-serial> tools/build/build-apps.sh
if [[ "${RAYDO_DEVICE_SMOKE:-0}" == "1" && -n "${ANDROID_SERIAL:-}" ]] \
    && command -v adb >/dev/null 2>&1 \
    && adb -s "$ANDROID_SERIAL" get-state 2>/dev/null | grep -q device; then
    echo "build-apps: RAYDO_DEVICE_SMOKE=1, installing smoke test on $ANDROID_SERIAL"
    for apk in hello-views hello-jni counter todo-list multi-activity form-validation; do
        adb -s "$ANDROID_SERIAL" install -r -g "$BUILD_DIR/$apk.apk"
    done
    echo "build-apps: device-verified (installed)"
else
    echo "build-apps: not device-verified (device smoke is opt-in: RAYDO_DEVICE_SMOKE=1 ANDROID_SERIAL=...)"
fi

echo "build-apps: done -> $BUILD_DIR/*.apk"
