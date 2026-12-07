#!/usr/bin/env bash
#
# Build fixtures/apps/media3-probe (an ExoPlayer / AndroidX Media3 oracle app)
# into fixtures/build/apps/media3-probe.apk without Gradle.
#
# The Media3 jars are never committed: on first use each pinned 1.9.0 module is
# staged into `.cache/media3-oracle/libs` from the host Gradle cache
# (`~/.gradle/caches`, override with ACOS_MEDIA3_GRADLE_CACHE). The script takes
# `jars/classes.jar` from a transformed-artifact entry when one exists, and
# otherwise extracts `classes.jar` from the pinned
# `media3-<module>-1.9.0.aar` found under `modules-2` (populate the cache once
# with any Gradle build that resolves androidx.media3 1.9.0, or point
# ACOS_MEDIA3_GRADLE_CACHE at a directory holding those AARs).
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

MEDIA3_MODULES="common exoplayer exoplayer-hls extractor container datasource decoder database"
DEP_JARS="guava-31.1-android.jar failureaccess-1.0.1.jar annotation-jvm-1.9.1.jar collection-1.1.0.jar"

stage_libs() {
    mkdir -p "$LIBS"
    local mod jar aar
    for mod in $MEDIA3_MODULES; do
        if [ -s "$LIBS/media3-$mod-1.9.0.jar" ]; then continue; fi
        jar="$(find "$GRADLE_CACHE" -path "*media3-$mod-1.9.0/jars/classes.jar" 2>/dev/null | head -1)"
        if [ -n "$jar" ]; then
            cp "$jar" "$LIBS/media3-$mod-1.9.0.jar"
            continue
        fi
        aar="$(find "$GRADLE_CACHE" -name "media3-$mod-1.9.0.aar" 2>/dev/null | head -1)"
        [ -n "$aar" ] || die "media3-$mod 1.9.0 not found under $GRADLE_CACHE (neither jars/classes.jar nor media3-$mod-1.9.0.aar); see the header of this script"
        python3 -I - "$aar" "$LIBS/media3-$mod-1.9.0.jar" <<'PY' || die "could not extract classes.jar from $aar"
import sys, zipfile
with zipfile.ZipFile(sys.argv[1]) as z, open(sys.argv[2], "wb") as out:
    out.write(z.read("classes.jar"))
PY
    done
    local dep pat
    for pat in $DEP_JARS; do
        if [ -s "$LIBS/$pat" ]; then continue; fi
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

MEDIA_DIR="$ROOT/fixtures/build/media/media3-probe"
"$ROOT/tools/build/gen-media-fixtures.sh" "$MEDIA_DIR" >/dev/null \
    || die "could not generate the oracle media (needs ffmpeg with libx264 and aac)"

rm -rf "$WORK"
mkdir -p "$WORK"/{compiled,gen,classes,dex}

"$AAPT2" compile --dir "$APP_DIR/res" -o "$WORK/compiled/app.zip"
"$AAPT2" link -o "$WORK/base.apk" -I "$ANDROID_JAR" \
    --manifest "$APP_DIR/AndroidManifest.xml" -R "$WORK/compiled/app.zip" \
    --java "$WORK/gen" --min-sdk-version 26 --target-sdk-version 34 --auto-add-overlay

STAGED_JARS=()
for mod in $MEDIA3_MODULES; do STAGED_JARS+=("$LIBS/media3-$mod-1.9.0.jar"); done
for pat in $DEP_JARS; do STAGED_JARS+=("$LIBS/$pat"); done
CP="$ANDROID_JAR:$(IFS=:; echo "${STAGED_JARS[*]}")"
# shellcheck disable=SC2046
javac --release 11 -encoding UTF-8 -cp "$CP" -d "$WORK/classes" \
    $(find "$APP_DIR/src" "$WORK/gen" -name '*.java')
(cd "$WORK/classes" && jar cf "$WORK/app-classes.jar" .)

"$D8" --lib "$ANDROID_JAR" --min-api 26 --output "$WORK/dex" \
    "$WORK/app-classes.jar" "${STAGED_JARS[@]}"

python3 "$ROOT/tools/build/apk_append.py" "$WORK/base.apk" "$WORK/dex:." \
    "$MEDIA_DIR/sample.mp4:assets/sample.mp4"

rm -f "$OUT" "$WORK/aligned.apk"
"$ZIPALIGN" -f 4 "$WORK/base.apk" "$WORK/aligned.apk"
"$APKSIGNER" sign --ks "$KEYSTORE" --ks-pass "pass:$KEY_PASS" --key-pass "pass:$KEY_PASS" \
    --ks-key-alias "$KEY_ALIAS" --v1-signing-enabled true --v2-signing-enabled true \
    --v3-signing-enabled true --out "$OUT" "$WORK/aligned.apk"
"$APKSIGNER" verify --verbose "$OUT" >/dev/null
echo "build-media3-probe: -> $OUT ($(stat -c '%s' "$OUT") bytes)"
