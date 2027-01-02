#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SDK="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}}"
SYSROOT=""
IN_JAR=""
OUT_JAR=""
WORK="${RAYDO_FRAMEWORK_OVERLAY_WORK:-$ROOT/.cache/framework-overlay}"

while [ $# -gt 0 ]; do
    case "$1" in
        --sysroot) SYSROOT="$2"; shift 2 ;;
        --in) IN_JAR="$2"; shift 2 ;;
        --out) OUT_JAR="$2"; shift 2 ;;
        --work) WORK="$2"; shift 2 ;;
        -h|--help)
            echo "usage: build-framework-overlay.sh [--sysroot DIR | --in JAR --out JAR] [--work DIR]"
            exit 0 ;;
        *) echo "build-framework-overlay: unknown argument: $1" >&2; exit 2 ;;
    esac
done

if [ -n "$SYSROOT" ]; then
    IN_JAR="$SYSROOT/system/framework/framework.jar"
    OUT_JAR="$IN_JAR"
fi
[ -n "$IN_JAR" ] || { echo "build-framework-overlay: need --sysroot or --in/--out" >&2; exit 2; }
[ -n "$OUT_JAR" ] || OUT_JAR="$IN_JAR"
[ -f "$IN_JAR" ] || { echo "build-framework-overlay: missing jar: $IN_JAR" >&2; exit 1; }

OVERLAY_VERSION="raydo-framework-overlay/v7"
jar_dex_has() {
    local name
    for name in $(unzip -Z1 "$IN_JAR" | grep -E '^classes[0-9]*\.dex$'); do
        if unzip -p "$IN_JAR" "$name" | grep -aF "$1" >/dev/null; then
            return 0
        fi
    done
    return 1
}
ALREADY_APPLIED=0
if jar_dex_has "$OVERLAY_VERSION"; then
    ALREADY_APPLIED=1
elif jar_dex_has 'Landroid/graphics/HardwareBitmapOverlay;'; then
    echo "build-framework-overlay: $IN_JAR carries an older framework overlay; restore the stock framework.jar (tools/fetch/art-sysroot.sh) and run again" >&2
    exit 3
fi
OUT_DIR="$(dirname "$OUT_JAR")"
if [ "$ALREADY_APPLIED" = 1 ]; then
    if [ "$IN_JAR" = "$OUT_JAR" ]; then
        echo "framework-overlay: already applied to $IN_JAR"
        exit 0
    fi
    mkdir -p "$OUT_DIR"
    TMP_JAR="$(mktemp "$OUT_JAR.tmp.XXXXXX")"
    cleanup_copy() {
        rm -f "$TMP_JAR"
    }
    trap cleanup_copy EXIT
    cp "$IN_JAR" "$TMP_JAR"
    mv -f "$TMP_JAR" "$OUT_JAR"
    echo "framework-overlay: copied already-applied $IN_JAR to $OUT_JAR"
    exit 0
fi

BUILD_TOOLS="$(ls -d "$SDK"/build-tools/* 2>/dev/null | sort -V | tail -1 || true)"
[ -n "$BUILD_TOOLS" ] || { echo "build-framework-overlay: no Android build-tools under $SDK" >&2; exit 1; }
D8="$BUILD_TOOLS/d8"
ANDROID_JAR="$SDK/platforms/android-34/android.jar"
[ -x "$D8" ] || { echo "build-framework-overlay: missing d8: $D8" >&2; exit 1; }
[ -f "$ANDROID_JAR" ] || { echo "build-framework-overlay: missing $ANDROID_JAR" >&2; exit 1; }

DEXLIB2="$(find "$SDK/cmdline-tools" -path '*/smali-dexlib2/*/smali-dexlib2-*.jar' 2>/dev/null | sort -V | tail -1 || true)"
[ -n "$DEXLIB2" ] || { echo "build-framework-overlay: missing smali-dexlib2.jar under $SDK/cmdline-tools" >&2; exit 1; }
GUAVA="$(find "$SDK/cmdline-tools" -path '*/com/google/guava/guava/*/guava-*.jar' 2>/dev/null | sort -V | tail -1 || true)"
[ -n "$GUAVA" ] || { echo "build-framework-overlay: missing guava jar under $SDK/cmdline-tools" >&2; exit 1; }
PATCP="$DEXLIB2:$GUAVA"

