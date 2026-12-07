#!/usr/bin/env bash
#
# Build fixtures/apps/media3-probe (an ExoPlayer / AndroidX Media3 oracle app)
# into fixtures/build/apps/media3-probe.apk without Gradle.
#
# The Media3 jars are never committed: they are copied from the host Gradle cache
# (`~/.gradle/caches`, media3 1.9.0) into `.cache/media3-oracle/libs` on first use.
# Override the source with ACOS_MEDIA3_GRADLE_CACHE.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

if [ -z "${ACOS_GUARDED:-}" ]; then
    exec "$ROOT/tools/guard/guarded.sh" --mem 6G --time 1800 -- \
        env ACOS_GUARDED=1 "$0" "$@"
fi

SDK="${ANDROID_HOME:-/home/user/Android/Sdk}"
BUILD_TOOLS_VERSION="${BUILD_TOOLS_VERSION:-35.0.0}"
BT="$SDK/build-tools/$BUILD_TOOLS_VERSION"
ANDROID_JAR="$SDK/platforms/android-34/android.jar"
AAPT2="$BT/aapt2"
D8="$BT/d8"
ZIPALIGN="$BT/zipalign"
APKSIGNER="$BT/apksigner"

APP_DIR="$ROOT/fixtures/apps/media3-probe"
BUILD_DIR="$ROOT/fixtures/build/apps"
WORK="$BUILD_DIR/media3-probe"
OUT="$BUILD_DIR/media3-probe.apk"
LIBS="$ROOT/.cache/media3-oracle/libs"
GRADLE_CACHE="${ACOS_MEDIA3_GRADLE_CACHE:-$HOME/.gradle/caches}"
KEYSTORE="$BUILD_DIR/debug.keystore"
KEY_ALIAS="androiddebugkey"
KEY_PASS="android"

die() { echo "build-media3-probe: error: $*" >&2; exit 1; }

for t in "$AAPT2" "$D8" "$ZIPALIGN" "$APKSIGNER"; do
    [ -x "$t" ] || die "missing tool: $t"
done
[ -f "$ANDROID_JAR" ] || die "android.jar not found: $ANDROID_JAR"

stage_libs() {
    mkdir -p "$LIBS"
    local mod jar
    for mod in common exoplayer exoplayer-hls extractor container datasource decoder database; do
        if ls "$LIBS"/media3-$mod-*.jar >/dev/null 2>&1; then continue; fi
        jar="$(find "$GRADLE_CACHE" -path "*media3-$mod-1.9.0/jars/classes.jar" 2>/dev/null | head -1)"
        [ -n "$jar" ] || die "media3-$mod 1.9.0 classes.jar not found under $GRADLE_CACHE"
        cp "$jar" "$LIBS/media3-$mod-1.9.0.jar"
    done
    local dep pat
    for pat in "guava-31.1-android.jar" "failureaccess-1.0.1.jar" "annotation-jvm-1.9.1.jar" "collection-1.1.0.jar"; do
        if [ -f "$LIBS/$pat" ]; then continue; fi
        dep="$(find "$GRADLE_CACHE/modules-2" -name "$pat" 2>/dev/null | head -1)"
        [ -n "$dep" ] || die "$pat not found under $GRADLE_CACHE/modules-2"
        cp "$dep" "$LIBS/$pat"
    done
}
stage_libs

mkdir -p "$BUILD_DIR"
if [ ! -f "$KEYSTORE" ]; then
    keytool -genkeypair \
        -keystore "$KEYSTORE" \
        -storepass "$KEY_PASS" -keypass "$KEY_PASS" \
        -alias "$KEY_ALIAS" \
        -dname "CN=Android Debug,O=Android,C=US" \
        -keyalg RSA -keysize 2048 -validity 10000 \
        -deststoretype pkcs12 >/dev/null 2>&1 \
        || die "keytool failed to create $KEYSTORE"
fi

"$ROOT/tools/build/gen-media-fixtures.sh" "$ROOT/fixtures/build/media" >/dev/null \
    || die "ffmpeg is required to generate the oracle media"

rm -rf "$WORK"
mkdir -p "$WORK"/{compiled,gen,classes,dex}

"$AAPT2" compile --dir "$APP_DIR/res" -o "$WORK/compiled/app.zip"
"$AAPT2" link -o "$WORK/base.apk" -I "$ANDROID_JAR" \
    --manifest "$APP_DIR/AndroidManifest.xml" -R "$WORK/compiled/app.zip" \
    --java "$WORK/gen" --min-sdk-version 26 --target-sdk-version 34 --auto-add-overlay

CP="$ANDROID_JAR:$(find "$LIBS" -name '*.jar' | sort | paste -sd: -)"
# shellcheck disable=SC2046
javac --release 11 -encoding UTF-8 -cp "$CP" -d "$WORK/classes" \
    $(find "$APP_DIR/src" "$WORK/gen" -name '*.java')
(cd "$WORK/classes" && jar cf "$WORK/app-classes.jar" .)

# shellcheck disable=SC2046
"$D8" --lib "$ANDROID_JAR" --min-api 26 --output "$WORK/dex" \
    "$WORK/app-classes.jar" $(find "$LIBS" -name '*.jar' | sort)

python3 "$ROOT/tools/build/apk_append.py" "$WORK/base.apk" "$WORK/dex:." \
    "$ROOT/fixtures/build/media/sample.mp4:assets/sample.mp4"

rm -f "$OUT" "$WORK/aligned.apk"
"$ZIPALIGN" -f 4 "$WORK/base.apk" "$WORK/aligned.apk"
"$APKSIGNER" sign --ks "$KEYSTORE" --ks-pass "pass:$KEY_PASS" --key-pass "pass:$KEY_PASS" \
    --ks-key-alias "$KEY_ALIAS" --v1-signing-enabled true --v2-signing-enabled true \
    --v3-signing-enabled true --out "$OUT" "$WORK/aligned.apk"
"$APKSIGNER" verify --verbose "$OUT" >/dev/null
echo "build-media3-probe: -> $OUT ($(stat -c '%s' "$OUT") bytes)"
