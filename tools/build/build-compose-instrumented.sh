#!/usr/bin/env bash
#
# Build fixtures/apps/compose-instrumented into the app and androidTest APKs a
# Gradle Compose project makes, without Gradle:
#   fixtures/build/apps/compose-instrumented.apk
#   fixtures/build/apps/compose-instrumented-android-test.apk
#
# Downloads the Compose, AndroidX Test and Kotlin compiler jars named in the
# fixture's deps.txt and toolchain-deps.txt and checks their SHA-256.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
if [ -z "${RAYDO_GUARDED:-}" ]; then
    exec "$ROOT/tools/guard/guarded.sh" --mem 6G --time 1200 -- \
        env RAYDO_GUARDED=1 "$0" "$@"
fi

SDK="${ANDROID_HOME:-$HOME/Android/Sdk}"
BT="$SDK/build-tools/${BUILD_TOOLS_VERSION:-35.0.0}"
ANDROID_JAR="$SDK/platforms/android-34/android.jar"
SRC="$ROOT/fixtures/apps/compose-instrumented"
CACHE="$ROOT/.cache/maven-compose-instrumented"
KOTLIN_CACHE="$ROOT/.cache/kotlin-2.0.21"
BUILD_DIR="$ROOT/fixtures/build/apps"
WORK="$BUILD_DIR/compose-instrumented"
KEYSTORE="$BUILD_DIR/debug.keystore"

die() { echo "build-compose-instrumented: error: $*" >&2; exit 1; }
for tool in "$BT/aapt2" "$BT/d8" "$BT/zipalign" "$BT/apksigner"; do
    [ -x "$tool" ] || die "missing tool: $tool"
done
[ -f "$ANDROID_JAR" ] || die "android.jar not found: $ANDROID_JAR"

mkdir -p "$CACHE" "$KOTLIN_CACHE" "$BUILD_DIR"
while read -r sha url; do
    [ -n "$sha" ] || continue
    file="$CACHE/${url##*/}"
    if [ ! -f "$file" ]; then
        curl -fsSL --max-time 120 -o "$file.part" "$url"
        mv "$file.part" "$file"
    fi
    echo "$sha  $file" | sha256sum --check --quiet
done <"$SRC/deps.txt"
while read -r sha url; do
    [ -n "$sha" ] || continue
    file="$KOTLIN_CACHE/${url##*/}"
    if [ ! -f "$file" ]; then
        curl -fsSL --max-time 180 -o "$file.part" "$url"
        mv "$file.part" "$file"
    fi
    echo "$sha  $file" | sha256sum --check --quiet
done <"$SRC/toolchain-deps.txt"

if [ ! -f "$KEYSTORE" ]; then
    keytool -genkeypair -keystore "$KEYSTORE" -storepass android -keypass android \
        -alias androiddebugkey -dname "CN=Android Debug,O=Android,C=US" \
        -keyalg RSA -keysize 2048 -validity 10000 -deststoretype pkcs12 >/dev/null 2>&1 \
        || die "keytool failed to create $KEYSTORE"
fi

rm -rf "$WORK"
mkdir -p "$WORK"/{app,test,libs,res}

