#!/usr/bin/env bash
# Smoke test for `tools/release/install.sh`: --strip, --symbols-dir and the
# boot-image step.
# It installs tiny ELF binaries from a fake checkout. It needs cc and binutils,
# and runs no cargo, ART or network.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
mkdir -p "$ROOT/.cache"
WORK=$(mktemp -d "$ROOT/.cache/test-install-strip.XXXXXX")
trap 'rm -rf -- "$WORK"' EXIT
CHECKS=0
fail() { echo "test-install-strip: FAIL: $*" >&2; exit 1; }
check() { local what=$1; shift; "$@" || fail "$what"; CHECKS=$((CHECKS + 1)); }
refuses() { # <what> <expected message> <command...>
    local what=$1 want=$2; shift 2
    if "$@" >"$WORK/out" 2>&1; then fail "$what: the installer succeeded"; fi
    check "$what: message" grep -qF -- "$want" "$WORK/out"
}
sha() { sha256sum <"$1" | cut -d' ' -f1; }
has_symtab() { readelf -SW "$1" | grep -q ' \.symtab '; }
no_symtab() { ! has_symtab "$1"; }

REPO="$WORK/repo"
TARGET="$WORK/target"
SYMBOLS="$WORK/symbols"
APPS="$REPO/.cache/boot/android-34/system-apps"
BINS=(raydo raydo-art raydo-mcp raydo-netd raydo-webview)
mkdir -p "$REPO/tools/release" "$REPO/.cache/art/sysroot" "$APPS" \
    "$REPO/crates/raydo-art/guest/java" "$TARGET/release"
cp "$ROOT/tools/release/install.sh" "$REPO/tools/release/"
printf '[workspace.package]\nversion = "0.0.1"\n' >"$REPO/Cargo.toml"
mkdir -p "$REPO/.cache/art/sysroot/system/framework" \
    "$REPO/.cache/art/sysroot/system/fonts" \
    "$REPO/.cache/art/sysroot/bootimg/x86_64"
printf 'dex\0acos-framework-overlay/v7\0' >"$REPO/.cache/art/sysroot/system/framework/framework.jar"
printf 'boot image for android-34 x86_64 built unix:1 from 35 boot classpath jars, format 2\n' \
    >"$REPO/.cache/art/sysroot/bootimg/MANIFEST.txt"
echo font >"$REPO/.cache/art/sysroot/system/fonts/Roboto-Regular.ttf"
echo art >"$REPO/.cache/art/sysroot/bootimg/x86_64/boot.art"
echo oat >"$REPO/.cache/art/sysroot/bootimg/x86_64/boot.oat"
for apk in com.android.webview com.raydo.launcher com.android.settings \
    com.android.permissioncontroller com.android.systemui \
    com.android.wallpaper.livepicker; do
    echo fake >"$APPS/$apk.apk"
