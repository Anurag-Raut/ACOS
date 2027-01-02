#!/usr/bin/env bash
#
# Produce a small, human-readable MCP session transcript against the real
# raydo-mcp binary: initialize, tools/list (truncated), inspect, run-dex.
#
# Usage: crates/raydo-mcp/tests/transcript.sh
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../../.." && pwd)"

MCP_BIN="${RAYDO_MCP_BIN:-$ROOT/target/debug/raydo-mcp}"
[ -x "$MCP_BIN" ] || MCP_BIN="$ROOT/target/release/raydo-mcp"
Raydo="${RAYDO_BIN:-$ROOT/target/release/raydo}"
[ -x "$Raydo" ] || Raydo="$ROOT/target/debug/raydo"

APK="$ROOT/fixtures/build/apps/hello-views.apk"
DEX="$ROOT/fixtures/build/dexprogs/01_hello/classes.dex"

export RAYDO_BIN="$Raydo"
export RAYDO_ALLOWED_ROOTS="$ROOT"
export RAYDO_MCP_QUIET=1

coproc MCP { "$MCP_BIN"; }
mcp_in="${MCP[1]}"
mcp_out="${MCP[0]}"

send() { printf '%s\n' "$1" >&"$mcp_in"; }

# roundtrip <label> <request-json> [truncate-chars]
roundtrip() {
  local label="$1" request="$2" limit="${3:-0}" response count
  echo "--> $label"
  send "$request"
  IFS= read -r response <&"$mcp_out" || true
  if [ "$limit" -gt 0 ] && [ "${#response}" -gt "$limit" ]; then
    count=$(grep -o '"name":"raydo_' <<<"$response" | wc -l || true)
    if [ "$count" -gt 0 ]; then
      echo "<-- ${response:0:$limit}… (truncated; response is ${#response} bytes, $count tools)"
    else
      echo "<-- ${response:0:$limit}… (truncated; response is ${#response} bytes)"
    fi
  else
    echo "<-- $response"
  fi
  echo
}

echo "# Raydo MCP session transcript"
echo
echo "server: $MCP_BIN"
echo "backend: $Raydo"
echo

roundtrip "initialize (protocolVersion 2025-06-18)" \
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"transcript","version":"0"}}}'

send '{"jsonrpc":"2.0","method":"notifications/initialized"}'

roundtrip "tools/list" \
  '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}' 320

roundtrip "tools/call raydo_inspect" \
  "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"raydo_inspect\",\"arguments\":{\"base\":{\"request_id\":\"tr_inspect\"},\"apk\":\"$APK\"}}}" 900

roundtrip "tools/call raydo_run_dex" \
  "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/call\",\"params\":{\"name\":\"raydo_run_dex\",\"arguments\":{\"base\":{\"request_id\":\"tr_rundex\"},\"path\":\"$DEX\",\"main\":\"Main\"}}}" 900

roundtrip "tools/call raydo_verify (unimplemented -> unsupported)" \
  '{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"raydo_verify","arguments":{"base":{"request_id":"tr_verify"},"scenario":"s.yaml","artifacts":"out"}}}' 700

exec {mcp_in}>&-
wait "$MCP_PID" 2>/dev/null || true
