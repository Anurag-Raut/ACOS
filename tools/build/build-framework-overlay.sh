#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SDK="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}}"
SYSROOT=""
IN_JAR=""
OUT_JAR=""
WORK="${ACOS_FRAMEWORK_OVERLAY_WORK:-$ROOT/.cache/framework-overlay}"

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

ALREADY_APPLIED=0
if unzip -p "$IN_JAR" classes.dex | grep -a 'Landroid/graphics/HardwareBitmapOverlay;' >/dev/null; then
    ALREADY_APPLIED=1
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
    "$ROOT/tools/build/framework-overlay/src/android/graphics/HardwareBitmapOverlay.java"
"$D8" --lib "$ANDROID_JAR" --min-api 26 --output "$HELPER_DEX" \
    "$HELPER_CLASSES/android/graphics/HardwareBitmapOverlay.class"

javac --release 11 -encoding UTF-8 -cp "$PATCP" -d "$PATCHER_CLASSES" \
    "$ROOT/tools/build/framework-overlay/PatchFramework.java"

unzip -q -p "$IN_JAR" classes.dex > "$EXTRACT/classes.dex"
PATCHED_DEX="$WORK/classes.dex"
TMP_JAR="$(mktemp "$OUT_DIR/.framework-overlay.XXXXXX")"
rm -f "$PATCHED_DEX"
cleanup() {
    rm -f "$PATCHED_DEX" "$TMP_JAR"
}
trap cleanup EXIT

java -cp "$PATCHER_CLASSES:$PATCP" \
    PatchFramework "$EXTRACT/classes.dex" "$HELPER_DEX/classes.dex" "$PATCHED_DEX"

python3 - "$IN_JAR" "$PATCHED_DEX" "$TMP_JAR" <<'PY'
import sys, zipfile
src_jar, new_dex, out_jar = sys.argv[1:4]
new_dex_bytes = open(new_dex, "rb").read()
with zipfile.ZipFile(src_jar, "r") as zin:
    entries = {info.filename: (zin.read(info.filename), info.compress_type) for info in zin.infolist()}
entries["classes.dex"] = (new_dex_bytes, zipfile.ZIP_DEFLATED)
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

mv -f "$TMP_JAR" "$OUT_JAR"
echo "framework-overlay: patched $OUT_JAR"
