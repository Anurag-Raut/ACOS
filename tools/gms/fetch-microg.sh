#!/usr/bin/env bash
#
# Fetch the pinned official microG Services (com.google.android.gms) and
# microG Companion/FakeStore (com.android.vending) release APKs into the private
# host cache. Nothing is committed to Git.
#
# Release: https://github.com/microg/GmsCore/releases/tag/v0.3.18.252432
# Signer:  microG's published release certificate (NOGAPPS Project):
#          SHA-256 9bd06727e62796c0130eb6dab39b73157451582cbd138e86c468acc395d14165
#
# The release tag, asset names, package names, versions, SHA-256 digests,
# LICENSE digest and signer fingerprint are pinned. Downloads are staged and
# validated in full (signer, package, version, digest) before any file is
# published to the cache. On any failure the existing cache is left untouched.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
if [ -n "${RAYDO_CACHE:-}" ]; then
    CACHE_ROOT="$RAYDO_CACHE/.cache/microg"
else
    CACHE_ROOT="$ROOT/.cache/microg"
fi

RELEASE_TAG="v0.3.18.252432"
SIGNER_SHA256="9bd06727e62796c0130eb6dab39b73157451582cbd138e86c468acc395d14165"
LICENSE_SHA256="0d542e0c8804e39aa7f37eb00da5a762149dc682d7829451287e11b938e94594"
# package|versionCode|versionName|asset filename|sha256
ASSETS=(
    "com.google.android.gms|252432036|0.3.18.252432|com.google.android.gms-252432036.apk|1094fa60ace2367ac52bd08d1bd4f33fa8144ba930e355121b28234b8ebbf382"
    "com.android.vending|84022636|0.3.18.40226|com.android.vending-84022636.apk|3f1bde2f72bca746fbb53b61a32c2a85fcb026f886ee96d6fe9a05de9a6c6d5b"
)

# Mirrors exist for offline tests only; every pinned value above is still
# enforced, so an unexpected mirror cannot publish unverified files.
RELEASE_BASE_URL="${MICROG_RELEASE_BASE_URL:-https://github.com/microg/GmsCore/releases/download/$RELEASE_TAG}"
RAW_BASE_URL="${MICROG_RAW_BASE_URL:-https://raw.githubusercontent.com/microg/GmsCore/$RELEASE_TAG}"

fail() {
    echo "fetch-microg: error: $*" >&2
    exit 1
}

command -v curl >/dev/null || fail "curl is required"
command -v python3 >/dev/null || fail "python3 is required"
command -v sha256sum >/dev/null || fail "sha256sum is required"

SDK="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
[ -n "$SDK" ] || fail "ANDROID_HOME or ANDROID_SDK_ROOT is required"
[ -d "$SDK" ] || fail "Android SDK directory not found: $SDK"
BUILD_TOOLS_VERSION="${BUILD_TOOLS_VERSION:-35.0.0}"
BUILD_TOOLS="$SDK/build-tools/$BUILD_TOOLS_VERSION"

APKSIGNER="$(command -v apksigner || true)"
if [ -z "$APKSIGNER" ]; then
    APKSIGNER="$BUILD_TOOLS/apksigner"
fi
[ -x "$APKSIGNER" ] || fail "apksigner not found on PATH or at $BUILD_TOOLS/apksigner"

AAPT2="$(command -v aapt2 || true)"
if [ -z "$AAPT2" ]; then
    AAPT2="$BUILD_TOOLS/aapt2"
fi
[ -x "$AAPT2" ] || fail "aapt2 not found on PATH or at $BUILD_TOOLS/aapt2"

PARENT="$(dirname "$CACHE_ROOT")"
mkdir -p "$PARENT"
WORK="$(mktemp -d "$PARENT/.microg-fetch.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

