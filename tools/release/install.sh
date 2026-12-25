#!/usr/bin/env bash
# Install ACOS into a self-contained prefix (REL1a).
#
#   tools/release/install.sh [--prefix DIR] [--version V] [--from-target DIR] [--force]
#                             [--register-mcp] [--strip [--symbols-dir DIR]]
#                             [--no-boot-image]
#
# The install root is a copy of the checkout's *runtime* trees under
# <prefix>/share/acos/<version>/ with the same relative layout the code already
# uses (`.cache/art/sysroot`, `.cache/boot/android-34`,
# `crates/acos-art/guest/java`), plus the five binaries and — when a pinned one
# is available — the `network` module's `pasta` transport at `libexec/pasta`
# together with its upstream licence and source notice under
# `share/doc/acos/pasta/`. `<prefix>/bin/acos`
# and `<prefix>/bin/acos-mcp` are thin wrappers that export ACOS_HOME and exec
# the versioned binary, so ACOS runs from any directory with no checkout.
#
# Nothing here needs root, downloads anything, or touches the source tree.
#
# The prefix contains files extracted from Google's Android SDK system image.
# They are covered by the Android SDK terms: do not redistribute the prefix.
set -euo pipefail

SELF_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
REPO=$(cd -- "$SELF_DIR/../.." && pwd)

PREFIX=${ACOS_PREFIX:-$HOME/.local}
# The default version is the workspace version (Cargo.toml), so the two cannot drift.
VERSION=$(awk -F'"' '/^\[workspace\.package\]/{w=1} w && /^version *=/{print $2; exit}' "$REPO/Cargo.toml")
FROM_TARGET=
FORCE=0
REGISTER_MCP=0
PASTA=
PROFILE=release
STRIP=0
SYMBOLS_DIR=
BOOT_IMAGE=1

die() {
    printf 'install.sh: %s\n' "$*" >&2
    exit 1
}

