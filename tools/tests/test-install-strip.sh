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
BINS=(acos acos-art acos-mcp acos-netd acos-webview)
mkdir -p "$REPO/tools/release" "$REPO/.cache/art/sysroot" "$APPS" \
    "$REPO/crates/acos-art/guest/java" "$TARGET/release"
cp "$ROOT/tools/release/install.sh" "$REPO/tools/release/"
printf '[workspace.package]\nversion = "0.0.1"\n' >"$REPO/Cargo.toml"
for apk in com.android.webview com.acos.launcher com.android.settings \
    com.android.permissioncontroller com.android.systemui; do
    echo fake >"$APPS/$apk.apk"
done
for bin in acos acos-mcp acos-netd acos-webview; do
    printf '#include <stdio.h>\nint named_symbol(void){return puts("%s");}\nint main(void){return named_symbol()<0;}\n' \
        "$bin" | cc -x c -o "$TARGET/release/$bin" -
done
# This acos-art records its environment and reports FAKE_BOOT_CACHE.
cc -x c -o "$TARGET/release/acos-art" - <<'FAKE'
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
extern char **environ;
int main(int argc, char **argv) {
    const char *cache = getenv("FAKE_BOOT_CACHE"), *log = getenv("FAKE_BOOT_LOG");
    if (argc < 2 || strcmp(argv[1], "warm-boot-image")) return puts("acos-art") < 0;
    if (log) {
        FILE *f = fopen(log, "w");
        for (char **e = environ; *e; e++) fprintf(f, "%s\n", *e);
        char current[4096];
        snprintf(current, sizeof current, "%s/../current", getenv("ACOS_HOME"));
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
    ACOS_NET_PASTA=/nonexistent "$REPO/tools/release/install.sh" \
        --prefix "$prefix" --from-target "$TARGET" "$@"
}

# Default: byte-identical copies, no symbol record.
run_install "$WORK/plain" >/dev/null
for bin in "${BINS[@]}"; do
    check "default install copies $bin unchanged" \
        cmp -s "$TARGET/release/$bin" "$WORK/plain/share/acos/0.0.1/bin/$bin"
done
check "default manifest has no unstripped lines" \
    test "$(grep -c '^unstripped ' "$WORK/plain/share/acos/0.0.1/MANIFEST.txt")" = 0

# --strip --symbols-dir, twice: the second run updates in place.
for _ in 1 2; do run_install "$WORK/slim" --strip --symbols-dir "$SYMBOLS" >/dev/null; done
DEST="$WORK/slim/share/acos/0.0.1"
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
    test -z "$(find "$WORK/slim" -maxdepth 1 -name '.acos-strip.*')"

# Refusals happen before the install root changes.
refuses "--symbols-dir alone" "--symbols-dir needs --strip" \
    run_install "$WORK/no1" --symbols-dir "$SYMBOLS"
refuses "empty --symbols-dir" "--symbols-dir must not be empty" \
    run_install "$WORK/no1" --strip --symbols-dir ""
refuses "empty --symbols-dir=" "--symbols-dir must not be empty" \
    run_install "$WORK/no1" --strip --symbols-dir=
refuses "symbols inside the install" "must be outside" \
    run_install "$WORK/no1" --strip --symbols-dir "$WORK/no1/share/acos/symbols"

# A PATH with every tool except strip.
mkdir "$WORK/nostrip"
ln -s /usr/bin/* "$WORK/nostrip/"
rm -f "$WORK/nostrip/strip"
refuses "missing strip" "--strip needs" env PATH="$WORK/nostrip" ACOS_NET_PASTA=/nonexistent \
    "$REPO/tools/release/install.sh" --prefix "$WORK/no1" --from-target "$TARGET" --strip
check "refused installs create nothing" test ! -e "$WORK/no1/share"

# A failing strip keeps the working install.
installed_before=$(sha "$DEST/bin/acos")
printf '#!/bin/sh\nexit 1\n' >"$WORK/nostrip/strip"
chmod +x "$WORK/nostrip/strip"
refuses "failing strip" "strip failed on" env PATH="$WORK/nostrip" ACOS_NET_PASTA=/nonexistent \
    "$REPO/tools/release/install.sh" --prefix "$WORK/slim" --from-target "$TARGET" --strip --force
check "a failed strip keeps the old install" test "$(sha "$DEST/bin/acos")" = "$installed_before"
check "a failed strip leaves no staging directory" \
    test -z "$(find "$WORK/slim" -maxdepth 1 -name '.acos-strip.*')"
check "originals are still untouched" originals_unchanged

# A build that replaces a binary after the first hash: hash, archive and
# installed copy still describe one binary.
cp -r "$TARGET" "$WORK/racing"
mkdir "$WORK/racebin"
cat >"$WORK/racebin/sha256sum" <<RACE
#!/bin/sh
/usr/bin/sha256sum "\$@"
cp "$TARGET/release/acos-mcp" "$WORK/racing/release/acos.new"
mv "$WORK/racing/release/acos.new" "$WORK/racing/release/acos"
RACE
chmod +x "$WORK/racebin/sha256sum"
PATH="$WORK/racebin:$PATH" ACOS_NET_PASTA=/nonexistent "$REPO/tools/release/install.sh" \
    --prefix "$WORK/raced" --from-target "$WORK/racing" --strip --symbols-dir "$WORK/raced-symbols" >/dev/null
old_sha=$(sha "$TARGET/release/acos")
check "the race replaced the build" cmp -s "$WORK/racing/release/acos" "$TARGET/release/acos-mcp"
check "the installed binary is the hashed one" \
    test "$("$WORK/raced/share/acos/0.0.1/bin/acos")" = acos
check "the archived symbols are the hashed ones" \
    test "$(sha "$WORK/raced-symbols/$old_sha/acos")" = "$old_sha"

# The boot-image step: right environment, before the `current` switch.
boot="$WORK/boot"
ACOS_CACHE_DIR=/a ACOS_BOOT_IMAGE_CACHE=/b ACOS_ART_BOOT_IMAGE=lz4 ACOS_SHARED_BOOT_IMAGE=/c \
    ACOS_ART_SYSROOT=/d ACOS_ART_DATA=/e ACOS_HOME=/f \
    FAKE_BOOT_CACHE=built FAKE_BOOT_LOG="$WORK/boot.env" run_install "$boot" >"$WORK/out" 2>&1
check "a built image is reported" grep -qE '^boot image: built in [0-9]+ ms$' "$WORK/out"
check "the step runs before the current switch" grep -qx 'current=pending' "$WORK/boot.env"
check "ACOS_HOME is the new version directory" \
    grep -qxF "ACOS_HOME=$boot/share/acos/0.0.1" "$WORK/boot.env"
check "the cache and image overrides are cleared" \
    test "$(grep -cE '^ACOS_(CACHE_DIR|BOOT_IMAGE_CACHE|ART_BOOT_IMAGE|SHARED_BOOT_IMAGE|ART_SYSROOT|ART_DATA)=' \
        "$WORK/boot.env")" = 0
FAKE_BOOT_CACHE=hit run_install "$boot" >"$WORK/out" 2>&1
check "a second install reports a hit" grep -qE '^boot image: hit in [0-9]+ ms$' "$WORK/out"

# A failed or unknown result warns, never claims an image, and still installs.
for cache in "" fallback; do
    rm -rf "$boot"
    if [ -n "$cache" ]; then export FAKE_BOOT_CACHE=$cache; fi
    run_install "$boot" >"$WORK/out" 2>&1
    check "result '$cache' warns" grep -q 'warning: the shared boot image was not built' "$WORK/out"
    check "result '$cache' claims no image" test "$(grep -cE 'built in|hit in' "$WORK/out")" = 0
    check "result '$cache' still installs" test "$(readlink "$boot/share/acos/current")" = 0.0.1
done
unset FAKE_BOOT_CACHE

rm -f "$WORK/boot.env"
FAKE_BOOT_LOG="$WORK/boot.env" run_install "$boot" --no-boot-image >"$WORK/out" 2>&1
check "--no-boot-image skips the step" test ! -e "$WORK/boot.env"
check "--no-boot-image is reported" grep -q '^boot image: not built (--no-boot-image)' "$WORK/out"

echo "test-install-strip: ok ($CHECKS checks)"