for spec in "${ASSETS[@]}"; do
    IFS='|' read -r package version_code version_name name expected_sha <<<"$spec"
    echo "download: $RELEASE_TAG $name"
    curl -fsSL --retry 3 "$RELEASE_BASE_URL/$name" -o "$WORK/$name" || \
        fail "download failed: $name ($RELEASE_TAG); the release pair is incomplete"

    certs="$("$APKSIGNER" verify --print-certs "$WORK/$name" 2>&1)" || \
        fail "$name failed apksigner verification"
    signer_count="$(printf '%s\n' "$certs" | grep -c '^Signer #[0-9][0-9]* certificate DN:' || true)"
    [ "$signer_count" = "1" ] || \
        fail "$name has $signer_count signers, expected exactly one microG release signer"
    actual_signer="$(printf '%s\n' "$certs" | sed -n 's/^Signer #1 certificate SHA-256 digest: //p' | head -1 | tr 'A-F' 'a-f')"
    [ "$actual_signer" = "$SIGNER_SHA256" ] || \
        fail "$name signer SHA-256 is '$actual_signer', expected microG release fingerprint $SIGNER_SHA256"

    if ! validation="$(python3 - "$AAPT2" "$WORK/$name" "$package" "$version_code" "$version_name" 2>&1 <<'PY'
import re
import subprocess
import sys

aapt2, apk, package, version_code, version_name = sys.argv[1:]
out = subprocess.check_output([aapt2, "dump", "badging", apk], text=True)
first = out.splitlines()[0] if out else ""
fields = dict(re.findall(r"([A-Za-z0-9_]+)='([^']*)'", first))
if fields.get("name") != package:
    sys.exit(f"package name is '{fields.get('name')}', expected '{package}'")
if fields.get("versionCode") != version_code:
    sys.exit(f"versionCode is '{fields.get('versionCode')}', expected '{version_code}'")
if fields.get("versionName") != version_name:
    sys.exit(f"versionName is '{fields.get('versionName')}', expected '{version_name}'")
PY
)"; then
        fail "$name manifest mismatch: $validation"
    fi

    actual_sha="$(sha256sum "$WORK/$name" | awk '{print $1}')"
    [ "$actual_sha" = "$expected_sha" ] || \
        fail "$name SHA-256 is '$actual_sha', expected pinned digest $expected_sha"
done

curl -fsSL --retry 3 "$RAW_BASE_URL/LICENSE" -o "$WORK/LICENSE" || \
    fail "download failed: LICENSE ($RELEASE_TAG)"
actual_license_sha="$(sha256sum "$WORK/LICENSE" | awk '{print $1}')"
[ "$actual_license_sha" = "$LICENSE_SHA256" ] || \
    fail "LICENSE SHA-256 is '$actual_license_sha', expected pinned digest $LICENSE_SHA256"

cat > "$WORK/NOTICE" <<EOF
microG Services (GmsCore) and microG Companion (FakeStore) $RELEASE_TAG

Copyright 2013-2025 microG Project Team

These unmodified official release APKs are downloaded by tools/gms/fetch-microg.sh
from https://github.com/microg/GmsCore/releases/tag/$RELEASE_TAG and are licensed under the
Apache License, Version 2.0 (see LICENSE in this directory). They are not part of
the Raydo repository and are not redistributed by Raydo.
EOF

# Everything is verified. Publish each file by an atomic rename on the cache
# filesystem only after all checks have passed.
mkdir -p "$CACHE_ROOT"
for spec in "${ASSETS[@]}"; do
    IFS='|' read -r package version_code version_name name expected_sha <<<"$spec"
    mv -f "$WORK/$name" "$CACHE_ROOT/$name"
done
mv -f "$WORK/LICENSE" "$CACHE_ROOT/LICENSE"
mv -f "$WORK/NOTICE" "$CACHE_ROOT/NOTICE"

echo "release: $RELEASE_TAG"
echo "versions:"
for spec in "${ASSETS[@]}"; do
    IFS='|' read -r package version_code version_name name expected_sha <<<"$spec"
    sha="$(sha256sum "$CACHE_ROOT/$name" | awk '{print $1}')"
    echo "  $package versionCode=$version_code versionName=$version_name apk=$CACHE_ROOT/$name sha256=$sha signer=$SIGNER_SHA256"
done