usage() {
    cat <<EOF
Usage: $(basename "$0") [options]

Builds (or takes) the ACOS binaries, installs them plus their runtime
assets into <prefix>/share/acos/<version>/, points <prefix>/share/acos/current
at it, and writes <prefix>/bin/{acos,acos-mcp} wrappers that export ACOS_HOME.

Options:
  --prefix DIR       install prefix (default: \$ACOS_PREFIX, else ~/.local)
  --version V        version directory to install into (default: $VERSION)
  --from-target DIR  use DIR/<profile> binaries instead of building
  --profile P        release (default) | debug
  --pasta PATH       install this \`pasta\` binary as the relay's transport
                     (default: \$ACOS_NET_PASTA, then <repo>/libexec/pasta, then
                     \`pasta\` on PATH); without one the network module stays
                     unavailable and the installer prints how to build it
  --force            overwrite an existing version directory built from
                     something else
  --register-mcp     register the installed wrappers with Claude Code (user
                     scope) after installing; default off
  --strip            strip the symbol tables of the installed binaries (default
                     off). The built binaries stay untouched. Panic messages and
                     locations survive; RUST_BACKTRACE and perf lose Rust names
  --symbols-dir DIR  with --strip: keep each unstripped binary as
                     DIR/<sha256>/<name>; MANIFEST.txt records the SHA-256
  --no-boot-image    do not build the shared boot image now (saves ~173 MiB and
                     ~4 s here); the first launch then builds it
  -h, --help         this text

Layout (under <prefix>/share/acos/<version>/):
  bin/acos bin/acos-art bin/acos-mcp bin/acos-netd bin/acos-webview
  libexec/pasta                   the pinned static transport (ADR-0030)
  share/doc/acos/pasta/           pasta GPL-2.0-or-later licence + SOURCE.md (when pasta is shipped)
  .cache/art/sysroot              read-only ART sysroot (the framework)
  .cache/boot/android-34          fonts, overlays, bootclasspath, system-apps
  crates/acos-art/guest/java      guest Java sources (compiled at run time)
  VERSION MANIFEST.txt            what this root contains

Mutable state (data, sessions, sockets, build caches, the shared boot image)
is created on demand under the same root: <prefix>/share/acos/<version>/.cache/.

Do not redistribute the prefix: it contains files extracted from Google's Android
SDK system image, which the Android SDK terms cover (see docs/INSTALL.md).

Uninstall: rm -rf <prefix>/share/acos/<version> <prefix>/bin/acos <prefix>/bin/acos-mcp
(and <prefix>/share/acos if no other version is left).
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        --prefix) PREFIX=$2; shift 2 ;;
        --prefix=*) PREFIX=${1#*=}; shift ;;
        --version) VERSION=$2; shift 2 ;;
        --version=*) VERSION=${1#*=}; shift ;;
        --from-target) FROM_TARGET=$2; shift 2 ;;
        --from-target=*) FROM_TARGET=${1#*=}; shift ;;
        --profile) PROFILE=$2; shift 2 ;;
        --profile=*) PROFILE=${1#*=}; shift ;;
        --pasta) PASTA=$2; shift 2 ;;
        --pasta=*) PASTA=${1#*=}; shift ;;
        --force) FORCE=1; shift ;;
        --register-mcp) REGISTER_MCP=1; shift ;;
        --strip) STRIP=1; shift ;;
        --no-boot-image) BOOT_IMAGE=0; shift ;;
        --symbols-dir) SYMBOLS_DIR=${2-}; [ -n "$SYMBOLS_DIR" ] || die "--symbols-dir must not be empty"; shift 2 ;;
        --symbols-dir=*) SYMBOLS_DIR=${1#*=}; [ -n "$SYMBOLS_DIR" ] || die "--symbols-dir must not be empty"; shift ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown argument: $1 (try --help)" ;;
    esac
done

[ -n "$PREFIX" ] || die "--prefix must not be empty"
[ -n "$VERSION" ] || die "--version must not be empty"
case "$PROFILE" in release|debug) ;; *) die "--profile must be release|debug (got '$PROFILE')" ;; esac
case "$VERSION" in
    */*|.*) die "--version must be a plain directory name (got '$VERSION')" ;;
esac

if [ "$STRIP" -eq 1 ]; then
    command -v strip >/dev/null || die "--strip needs \`strip\` (binutils) on PATH"
elif [ -n "$SYMBOLS_DIR" ]; then
    die "--symbols-dir needs --strip"
fi

SHARE="$PREFIX/share/acos"
FINAL_DEST="$SHARE/$VERSION"
STAGE=
STAGE_INSTALL=
STRIP_DIR=
OLD_BACKUP=
cleanup_install() {
    local rc=$?
    if [ -n "$STAGE_INSTALL" ] && [ -d "$STAGE_INSTALL" ]; then
        rm -rf -- "$STAGE_INSTALL"
    fi
    if [ -n "$STRIP_DIR" ] && [ -d "$STRIP_DIR" ]; then
        rm -rf -- "$STRIP_DIR"
    fi
    if [ -n "$OLD_BACKUP" ] && [ -d "$OLD_BACKUP" ]; then
        if [ ! -e "$FINAL_DEST" ]; then
            mv -- "$OLD_BACKUP" "$FINAL_DEST" || true
        else
            rm -rf -- "$OLD_BACKUP"
        fi
    fi
    return "$rc"
}
trap cleanup_install EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
# acos-netd is the network module's relay supervisor (ADR-0030) and acos-webview
# is the webview module's shared host broker (ADR-0031); clients resolve both as
# siblings of their own executable, so an install without them could never attach
# `network:real` or `webview:real`.
BINS=(acos acos-art acos-mcp acos-netd acos-webview)

# ---------------------------------------------------------------- binaries

if [ -n "$FROM_TARGET" ]; then
    BIN_DIR=$(cd -- "$FROM_TARGET" 2>/dev/null && pwd) ||
        die "--from-target $FROM_TARGET does not exist"
    BIN_DIR="$BIN_DIR/$PROFILE"
    [ -d "$BIN_DIR" ] || die "--from-target $FROM_TARGET has no $PROFILE/ directory"
    printf 'using binaries from %s\n' "$BIN_DIR"
else
    [ -f "$REPO/Cargo.toml" ] || die "no Cargo.toml at $REPO (run from a checkout)"
    command -v cargo >/dev/null || die "cargo is not on PATH"
    TARGET_DIR=${CARGO_TARGET_DIR:-$REPO/target}
    case "$TARGET_DIR" in
        /*) ;;
        *) TARGET_DIR="$REPO/$TARGET_DIR" ;;
    esac
    printf 'building %s binaries (%s)\n' "$PROFILE" "$TARGET_DIR"
    if [ "$PROFILE" = release ]; then
        ( cd "$REPO" && CARGO_TARGET_DIR="$TARGET_DIR" \
            cargo build --release --offline -p acos-cli -p acos-art -p acos-mcp -p acos-netd -p acos-webview )
    else
        ( cd "$REPO" && CARGO_TARGET_DIR="$TARGET_DIR" \
            cargo build --offline -p acos-cli -p acos-art -p acos-mcp -p acos-netd -p acos-webview )
    fi
    BIN_DIR="$TARGET_DIR/$PROFILE"
fi
for bin in "${BINS[@]}"; do
    [ -x "$BIN_DIR/$bin" ] || die "missing $BIN_DIR/$bin"
done

# --strip writes stripped copies to a staging directory before the version
# directory changes. A failure here leaves the build and any existing install as
# they were.
INSTALL_BIN_DIR="$BIN_DIR"
UNSTRIPPED=
if [ "$STRIP" -eq 1 ]; then
    if [ -n "$SYMBOLS_DIR" ]; then
        # --force deletes the version directory, and an install must not carry symbols.
        case "$(realpath -m -- "$SYMBOLS_DIR")/" in
            "$(realpath -m -- "$SHARE")"/*) die "--symbols-dir must be outside $SHARE" ;;
        esac
    fi
    mkdir -p "$PREFIX"
    STRIP_DIR=$(mktemp -d "$PREFIX/.acos-strip.XXXXXX")
    INSTALL_BIN_DIR="$STRIP_DIR"
    for bin in "${BINS[@]}"; do
        # One private copy feeds the hash, the archive and the strip, so a build
        # that replaces the binary meanwhile cannot mix two versions.
        copy="$INSTALL_BIN_DIR/$bin.unstripped"
        cp --reflink=auto -- "$BIN_DIR/$bin" "$copy"
        sha=$(sha256sum <"$copy" | cut -d' ' -f1)
        if [ -n "$SYMBOLS_DIR" ]; then
            archived="$SYMBOLS_DIR/$sha/$bin"
            mkdir -p "$SYMBOLS_DIR/$sha"
            cp --reflink=auto -- "$copy" "$archived.tmp.$$"
            mv -f -- "$archived.tmp.$$" "$archived"
        fi
        strip --strip-all -o "$INSTALL_BIN_DIR/$bin" "$copy" ||
            die "strip failed on $BIN_DIR/$bin"
        UNSTRIPPED+="unstripped $bin sha256 $sha"$'\n'
        printf 'strip %s: %s -> %s bytes (unstripped sha256 %s)\n' "$bin" \
            "$(stat -c '%s' "$copy")" "$(stat -c '%s' "$INSTALL_BIN_DIR/$bin")" "$sha"
        rm -f -- "$copy"
    done
fi

# ------------------------------------------------------------ version dir

if [ -d "$FINAL_DEST" ]; then
    if [ -f "$FINAL_DEST/VERSION" ] && [ "$(cat "$FINAL_DEST/VERSION")" = "$VERSION" ]; then
        printf 'updating existing %s in place (idempotent)\n' "$FINAL_DEST"
    elif [ "$FORCE" -eq 1 ]; then
        printf 'overwriting %s (--force)\n' "$FINAL_DEST"
    else
        die "$FINAL_DEST exists and was not installed for version $VERSION; pass --force to replace it"
    fi
fi
mkdir -p "$PREFIX/bin" "$SHARE"
STAGE="$SHARE/.$VERSION.staging.$$"
STAGE_INSTALL="$STAGE"
rm -rf -- "$STAGE"
DEST="$STAGE"
mkdir -p "$DEST/bin"

# ---------------------------------------------------------------- assets
# The runtime trees are copied from their *resolved* location (a worktree's
# `.cache/art` is a symlink into the main checkout) while symlinks **inside**
# them are preserved: those are the sysroot's own relative links, and some of
# them are already dangling in the source extraction. Afterwards the tree is
# checked for a link that escapes the install root — an installed ACOS must not
# point back into a checkout.
copy_tree() {
    local rel=$1 required=$2
    local src
    src=$(readlink -f -- "$REPO/$rel" 2>/dev/null || true)
    if [ -z "$src" ] || [ ! -e "$src" ]; then
        if [ "$required" -eq 1 ]; then
            die "missing runtime asset $REPO/$rel (run from a checkout that has built it)"
        fi
        printf 'skip (absent) %s\n' "$rel"
        return 0
    fi
    mkdir -p "$DEST/$(dirname -- "$rel")"
    printf 'copy %s (%s)\n' "$rel" "$src"
    rm -rf "$DEST/$rel"
    cp -a --reflink=auto -- "$src" "$DEST/$rel"
}

copy_tree ".cache/art/sysroot" 1
copy_tree ".cache/boot/android-34" 1
copy_tree "crates/acos-art/guest/java" 1
copy_tree "research/art-feasibility/a-dalvikvm/bootclasspath.txt" 0

# ------------------------------------------------ framework overlay v3
FRAMEWORK_JAR="$DEST/.cache/art/sysroot/system/framework/framework.jar"
[ -f "$FRAMEWORK_JAR" ] ||
    die "missing framework.jar at $FRAMEWORK_JAR (the sysroot copy is incomplete)"
if grep -aqF 'acos-framework-overlay/v3' "$FRAMEWORK_JAR"; then
    printf 'framework overlay: v3\n'
elif grep -aqF 'Landroid/graphics/HardwareBitmapOverlay;' "$FRAMEWORK_JAR"; then
    die "$FRAMEWORK_JAR has an older framework overlay: missing framework overlay v3 (TextureView in software windows); run tools/fetch/art-sysroot.sh --force and reinstall"
else
    die "$FRAMEWORK_JAR is the stock framework.jar: missing framework overlay v3 (TextureView in software windows); run tools/fetch/art-sysroot.sh --force and reinstall"
fi

# ------------------------------------------------- the WebView provider APK
# The `webview` module (ADR-0031) installs `com.android.webview` as a system app,
# so the installed tree must *carry* that APK: an installed ACOS has no checkout
# to build it from, and "run build-apps.sh first" is exactly the separate step a
# fresh install must not need. The image build
# (`tools/fetch/extract-bootclasspath.sh`) ships it under `system-apps/`, the copy
# above carries it, and this block is the belt-and-braces: if the source image
# predates that (or the copy lost it), build it into the install root with the
# one build implementation.
PROVIDER_REL=".cache/boot/android-34/system-apps/com.android.webview.apk"
ensure_webview_provider() {
    if [ -f "$DEST/$PROVIDER_REL" ]; then
        printf 'webview provider: %s (%s bytes)\n' "$PROVIDER_REL" \
            "$(stat -c '%s' "$DEST/$PROVIDER_REL")"
        return 0
    fi
    printf 'webview provider: missing from the image, building it into the install\n'
    [ -x "$REPO/tools/build/build-webview-provider.sh" ] ||
        die "the image has no $PROVIDER_REL and $REPO/tools/build/build-webview-provider.sh is missing"
    mkdir -p "$DEST/$(dirname -- "$PROVIDER_REL")"
    "$REPO/tools/build/build-webview-provider.sh" --out "$DEST/$PROVIDER_REL" ||
        die "building the WebView provider into $DEST failed"
    [ -f "$DEST/$PROVIDER_REL" ] ||
        die "the WebView provider build produced no APK at $DEST/$PROVIDER_REL"
    printf 'webview provider: %s (%s bytes, built at install)\n' "$PROVIDER_REL" \
        "$(stat -c '%s' "$DEST/$PROVIDER_REL")"
}
ensure_webview_provider

# ------------------------------------------------- system-app APKs (v0.6.0)
# System-app modules (`system.launcher`, `system.settings`, `system.permissions`,
# `system.notifications`) resolve their guest APKs from `$ACOS_HOME/.cache/boot/
# android-34/system-apps/<pkg>.apk` first, mirroring the WebView provider above.
# An installed prefix has no checkout `fixtures/build/apps/`, so stage all four
# into `$DEST/.cache/boot/android-34/system-apps/` (building any missing ones
# once with `tools/build/build-apps.sh`) and fail closed if any is absent.
SYSTEM_APPS_DIR_REL=".cache/boot/android-34/system-apps"
SYSTEM_APP_SPECS=(
    "launcher:com.acos.launcher.apk"
    "settings:com.android.settings.apk"
    "permissioncontroller:com.android.permissioncontroller.apk"
    "systemui:com.android.systemui.apk"
)
ensure_system_apps() {
    local spec src_name pkg_apk dst_rel src
    local -a missing_dest=()
    local -a missing_build=()

    for spec in "${SYSTEM_APP_SPECS[@]}"; do
        src_name=${spec%%:*}
        pkg_apk=${spec#*:}
        dst_rel="$SYSTEM_APPS_DIR_REL/$pkg_apk"
        if [ -f "$DEST/$dst_rel" ]; then
            printf 'system app: %s (%s bytes)\n' "$dst_rel" \
                "$(stat -c '%s' "$DEST/$dst_rel")"
            continue
        fi
        missing_dest+=("$spec")
        src=$(readlink -f -- "$REPO/fixtures/build/apps/${src_name}.apk" 2>/dev/null || true)
        if [ -z "$src" ] || [ ! -f "$src" ]; then
            missing_build+=("$src_name")
        fi
    done

    if [ "${#missing_dest[@]}" -eq 0 ]; then
        return 0
    fi

    if [ "${#missing_build[@]}" -gt 0 ]; then
        printf 'system apps: building missing fixtures (%s)\n' "${missing_build[*]}"
        [ -x "$REPO/tools/build/build-apps.sh" ] ||
            die "missing system-app APKs (${missing_build[*]}) and $REPO/tools/build/build-apps.sh is missing"
        ACOS_APP_ONLY="${missing_build[*]}" "$REPO/tools/build/build-apps.sh" ||
            die "building system-app APKs (${missing_build[*]}) failed"
    fi

    mkdir -p "$DEST/$SYSTEM_APPS_DIR_REL"
    for spec in "${missing_dest[@]}"; do
        src_name=${spec%%:*}
        pkg_apk=${spec#*:}
        dst_rel="$SYSTEM_APPS_DIR_REL/$pkg_apk"
        src=$(readlink -f -- "$REPO/fixtures/build/apps/${src_name}.apk" 2>/dev/null || true)
        [ -n "$src" ] && [ -f "$src" ] ||
            die "system app $src_name APK still missing at $REPO/fixtures/build/apps/${src_name}.apk after build"
        install -m 0644 -- "$src" "$DEST/$dst_rel" ||
            die "failed to stage $src -> $DEST/$dst_rel"
        [ -f "$DEST/$dst_rel" ] ||
            die "staged system app missing at $DEST/$dst_rel"
        printf 'system app: %s (%s bytes, staged from %s)\n' "$dst_rel" \
            "$(stat -c '%s' "$DEST/$dst_rel")" "$src"
    done
}
ensure_system_apps

# ------------------------------------------------- ADR-0030's transport (pasta)
# The `network` module's `real` profile runs the session's traffic through one
# static `pasta` per host. It is *pinned*: `research/spike-net/artifacts/
# passt-build.txt` records the source tag, the build command, the licence and the
# binary's sha256, and the relay reports the tag it found next to the expected
# one.
#
# The install must be self-contained (an installed ACOS has no checkout to find
# a binary in), so this block copies the pinned binary to the one location
# `acos doctor`, the relay supervisor and the scenario runners all read:
# `<install root>/libexec/pasta` (see crates/acos-netd-ctl/src/pasta.rs).
# Nothing is downloaded: with no pinned binary on the host the installer prints
# the exact recipe and the install stays honest (`pasta: missing`, and
# `needs_env: [pasta]` scenarios are skipped rather than faked).
PASTA_REL="libexec/pasta"
PASTA_DOC_REL="share/doc/acos/pasta"
PASTA_RECORD="$REPO/research/spike-net/artifacts/passt-build.txt"
PASTA_URL="https://passt.top/passt"
PASTA_TAG=$(awk '/^pasta /{print $2; exit}' "$PASTA_RECORD" 2>/dev/null || true)
PASTA_SHA=$(awk '/^sha256:/{print $2; exit}' "$PASTA_RECORD" 2>/dev/null || true)
PASTA_COMMIT=$(awk '/^commit:/{sub(/^commit:[[:space:]]*/, ""); print; exit}' "$PASTA_RECORD" 2>/dev/null || true)
PASTA_BUILD=$(awk '/^build:/{sub(/^build:[[:space:]]*/, ""); print; exit}' "$PASTA_RECORD" 2>/dev/null || true)
PASTA_GCC=$(awk '/^gcc:/{sub(/^gcc:[[:space:]]*/, ""); print; exit}' "$PASTA_RECORD" 2>/dev/null || true)
PASTA_TAG=${PASTA_TAG:-2026_10_02.cba3570}
PASTA_COMMIT=${PASTA_COMMIT:-"cba357068dc586e7540971eb40bb56c5e62c4de1 (2026-09-28)"}
PASTA_BUILD=${PASTA_BUILD:-"make clean && make static -j8 VERSION=$PASTA_TAG"}
PASTA_LICENSE_DIR="$REPO/tools/release/licenses/pasta"

pasta_recipe() {
    cat <<EOF
  build it (pinned tag $PASTA_TAG, sha256 $PASTA_SHA):
      git clone --depth 1 -b $PASTA_TAG $PASTA_URL pasta-src
      make -C pasta-src static VERSION=$PASTA_TAG
      $0 --prefix $PREFIX --pasta pasta-src/pasta
  ...or drop it at <repo>/libexec/pasta and re-run this installer.
  \`acos doctor\` reports \`pasta: missing\` until then, and scenarios that
  declare \`needs_env: [pasta]\` are skipped (the default network profile is
  off, so nothing else is affected).
EOF
}

pasta_source() {
    if [ -n "$PASTA" ]; then printf '%s\n' "$PASTA"; return 0; fi
    if [ -n "${ACOS_NET_PASTA:-}" ]; then printf '%s\n' "$ACOS_NET_PASTA"; return 0; fi
    local cand
    for cand in "$REPO/libexec/pasta" "$REPO/.cache/spike-net/bin/pasta"; do
        [ -f "$cand" ] && { printf '%s\n' "$cand"; return 0; }
    done
    if command -v pasta >/dev/null 2>&1; then command -v pasta; return 0; fi
    return 1
}

find_pasta_licence() {
    local name=$1 src_real=$2
    local src_dir cand
    src_dir=$(dirname -- "$src_real")
    for cand in \
        "$src_dir/LICENSES/$name" \
        "$src_dir/../LICENSES/$name" \
        "$PASTA_LICENSE_DIR/$name"; do
        [ -f "$cand" ] && { printf '%s\n' "$cand"; return 0; }
    done
    return 1
}

install_pasta() {
    local src src_real sha version size gpl_src bsd_src doc_dir
    if ! src=$(pasta_source); then
        printf 'pasta: not found on this host; the network module stays unavailable\n'
        pasta_recipe
        return 0
    fi
    [ -f "$src" ] || { printf 'pasta: %s is not a file; skipping\n' "$src"; pasta_recipe; return 0; }
    sha=$(sha256sum -- "$src" | cut -d' ' -f1)
    version=$("$src" --version 2>/dev/null | head -1 | awk '{print $NF}') || version=
    if [ -n "$PASTA_SHA" ] && [ "$sha" != "$PASTA_SHA" ]; then
        printf 'pasta: %s is %s (version %s), not the pinned build (%s);\n' \
            "$src" "$sha" "${version:-unknown}" "$PASTA_SHA"
        printf 'pasta: NOT installing it — the relay would run an unmeasured transport.\n'
        pasta_recipe
        return 0
    fi
    if [ -n "$PASTA_TAG" ] && [ -n "$version" ] && [ "$version" != "$PASTA_TAG" ]; then
        printf 'pasta: %s reports version %s, expected the pinned tag %s; skipping\n' \
            "$src" "$version" "$PASTA_TAG"
        pasta_recipe
        return 0
    fi
    src_real=$(readlink -f -- "$src" 2>/dev/null || printf '%s' "$src")
    gpl_src=$(find_pasta_licence "GPL-2.0-or-later.txt" "$src_real") ||
        die "cannot ship GPL-2.0-or-later libexec/pasta without its licence text (expected LICENSES/GPL-2.0-or-later.txt or $PASTA_LICENSE_DIR/GPL-2.0-or-later.txt)"
    size=$(stat -L -c '%s' "$src")
    mkdir -p "$DEST/$(dirname -- "$PASTA_REL")"
    install -m 0755 -- "$src" "$DEST/$PASTA_REL"
    doc_dir="$DEST/$PASTA_DOC_REL"
    mkdir -p "$doc_dir"
    install -m 0644 -- "$gpl_src" "$doc_dir/COPYING"
    if bsd_src=$(find_pasta_licence "BSD-3-Clause.txt" "$src_real"); then
        install -m 0644 -- "$bsd_src" "$doc_dir/BSD-3-Clause.txt"
    fi
    cat >"$doc_dir/SOURCE.md" <<EOF
# pasta — third-party binary licence and corresponding source notice

This ACOS installation contains the unmodified upstream \`pasta\` static binary at
\`$PASTA_REL\` for the optional \`network:real\` module (ADR-0030). \`pasta\` is a
separate standalone executable invoked by \`acos-netd\` and is never linked into
any ACOS binary (ACOS itself is licensed under Apache-2.0).

## Provenance and build

- **Project:** passt / pasta (Plug A Simple Socket Transport)
- **Upstream repository:** $PASTA_URL
- **Pinned release tag:** \`$PASTA_TAG\`
- **Upstream commit:** \`$PASTA_COMMIT\`
- **Upstream modifications:** none (unmodified upstream source at tag \`$PASTA_TAG\`)
- **Installed binary:** \`$PASTA_REL\`
- **Binary size:** $size bytes
- **Binary SHA-256:** \`$sha\`
- **Build command:** \`$PASTA_BUILD\`${PASTA_GCC:+
- **Reference build compiler:** \`$PASTA_GCC\`}

Reproduce from upstream source:

\`\`\`bash
git clone --depth 1 -b $PASTA_TAG $PASTA_URL pasta-src
make -C pasta-src static VERSION=$PASTA_TAG
\`\`\`

## Licences

- **GNU General Public License, version 2 or later (\`GPL-2.0-or-later\`):**
  full verbatim upstream licence text installed alongside this notice at
  \`$PASTA_DOC_REL/COPYING\` (upstream \`LICENSES/GPL-2.0-or-later.txt\`).
- **BSD-3-Clause** (bundled compat/siphash components in upstream passt):
  installed alongside this notice at \`$PASTA_DOC_REL/BSD-3-Clause.txt\` when
  present (upstream \`LICENSES/BSD-3-Clause.txt\`).

## Corresponding source

The complete, unmodified corresponding source code for this \`pasta\` binary is
publicly available from the upstream passt project:

- **Repository:** $PASTA_URL
- **Tag:** \`$PASTA_TAG\`
- **Commit:** \`$PASTA_COMMIT\`

The ACOS project does not distribute \`pasta\` binaries. The installer copied this
file from the machine that ran it. This notice is not a written offer from the
ACOS project or its contributors. If you redistribute this binary, you must meet
the source conditions in section 3 of the GNU General Public License, version 2,
for example by including the source code from the commit above.
EOF
    chmod 0644 "$doc_dir/SOURCE.md"
    printf 'pasta: %s (%s bytes, version %s, sha256 %s) -> %s\n' \
        "$src" "$size" "${version:-unknown}" "$sha" "$PASTA_REL"
    printf 'pasta docs: %s/COPYING, %s/SOURCE.md\n' "$PASTA_DOC_REL" "$PASTA_DOC_REL"
}
install_pasta
# Fail closed if the copy still points outside the install root.
escaped=$(find "$DEST" -type l 2>/dev/null | while read -r link; do
    target=$(readlink -f -- "$link" 2>/dev/null || true)
    [ -n "$target" ] || continue # already dangling in the source tree
    case "$target" in
        "$DEST"/*) ;;
        *) printf '%s -> %s\n' "$link" "$target" ;;
    esac
done)
[ -z "$escaped" ] || die "the copied tree has symlinks outside $DEST:
$escaped"

for bin in "${BINS[@]}"; do
    install -m 0755 "$INSTALL_BIN_DIR/$bin" "$DEST/bin/$bin"
done

# ------------------------------------------------------- LZ4 boot image
LZ4_LINE="not checked"
ensure_lz4_boot_image() {
    local sysroot="$DEST/.cache/art/sysroot"
    local bootimg="$sysroot/bootimg"
    local manifest="$bootimg/MANIFEST.txt"
    local log="$DEST/.lz4-build.log"
    if [ -f "$manifest" ] && grep -qs ', format 2$' "$manifest" \
        && [ -f "$bootimg/x86_64/boot.art" ] && [ -f "$bootimg/x86_64/boot.oat" ] \
        && [ ! "$sysroot/system/framework/framework.jar" -nt "$bootimg/x86_64/boot.art" ]; then
        LZ4_LINE="present (format 2)"
        return 0
    fi
    printf 'lz4 boot image: rebuilding\n'
    mkdir -p "$bootimg"
    if ! env -u ACOS_CACHE_DIR -u ACOS_BOOT_IMAGE_CACHE -u ACOS_ART_BOOT_IMAGE \
        -u ACOS_SHARED_BOOT_IMAGE -u ACOS_ART_DATA \
        ACOS_HOME="$DEST" ACOS_ART_SYSROOT="$sysroot" \
        "$DEST/bin/acos-art" build-image --out "$bootimg" --force >"$log" 2>&1; then
        tail -20 "$log" >&2 || true
        rm -f -- "$log"
        die "building the lz4 boot image failed"
    fi
    rm -f -- "$log"
    if [ ! -f "$manifest" ] || ! grep -qs ', format 2$' "$manifest" \
        || [ ! -f "$bootimg/x86_64/boot.art" ] || [ ! -f "$bootimg/x86_64/boot.oat" ]; then
        die "the lz4 boot image at $bootimg did not produce format 2"
    fi
    LZ4_LINE="rebuilt (format 2)"
}
ensure_lz4_boot_image
printf 'lz4 boot image: %s\n' "$LZ4_LINE"

# ------------------------------------------------------ media bridge shim
# The first audio/media call compiles `libacos_media.so` with the NDK clang.
# Build it here so the first media use does not pay that compile; a missing
# NDK or a failed compile only warns and leaves the first use to build it.
MEDIA_LINE="not built (see the warning above); the first media use builds it"
prebuild_media_bridge() {
    local started log="$DEST/.media-shim-build.log"
    started=$(date +%s%3N)
    if env -u ACOS_CACHE_DIR -u ACOS_BOOT_IMAGE_CACHE -u ACOS_ART_BOOT_IMAGE \
        -u ACOS_SHARED_BOOT_IMAGE -u ACOS_ART_DATA -u ACOS_ART_BUILD_CACHE \
        ACOS_HOME="$DEST" ACOS_ART_SYSROOT="$DEST/.cache/art/sysroot" \
        "$DEST/bin/acos-art" build-media-shim >"$log" 2>&1; then
        rm -f -- "$log"
        MEDIA_LINE="built in $(($(date +%s%3N) - started)) ms"
        return 0
    fi
    tail -20 "$log" >&2 || true
    rm -f -- "$log"
    printf 'install.sh: warning: the media bridge was not prebuilt; the first media use builds it\n' >&2
}
prebuild_media_bridge
printf 'media bridge: %s\n' "$MEDIA_LINE"

# --------------------------------------------------- software GL (GLSHIP)
# The guest's software GL provider (ANGLE on SwiftShader) is part of the sysroot
# the copy above already carried (`<root>/.cache/art/sysroot/gles/<provider>/`),
# so an install is GL-capable with no extra step. Report it, and fail closed if
# the manifest it ships is unreadable: `acos doctor` verifies the bytes on every
# launch, so a half-copied provider must not look installed.
GLES_LINE="none"
GLES_DIR="$DEST/.cache/art/sysroot/gles/angle-swiftshader"
if [ -f "$GLES_DIR/manifest.json" ]; then
    GLES_LINE=$(python3 - "$GLES_DIR/manifest.json" <<'GLESMANIFEST'
import json, sys
m = json.load(open(sys.argv[1]))
total = sum(f["size"] for f in m["files"])
print(f'{m["provider"]} | {m["version"]} | {m["licence"]} | {total // (1024 * 1024)} MiB staged')
GLESMANIFEST
    ) || die "$GLES_DIR/manifest.json is not a provider manifest (the sysroot copy is broken)"
else
    printf 'gles: no provider in the sysroot (software GL off; apps run exactly as before)\n'
fi

# ------------------------------------------------------------- metadata

MANIFEST_ROOTS=()
for d in bin libexec share .cache/art/sysroot .cache/boot/android-34 crates/acos-art/guest/java; do
    [ -e "$DEST/$d" ] && MANIFEST_ROOTS+=("$d")
done

printf '%s\n' "$VERSION" >"$DEST/VERSION"
{
    printf 'ACOS %s\n' "$VERSION"
    printf 'installed %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    printf 'source %s\n' "${FROM_TARGET:-$BIN_DIR}"
    printf 'gles %s\n' "$GLES_LINE"
    printf '%s' "$UNSTRIPPED"
    printf 'assets:\n'
    ( cd "$DEST" && find "${MANIFEST_ROOTS[@]}" -type f -print | LC_ALL=C sort )
} >"$DEST/MANIFEST.txt"

for rel in "$PROVIDER_REL" \
    "$SYSTEM_APPS_DIR_REL/com.acos.launcher.apk" \
    "$SYSTEM_APPS_DIR_REL/com.android.settings.apk" \
    "$SYSTEM_APPS_DIR_REL/com.android.permissioncontroller.apk" \
    "$SYSTEM_APPS_DIR_REL/com.android.systemui.apk"; do
    grep -Fxq "$rel" "$DEST/MANIFEST.txt" ||
        die "installed MANIFEST.txt is missing required system app $rel"
done

# ------------------------------------------------------------ swap
# Everything above stayed in a hidden staging tree; a kill before this point
# leaves the old version untouched. The swap is atomic when mv supports it.
preserve_mutable_cache() {
    local old="$1" new="$2" entry name sub sname cached cname
    [ -d "$old/.cache" ] || return 0
    mkdir -p "$new/.cache/art"
    for entry in "$old/.cache"/* "$old/.cache"/.[!.]*; do
        [ -e "$entry" ] || continue
        name=$(basename -- "$entry")
        case "$name" in
            art)
                [ -d "$entry" ] || continue
                for sub in "$entry"/* "$entry"/.[!.]*; do
                    [ -e "$sub" ] || continue
                    sname=$(basename -- "$sub")
                    [ "$sname" = sysroot ] && continue
                    if [ ! -e "$new/.cache/art/$sname" ]; then
                        mv -- "$sub" "$new/.cache/art/$sname"
                    elif [ "$sname" = build-cache ] && [ -d "$sub" ]; then
                        mkdir -p "$new/.cache/art/$sname"
                        for cached in "$sub"/*; do
                            [ -e "$cached" ] || continue
                            cname=$(basename -- "$cached")
                            if [ ! -e "$new/.cache/art/$sname/$cname" ]; then
                                mv -- "$cached" "$new/.cache/art/$sname/$cname"
                            fi
                        done
                    fi
                done
                ;;
            boot) ;;
            *)
                if [ ! -e "$new/.cache/$name" ]; then
                    mv -- "$entry" "$new/.cache/$name"
                fi
                ;;
        esac
    done
}
if [ -e "$FINAL_DEST" ]; then
    if mv -T --exchange -- "$STAGE" "$FINAL_DEST" 2>/dev/null; then
        OLD_BACKUP="$STAGE"
    else
        OLD_BACKUP="$SHARE/.$VERSION.previous.$$"
        rm -rf -- "$OLD_BACKUP"
        mv -- "$FINAL_DEST" "$OLD_BACKUP" ||
            die "cannot move the existing $FINAL_DEST aside"
        if ! mv -T -- "$STAGE" "$FINAL_DEST"; then
            mv -- "$OLD_BACKUP" "$FINAL_DEST" || true
            OLD_BACKUP=
            die "cannot move the staged install into $FINAL_DEST"
        fi
    fi
    STAGE_INSTALL=
    DEST="$FINAL_DEST"
    preserve_mutable_cache "$OLD_BACKUP" "$DEST"
else
    if ! mv -T -- "$STAGE" "$FINAL_DEST"; then
        die "cannot move the staged install into $FINAL_DEST"
    fi
    STAGE_INSTALL=
    DEST="$FINAL_DEST"
    OLD_BACKUP=
fi
if [ -n "$OLD_BACKUP" ]; then
    rm -rf -- "$OLD_BACKUP"
    OLD_BACKUP=
fi

# ------------------------------------------------------------ boot image
# Built here with this Host's own sysroot, never shipped: the cache key holds
# file mtimes. The variables that move the image or select another one are
# cleared, so the entry lands where a launch of this install looks.
BOOT_LINE="not built (--no-boot-image); the first launch builds it"
warm_boot_image() {
    local started out cache
    started=$(date +%s%3N)
    if out=$(env -u ACOS_CACHE_DIR -u ACOS_BOOT_IMAGE_CACHE -u ACOS_ART_BOOT_IMAGE \
        -u ACOS_SHARED_BOOT_IMAGE -u ACOS_ART_SYSROOT -u ACOS_ART_DATA \
        ACOS_HOME="$DEST" "$DEST/bin/acos-art" warm-boot-image); then
        cache=$(sed -n 's/^boot_image: mode=shared-fixed cache=\(built\|hit\) .*/\1/p' <<<"$out")
        if [ -n "$cache" ]; then
            BOOT_LINE="$cache in $(($(date +%s%3N) - started)) ms"
            return 0
        fi
    fi
    BOOT_LINE="not built (see the warning above); the first launch builds it"
    printf 'install.sh: warning: the shared boot image was not built; the first launch builds it\n' >&2
}
if [ "$BOOT_IMAGE" -eq 1 ]; then warm_boot_image; fi
printf 'boot image: %s\n' "$BOOT_LINE"

# -------------------------------------------------------------- wrappers
# ACOS_HOME resolves to the versioned root named by `current` at each start;
# an explicit ACOS_HOME wins, and a running process keeps its resolved path.
write_wrapper() {
    local name=$1 target="$SHARE/current"
    local path="$PREFIX/bin/$name"
    local tmp="$PREFIX/bin/.$name.tmp.$$"
    {
        printf '#!/bin/sh\n'
        printf '# ACOS %s launcher (generated by tools/release/install.sh).\n' "$VERSION"
        printf '# ACOS_HOME defaults to the version named by current at each start.\n'
        printf 'if [ -z "${ACOS_HOME:-}" ]; then\n'
        printf '    if [ -d "%s" ]; then\n' "$target"
        printf '        ACOS_HOME=$(cd -P -- "%s" && pwd) || ACOS_HOME="%s"\n' "$target" "$DEST"
        printf '    else\n'
        printf '        ACOS_HOME="%s"\n' "$DEST"
        printf '    fi\n'
        printf 'fi\n'
        printf 'export ACOS_HOME\n'
        printf 'exec "$ACOS_HOME/bin/%s" "$@"\n' "$name"
    } >"$tmp"
    chmod 0755 "$tmp"
    mv -f -- "$tmp" "$path"
    printf 'wrote %s\n' "$path"
}
write_wrapper acos
write_wrapper acos-mcp

ln -s "$VERSION" "$SHARE/.current.tmp.$$"
mv -Tf -- "$SHARE/.current.tmp.$$" "$SHARE/current"

# -------------------------------------------------------------- next steps
if [ "$REGISTER_MCP" -eq 1 ]; then
    printf '\nregistering the MCP server (user scope)\n'
    "$SELF_DIR/register-mcp.sh" --prefix "$PREFIX"
fi

# ------------------------------------------------------------------ report
SIZE=$(du -sh "$DEST" | cut -f1)
FILES=$(grep -c '^bin/\|^libexec/\|^share/\|^\.cache/\|^crates/' "$DEST/MANIFEST.txt" || true)
cat <<EOF

installed ACOS $VERSION
  root    $DEST
  size    $SIZE ($FILES files listed in MANIFEST.txt)
  current $SHARE/current -> $VERSION
  wrapper $PREFIX/bin/acos, $PREFIX/bin/acos-mcp
  gles    $GLES_LINE
  lz4     $LZ4_LINE
  media   $MEDIA_LINE
  boot    $BOOT_LINE

Next steps
  1. preflight:   $PREFIX/bin/acos doctor   (the network line reads "pasta: <version>" or missing)
  2. try it:      $PREFIX/bin/acos inspect app.apk
  3. run:         $PREFIX/bin/acos launch app.apk --engine art --json
  4. real network (optional): the network module's real profile needs the
     pinned pasta; this installer put it at $DEST/libexec/pasta when one was
     available (see docs/INSTALL.md, "The network module's pasta")
  5. MCP (Claude Code, user scope):
       $PREFIX/bin/acos-mcp is registered by:
       tools/release/register-mcp.sh --prefix $PREFIX
     (or re-run this installer with --register-mcp; --dry-run prints the command)
EOF
