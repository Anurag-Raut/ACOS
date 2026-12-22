#!/usr/bin/env bash
#
# Private-data guard for the public source tree.
#
# Fails when a tracked file outside tools/verify/public-exclude.txt holds a
# personal home path, an email address, or a listed private name (in its text
# or in its path). Hits print as file:line only, never the matched text.
#
# The private names are not in the repository: that would publish them. Put one
# name per line (case-insensitive, `#` starts a comment) in the first of
#   $ACOS_PRIVATE_NAMES, <checkout>/.cache/private-names.txt,
#   <main checkout>/.cache/private-names.txt
# Without that file the name check does not run, and the script says so.
#
# Usage: tools/verify/check-private.sh      (exit 0 = clean, 1 = hits listed)
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

HOME_PATH='/(home|Users)/(?!(user|you|agent|u|x|replaced|somebody|recents|pushed|index)\b)[A-Za-z0-9_.-]+'
EMAIL='[A-Za-z0-9._%+-]+@(?!([A-Za-z0-9-]+\.)*example\.)([A-Za-z0-9-]+\.)+(?!(so|service|js|example|invalid|test|minigbm)\b)[A-Za-z]{2,}'

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
git ls-files -z | sort -z > "$tmp/all"
git ls-files -z -ci -X tools/verify/public-exclude.txt | sort -z > "$tmp/excluded"
comm -z -23 "$tmp/all" "$tmp/excluded" > "$tmp/public"
[ -s "$tmp/public" ] || { echo "check-private: no tracked files to check" >&2; exit 1; }

fail=0
scan() {
    local label="$1" rc=0
    shift
    xargs -0 grep -HnZ "$@" -- < "$tmp/public" > "$tmp/hits" 2> "$tmp/errors" || rc=$?
    if [ -s "$tmp/errors" ] || { [ "$rc" -ne 0 ] && [ "$rc" -ne 123 ]; }; then
        cat "$tmp/errors" >&2
        echo "check-private: the $label scan did not complete" >&2
        exit 1
    fi
    if [ -s "$tmp/hits" ]; then
        tr '\0' ':' < "$tmp/hits" | sed -nE "s/^(.*[^0-9:]):([0-9]+):.*/check-private: $label: \1:\2/p" | sort -u >&2
        fail=1
    fi
}

scan "home path" -aoP "$HOME_PATH"
grep -zvxF THIRD_PARTY_NOTICES.md "$tmp/public" > "$tmp/no-notices"
mv "$tmp/public" "$tmp/full"
mv "$tmp/no-notices" "$tmp/public"
scan "email address" -IoP "$EMAIL"
mv "$tmp/full" "$tmp/public"

names=""
for f in "${ACOS_PRIVATE_NAMES:-}" .cache/private-names.txt "$(bash tools/dev/main-root.sh)/.cache/private-names.txt"; do
    if [ -n "$f" ] && [ -f "$f" ]; then names="$f"; break; fi
done
if [ -n "$names" ]; then
    { grep -vE '^[[:space:]]*(#|$)' "$names" || true; } > "$tmp/names"
    [ -s "$tmp/names" ] || { echo "check-private: $names lists no names" >&2; exit 1; }
    scan "private name" -aoiFf "$tmp/names"
    if tr '\0' '\n' < "$tmp/public" | grep -iFf "$tmp/names" > "$tmp/paths"; then
        sed 's/^/check-private: private name in a path: /' "$tmp/paths" >&2
        fail=1
    fi
else
    echo "check-private: WARNING: PRIVATE NAMES WERE NOT CHECKED: no .cache/private-names.txt (see $0)" >&2
fi

[ "$fail" = 0 ] && echo "check-private: ok"
exit "$fail"