done
mkdir -p "$REPO/tools/build"
cat >"$REPO/tools/build/build-webview-provider.sh" <<'FAKE'
#!/bin/sh
while [ $# -gt 0 ]; do [ "$1" = --out ] && echo fake >"$2"; shift; done
FAKE
cat >"$REPO/tools/build/build-apps.sh" <<'FAKE'
#!/bin/sh
out="$(dirname "$0")/../../fixtures/build/apps"
mkdir -p "$out"
for app in $RAYDO_APP_ONLY; do echo fake >"$out/$app.apk"; done
FAKE
chmod +x "$REPO/tools/build"/*.sh
for bin in raydo raydo-mcp raydo-netd raydo-webview; do
    printf '#include <stdio.h>\nint named_symbol(void){return puts("%s");}\nint main(void){return named_symbol()<0;}\n' \
        "$bin" | cc -x c -o "$TARGET/release/$bin" -
done
# This raydo-art records its environment and reports FAKE_BOOT_CACHE.
cc -x c -o "$TARGET/release/raydo-art" - <<'FAKE'
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
extern char **environ;
static int build_image(int argc, char **argv) {
    if (getenv("FAKE_LZ4_FAIL")) return 1;
    const char *out = NULL;
    for (int i = 2; i + 1 < argc; i++)
        if (!strcmp(argv[i], "--out")) out = argv[i + 1];
    if (!out) return 2;
    char path[4096];
    snprintf(path, sizeof path, "%s/x86_64", out);
    mkdir(out, 0755);
    mkdir(path, 0755);
    snprintf(path, sizeof path, "%s/x86_64/boot.art", out);
    FILE *f = fopen(path, "w"); if (!f) return 2; fputs("art", f); fclose(f);
    snprintf(path, sizeof path, "%s/x86_64/boot.oat", out);
    f = fopen(path, "w"); if (!f) return 2; fputs("oat", f); fclose(f);
    snprintf(path, sizeof path, "%s/MANIFEST.txt", out);
    f = fopen(path, "w"); if (!f) return 2;
    fputs("boot image for android-34 x86_64 built unix:1 from 35 boot classpath jars, format 2\n", f);
    fclose(f);
    return 0;
}
static void dump_env(const char *log) {
    if (!log) return;
    FILE *f = fopen(log, "w");
    if (!f) return;
    for (char **e = environ; *e; e++) fprintf(f, "%s\n", *e);
    fclose(f);
}
int main(int argc, char **argv) {
    const char *cache = getenv("FAKE_BOOT_CACHE"), *log = getenv("FAKE_BOOT_LOG");
    if (argc >= 2 && !strcmp(argv[1], "build-image")) return build_image(argc, argv);
    if (argc >= 2 && !strcmp(argv[1], "build-media-shim")) {
        if (getenv("FAKE_MEDIA_FAIL")) { fputs("fake media build failed\n", stderr); return 1; }
        dump_env(getenv("FAKE_MEDIA_LOG"));
        return puts("media shim ready") < 0;
    }
    if (argc < 2 || strcmp(argv[1], "warm-boot-image")) return puts("raydo-art") < 0;
    if (log) {
        FILE *f = fopen(log, "w");
        for (char **e = environ; *e; e++) fprintf(f, "%s\n", *e);
        char current[4096];
        snprintf(current, sizeof current, "%s/../current", getenv("RAYDO_HOME"));
        FILE *c = fopen(strcat(current, "/VERSION"), "r");
        fprintf(f, "current=%s\n", c ? "switched" : "pending");
        fclose(f);
    }
    if (!cache) return 2;
    printf("boot_image: mode=shared-fixed cache=%s dir=/x input=1\n", cache);
    return 0;
}
FAKE
(cd "$TARGET/release" && sha256sum "${BINS[@]}") >"$WORK/before.sha256"
originals_unchanged() { (cd "$TARGET/release" && sha256sum --quiet -c "$WORK/before.sha256"); }

run_install() { # <prefix> [args...]
    local prefix=$1; shift
    RAYDO_NET_PASTA=/nonexistent "$REPO/tools/release/install.sh" \
        --prefix "$prefix" --from-target "$TARGET" "$@"
}

# Default: byte-identical copies, no symbol record.
run_install "$WORK/plain" >/dev/null
for bin in "${BINS[@]}"; do
    check "default install copies $bin unchanged" \
        cmp -s "$TARGET/release/$bin" "$WORK/plain/share/raydo/0.0.1/bin/$bin"
done
check "default manifest has no unstripped lines" \
    test "$(grep -c '^unstripped ' "$WORK/plain/share/raydo/0.0.1/MANIFEST.txt")" = 0

# --strip --symbols-dir, twice: the second run updates in place.
for _ in 1 2; do run_install "$WORK/slim" --strip --symbols-dir "$SYMBOLS" >/dev/null; done
DEST="$WORK/slim/share/raydo/0.0.1"
for bin in "${BINS[@]}"; do
    original="$TARGET/release/$bin"
    archived="$SYMBOLS/$(sha "$original")/$bin"
    check "the original $bin has symbols" has_symtab "$original"
    check "the installed $bin is stripped" no_symtab "$DEST/bin/$bin"
    check "the installed $bin runs" test "$("$DEST/bin/$bin")" = "$bin"
    check "the archived $bin matches its SHA-256" cmp -s "$original" "$archived"
    check "the manifest records $bin" \
        grep -qxF "unstripped $bin sha256 $(sha "$original")" "$DEST/MANIFEST.txt"
done
check "originals are untouched" originals_unchanged
check "the archive holds one file per binary" \
    test "$(find "$SYMBOLS" -type f | wc -l)" = "${#BINS[@]}"
check "no staging directory is left" \
    test -z "$(find "$WORK/slim" -maxdepth 1 -name '.raydo-strip.*')"

# Refusals happen before the install root changes.
refuses "--symbols-dir alone" "--symbols-dir needs --strip" \
    run_install "$WORK/no1" --symbols-dir "$SYMBOLS"
refuses "empty --symbols-dir" "--symbols-dir must not be empty" \
    run_install "$WORK/no1" --strip --symbols-dir ""
refuses "empty --symbols-dir=" "--symbols-dir must not be empty" \
    run_install "$WORK/no1" --strip --symbols-dir=
refuses "symbols inside the install" "must be outside" \
    run_install "$WORK/no1" --strip --symbols-dir "$WORK/no1/share/raydo/symbols"

# A PATH with every tool except strip.
mkdir "$WORK/nostrip"
ln -s /usr/bin/* "$WORK/nostrip/"
rm -f "$WORK/nostrip/strip"
refuses "missing strip" "--strip needs" env PATH="$WORK/nostrip" RAYDO_NET_PASTA=/nonexistent \
    "$REPO/tools/release/install.sh" --prefix "$WORK/no1" --from-target "$TARGET" --strip
check "refused installs create nothing" test ! -e "$WORK/no1/share"

# A failing strip keeps the working install.
installed_before=$(sha "$DEST/bin/raydo")
printf '#!/bin/sh\nexit 1\n' >"$WORK/nostrip/strip"
chmod +x "$WORK/nostrip/strip"
refuses "failing strip" "strip failed on" env PATH="$WORK/nostrip" RAYDO_NET_PASTA=/nonexistent \
    "$REPO/tools/release/install.sh" --prefix "$WORK/slim" --from-target "$TARGET" --strip --force
check "a failed strip keeps the old install" test "$(sha "$DEST/bin/raydo")" = "$installed_before"
check "a failed strip leaves no staging directory" \
    test -z "$(find "$WORK/slim" -maxdepth 1 -name '.raydo-strip.*')"
check "originals are still untouched" originals_unchanged

# A failure after strip cleans the strip directory and the staged install.
FONT="$REPO/.cache/art/sysroot/system/fonts/Roboto-Regular.ttf"
mv "$FONT" "$WORK/font.saved"
refuses "post-strip failure" "the sysroot has no /system/fonts" \
    run_install "$WORK/slim" --strip --force
mv "$WORK/font.saved" "$FONT"
check "a post-strip failure keeps the old install" test "$(sha "$DEST/bin/raydo")" = "$installed_before"
check "a post-strip failure leaves no strip directory" \
    test -z "$(find "$WORK/slim" -maxdepth 1 -name '.raydo-strip.*')"
check "a post-strip failure leaves no staging tree" \
    test -z "$(find "$DEST/.." -maxdepth 1 -name '.0.0.1.staging.*')"

# SIGINT during the fallback swap (mv without --exchange) restores the old install.
mkdir "$WORK/cutbin"
REAL_MV=$(command -v mv)
cat >"$WORK/cutbin/mv" <<MV
#!/bin/sh
for arg in "\$@"; do
    [ "\$arg" = "--exchange" ] && exit 1
done
case " \$* " in
    *".0.0.1.staging."*)
        if [ -n "\${FAKE_MV_INT:-}" ]; then
            kill -INT "\$PPID" 2>/dev/null || true
            exit 1
        fi
        ;;
esac
exec "$REAL_MV" "\$@"
MV
chmod +x "$WORK/cutbin/mv"
printf 'old install marker\n' >"$DEST/marker"
set +e
env PATH="$WORK/cutbin:$PATH" FAKE_MV_INT=1 RAYDO_NET_PASTA=/nonexistent \
    "$REPO/tools/release/install.sh" --prefix "$WORK/slim" --from-target "$TARGET" \
    --strip --force >"$WORK/out" 2>&1
cut_rc=$?
set -e
check "SIGINT during the fallback swap exits non-zero" test "$cut_rc" -ne 0
check "SIGINT during the fallback swap keeps the old install" \
    test "$(cat "$DEST/marker")" = "old install marker"
check "SIGINT during the fallback swap keeps the old binary" \
    test "$(sha "$DEST/bin/raydo")" = "$installed_before"
check "SIGINT during the fallback swap leaves no previous directory" \
    test -z "$(find "$DEST/.." -maxdepth 1 -name '.0.0.1.previous.*')"
check "SIGINT during the fallback swap leaves no staging tree" \
    test -z "$(find "$DEST/.." -maxdepth 1 -name '.0.0.1.staging.*')"
check "SIGINT during the fallback swap leaves no strip directory" \
    test -z "$(find "$WORK/slim" -maxdepth 1 -name '.raydo-strip.*')"
rm -f "$DEST/marker"

# A build that replaces a binary after the first hash: hash, archive and
# installed copy still describe one binary.
cp -r "$TARGET" "$WORK/racing"
mkdir "$WORK/racebin"
cat >"$WORK/racebin/sha256sum" <<RACE
#!/bin/sh
/usr/bin/sha256sum "\$@"
cp "$TARGET/release/raydo-mcp" "$WORK/racing/release/raydo.new"
mv "$WORK/racing/release/raydo.new" "$WORK/racing/release/raydo"
RACE
chmod +x "$WORK/racebin/sha256sum"
PATH="$WORK/racebin:$PATH" RAYDO_NET_PASTA=/nonexistent "$REPO/tools/release/install.sh" \
    --prefix "$WORK/raced" --from-target "$WORK/racing" --strip --symbols-dir "$WORK/raced-symbols" >/dev/null
old_sha=$(sha "$TARGET/release/raydo")
check "the race replaced the build" cmp -s "$WORK/racing/release/raydo" "$TARGET/release/raydo-mcp"
check "the installed binary is the hashed one" \
    test "$("$WORK/raced/share/raydo/0.0.1/bin/raydo")" = raydo
check "the archived symbols are the hashed ones" \
    test "$(sha "$WORK/raced-symbols/$old_sha/raydo")" = "$old_sha"

# The boot-image step: right environment, before the `current` switch.
boot="$WORK/boot"
RAYDO_CACHE_DIR=/a RAYDO_BOOT_IMAGE_CACHE=/b RAYDO_ART_BOOT_IMAGE=lz4 RAYDO_SHARED_BOOT_IMAGE=/c \
    RAYDO_ART_SYSROOT=/d RAYDO_ART_DATA=/e RAYDO_HOME=/f \
    FAKE_BOOT_CACHE=built FAKE_BOOT_LOG="$WORK/boot.env" run_install "$boot" >"$WORK/out" 2>&1
check "a built image is reported" grep -qE '^boot image: built in [0-9]+ ms$' "$WORK/out"
check "the step runs before the current switch" grep -qx 'current=pending' "$WORK/boot.env"
check "RAYDO_HOME is the new version directory" \
    grep -qxF "RAYDO_HOME=$boot/share/raydo/0.0.1" "$WORK/boot.env"
check "the cache and image overrides are cleared" \
    test "$(grep -cE '^RAYDO_(CACHE_DIR|BOOT_IMAGE_CACHE|ART_BOOT_IMAGE|SHARED_BOOT_IMAGE|ART_SYSROOT|ART_DATA)=' \
        "$WORK/boot.env")" = 0
FAKE_BOOT_CACHE=hit run_install "$boot" >"$WORK/out" 2>&1
check "a second install reports a hit" grep -qE '^boot image: hit in [0-9]+ ms$' "$WORK/out"

# A failed or unknown result warns, never claims an image, and still installs.
for cache in "" fallback; do
    rm -rf "$boot"
    if [ -n "$cache" ]; then export FAKE_BOOT_CACHE=$cache; fi
    run_install "$boot" >"$WORK/out" 2>&1
    check "result '$cache' warns" grep -q 'warning: the shared boot image was not built' "$WORK/out"
    check "result '$cache' claims no image" test "$(grep -cE '^boot image: (built|hit) in' "$WORK/out")" = 0
    check "result '$cache' still installs" test "$(readlink "$boot/share/raydo/current")" = 0.0.1
done
unset FAKE_BOOT_CACHE

rm -f "$WORK/boot.env"
FAKE_BOOT_LOG="$WORK/boot.env" run_install "$boot" --no-boot-image >"$WORK/out" 2>&1
check "--no-boot-image skips the step" test ! -e "$WORK/boot.env"
check "--no-boot-image is reported" grep -q '^boot image: not built (--no-boot-image)' "$WORK/out"

# The media bridge is prebuilt with the install root's own cache and env.
RAYDO_CACHE_DIR=/a RAYDO_BOOT_IMAGE_CACHE=/b RAYDO_ART_BOOT_IMAGE=lz4 RAYDO_SHARED_BOOT_IMAGE=/c \
    RAYDO_ART_SYSROOT=/d RAYDO_ART_DATA=/e RAYDO_ART_BUILD_CACHE=/f RAYDO_HOME=/g \
    FAKE_MEDIA_LOG="$WORK/media.env" run_install "$WORK/media" >"$WORK/out" 2>&1
check "a built media bridge is reported" grep -qE '^media bridge: built in [0-9]+ ms$' "$WORK/out"
check "the media step uses the staged version directory" \
    grep -qE "^RAYDO_HOME=$WORK/media/share/raydo/[.]0[.]0[.]1[.]staging[.][0-9]+$" "$WORK/media.env"
check "the media sysroot points into the staged version" \
    grep -qE "^RAYDO_ART_SYSROOT=$WORK/media/share/raydo/[.]0[.]0[.]1[.]staging[.][0-9]+/[.]cache/art/sysroot$" "$WORK/media.env"
check "the media cache and data overrides are cleared" \
    test "$(grep -cE '^RAYDO_(CACHE_DIR|BOOT_IMAGE_CACHE|ART_BOOT_IMAGE|SHARED_BOOT_IMAGE|ART_DATA|ART_BUILD_CACHE)=' \
        "$WORK/media.env")" = 0
FAKE_MEDIA_FAIL=1 run_install "$WORK/media-fail" >"$WORK/out" 2>&1
check "a failed media prebuild warns" \
    grep -q 'warning: the media bridge was not prebuilt; the first media use builds it' "$WORK/out"
check "a failed media prebuild still installs" \
    test "$(readlink "$WORK/media-fail/share/raydo/current")" = 0.0.1
check "a failed media prebuild reports no build" \
    test "$(grep -cE 'media bridge: built in' "$WORK/out")" = 0

# Old LZ4 boot image: rebuild it at install time, and refuse when the rebuild fails.
LZ4_MANIFEST="$REPO/.cache/art/sysroot/bootimg/MANIFEST.txt"
cp "$LZ4_MANIFEST" "$WORK/lz4-manifest.saved"
printf 'boot image for android-34 x86_64 built unix:1 from 35 boot classpath jars\n' >"$LZ4_MANIFEST"
run_install "$WORK/lz4fix" >"$WORK/out" 2>&1
check "an old LZ4 image is rebuilt" grep -qx 'lz4 boot image: rebuilt (format 2)' "$WORK/out"
check "the installed LZ4 image is format 2" \
    grep -qs ', format 2$' "$WORK/lz4fix/share/raydo/0.0.1/.cache/art/sysroot/bootimg/MANIFEST.txt"
printf 'boot image for android-34 x86_64 built unix:1 from 35 boot classpath jars\n' >"$LZ4_MANIFEST"
if FAKE_LZ4_FAIL=1 RAYDO_NET_PASTA=/nonexistent "$REPO/tools/release/install.sh" \
    --prefix "$WORK/lz4bad" --from-target "$TARGET" >"$WORK/out" 2>&1; then
    fail "a failed LZ4 rebuild must refuse the install"
fi
check "a failed LZ4 rebuild is reported" grep -qF 'building the lz4 boot image failed' "$WORK/out"
check "a failed LZ4 rebuild leaves no version" test ! -e "$WORK/lz4bad/share/raydo/0.0.1"
check "a failed LZ4 rebuild leaves no staging tree" \
    test -z "$(find "$WORK/lz4bad/share/raydo" -maxdepth 1 -name '.0.0.1.staging.*' 2>/dev/null)"
cp "$WORK/lz4-manifest.saved" "$LZ4_MANIFEST"

# Framework overlay: an older or stock framework.jar is refused before the swap.
FRAMEWORK_JAR="$REPO/.cache/art/sysroot/system/framework/framework.jar"
cp "$FRAMEWORK_JAR" "$WORK/framework.saved"
printf 'dex\0acos-framework-overlay/v4\0Landroid/graphics/HardwareBitmapOverlay;\0' >"$FRAMEWORK_JAR"
refuses "older framework overlay" "missing framework overlay v7" \
    run_install "$WORK/old-overlay"
check "older overlay leaves no version" test ! -e "$WORK/old-overlay/share/raydo/0.0.1"
printf 'dex\0android/app/Activity;\0' >"$FRAMEWORK_JAR"
refuses "stock framework.jar" "stock framework.jar: missing framework overlay v7" \
    run_install "$WORK/stock-jar"
check "stock jar leaves no version" test ! -e "$WORK/stock-jar/share/raydo/0.0.1"
cp "$WORK/framework.saved" "$FRAMEWORK_JAR"

# Wrapper follows `current` at each start; switching current starts the old version.
SWITCH="$WORK/switch-target/release"
mkdir -p "$SWITCH"
printf '#!/bin/sh\necho raydo:$RAYDO_HOME\n' >"$SWITCH/raydo"
printf '#!/bin/sh\necho raydo-mcp:$RAYDO_HOME\n' >"$SWITCH/raydo-mcp"
printf '#!/bin/sh\necho raydo-netd:$RAYDO_HOME\n' >"$SWITCH/raydo-netd"
printf '#!/bin/sh\necho raydo-webview:$RAYDO_HOME\n' >"$SWITCH/raydo-webview"
cat >"$SWITCH/raydo-art" <<'FAKEART'
#!/bin/sh
if [ "$1" = "build-image" ]; then
    out=
    while [ $# -gt 0 ]; do
        [ "$1" = "--out" ] && out=$2
        shift
    done
    mkdir -p "$out/x86_64"
    echo art >"$out/x86_64/boot.art"
    echo oat >"$out/x86_64/boot.oat"
    echo 'boot image for android-34 x86_64 built unix:1 from 35 boot classpath jars, format 2' >"$out/MANIFEST.txt"
    exit 0
fi
if [ "$1" = "build-media-shim" ]; then
    mkdir -p "$RAYDO_HOME/.cache/art/build-cache/newkey"
    echo cached >"$RAYDO_HOME/.cache/art/build-cache/newkey/libacos_media.so"
    echo 'media shim ready'
    exit 0
fi
if [ "$1" = "warm-boot-image" ]; then
    if [ -n "${FAKE_WARM_SLEEP:-}" ]; then
        touch "$FAKE_WARM_SLEEP"
        sleep 30
    fi
    echo 'boot_image: mode=shared-fixed cache=hit dir=/x input=1'
fi
exit 0
FAKEART
chmod +x "$SWITCH"/*
switch_install() {
    RAYDO_NET_PASTA=/nonexistent "$REPO/tools/release/install.sh" \
        --prefix "$WORK/switch" --from-target "$WORK/switch-target" "$@" >/dev/null
}
switch_install --version 0.0.1
check "wrapper starts 0.0.1" test "$("$WORK/switch/bin/raydo")" = "raydo:$WORK/switch/share/raydo/0.0.1"
switch_install --version 0.0.2
check "wrapper starts 0.0.2 after upgrade" test "$("$WORK/switch/bin/raydo")" = "raydo:$WORK/switch/share/raydo/0.0.2"
mkdir -p "$WORK/switch/share/raydo/0.0.2/.cache/art/build-cache/oldkey"
echo old >"$WORK/switch/share/raydo/0.0.2/.cache/art/build-cache/oldkey/marker"
switch_install --version 0.0.2
check "an in-place update keeps the old version build cache" \
    test "$(cat "$WORK/switch/share/raydo/0.0.2/.cache/art/build-cache/oldkey/marker")" = old
check "an in-place update keeps the new version build cache" \
    test -f "$WORK/switch/share/raydo/0.0.2/.cache/art/build-cache/newkey/libacos_media.so"
check "the old version directory remains" test -x "$WORK/switch/share/raydo/0.0.1/bin/raydo"
ln -s 0.0.1 "$WORK/switch/share/raydo/.current.test"
mv -Tf "$WORK/switch/share/raydo/.current.test" "$WORK/switch/share/raydo/current"
check "switching current starts the old version" test "$("$WORK/switch/bin/raydo")" = "raydo:$WORK/switch/share/raydo/0.0.1"
mkdir -p "$WORK/custom/bin"
printf '#!/bin/sh\necho custom:$RAYDO_HOME\n' >"$WORK/custom/bin/raydo"
chmod +x "$WORK/custom/bin/raydo"
check "an explicit RAYDO_HOME wins" \
    test "$(RAYDO_HOME="$WORK/custom" "$WORK/switch/bin/raydo")" = "custom:$WORK/custom"

echo "test-install-strip: ok ($CHECKS checks)"
