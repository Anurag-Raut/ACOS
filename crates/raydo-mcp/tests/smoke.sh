#!/usr/bin/env bash
#
# Manual MCP conformance smoke test: drives the real raydo-mcp binary with
# printf'd JSON-RPC lines and checks the responses with grep. No jq, no python.
#
# Usage:  crates/raydo-mcp/tests/smoke.sh
# Env:    RAYDO_MCP_BIN (default: target/debug/raydo-mcp, else target/release)
#         RAYDO_BIN     (default: target/release/raydo, else target/debug)
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../../.." && pwd)"

MCP_BIN="${RAYDO_MCP_BIN:-$ROOT/target/debug/raydo-mcp}"
if [ ! -x "$MCP_BIN" ]; then
  MCP_BIN="$ROOT/target/release/raydo-mcp"
fi
if [ ! -x "$MCP_BIN" ]; then
  echo "smoke: raydo-mcp binary not found; run: cargo build -p raydo-mcp" >&2
  exit 1
fi

Raydo="${RAYDO_BIN:-$ROOT/target/release/raydo}"
if [ ! -x "$Raydo" ]; then
  Raydo="$ROOT/target/debug/raydo"
fi
if [ ! -x "$Raydo" ]; then
  echo "smoke: raydo binary not found; run: cargo build --release -p raydo-cli" >&2
  exit 1
fi

export RAYDO_BIN="$Raydo"
export RAYDO_ALLOWED_ROOTS="$ROOT"
export RAYDO_MCP_QUIET=1

APK="$ROOT/fixtures/build/apps/hello-views.apk"
DEX="$ROOT/fixtures/build/dexprogs/01_hello/classes.dex"
if [ ! -f "$APK" ] || [ ! -f "$DEX" ]; then
  echo "smoke: fixtures are missing; run tools/build/build-apps.sh and tools/build/build-fixtures.sh" >&2
  exit 1
fi

responses="$(
  {
    printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"smoke","version":"0"}}}'
    printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/initialized"}'
    printf '%s\n' '{"jsonrpc":"2.0","id":2,"method":"ping","params":{}}'
    printf '%s\n' '{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{}}'
    printf '%s\n' '{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"raydo_capabilities","arguments":{}}}'
    printf '%s\n' "{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"tools/call\",\"params\":{\"name\":\"raydo_inspect\",\"arguments\":{\"base\":{\"request_id\":\"smoke_inspect\"},\"apk\":\"$APK\"}}}"
    printf '%s\n' "{\"jsonrpc\":\"2.0\",\"id\":6,\"method\":\"tools/call\",\"params\":{\"name\":\"raydo_run_dex\",\"arguments\":{\"base\":{\"request_id\":\"smoke_rundex\"},\"path\":\"$DEX\",\"main\":\"Main\"}}}"
  } | "$MCP_BIN"
)"

echo "$responses"

fail=0
check() {
  if ! grep -q "$1" <<<"$responses"; then
    echo "smoke: FAIL missing: $1" >&2
    fail=1
  fi
}

check '"serverInfo":{"name":"raydo-mcp"'
check '"result":{}'
check '"name":"raydo_inspect"'
check '"command":"inspect"'
check '"available":true'
check '"status":"pass"'
check '"fidelity":"static-analysis"'
check '"fidelity":"native-runtime"'
check 'Hello, Raydo!'

if [ "$fail" -ne 0 ]; then
  echo "smoke: FAILED" >&2
  exit 1
fi
echo "smoke: OK"