mkdir -p "$WORK" "$OUT_DIR"
HELPER_CLASSES="$WORK/helper-classes"
HELPER_DEX="$WORK/helper-dex"
PATCHER_CLASSES="$WORK/patcher-classes"
EXTRACT="$WORK/extract"
rm -rf "$HELPER_CLASSES" "$HELPER_DEX" "$PATCHER_CLASSES" "$EXTRACT"
mkdir -p "$HELPER_CLASSES" "$HELPER_DEX" "$PATCHER_CLASSES" "$EXTRACT"

javac --release 11 -encoding UTF-8 -cp "$ANDROID_JAR" -d "$HELPER_CLASSES" \
    "$ROOT/tools/build/framework-overlay/src/android/graphics/HardwareBitmapOverlay.java" \
    "$ROOT/tools/build/framework-overlay/src/android/graphics/RenderEffectOverlay.java" \
    "$ROOT/tools/build/framework-overlay/src/android/graphics/drawable/AnimatorNextFrame.java" \
    "$ROOT/tools/build/framework-overlay/src/android/view/TextureViewOverlay.java" \
    "$ROOT/tools/build/framework-overlay/src/android/view/RenderNodeOverlay.java"
"$D8" --lib "$ANDROID_JAR" --min-api 26 --output "$HELPER_DEX" \
    $(find "$HELPER_CLASSES" -name '*.class')

javac --release 11 -encoding UTF-8 -cp "$PATCP" -d "$PATCHER_CLASSES" \
    "$ROOT/tools/build/framework-overlay/PatchFramework.java"

PATCHED_DIR="$WORK/patched"
TMP_JAR="$(mktemp "$OUT_DIR/.framework-overlay.XXXXXX")"
rm -rf "$PATCHED_DIR"
mkdir -p "$PATCHED_DIR"
cleanup() {
    rm -rf "$PATCHED_DIR" "$TMP_JAR"
}
trap cleanup EXIT

ZIPALIGN="$BUILD_TOOLS/zipalign"
[ -x "$ZIPALIGN" ] || { echo "build-framework-overlay: missing zipalign: $ZIPALIGN" >&2; exit 1; }
KINDS=""
for dex_name in $(unzip -Z1 "$IN_JAR" | grep -E '^classes[0-9]*\.dex$'); do
    unzip -q -p "$IN_JAR" "$dex_name" > "$EXTRACT/$dex_name"
    KINDS="$KINDS $(java -cp "$PATCHER_CLASSES:$PATCP" \
        PatchFramework "$EXTRACT/$dex_name" "$HELPER_DEX/classes.dex" "$PATCHED_DIR/$dex_name" | tr '\n' ' ')"
done
for kind in bitmap viewroot textureview surface canvas rendernode rendereffect view surfaceview \
    insets animatedvector animatedvector-rt animatedvector-ui edgeeffect; do
    case " $KINDS " in
        *" patched:$kind "*) ;;
        *) echo "build-framework-overlay: patched:$kind was not applied to any dex in $IN_JAR" >&2; exit 1 ;;
    esac
done
printf 'framework-overlay: applied%s\n' "$KINDS"

UNALIGNED="$PATCHED_DIR/unaligned.jar"
python3 - "$IN_JAR" "$PATCHED_DIR" "$UNALIGNED" <<'PY'
import os, re, sys, zipfile
src_jar, patched_dir, out_jar = sys.argv[1:4]
with zipfile.ZipFile(src_jar, "r") as zin:
    entries = {info.filename: (zin.read(info.filename), info.compress_type) for info in zin.infolist()}
for name in os.listdir(patched_dir):
    if re.fullmatch(r"classes\d*\.dex", name):
        ctype = entries[name][1]
        entries[name] = (open(os.path.join(patched_dir, name), "rb").read(), ctype)
with zipfile.ZipFile(out_jar, "w") as zout:
    for name in sorted(entries):
        data, ctype = entries[name]
        if ctype not in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED):
            ctype = zipfile.ZIP_DEFLATED
        info = zipfile.ZipInfo(name, date_time=(2008, 1, 1, 0, 0, 0))
        info.compress_type = ctype
        info.external_attr = 0o100644 << 16
        zout.writestr(info, data, compress_type=ctype)
PY
"$ZIPALIGN" -f 4 "$UNALIGNED" "$TMP_JAR"

mv -f "$TMP_JAR" "$OUT_JAR"
echo "framework-overlay: patched $OUT_JAR"
