#!/usr/bin/env bash
#
# Fetch and SHA-256-verify the AndroidX Test files that
# fixtures/apps/instrumented-tests/deps.txt names into
# `.cache/maven-androidx-test/` (Google Maven and Maven Central only).
#
# Usage:
#   tools/fetch/fetch-androidx-test-deps.sh               # download missing files, verify all
#   tools/fetch/fetch-androidx-test-deps.sh --verify-only # offline check for the build script
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
LIST="$ROOT/fixtures/apps/instrumented-tests/deps.txt"
CACHE_DIR="$ROOT/.cache/maven-androidx-test"
VERIFY_ONLY="${1:-}"
case "$VERIFY_ONLY" in
    "" | --verify-only) ;;
    *) echo "usage: $0 [--verify-only]" >&2; exit 2 ;;
esac

mkdir -p "$CACHE_DIR"
while read -r sha url; do
    case "$sha" in "#"* | "") continue ;; esac
    path="${url#*/maven2/}"
    file="$CACHE_DIR/${path//\//__}"
    if [ ! -f "$file" ]; then
        if [ -n "$VERIFY_ONLY" ]; then
            echo "fetch-androidx-test-deps: missing ${file##*/}; run tools/fetch/fetch-androidx-test-deps.sh" >&2
            exit 1
        fi
        curl -sSfL --max-time 120 -o "$file.part" "$url"
        mv "$file.part" "$file"
    fi
    if ! echo "$sha  $file" | sha256sum --check --status; then
        echo "fetch-androidx-test-deps: SHA-256 mismatch: $file (remove it and fetch again)" >&2
        exit 1
    fi
done < "$LIST"
echo "fetch-androidx-test-deps: ok ($CACHE_DIR)"
