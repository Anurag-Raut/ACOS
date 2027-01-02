#!/usr/bin/env bash
#
# Build fixtures/apps/instrumented-tests into the two APKs a Gradle project
# makes, without Gradle:
#   fixtures/build/apps/testlab.apk          the app under test
#   fixtures/build/apps/testlab-android-test.apk  its androidTest APK
#
# Needs `tools/fetch/fetch-androidx-test-deps.sh` once.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
if [ -z "${RAYDO_GUARDED:-}" ]; then
    exec "$ROOT/tools/guard/guarded.sh" --mem 6G --time 1200 -- \
        env RAYDO_GUARDED=1 "$0" "$@"
fi

SDK="${ANDROID_HOME:-$HOME/Android/Sdk}"
BT="$SDK/build-tools/${BUILD_TOOLS_VERSION:-35.0.0}"
ANDROID_JAR="$SDK/platforms/android-34/android.jar"
SRC="$ROOT/fixtures/apps/instrumented-tests"
BUILD_DIR="$ROOT/fixtures/build/apps"
WORK="$BUILD_DIR/instrumented-tests"
CACHE_DIR="$ROOT/.cache/maven-androidx-test"
KEYSTORE="$BUILD_DIR/debug.keystore"

die() { echo "build-instrumented-tests: error: $*" >&2; exit 1; }
for tool in "$BT/aapt2" "$BT/d8" "$BT/zipalign" "$BT/apksigner"; do
    [ -x "$tool" ] || die "missing tool: $tool"
done
[ -f "$ANDROID_JAR" ] || die "android.jar not found: $ANDROID_JAR"
"$ROOT/tools/fetch/fetch-androidx-test-deps.sh" --verify-only

rm -rf "$WORK"
mkdir -p "$WORK"/{libs,res,app,test}
if [ ! -f "$KEYSTORE" ]; then
    keytool -genkeypair -keystore "$KEYSTORE" -storepass android -keypass android \
        -alias androiddebugkey -dname "CN=Android Debug,O=Android,C=US" \
        -keyalg RSA -keysize 2048 -validity 10000 -deststoretype pkcs12 >/dev/null 2>&1 \
        || die "keytool failed to create $KEYSTORE"
fi

for dep in "$CACHE_DIR"/*; do
    name="$(basename "${dep%.*}")"
    case "$dep" in
        *.jar) cp "$dep" "$WORK/libs/$name.jar" ;;
        *.aar)
            mkdir -p "$WORK/aar/$name"
            unzip -oq "$dep" -d "$WORK/aar/$name"
            cp "$WORK/aar/$name/classes.jar" "$WORK/libs/$name.jar"
            if [ -d "$WORK/aar/$name/res" ]; then
                "$BT/aapt2" compile --dir "$WORK/aar/$name/res" -o "$WORK/res/$name.zip"
            fi
            ;;
    esac
done

# link <name> <manifest> <aapt2 args...>: resources, manifest and R.java.
link() {
    local name="$1" manifest="$2"
    shift 2
    mkdir -p "$WORK/$name/gen" "$WORK/$name/classes" "$WORK/$name/dex"
    "$BT/aapt2" link -o "$WORK/$name/base.apk" -I "$ANDROID_JAR" --manifest "$manifest" \
        --java "$WORK/$name/gen" --min-sdk-version 26 --target-sdk-version 34 \
        --auto-add-overlay "$@"
}

# package <name> <output>: add the dex files, align and sign.
package() {
    local name="$1" out="$2"
    shift 2
    python3 "$ROOT/tools/build/apk_append.py" "$WORK/$name/base.apk" "$WORK/$name/dex:." "$@"
    "$BT/zipalign" -f 4 "$WORK/$name/base.apk" "$WORK/$name/aligned.apk"
    "$BT/apksigner" sign --ks "$KEYSTORE" --ks-pass pass:android --key-pass pass:android \
        --ks-key-alias androiddebugkey --out "$out" "$WORK/$name/aligned.apk"
    echo "build-instrumented-tests: -> $out ($(stat -c '%s' "$out") bytes)"
}

"$BT/aapt2" compile --dir "$SRC/app/res" -o "$WORK/app-res.zip"
link app "$SRC/app/AndroidManifest.xml" -R "$WORK/app-res.zip"
find "$SRC/app/src" "$WORK/app/gen" -name '*.java' > "$WORK/app/sources"
javac --release 11 -encoding UTF-8 -cp "$ANDROID_JAR" -d "$WORK/app/classes" "@$WORK/app/sources"
(cd "$WORK/app/classes" && jar cf "$WORK/app/classes.jar" .)
"$BT/d8" --lib "$ANDROID_JAR" --min-api 26 --output "$WORK/app/dex" "$WORK/app/classes.jar"
NDK="${ANDROID_NDK_HOME:-$(ls -d "$SDK"/ndk/* 2>/dev/null | sort | tail -1)}"
NDK_BIN="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin"
mkdir -p "$WORK/app/x86_64/x86_64" "$WORK/app/arm64/arm64-v8a"
"$NDK_BIN/x86_64-linux-android26-clang" -shared -fPIC -O2 \
    -o "$WORK/app/x86_64/x86_64/libtestlab.so" "$SRC/app/jni/testlab.c"
"$NDK_BIN/aarch64-linux-android26-clang" -shared -fPIC -O2 \
    -o "$WORK/app/arm64/arm64-v8a/libtestlab.so" "$SRC/app/jni/testlab.c"
cp "$WORK/app/base.apk" "$WORK/app/base-nolib.apk"
package app "$BUILD_DIR/testlab.apk" "$WORK/app/x86_64:lib"
cp "$WORK/app/base-nolib.apk" "$WORK/app/base.apk"
package app "$BUILD_DIR/testlab-arm64.apk" "$WORK/app/arm64:lib"

LINK_RES=()
for zip in "$WORK"/res/*.zip; do LINK_RES+=(-R "$zip"); done
link test "$SRC/test/AndroidManifest.xml" "${LINK_RES[@]}" \
    --extra-packages androidx.test.core:androidx.test.espresso.core
CP="$ANDROID_JAR:$WORK/app/classes.jar:$(find "$WORK/libs" -name '*.jar' | sort | paste -sd: -)"
find "$SRC/test/src" "$WORK/test/gen" -name '*.java' > "$WORK/test/sources"
javac --release 11 -encoding UTF-8 -proc:none -cp "$CP" -d "$WORK/test/classes" "@$WORK/test/sources"
(cd "$WORK/test/classes" && jar cf "$WORK/test/classes.jar" .)
"$BT/d8" --lib "$ANDROID_JAR" --classpath "$WORK/app/classes.jar" --min-api 26 \
    --output "$WORK/test/dex" "$WORK/test/classes.jar" "$WORK"/libs/*.jar
package test "$BUILD_DIR/testlab-android-test.apk"