APP_FILES=()
TEST_FILES=()
while read -r scope file; do
    [ -n "$scope" ] || continue
    case "$file" in
        *.jar) cp "$CACHE/$file" "$WORK/libs/${file%.jar}.jar" ;;
        *.aar)
            name="${file%.aar}"
            mkdir -p "$WORK/aar/$name"
            unzip -oq "$CACHE/$file" -d "$WORK/aar/$name"
            cp "$WORK/aar/$name/classes.jar" "$WORK/libs/$name.jar"
            if [ -d "$WORK/aar/$name/res" ]; then
                "$BT/aapt2" compile --dir "$WORK/aar/$name/res" -o "$WORK/res/$scope-$name.zip"
                pkg="$(sed -n 's/.*package="\([^"]*\)".*/\1/p' "$WORK/aar/$name/AndroidManifest.xml" | head -1)"
                if [ -n "$pkg" ]; then
                    echo "$pkg" >> "$WORK/res/$scope-packages.txt"
                fi
            fi
            ;;
        *) die "unknown dependency type: $file" ;;
    esac
    if [ "$scope" = "app" ]; then
        APP_FILES+=("$WORK/libs/${file%.*}.jar")
    else
        TEST_FILES+=("$WORK/libs/${file%.*}.jar")
    fi
done <"$SRC/libs.txt"

join_by() { local IFS="$1"; shift; echo "$*"; }
extra_packages() {
    local file="$WORK/res/$1-packages.txt"
    [ -f "$file" ] || return 0
    sort -u "$file" | paste -sd: -
}
scope_res() {
    local scope="$1"
    local zips=()
    shopt -s nullglob
    local matches=("$WORK"/res/"$scope"-*.zip)
    shopt -u nullglob
    for zip in "${matches[@]}"; do
        zips+=(-R "$zip")
    done
    printf '%s\n' "${zips[@]+"${zips[@]}"}"
}

link() {
    local name="$1" manifest="$2" scope="$3"
    mkdir -p "$WORK/$name/gen" "$WORK/$name/classes" "$WORK/$name/dex"
    local args=()
    mapfile -t args < <(scope_res "$scope")
    local extra
    extra="$(extra_packages "$scope")"
    local extra_args=()
    if [ -n "$extra" ]; then
        extra_args=(--extra-packages "$extra")
    fi
    "$BT/aapt2" link -o "$WORK/$name/base.apk" -I "$ANDROID_JAR" --manifest "$manifest" \
        --java "$WORK/$name/gen" --min-sdk-version 26 --target-sdk-version 34 \
        --auto-add-overlay "${args[@]+"${args[@]}"}" "${extra_args[@]+"${extra_args[@]}"}"
}

package() {
    local name="$1" out="$2"
    python3 "$ROOT/tools/build/apk_append.py" "$WORK/$name/base.apk" "$WORK/$name/dex:." "$WORK/$name/resources:."
    "$BT/zipalign" -f 4 "$WORK/$name/base.apk" "$WORK/$name/aligned.apk"
    "$BT/apksigner" sign --ks "$KEYSTORE" --ks-pass pass:android --key-pass pass:android \
        --ks-key-alias androiddebugkey --out "$out" "$WORK/$name/aligned.apk"
    echo "build-compose-instrumented: -> $out ($(stat -c '%s' "$out") bytes)"
}

merge_services() {
    local out="$1"
    shift
    mkdir -p "$out/META-INF/services"
    python3 - "$out/META-INF/services" "$@" <<'PY'
import os, sys, zipfile
out = sys.argv[1]
seen = {}
for path in sys.argv[2:]:
    try:
        archive = zipfile.ZipFile(path)
    except Exception:
        continue
    for name in archive.namelist():
        if name.startswith("META-INF/services/") and not name.endswith("/"):
            lines = seen.setdefault(os.path.basename(name), [])
            for line in archive.read(name).decode("utf-8", "replace").splitlines():
                entry = line.strip()
                if entry and entry not in lines:
                    lines.append(entry)
for name, lines in seen.items():
    with open(os.path.join(out, name), "w") as handle:
        handle.write("\n".join(lines) + "\n")
PY
}

KOTLIN_CP="$KOTLIN_CACHE/kotlin-compiler-embeddable-2.0.21.jar:$CACHE/kotlin-stdlib-2.0.21.jar:$KOTLIN_CACHE/kotlin-script-runtime-2.0.21.jar:$KOTLIN_CACHE/kotlin-reflect-1.6.10.jar:$KOTLIN_CACHE/trove4j-1.0.20200330.jar:$KOTLIN_CACHE/kotlinx-coroutines-core-jvm-1.6.4.jar:$CACHE/annotations-23.0.0.jar"
compile_kotlin() {
    local out="$1" cp="$2"
    shift 2
    java -Xmx2g -cp "$KOTLIN_CP" org.jetbrains.kotlin.cli.jvm.K2JVMCompiler \
        -no-stdlib -no-reflect -jvm-target 11 \
        -Xplugin="$KOTLIN_CACHE/kotlin-compose-compiler-plugin-embeddable-2.0.21.jar" \
        -classpath "$ANDROID_JAR:$cp" -d "$out" "$@"
}

link app "$SRC/app/AndroidManifest.xml" app
APP_CP="$(join_by : "${APP_FILES[@]}")"
find "$WORK/app/gen" -name '*.java' > "$WORK/app/r-sources"
javac --release 11 -encoding UTF-8 -proc:none -cp "$ANDROID_JAR:$APP_CP" \
    -d "$WORK/app/classes" "@$WORK/app/r-sources"
compile_kotlin "$WORK/app/classes" "$APP_CP" $(find "$SRC/app/src" -name '*.kt')
(cd "$WORK/app/classes" && jar cf "$WORK/app/classes.jar" .)
merge_services "$WORK/app/resources" "${APP_FILES[@]}"
"$BT/d8" --lib "$ANDROID_JAR" --min-api 26 --output "$WORK/app/dex" \
    "$WORK/app/classes.jar" "${APP_FILES[@]}"
package app "$BUILD_DIR/compose-instrumented.apk"

link test "$SRC/test/AndroidManifest.xml" test
ALL_CP="$WORK/app/classes.jar:$APP_CP:$(join_by : "${TEST_FILES[@]}")"
find "$WORK/test/gen" -name '*.java' > "$WORK/test/r-sources"
javac --release 11 -encoding UTF-8 -proc:none -cp "$ANDROID_JAR:$ALL_CP" \
    -d "$WORK/test/classes" "@$WORK/test/r-sources"
compile_kotlin "$WORK/test/classes" "$ALL_CP" $(find "$SRC/test/src" -name '*.kt')
(cd "$WORK/test/classes" && jar cf "$WORK/test/classes.jar" .)
merge_services "$WORK/test/resources" "${TEST_FILES[@]}"
D8_CP=(--classpath "$WORK/app/classes.jar")
for jar in "${APP_FILES[@]}"; do
    D8_CP+=(--classpath "$jar")
done
"$BT/d8" --lib "$ANDROID_JAR" "${D8_CP[@]}" --min-api 26 \
    --output "$WORK/test/dex" "$WORK/test/classes.jar" "${TEST_FILES[@]}"
package test "$BUILD_DIR/compose-instrumented-android-test.apk"
