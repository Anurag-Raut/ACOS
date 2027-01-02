#!/usr/bin/env bash
# Register the Raydo MCP server with coding agents.
#
#   tools/release/register-mcp.sh [--prefix DIR] [--scope user|local|project]
#                                 [--raydo-bin PATH] [--raydo-mcp-bin PATH]
#                                 [--allowed-roots PATH[:PATH...]] [--dry-run]
#
# What it does:
#   * `claude mcp add` (Claude Code) with the Raydo binaries and the roots an
#     agent may read APKs/scenarios from;
#   * prints the equivalent `mcpServers` JSON for every other MCP client.
#
# Which binaries: an installed Raydo wins. When `<prefix>/bin/raydo` and
# `<prefix>/bin/raydo-mcp` both exist (default prefix: $RAYDO_PREFIX, else
# ~/.local; or --prefix) they are registered, because those wrappers export
# RAYDO_HOME pinned to the versioned install root, so the server and every `raydo`
# it spawns read the installed tree from any directory. Only when no install is
# present does it fall back to `<checkout>/target/release/*` (then PATH).
#
# Why RAYDO_ALLOWED_ROOTS defaults to $HOME: the server refuses every path
# argument that does not resolve under an allowed root (`UNSAFE_PATH`). An agent
# working in a *different* repository (for example ~/Projects/refapp) has to pass
# that repo's APK and scenario paths, so a single project root is not enough.
# $HOME covers every repository the user owns; narrow it with --allowed-roots if
# the host holds code that should stay out of reach.
#
# The script never registers anything without `--dry-run` being absent, and it
# never edits files.
set -euo pipefail

scope=user
prefix="${RAYDO_PREFIX:-$HOME/.local}"
raydo_bin=""
raydo_mcp_bin=""
allowed_roots="${RAYDO_ALLOWED_ROOTS:-$HOME}"
dry_run=0
artifacts_dir=""
bin_source=""

usage() {
  sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'
  exit "${1:-0}"
}

while [ $# -gt 0 ]; do
  case "$1" in
    --prefix) prefix=${2:?}; shift 2 ;;
    --prefix=*) prefix=${1#*=}; shift ;;
    --scope) scope=${2:?}; shift 2 ;;
    --raydo-bin) raydo_bin=${2:?}; shift 2 ;;
    --raydo-mcp-bin) raydo_mcp_bin=${2:?}; shift 2 ;;
    --allowed-roots) allowed_roots=${2:?}; shift 2 ;;
    --artifacts-dir) artifacts_dir=${2:?}; shift 2 ;;
    --dry-run) dry_run=1; shift ;;
    -h|--help) usage 0 ;;
    *) echo "register-mcp.sh: unknown argument $1" >&2; usage 2 ;;
  esac
done

case "$scope" in user|local|project) ;; *) echo "register-mcp.sh: --scope must be user, local or project" >&2; exit 2 ;; esac

# Locate the binaries. Order: explicit flag, then an installed Raydo (both
# wrappers present under <prefix>/bin), then $RAYDO_BIN/$RAYDO_MCP_BIN, then this
# script's checkout, then PATH.
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
if [ -z "$raydo_bin" ] && [ -z "$raydo_mcp_bin" ] \
   && [ -x "$prefix/bin/raydo" ] && [ -x "$prefix/bin/raydo-mcp" ]; then
  raydo_bin=$prefix/bin/raydo
  raydo_mcp_bin=$prefix/bin/raydo-mcp
  bin_source="installed ($prefix)"
fi
if [ -z "$raydo_bin" ]; then
  if [ -n "${RAYDO_BIN:-}" ]; then raydo_bin=$RAYDO_BIN; bin_source="RAYDO_BIN"
  elif [ -x "$here/target/release/raydo" ]; then raydo_bin=$here/target/release/raydo; bin_source="checkout target/release"
  elif command -v raydo >/dev/null 2>&1; then raydo_bin=$(command -v raydo); bin_source="PATH"
  else echo "register-mcp.sh: cannot find the raydo binary (pass --raydo-bin)" >&2; exit 2; fi
fi
if [ -z "$raydo_mcp_bin" ]; then
  if [ -n "${RAYDO_MCP_BIN:-}" ]; then raydo_mcp_bin=$RAYDO_MCP_BIN
  elif [ -x "$here/target/release/raydo-mcp" ]; then raydo_mcp_bin=$here/target/release/raydo-mcp
  elif command -v raydo-mcp >/dev/null 2>&1; then raydo_mcp_bin=$(command -v raydo-mcp)
  else echo "register-mcp.sh: cannot find the raydo-mcp binary (pass --raydo-mcp-bin)" >&2; exit 2; fi
fi
for bin in "$raydo_bin" "$raydo_mcp_bin"; do
  [ -x "$bin" ] || { echo "register-mcp.sh: $bin is not executable" >&2; exit 2; }
  # A relative path would break the moment the client starts the server from
  # another directory, so resolve it now.
  bin=$(cd -- "$(dirname -- "$bin")" && pwd)/$(basename -- "$bin")
done
raydo_bin=$(cd -- "$(dirname -- "$raydo_bin")" && pwd)/$(basename -- "$raydo_bin")
raydo_mcp_bin=$(cd -- "$(dirname -- "$raydo_mcp_bin")" && pwd)/$(basename -- "$raydo_mcp_bin")

# The artifacts directory must exist before the server starts: it is added to
# the allowed roots, and a missing root cannot be canonicalised.
[ -n "$artifacts_dir" ] || artifacts_dir="$HOME/.acos-mcp-artifacts"
mkdir -p "$artifacts_dir"

echo "binaries  : ${bin_source:-explicit}"
echo "raydo      : $raydo_bin"
echo "raydo-mcp  : $raydo_mcp_bin"
echo "roots     : $allowed_roots"
echo "artifacts : $artifacts_dir"
echo "scope     : $scope"
echo

cmd=(claude mcp add --scope "$scope" raydo
     --env "RAYDO_BIN=$raydo_bin"
     --env "RAYDO_ALLOWED_ROOTS=$allowed_roots"
     --env "RAYDO_ARTIFACTS_DIR=$artifacts_dir"
     -- "$raydo_mcp_bin")

if [ "$dry_run" = 1 ]; then
  printf 'dry run: '
  printf '%q ' "${cmd[@]}"
  printf '\n\n'
elif command -v claude >/dev/null 2>&1; then
  # Idempotent: drop any previous `raydo` entry at this scope first, so a re-run
  # either repairs stale paths or is a no-op for an identical registration.
  claude mcp remove --scope "$scope" raydo >/dev/null 2>&1 || true
  "${cmd[@]}"
  echo
  echo "registered; check with: claude mcp list"
  echo
else
  echo "claude CLI not found: not registered. Run this by hand when it is installed:" >&2
  printf '  '
  printf '%q ' "${cmd[@]}"
  printf '\n\n'
fi

cat <<JSON
Other MCP clients (Claude Desktop, Cursor, Cline, Continue, Zed, ...) accept an
mcpServers entry like this:

{
  "mcpServers": {
    "raydo": {
      "command": "$raydo_mcp_bin",
      "args": [],
      "env": {
        "RAYDO_BIN": "$raydo_bin",
        "RAYDO_ALLOWED_ROOTS": "$allowed_roots",
        "RAYDO_ARTIFACTS_DIR": "$artifacts_dir"
      }
    }
  }
}

Then ask the agent to call raydo_help (or read the resource raydo://guide) before
its first Raydo call: it returns the whole agent guide.
JSON
