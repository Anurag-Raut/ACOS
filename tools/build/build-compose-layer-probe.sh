#!/usr/bin/env bash
#
# Build fixtures/apps/compose-layer-probe with Compose 1.7.8 and 1.9.0 into
# fixtures/build/apps/compose-layer-probe-<version>.apk, without Gradle.
# The libraries (8 MB) come from Google Maven and Maven Central into
# .cache/maven-compose, checked against the SHA-256 list in the fixture's deps.txt.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
APP="$ROOT/fixtures/apps/compose-layer-probe"
CACHE="$ROOT/.cache/maven-compose"
OUT="$ROOT/fixtures/build/apps"
SDK="${ANDROID_HOME:-$HOME/Android/Sdk}"
BT="$SDK/build-tools/${BUILD_TOOLS_VERSION:-35.0.0}"
ANDROID_JAR="$SDK/platforms/android-34/android.jar"
KEYSTORE="$OUT/debug.keystore"

mkdir -p "$CACHE" "$OUT"
while read -r sha url; do
    file="$CACHE/${url##*/}"
    if [ ! -f "$file" ]; then
        curl -fsSL --max-time 60 -o "$file.part" "$url"
        mv "$file.part" "$file"
    fi
    echo "$sha  $file" | sha256sum --check --quiet
done <"$APP/deps.txt"

if [ ! -f "$KEYSTORE" ]; then
    keytool -genkeypair -keystore "$KEYSTORE" -storepass android -keypass android \
        -alias androiddebugkey -dname "CN=Android Debug,O=Android,C=US" \
        -keyalg RSA -keysize 2048 -validity 10000 -deststoretype pkcs12 >/dev/null 2>&1
fi

for version in 1.7.8 1.9.0; do
    work="$OUT/compose-layer-probe-$version"
    rm -rf "$work"
    mkdir -p "$work/libs" "$work/classes"
    cp "$CACHE"/*.jar "$work/libs/"
    for aar in "$CACHE"/*-"$version".aar; do
        unzip -q -p "$aar" classes.jar >"$work/libs/$(basename "$aar" .aar).jar"
    done
    javac --release 11 -encoding UTF-8 -nowarn -cp "$ANDROID_JAR:$work/libs/*" \
        -d "$work/classes" $(find "$APP/src" -name '*.java') 2>&1 | grep -A3 'error:' && exit 1
    "$BT/d8" --lib "$ANDROID_JAR" --min-api 31 --output "$work" \
        $(find "$work/classes" -name '*.class') "$work"/libs/*.jar 2>/dev/null
    "$BT/aapt2" link -I "$ANDROID_JAR" --manifest "$APP/AndroidManifest.xml" -o "$work/base.apk"
    (cd "$work" && jar --update --no-manifest --file base.apk classes*.dex)
    "$BT/zipalign" -f 4 "$work/base.apk" "$work/aligned.apk"
    "$BT/apksigner" sign --ks "$KEYSTORE" --ks-pass pass:android \
        --out "$OUT/compose-layer-probe-$version.apk" "$work/aligned.apk"
    rm -rf "$work"
    echo "build-compose-layer-probe: $OUT/compose-layer-probe-$version.apk"
done
