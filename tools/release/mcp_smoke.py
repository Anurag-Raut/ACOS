#!/usr/bin/env python3
"""Drive a *installed* `raydo-mcp` over MCP stdio and check the agent loop.

This is the REL1c release smoke test: it talks to the server exactly as an MCP
client would (newline-delimited JSON-RPC 2.0 on stdin/stdout), from an empty
directory outside any checkout, and proves that the installed server drives a
real session and a real scenario:

    initialize -> tools/list -> raydo_help
    -> raydo_launch (APK) -> raydo_observe_tree ("0", "Increment")
    -> raydo_tap Increment -> raydo_observe_tree ("1")
    -> raydo_destroy
    -> raydo_verify (optional scenario) -> verdict.json pass

Every request and response frame is printed as one JSON line (so a run can be
recorded verbatim), followed by one `{"check": ...}` line per assertion and a
final `{"smoke": "ok"|"fail", ...}` line. Exit status is 0 only when every check
passed: a non-pass envelope or a missing node is a failure, never a skip.

Usage:
  tools/release/mcp_smoke.py --mcp-bin <prefix>/bin/raydo-mcp \\
      --apk /path/to/counter.apk \\
      [--scenario /path/to/refapp-home.yaml --scenario-apk /path/to/refapp.apk \\
       --artifacts /path/to/rel1c-artifacts] [--timeout 600]

The session engine (in-process Rust VM vs a running `raydo serve --engine art`
daemon) is whatever the server's environment selects (`RAYDO_SESSION_DAEMON`,
`RAYDO_SESSION_SOCKET`), so the same client covers both.
"""

from __future__ import annotations

import argparse
import json
import os
import select
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

PROTOCOL_VERSION = "2025-03-26"

TAB_WAIT_SECONDS = 20

FULL_MODE_TOOLS = {
    "raydo_action",
    "raydo_annotations",
    "raydo_capabilities",
    "raydo_destroy",
    "raydo_doctor",
    "raydo_files",
    "raydo_help",
    "raydo_inspect",
    "raydo_key",
    "raydo_launch",
    "raydo_logs",
    "raydo_net",
    "raydo_observe",
    "raydo_observe_tree",
    "raydo_record",
    "raydo_reset",
    "raydo_run",
    "raydo_run_dex",
    "raydo_service_ctl",
    "raydo_services",
    "raydo_status",
    "raydo_swipe",
    "raydo_tap",
    "raydo_test",
    "raydo_text",
    "raydo_verify",
}


class SmokeError(Exception):
    pass


def reply_names_search_field(target, content_desc):
    """When the reply names a node, it must be the search field (no other field)."""
    node = target.get("node")
    return not node or node.get("content_desc") == content_desc


def typed_reply_is_honest(target, query):
    """The reply to `raydo_text` either echoes the typed text, or -- when the engine
    masks the field as a password -- carries `text_masked` and the exact count.
    Either is honest; a masked reply never proves the query by itself, so the
    flow's proof is the query in the next tree (checked separately)."""
    if target.get("text") == query:
        return True
    return target.get("text_masked") is True and target.get("chars") == len(query)


def emit(obj):
    sys.stdout.write(json.dumps(obj, sort_keys=True) + "\n")
    sys.stdout.flush()


class Mcp:
    """A minimal blocking MCP stdio client (no third-party packages)."""

    def __init__(self, bin_path: Path, env: dict[str, str]):
        self.next_id = 1
        self.buf = b""
        self.called: set[str] = set()
        self.proc = subprocess.Popen(
            [str(bin_path)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=sys.stderr,
            env=env,
            bufsize=0,
        )

    def send(self, frame: dict):
        emit({"dir": "send", "frame": frame})
        data = (json.dumps(frame) + "\n").encode()
        assert self.proc.stdin is not None
        self.proc.stdin.write(data)
        self.proc.stdin.flush()

    def _read_one(self, deadline: float) -> dict:
        assert self.proc.stdout is not None
        while b"\n" not in self.buf:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise SmokeError("timeout waiting for a server frame")
            ready, _, _ = select.select([self.proc.stdout], [], [], remaining)
            if not ready:
                raise SmokeError("timeout waiting for a server frame")
            chunk = os.read(self.proc.stdout.fileno(), 1 << 20)
            if not chunk:
                code = self.proc.poll()
                raise SmokeError(f"server closed stdout (exit {code})")
            self.buf += chunk
        line, self.buf = self.buf.split(b"\n", 1)
        line = line.strip()
        if not line:
            return self._read_one(deadline)
        try:
            frame = json.loads(line)
        except json.JSONDecodeError as e:
            raise SmokeError(f"server wrote a non-JSON line: {line[:200]!r} ({e})")
        emit({"dir": "recv", "frame": frame})
        return frame

    def request(self, method: str, params: dict | None = None, timeout: float = 120.0) -> dict:
        rid = self.next_id
        self.next_id += 1
        frame = {"jsonrpc": "2.0", "id": rid, "method": method}
        if params is not None:
            frame["params"] = params
        self.send(frame)
        deadline = time.monotonic() + timeout
        while True:
            reply = self._read_one(deadline)
            if reply.get("id") == rid:
                if "error" in reply:
                    raise SmokeError(f"{method} returned JSON-RPC error: {reply['error']}")
                return reply["result"]

    def notify(self, method: str, params: dict | None = None):
        frame = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            frame["params"] = params
        self.send(frame)

    def call_tool(self, name: str, arguments: dict, timeout: float = 120.0) -> dict:
        self.called.add(name)
        return self.request(
            "tools/call", {"name": name, "arguments": arguments}, timeout=timeout
        )

    def close(self):
        try:
            if self.proc.stdin:
                self.proc.stdin.close()
        except OSError:
            pass
        try:
            self.proc.wait(timeout=30)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait()


def guide_text(result: dict) -> str:
    guide = result.get("guide") or ""
    if guide:
        return guide
    path = result.get("guide_path")
    if not path:
        return ""
    try:
        return Path(path).read_text(encoding="utf-8", errors="replace")
    except OSError:
        return ""


def envelope(result: dict) -> dict:
    """The Raydo envelope carried as the tool result's first text item."""
    content = result.get("content") or []
    if not content or content[0].get("type") != "text":
        raise SmokeError(f"tool result has no text envelope: {result}")
    try:
        return json.loads(content[0]["text"])
    except json.JSONDecodeError as e:
        raise SmokeError(f"tool text is not JSON ({e}): {content[0]['text'][:200]!r}")


def check(name: str, ok: bool, detail=None):
    emit({"check": name, "ok": bool(ok), "detail": detail})
    if not ok:
        raise SmokeError(f"check failed: {name} ({detail})")


def node_texts(value, out: list[str]):
    if isinstance(value, dict):
        for key, item in value.items():
            if key == "text" and isinstance(item, str):
                out.append(item)
            else:
                node_texts(item, out)
    elif isinstance(value, list):
        for item in value:
            node_texts(item, out)


def tree_texts(env: dict) -> list[str]:
    out: list[str] = []
    node_texts(env.get("result", {}), out)
    return out


def named_texts(env: dict) -> list[str]:
    """Every **name** the tree reports: node `text`, else its `content_desc`.

    This is the platform's accessible-name composition, i.e. what an agent reads
    off a node and what `raydo_tap {"text": ...}` resolves (see
    docs/AGENT_GUIDE.md). React Native pressables are text-less `ViewGroup`s whose
    whole name is the content description, so a tab bar is only visible here.
    """
    out: list[str] = []

    def walk(value):
        if isinstance(value, dict):
            if "text" in value or "content_desc" in value:
                name = value.get("text") or value.get("content_desc") or ""
                if name:
                    out.append(name)
                for key in ("children",):
                    walk(value.get(key))
                return
            for item in value.values():
                walk(item)
        elif isinstance(value, list):
            for item in value:
                walk(item)

    walk(env.get("result", {}))
    return out


def content_desc_nodes(env: dict, needle: str) -> list[dict]:
    """Every node whose `content_desc` contains `needle` (visible ones first).

    The *name* an agent reads is the platform's accessible name: a node's text,
    else its content description. A React Native `TextInput` is the awkward case
    -- its `text` is the placeholder it draws -- so the field is only reachable
    by its explicit `content_desc` ("Search the dictionary"). This helper
    reads that field so the smoke can tap by the value the tree reports instead
    of hard-coding a label.
    """
    found: list[dict] = []

    def walk(value):
        if isinstance(value, dict):
            if "content_desc" in value or "class" in value:
                desc = value.get("content_desc") or ""
                if needle.lower() in desc.lower():
                    found.append(value)
                for item in value.get("children") or []:
                    walk(item)
                return
            for item in value.values():
                walk(item)
        elif isinstance(value, list):
            for item in value:
                walk(item)

    walk(env.get("result", {}))
    found.sort(key=lambda node: node.get("visible") is not True)
    return found


def clickable_texts(env: dict) -> list[str]:
    """Texts of nodes the user can actually tap (visible and clickable)."""
    nodes: list[dict] = []

    def walk(value):
        if isinstance(value, dict):
            if "clickable" in value and "text" in value:
                nodes.append(value)
            for item in value.values():
                walk(item)
        elif isinstance(value, list):
            for item in value:
                walk(item)

    walk(env.get("result", {}))
    seen: list[str] = []
    for node in nodes:
        text = (node.get("text") or "").strip()
        if (
            text
            and node.get("clickable") is True
            and node.get("visible") is True
            and text not in seen
        ):
            seen.append(text)
    return seen


def node_center(env: dict, text: str):
    """Centre of the first tree node whose text matches, from its bounds."""
    found = []

    def walk(value):
        if isinstance(value, dict):
            if value.get("text") == text and value.get("bounds"):
                found.append(value)
            for item in value.values():
                walk(item)
        elif isinstance(value, list):
            for item in value:
                walk(item)

    walk(env.get("result", {}))
    for node in found:
        raw = node.get("visible_bounds") or node.get("bounds")
        try:
            left, rest = raw.split("][")
            x1, y1 = left.lstrip("[").split(",")
            x2, y2 = rest.rstrip("]").split(",")
            x = (int(x1) + int(x2)) // 2
            y = (int(y1) + int(y2)) // 2
            if int(x2) > int(x1) and int(y2) > int(y1):
                return x, y
        except (AttributeError, ValueError):
            continue
    return None


def png_ihdr(data: bytes):
    """(width, height) from a PNG's IHDR, or None when the bytes are not a PNG."""
    if len(data) < 33 or data[:8] != b"\x89PNG\r\n\x1a\n":
        return None
    if data[12:16] != b"IHDR":
        return None
    width = int.from_bytes(data[16:20], "big")
    height = int.from_bytes(data[20:24], "big")
    return width, height


def check_screenshot(env: dict, result: dict, args):
    """FB2b: `raydo_observe_tree {"screenshot": true}` gives a real, bounded PNG."""
    import base64

    shot = (env.get("result") or {}).get("screenshot")
    check(
        "observe_tree_screenshot_status",
        env.get("status") == "pass" and isinstance(shot, dict),
        {"status": env.get("status"), "screenshot": shot, "error": env.get("error")},
    )
    raw_path = shot.get("path") or ""
    path = Path(raw_path)
    check(
        "screenshot_path_absolute_and_exists",
        bool(raw_path) and path.is_absolute() and path.is_file(),
        {"path": raw_path, "exists": path.is_file()},
    )
    size = path.stat().st_size
    check(
        "screenshot_bytes_under_1MB",
        0 < size < 1024 * 1024,
        {"bytes": size, "reported": shot.get("bytes")},
    )
    data = path.read_bytes()
    ihdr = png_ihdr(data)
    check(
        "screenshot_is_a_png",
        ihdr is not None and shot.get("format") == "png",
        {"format": shot.get("format"), "ihdr": ihdr, "magic": data[:8].hex()},
    )
    display_size = shot.get("display_size") or []
    origin = shot.get("display_origin")
    width, height = ihdr
    check(
        "screenshot_geometry",
        display_size == [1080, 2400]
        and isinstance(origin, list)
        and len(origin) == 2
        and all(isinstance(v, int) for v in origin)
        and width == shot.get("width")
        and height == shot.get("height")
        and 0 < width <= 2400
        and 0 < height <= 2400,
        {
            "ihdr": ihdr,
            "reported": [shot.get("width"), shot.get("height")],
            "display_size": display_size,
            "display_origin": origin,
        },
    )

    content = result.get("content") or []
    images = [b for b in content if b.get("type") == "image"]
    links = [b for b in content if b.get("type") == "resource_link"]
    # The envelope itself is the first text block; the preview's own line is the
    # one that names the lossless file.
    notes = [
        b.get("text", "")
        for b in content
        if b.get("type") == "text" and "lossless file:" in b.get("text", "")
    ]
    note = notes[0] if notes else ""
    check(
        "screenshot_inline_preview_present",
        len(images) == 1 and images[0].get("mimeType") == "image/png",
        {"images": len(images), "mime": [i.get("mimeType") for i in images]},
    )
    preview_bytes = base64.b64decode(images[0]["data"])
    max_bytes = int(os.environ.get("RAYDO_MCP_MAX_IMAGE_BYTES", 512 * 1024))
    max_side = int(os.environ.get("RAYDO_MCP_PREVIEW_MAX_SIDE", 1280))
    preview_ihdr = png_ihdr(preview_bytes)
    check(
        "screenshot_inline_preview_bounded",
        preview_ihdr is not None
        and len(preview_bytes) <= max_bytes
        and max(preview_ihdr) <= max_side,
        {
            "bytes": len(preview_bytes),
            "max_bytes": max_bytes,
            "ihdr": preview_ihdr,
            "max_side": max_side,
        },
    )
    check(
        "screenshot_preview_names_the_lossless_file",
        bool(note)
        and raw_path in note
        and (not links or any(raw_path in link.get("uri", "") for link in links)),
        {"note": note, "links": links},
    )
    emit(
        {
            "screenshot_evidence": {
                "path": raw_path,
                "bytes": size,
                "ihdr": ihdr,
                "display_size": display_size,
                "display_origin": origin,
                "preview_bytes": len(preview_bytes),
                "preview_ihdr": preview_ihdr,
            }
        }
    )


def destroy_and_check(client: "Mcp", sid: str, args):
    destroyed = envelope(
        client.call_tool("raydo_destroy", {"session_id": sid}, timeout=args.timeout)
    )
    check(
        "raydo_destroy",
        destroyed.get("status") == "pass"
        and destroyed.get("result", {}).get("destroyed") is True,
        {"status": destroyed.get("status"), "result": destroyed.get("result")},
    )
    gone = envelope(
        client.call_tool("raydo_status", {"session_id": sid}, timeout=args.timeout)
    )
    check(
        "status_after_destroy",
        gone.get("status") != "pass"
        and (gone.get("error") or {}).get("code")
        in {"SESSION_NOT_FOUND", "UNSUPPORTED_BACKEND"},
        {
            "status": gone.get("status"),
            "code": (gone.get("error") or {}).get("code"),
        },
    )


def full_work_root() -> Path:
    roots = os.environ.get("RAYDO_ALLOWED_ROOTS")
    if roots:
        for raw in roots.split(os.pathsep):
            candidate = Path(raw)
            if candidate.is_dir():
                return candidate
    return Path.cwd()


def full_prelaunch(client: "Mcp", args, apk: Path, dex: Path,
                   test_app_apk: Path, test_apk: Path):
    caps = envelope(client.call_tool("raydo_capabilities", {}))
    check(
        "raydo_capabilities",
        caps.get("status") == "pass" and isinstance(caps.get("result"), dict),
        {"status": caps.get("status"), "error": caps.get("error")},
    )
    doctor = envelope(
        client.call_tool("raydo_doctor", {"base": {}}, timeout=args.timeout)
    )
    doctor_result = doctor.get("result") or {}
    check(
        "raydo_doctor",
        doctor.get("status") == "pass"
        and isinstance(doctor_result.get("checks"), list)
        and len(doctor_result.get("checks") or []) > 0,
        {
            "status": doctor.get("status"),
            "ok": doctor_result.get("ok"),
            "error": doctor.get("error"),
        },
    )
    inspected = envelope(
        client.call_tool(
            "raydo_inspect",
            {"apk": str(apk), "base": {}},
            timeout=args.timeout,
        )
    )
    check(
        "raydo_inspect",
        inspected.get("status") == "pass"
        and isinstance(inspected.get("result"), dict)
        and bool(inspected.get("result")),
        {"status": inspected.get("status"), "error": inspected.get("error")},
    )
    ran_dex = envelope(
        client.call_tool(
            "raydo_run_dex",
            {"base": {}, "path": str(dex)},
            timeout=args.timeout,
        )
    )
    dex_result = ran_dex.get("result") or {}
    check(
        "raydo_run_dex",
        ran_dex.get("status") == "pass"
        and dex_result.get("exit_code") == 0
        and "Hello, Raydo!" in (dex_result.get("stdout") or ""),
        {
            "status": ran_dex.get("status"),
            "exit_code": dex_result.get("exit_code"),
            "stdout": (dex_result.get("stdout") or "")[:120],
            "error": ran_dex.get("error"),
        },
    )
    tested = envelope(
        client.call_tool(
            "raydo_test",
            {
                "apk": str(test_app_apk),
                "test_apk": str(test_apk),
                "args": {"class": "dev.acos.fixtures.testlab.GreeterTest"},
                "timeout_secs": 180,
            },
            timeout=args.timeout,
        )
    )
    tested_result = tested.get("result") or {}
    tested_counts = tested_result.get("counts") or {}
    check(
        "raydo_test",
        tested.get("status") == "pass"
        and tested_result.get("outcome") == "finished"
        and (tested_counts.get("passed") or 0) >= 1
        and (tested_counts.get("failed") or 0) == 0,
        {
            "status": tested.get("status"),
            "outcome": tested_result.get("outcome"),
            "counts": tested_counts,
            "error": tested.get("error"),
        },
    )
    ran = envelope(
        client.call_tool(
            "raydo_run",
            {"apk": str(apk), "name": "mcp-full-smoke"},
            timeout=args.timeout,
        )
    )
    run_sid = ran.get("session_id") or (ran.get("result") or {}).get("session_id")
    check(
        "raydo_run",
        ran.get("status") == "pass" and bool(run_sid),
        {
            "status": ran.get("status"),
            "session_id": run_sid,
            "error": ran.get("error"),
        },
    )
    run_status = envelope(
        client.call_tool(
            "raydo_status", {"session_id": run_sid}, timeout=args.timeout
        )
    )
    check(
        "raydo_run_session_status",
        run_status.get("status") == "pass",
        {"status": run_status.get("status"), "error": run_status.get("error")},
    )
    run_destroyed = envelope(
        client.call_tool(
            "raydo_destroy", {"session_id": run_sid}, timeout=args.timeout
        )
    )
    check(
        "raydo_run_session_destroy",
        run_destroyed.get("status") == "pass"
        and (run_destroyed.get("result") or {}).get("destroyed") is True,
        {
            "status": run_destroyed.get("status"),
            "result": run_destroyed.get("result"),
        },
    )


def full_primary_extras(client: "Mcp", args, sid: str, host_dir: Path):
    observed = envelope(
        client.call_tool(
            "raydo_observe",
            {"session_id": sid, "tree": True},
            timeout=args.timeout,
        )
    )
    check(
        "raydo_observe",
        observed.get("status") == "pass"
        and isinstance(observed.get("result"), dict),
        {"status": observed.get("status"), "error": observed.get("error")},
    )
    action = envelope(
        client.call_tool(
            "raydo_action",
            {
                "session_id": sid,
                "action": {"kind": "tap", "text": "Increment"},
            },
            timeout=args.timeout,
        )
    )
    check(
        "raydo_action",
        action.get("status") == "pass"
        and (action.get("result") or {}).get("accepted") is True,
        {
            "status": action.get("status"),
            "accepted": (action.get("result") or {}).get("accepted"),
            "error": action.get("error"),
        },
    )
    swipe = envelope(
        client.call_tool(
            "raydo_swipe",
            {"session_id": sid, "direction": "up"},
            timeout=args.timeout,
        )
    )
    check(
        "raydo_swipe",
        swipe.get("status") == "pass"
        and (swipe.get("result") or {}).get("accepted") is True,
        {
            "status": swipe.get("status"),
            "accepted": (swipe.get("result") or {}).get("accepted"),
            "error": swipe.get("error"),
        },
    )
    logs = envelope(
        client.call_tool(
            "raydo_logs",
            {"session_id": sid, "all": True},
            timeout=args.timeout,
        )
    )
    check(
        "raydo_logs",
        logs.get("status") == "pass" and isinstance(logs.get("result"), dict),
        {"status": logs.get("status"), "error": logs.get("error")},
    )
    listed = envelope(
        client.call_tool(
            "raydo_files",
            {"session_id": sid, "op": "ls", "path": "files"},
            timeout=args.timeout,
        )
    )
    check(
        "raydo_files_ls",
        listed.get("status") == "pass",
        {"status": listed.get("status"), "error": listed.get("error")},
    )
    secret = "full-smoke-secret"
    host_src = host_dir / "host-src.txt"
    host_src.write_text(secret + "\n", encoding="utf-8")
    host_dst = host_dir / "host-dst.txt"
    pushed = envelope(
        client.call_tool(
            "raydo_files",
            {
                "session_id": sid,
                "op": "push",
                "path": "files/full-smoke.txt",
                "host_path": str(host_src),
            },
            timeout=args.timeout,
        )
    )
    check(
        "raydo_files_push",
        pushed.get("status") == "pass",
        {"status": pushed.get("status"), "error": pushed.get("error")},
    )
    read = envelope(
        client.call_tool(
            "raydo_files",
            {"session_id": sid, "op": "read", "path": "files/full-smoke.txt"},
            timeout=args.timeout,
        )
    )
    check(
        "raydo_files_read",
        read.get("status") == "pass",
        {"status": read.get("status"), "error": read.get("error")},
    )
    pulled = envelope(
        client.call_tool(
            "raydo_files",
            {
                "session_id": sid,
                "op": "pull",
                "path": "files/full-smoke.txt",
                "host_path": str(host_dst),
                "overwrite": True,
            },
            timeout=args.timeout,
        )
    )
    check(
        "raydo_files_pull",
        pulled.get("status") == "pass"
        and host_dst.is_file()
        and host_dst.read_text(encoding="utf-8") == secret + "\n",
        {
            "status": pulled.get("status"),
            "exists": host_dst.is_file(),
            "error": pulled.get("error"),
        },
    )
    removed = envelope(
        client.call_tool(
            "raydo_files",
            {"session_id": sid, "op": "rm", "path": "files/full-smoke.txt"},
            timeout=args.timeout,
        )
    )
    check(
        "raydo_files_rm",
        removed.get("status") == "pass",
        {"status": removed.get("status"), "error": removed.get("error")},
    )
    services = envelope(
        client.call_tool(
            "raydo_services",
            {"base": {"session_id": sid}, "op": "list"},
            timeout=args.timeout,
        )
    )
    service_result = services.get("result") or {}
    check(
        "raydo_services",
        services.get("status") == "pass"
        and isinstance(service_result.get("modules"), list)
        and len(service_result.get("modules") or []) > 0,
        {
            "status": services.get("status"),
            "modules": len(service_result.get("modules") or []),
            "error": services.get("error"),
        },
    )
    controlled = envelope(
        client.call_tool(
            "raydo_service_ctl",
            {
                "base": {"session_id": sid},
                "module": "ui",
                "op": "set_theme",
                "args": {"theme": "dark"},
            },
            timeout=args.timeout,
        )
    )
    check(
        "raydo_service_ctl",
        controlled.get("status") == "pass",
        {"status": controlled.get("status"), "error": controlled.get("error")},
    )
    net = envelope(
        client.call_tool(
            "raydo_net",
            {"base": {"session_id": sid}, "action": "status"},
            timeout=args.timeout,
        )
    )
    net_error = net.get("error") or {}
    net_details = net_error.get("details") or {}
    if not isinstance(net_details, dict):
        net_details = {}
    net_reply = net_details.get("reply") or {}
    if not isinstance(net_reply, dict):
        net_reply = {}
    net_message = net_error.get("message") or ""
    net_reply_message = net_reply.get("message") or ""
    net_text = (net_message + " " + net_reply_message).lower()
    net_code = net_error.get("code")
    net_reply_code = net_reply.get("code")
    net_refused = (
        net.get("status") != "pass"
        and (
            (
                net_code == "INVALID_ARGUMENT"
                and net_details.get("art_code") == "SERVICE_MODULE_REJECTED"
                and net_reply_code == "SERVICE_MODULE_REJECTED"
            )
            or net_code == "SERVICE_MODULE_REJECTED"
        )
        and "service module network: module is off" in net_text
        and '"status" was not applied' in net_text
    )
    check(
        "raydo_net",
        net.get("status") == "pass" or net_refused,
        {
            "status": net.get("status"),
            "error": net_error or None,
        },
    )
    annotations = envelope(
        client.call_tool(
            "raydo_annotations",
            {"session_id": sid, "action": "list"},
            timeout=args.timeout,
        )
    )
    check(
        "raydo_annotations_list",
        annotations.get("status") == "pass",
        {"status": annotations.get("status"), "error": annotations.get("error")},
    )
    added = envelope(
        client.call_tool(
            "raydo_annotations",
            {
                "session_id": sid,
                "action": "add",
                "comment": "mcp full smoke annotation",
                "bounds": [0, 0, 100, 100],
            },
            timeout=args.timeout,
        )
    )
    added_result = added.get("result") or {}
    annotation = added_result.get("annotation")
    if not isinstance(annotation, dict):
        annotation = added_result
    annotation_id = annotation.get("id")
    check(
        "raydo_annotations_add",
        added.get("status") == "pass" and isinstance(annotation_id, int),
        {
            "status": added.get("status"),
            "annotation_id": annotation_id,
            "error": added.get("error"),
        },
    )
    resolved = envelope(
        client.call_tool(
            "raydo_annotations",
            {
                "session_id": sid,
                "action": "resolve",
                "id": annotation_id,
                "resolution_note": "mcp full smoke resolved",
            },
            timeout=args.timeout,
        )
    )
    check(
        "raydo_annotations_resolve",
        resolved.get("status") == "pass",
        {"status": resolved.get("status"), "error": resolved.get("error")},
    )
    recording_idle = envelope(
        client.call_tool(
            "raydo_record",
            {"session_id": sid, "action": "status"},
            timeout=args.timeout,
        )
    )
    check(
        "raydo_record_status",
        recording_idle.get("status") == "pass",
        {
            "status": recording_idle.get("status"),
            "error": recording_idle.get("error"),
        },
    )
    recording = envelope(
        client.call_tool(
            "raydo_record",
            {
                "session_id": sid,
                "action": "start",
                "max_fps": 4,
                "max_duration_ms": 2000,
            },
            timeout=args.timeout,
        )
    )
    recording_result = recording.get("result") or {}
    recording_id = recording_result.get("recording_id")
    check(
        "raydo_record_start",
        recording.get("status") == "pass" and bool(recording_id),
        {
            "status": recording.get("status"),
            "recording_id": recording_id,
            "error": recording.get("error"),
        },
    )
    time.sleep(1.0)
    stopped = envelope(
        client.call_tool(
            "raydo_record",
            {"session_id": sid, "action": "stop"},
            timeout=args.timeout,
        )
    )
    stopped_result = stopped.get("result") or {}
    check(
        "raydo_record_stop",
        stopped.get("status") == "pass"
        and stopped_result.get("recording_id") == recording_id
        and (stopped_result.get("frames") or 0) >= 1,
        {
            "status": stopped.get("status"),
            "recording_id": stopped_result.get("recording_id"),
            "frames": stopped_result.get("frames"),
            "error": stopped.get("error"),
        },
    )
    reset_task = envelope(
        client.call_tool(
            "raydo_reset",
            {"session_id": sid, "scope": "task"},
            timeout=args.timeout,
        )
    )
    reset_task_result = reset_task.get("result") or {}
    check(
        "raydo_reset_task",
        reset_task.get("status") == "pass"
        and reset_task_result.get("state_reset") is True
        and reset_task_result.get("data_cleared") is False,
        {
            "status": reset_task.get("status"),
            "state_reset": reset_task_result.get("state_reset"),
            "data_cleared": reset_task_result.get("data_cleared"),
            "error": reset_task.get("error"),
        },
    )


def full_text_actions(client: "Mcp", args, sid: str, host_src: Path, secret: str):
    tapped = envelope(
        client.call_tool(
            "raydo_tap", {"session_id": sid, "id": "input"}, timeout=args.timeout
        )
    )
    check(
        "full_text_tap",
        tapped.get("status") == "pass"
        and (tapped.get("result") or {}).get("accepted") is True,
        {
            "status": tapped.get("status"),
            "accepted": (tapped.get("result") or {}).get("accepted"),
            "error": tapped.get("error"),
        },
    )
    typed = envelope(
        client.call_tool(
            "raydo_text", {"session_id": sid, "text": "abc"}, timeout=args.timeout
        )
    )
    check(
        "full_text_type",
        typed.get("status") == "pass"
        and (typed.get("result") or {}).get("accepted") is True
        and (typed.get("result") or {}).get("action") == "text",
        {
            "status": typed.get("status"),
            "action": (typed.get("result") or {}).get("action"),
            "error": typed.get("error"),
        },
    )
    cleared = envelope(
        client.call_tool(
            "raydo_text", {"session_id": sid, "clear": True}, timeout=args.timeout
        )
    )
    check(
        "full_text_clear",
        cleared.get("status") == "pass"
        and (cleared.get("result") or {}).get("accepted") is True,
        {
            "status": cleared.get("status"),
            "accepted": (cleared.get("result") or {}).get("accepted"),
            "error": cleared.get("error"),
        },
    )
    secret_file = Path(host_src)
    secret_file.write_text(secret + "\n", encoding="utf-8")
    from_file = envelope(
        client.call_tool(
            "raydo_text",
            {"session_id": sid, "from_file": str(secret_file)},
            timeout=args.timeout,
        )
    )
    check(
        "full_text_from_file",
        from_file.get("status") == "pass"
        and (from_file.get("result") or {}).get("accepted") is True
        and secret not in json.dumps(from_file),
        {
            "status": from_file.get("status"),
            "accepted": (from_file.get("result") or {}).get("accepted"),
            "error": from_file.get("error"),
        },
    )
    key = envelope(
        client.call_tool(
            "raydo_key", {"session_id": sid, "code": "back"}, timeout=args.timeout
        )
    )
    check(
        "full_text_key",
        key.get("status") == "pass"
        and (key.get("result") or {}).get("handled") is True,
        {
            "status": key.get("status"),
            "handled": (key.get("result") or {}).get("handled"),
            "error": key.get("error"),
        },
    )
    status = envelope(
        client.call_tool(
            "raydo_status", {"session_id": sid}, timeout=args.timeout
        )
    )
    check(
        "full_text_status",
        status.get("status") == "pass",
        {"status": status.get("status"), "error": status.get("error")},
    )
    destroyed = envelope(
        client.call_tool(
            "raydo_destroy", {"session_id": sid}, timeout=args.timeout
        )
    )
    check(
        "full_text_destroy",
        destroyed.get("status") == "pass"
        and (destroyed.get("result") or {}).get("destroyed") is True,
        {
            "status": destroyed.get("status"),
            "result": destroyed.get("result"),
        },
    )


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--mcp-bin", required=True, help="the raydo-mcp binary or wrapper")
    ap.add_argument("--apk", required=True, help="APK to launch (must be readable from here)")
    ap.add_argument("--scenario", help="optional scenario YAML to run with raydo_verify")
    ap.add_argument("--scenario-apk", help="APK the scenario should use (app: rewritten)")
    ap.add_argument("--artifacts", help="artifacts dir for the verify call")
    ap.add_argument("--timeout", type=float, default=600.0, help="per tool call, seconds")
    ap.add_argument(
        "--mode",
        choices=["counter", "refapp", "refapp-search", "refapp-shot", "full"],
        default="counter",
        help="counter: 0 -> tap Increment -> 1 -> reset -> 0; refapp: launch, read the "
        "real RN tree, tap a bottom tab and require the tree to change; "
        "refapp-search: focus the search field by its `content_desc`, type with "
        "`raydo_text`, and require the query/results in the next tree; refapp-shot: "
        "launch and ask raydo_observe_tree for {screenshot: true}, then check the PNG "
        "on disk (exists, < 1 MB, decodes, IHDR size, display_origin) and that the "
        "reply carries a bounded inline preview; full: exercise all 26 advertised "
        "real-ART MCP tools including counter, instrumented-test and text-input flows",
    )
    ap.add_argument(
        "--search-text",
        default="kayou",
        help="refapp-search mode: text to type into the search field",
    )
    ap.add_argument(
        "--search-content-desc",
        help="refapp-search mode: the field's content description (default: the "
        "private label file), as read from "
        "the tree (the RN TextInput's text is its placeholder, so this is the "
        "explicit selector)",
    )
    ap.add_argument(
        "--tap-text",
        help="counter mode: node text to tap (default Increment); refapp mode: the "
        "bottom-tab label to tap (default: the first candidate present in the tree)",
    )
    ap.add_argument(
        "--verify-engine",
        help="optional engine argument for raydo_verify. Omitted means the tool's "
        "default (real ART); pass rust-vm only for the frozen VM",
    )
    ap.add_argument(
        "--text-apk",
        help="full mode: text-input APK (default: text-input.apk beside --apk)",
    )
    ap.add_argument(
        "--dex",
        help="full mode: path to classes.dex for raydo_run_dex",
    )
    ap.add_argument(
        "--test-app-apk",
        help="full mode: app APK under test for raydo_test "
        "(default: fixtures/build/apps/testlab.apk)",
    )
    ap.add_argument(
        "--test-apk",
        help="full mode: androidTest APK for raydo_test "
        "(default: fixtures/build/apps/testlab-android-test.apk)",
    )
    args = ap.parse_args()
    labels = {}
    if args.mode.startswith("refapp"):
        refapp_dir = os.environ.get("RAYDO_REFAPP_DIR") or Path(__file__).resolve().parents[2] / ".cache/refapp"
        path = Path(refapp_dir) / "refapp-labels.json"
        if not path.is_file():
            print(f"mcp_smoke: --mode {args.mode} needs the private {path}", file=sys.stderr)
            return 2
        labels = json.loads(path.read_text())
        args.search_content_desc = args.search_content_desc or labels["search_field"]

    mcp_bin = Path(args.mcp_bin).resolve()
    apk = Path(args.apk).resolve()
    for path, label in ((mcp_bin, "--mcp-bin"), (apk, "--apk")):
        if not path.exists():
            print(f"mcp_smoke: {label} {path} does not exist", file=sys.stderr)
            return 2
    text_apk = None
    dex_path = None
    test_app_apk = None
    test_apk = None
    if args.mode == "full":
        repo_root = Path(__file__).resolve().parents[2]
        text_apk = (
            Path(args.text_apk).resolve()
            if args.text_apk
            else apk.with_name("text-input.apk")
        )
        dex_path = (
            Path(args.dex).resolve()
            if args.dex
            else repo_root / "fixtures/build/dexprogs/01_hello/classes.dex"
        )
        test_app_apk = (
            Path(args.test_app_apk).resolve()
            if args.test_app_apk
            else repo_root / "fixtures/build/apps/testlab.apk"
        )
        test_apk = (
            Path(args.test_apk).resolve()
            if args.test_apk
            else repo_root / "fixtures/build/apps/testlab-android-test.apk"
        )
        for path, label in (
            (text_apk, "--text-apk"),
            (dex_path, "--dex"),
            (test_app_apk, "--test-app-apk"),
            (test_apk, "--test-apk"),
        ):
            if not path.is_file():
                print(f"mcp_smoke: {label} {path} does not exist", file=sys.stderr)
                return 2

    env = dict(os.environ)
    emit(
        {
            "smoke": "start",
            "mcp_bin": str(mcp_bin),
            "apk": str(apk),
            "cwd": os.getcwd(),
            "raydo_home": env.get("RAYDO_HOME"),
            "raydo_bin": env.get("RAYDO_BIN"),
            "allowed_roots": env.get("RAYDO_ALLOWED_ROOTS"),
            "session_daemon": env.get("RAYDO_SESSION_DAEMON"),
        }
    )

    client = Mcp(mcp_bin, env)
    sid = None
    full_tmp = None
    scratch_dir = None
    try:
        init = client.request(
            "initialize",
            {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "rel1c-mcp-smoke", "version": "1"},
            },
        )
        check(
            "initialize",
            init.get("serverInfo", {}).get("name") == "raydo-mcp"
            and init.get("protocolVersion") == PROTOCOL_VERSION,
            init.get("serverInfo"),
        )
        client.notify("notifications/initialized")

        tools = client.request("tools/list", {}).get("tools", [])
        names = {t.get("name") for t in tools}
        need = {
            "raydo_help",
            "raydo_launch",
            "raydo_observe_tree",
            "raydo_tap",
            "raydo_destroy",
            "raydo_verify",
            "raydo_doctor",
        }
        check("tools/list", need <= names, sorted(names & need))
        available = {
            t["name"]: t.get("annotations", {}).get("available") for t in tools
        }
        check(
            "tools/available",
            available.get("raydo_launch") is True
            and available.get("raydo_verify") is True
            and available.get("raydo_observe_tree") is True,
            available,
        )

        # raydo_help with no topic returns the short overview (REL3b); the whole
        # guide is topic "all".
        help_env = envelope(client.call_tool("raydo_help", {}))
        overview = help_env.get("result", {}).get("guide") or ""
        full_env = envelope(client.call_tool("raydo_help", {"topic": "all"}))
        guide = guide_text(full_env.get("result", {}))
        check(
            "raydo_help",
            help_env.get("status") == "pass"
            and 1000 < len(overview) < 6000
            and full_env.get("status") == "pass"
            and len(guide) > 20000
            and "raydo_tap" in guide,
            {"overview_chars": len(overview), "full_chars": len(guide)},
        )
        full_env = envelope(client.call_tool("raydo_help", {"topic": "all"}))
        full_guide = guide_text(full_env.get("result", {}))
        check(
            "raydo_help all",
            full_env.get("status") == "pass"
            and len(full_guide) > 20000
            and "raydo_tap" in full_guide,
            {"chars": len(full_guide)},
        )

        if args.mode == "full":
            full_tmp = Path(
                tempfile.mkdtemp(prefix="raydo-mcp-full-", dir=str(full_work_root()))
            )
            full_prelaunch(client, args, apk, dex_path, test_app_apk, test_apk)

        launched = envelope(
            client.call_tool("raydo_launch", {"apk": str(apk)}, timeout=args.timeout)
        )
        check(
            "raydo_launch",
            launched.get("status") == "pass",
            {
                "status": launched.get("status"),
                "stage": launched.get("result", {}).get("reached_stage"),
                "engine": launched.get("result", {}).get("engine"),
                "error": launched.get("error"),
            },
        )
        sid = launched.get("session_id") or launched.get("result", {}).get("session_id")
        check("session_id", bool(sid), sid)

        # The default engine is real ART. A default run must say so, both in the
        # envelope fidelity and in the launch result, with an honest ladder that
        # ends at first_frame.
        result0 = launched.get("result") or {}
        stages = result0.get("stages") or []
        ladder_ok = bool(stages) and all(
            stage.get("ok") is True for stage in stages
        ) and any(stage.get("stage") == "first_frame" for stage in stages)
        check(
            "engine_art_reference",
            launched.get("fidelity") == "art-reference"
            and result0.get("engine") == "art"
            and result0.get("stage_reached") == "first_frame"
            and ladder_ok,
            {
                "fidelity": launched.get("fidelity"),
                "engine": result0.get("engine"),
                "stage_reached": result0.get("stage_reached"),
                "stages": stages,
            },
        )

        observe_args: dict = {"session_id": sid}
        if args.mode == "refapp-shot":
            # The FB2 item: a screenshot through the observe verb an agent
            # already calls, not a separate capture tool.
            observe_args["screenshot"] = True
        tree0_result = client.call_tool(
            "raydo_observe_tree", observe_args, timeout=args.timeout
        )
        tree0 = envelope(tree0_result)
        texts0 = tree_texts(tree0)

        if args.mode == "refapp-shot":
            check_screenshot(tree0, tree0_result, args)

        if args.mode == "refapp-shot":
            # Nothing to tap: the PNG + inline preview is the whole assertion.
            tap_text = None
        elif args.mode in {"counter", "full"}:
            check(
                "observe_tree initial",
                tree0.get("status") == "pass"
                and "0" in texts0
                and "Increment" in texts0,
                {"texts": texts0},
            )
            tap_text = args.tap_text or "Increment"
        else:
            real = [t for t in texts0 if t and t.lower() != labels["app_name"].lower()]
            check(
                "observe_tree refapp",
                tree0.get("status") == "pass" and len(real) >= 5,
                {"texts": texts0, "non_empty": len(real)},
            )
            # A fresh RefApp install boots into onboarding; the bottom tab bar only
            # exists once the three Skip pages are done. Walk there by tapping the
            # onboarding controls **by their text** -- exactly what the tap rule
            # under test has to resolve -- then tap a bottom tab by the label the
            # tree reports (RN pressables carry their whole name in
            # `content_desc`, see docs/AGENT_GUIDE.md "what a `tap` selector
            # resolves to").
            ctas = labels["onboarding"]
            tab_expect = labels["tabs"]
            for _ in range(8):
                names = named_texts(tree0)
                # Home is proven only when no onboarding control is left: an
                # onboarding page can carry the tab words ("Screen lookup", ...),
                # so the tab names alone do not mean the app reached Home.
                onboarding_left = any(
                    control in names for control in labels["onboarding_only"]
                )
                if (
                    not onboarding_left
                    and any(tab in names for tab in tab_expect)
                    and any(hint in names for hint in tab_expect.values())
                ):
                    break
                cta = next((c for c in ctas if c in names), None)
                check("refapp_onboarding_control_present", cta is not None, {"names": names[:40]})
                stepped = envelope(
                    client.call_tool(
                        "raydo_tap", {"session_id": sid, "text": cta}, timeout=args.timeout
                    )
                )
                check(
                    "refapp_onboarding_tap_by_text",
                    stepped.get("status") == "pass"
                    and stepped.get("result", {}).get("accepted") is True,
                    {"text": cta, "status": stepped.get("status"), "error": stepped.get("error")},
                )
                tree0 = envelope(
                    client.call_tool(
                        "raydo_observe_tree", {"session_id": sid}, timeout=args.timeout
                    )
                )
                texts0 = tree_texts(tree0)
            names = named_texts(tree0)
            present = [tab for tab in tab_expect if tab in names]
            check(
                "refapp_bottom_tab_present",
                bool(present),
                {"present": present, "names": names[:40]},
            )
            # A tab that is not the current one, so the tap has to navigate.
            tap_text = args.tap_text or next(
                (tab for tab in labels["tab_order"] if tab in present),
                present[0],
            )

        if args.mode == "refapp-shot":
            destroy_and_check(client, sid, args)
            emit({"smoke": "ok"})
            return 0
        if args.mode == "refapp-search":
            # FB1: the live channel types. Three claims, each an agent call:
            #  1. the field is named by its `content_desc` (its `text` is the
            #     placeholder), and the tap lands on it;
            #  2. `raydo_text` types after that tap -- the same guest `type_text`
            #     command a scenario `type` step sends;
            #  3. the next tree carries the query and the result list, so the
            #     flow is proven by the app's state, never by the call's status.
            fields = content_desc_nodes(tree0, args.search_content_desc)
            check(
                "refapp_search_field_present",
                tree0.get("status") == "pass" and bool(fields),
                {
                    "content_desc": args.search_content_desc,
                    "matched": [f.get("text") for f in fields[:5]],
                    "texts": texts0[:40],
                },
            )
            field = fields[0]
            # Onboarding can end while Home is still settling (the tab bar is
            # already in the tree). Tap only once the field's bounds hold still
            # across two consecutive trees, bounded, so the tap lands on the
            # laid-out field and not on a transition frame.
            def field_geometry(env):
                return [
                    (node.get("bounds"), node.get("text"))
                    for node in content_desc_nodes(env, args.search_content_desc)
                ]

            previous = field_geometry(tree0)
            for _ in range(TAB_WAIT_SECONDS):
                time.sleep(1)
                current_env = envelope(
                    client.call_tool(
                        "raydo_observe_tree", {"session_id": sid}, timeout=args.timeout
                    )
                )
                current = field_geometry(current_env)
                if current and current == previous:
                    break
                previous = current
            focused_tap = envelope(
                client.call_tool(
                    "raydo_tap",
                    {"session_id": sid, "content_desc": field["content_desc"]},
                    timeout=args.timeout,
                )
            )
            tap_result = focused_tap.get("result") or {}
            settle = tap_result.get("settle") or {}
            # A field tap moves focus and opens the keyboard on the *next* frame,
            # so `state_changed` (the settled tree/pixel verdict) can be false
            # while the gesture was delivered and a change was already measured
            # (`settle.first_change_ms`). The claim here is delivery + change;
            # the proof that it landed *on this field* is the typed query in the
            # next tree (`refapp_search_results_after_typing`), never this flag.
            check(
                "refapp_search_tap_by_content_desc",
                focused_tap.get("status") == "pass"
                and tap_result.get("accepted") is True
                and (
                    tap_result.get("state_changed") is True
                    or settle.get("first_change_ms") is not None
                    or settle.get("frame_ms") is not None
                ),
                {
                    "content_desc": field["content_desc"],
                    "status": focused_tap.get("status"),
                    "accepted": tap_result.get("accepted"),
                    "state_changed": tap_result.get("state_changed"),
                    "settle": {
                        "bound": settle.get("bound"),
                        "first_change_ms": settle.get("first_change_ms"),
                        "frame_ms": settle.get("frame_ms"),
                    },
                    "error": focused_tap.get("error"),
                },
            )
            # The field must hold focus before typing: the typed text lands in the
            # focused node, so the tree's own focus flag is the precondition. The
            # focus flag can arrive a frame after the tap's settle, so poll (bounded).
            focus_nodes = []
            for _ in range(10):
                focus_env = envelope(
                    client.call_tool(
                        "raydo_observe_tree", {"session_id": sid}, timeout=args.timeout
                    )
                )
                focus_nodes = content_desc_nodes(focus_env, args.search_content_desc)
                if any(node.get("focused") is True for node in focus_nodes):
                    break
                time.sleep(1)
            check(
                "refapp_search_field_focused_after_tap",
                any(node.get("focused") is True for node in focus_nodes),
                {
                    "content_desc": args.search_content_desc,
                    "nodes": [
                        {k: n.get(k) for k in ("id", "text", "focused", "password")}
                        for n in focus_nodes[:3]
                    ],
                },
            )
            typed = envelope(
                client.call_tool(
                    "raydo_text",
                    {"session_id": sid, "text": args.search_text},
                    timeout=args.timeout,
                )
            )
            check(
                "raydo_text_live",
                typed.get("status") == "pass"
                and typed.get("result", {}).get("action") == "text"
                and typed.get("result", {}).get("accepted") is True
                and typed_reply_is_honest(
                    (typed.get("result", {}).get("target") or {}), args.search_text
                )
                and reply_names_search_field(
                    (typed.get("result", {}).get("target") or {}), args.search_content_desc
                ),
                {
                    "text": args.search_text,
                    "status": typed.get("status"),
                    "accepted": typed.get("result", {}).get("accepted"),
                    "target": typed.get("result", {}).get("target"),
                    "error": typed.get("error"),
                },
            )
            # The query and the result list mount on later frames: poll the tree
            # (bounded, never forever) for both. A field that never shows the
            # query, or a list that never arrives, still fails.
            # The proof of typing is the TREE, never the reply echo: the search
            # field's own text holds the query, and the results mount later.
            result_markers = tuple(labels["search_results"])

            def field_has_query(env):
                return any(
                    args.search_text in (node.get("text") or "")
                    for node in content_desc_nodes(env, args.search_content_desc)
                )

            def has_results(env):
                texts = tree_texts(env)
                return any(marker in text for text in texts for marker in result_markers)

            typed_env = envelope(
                client.call_tool(
                    "raydo_observe_tree", {"session_id": sid}, timeout=args.timeout
                )
            )
            for _ in range(TAB_WAIT_SECONDS):
                if field_has_query(typed_env) and has_results(typed_env):
                    break
                time.sleep(1)
                typed_env = envelope(
                    client.call_tool(
                        "raydo_observe_tree", {"session_id": sid}, timeout=args.timeout
                    )
                )
            typed_texts = tree_texts(typed_env)
            check(
                "refapp_search_field_text_in_tree",
                field_has_query(typed_env),
                {
                    "query": args.search_text,
                    "field": [
                        {k: n.get(k) for k in ("id", "text", "focused", "password")}
                        for n in content_desc_nodes(typed_env, args.search_content_desc)[:3]
                    ],
                },
            )
            check(
                "refapp_search_results_after_typing",
                args.search_text in typed_texts and has_results(typed_env),
                {"query": args.search_text, "texts": typed_texts[:40]},
            )

        if tap_text is None and args.mode != "refapp-search":
            raise SmokeError("no node text to tap")
        tap_args = None
        if args.mode == "refapp":
            # Tap by the label read off the tree, never by bounds: this is the
            # claim (an RN tab is reachable by the name an agent reads).
            tap_args = {"session_id": sid, "text": tap_text}
        elif args.mode in {"counter", "full"}:
            tap_args = {"session_id": sid, "text": tap_text}
        tapped = (
            envelope(client.call_tool("raydo_tap", tap_args, timeout=args.timeout))
            if tap_args is not None
            else None
        )
        if tapped is not None:
            check(
                "raydo_tap",
                tapped.get("status") == "pass"
                and tapped.get("result", {}).get("accepted") is True,
                {
                    "text": tap_text,
                    "args": tap_args,
                    "status": tapped.get("status"),
                    "accepted": tapped.get("result", {}).get("accepted"),
                    "state_changed": tapped.get("result", {}).get("state_changed"),
                    "error": tapped.get("error"),
                },
            )
        if args.mode == "refapp" and tapped is not None:
            check(
                "refapp_tab_tap_state_changed",
                tapped.get("result", {}).get("state_changed") is True,
                {"text": tap_text, "result": tapped.get("result", {}).get("settle")},
            )
            # FB3: the tab tap's own reply describes the screen change, so an
            # agent that only needs "did the screen change and how" makes one
            # call. A whole-screen navigation is additions + removals; a
            # re-render may also be pure field changes, so require the diff to
            # be non-empty rather than dictating which list it lands in.
            changes = (tapped.get("result") or {}).get("changes") or {}
            counts = changes.get("counts") or {}
            check(
                "refapp_tab_tap_changes",
                changes.get("baseline") == "session"
                and (
                    counts.get("added", 0)
                    + counts.get("removed", 0)
                    + counts.get("changed", 0)
                )
                > 0,
                {
                    "counts": counts,
                    "truncated": changes.get("truncated"),
                    "activity": changes.get("activity"),
                    "frames": changes.get("frames"),
                },
            )

        tree1 = envelope(
            client.call_tool(
                "raydo_observe_tree", {"session_id": sid}, timeout=args.timeout
            )
        )
        texts1 = tree_texts(tree1)
        if args.mode in {"counter", "full"}:
            check(
                "observe_tree after tap",
                tree1.get("status") == "pass" and "1" in texts1 and "0" not in texts1,
                {"texts": texts1},
            )
            # FB3: the tap reply itself says what changed, so the observe above
            # is confirmation rather than the only way to learn the count moved.
            changes = (tapped.get("result") or {}).get("changes")
            check(
                "raydo_tap_changes",
                isinstance(changes, dict)
                and changes.get("baseline") == "session"
                and changes.get("truncated") is False
                and isinstance(changes.get("activity"), str)
                and changes.get("activity") != "",
                changes,
            )
            text_changes = [
                entry
                for entry in (changes or {}).get("changed", [])
                if "text" in (entry.get("fields") or {})
            ]
            check(
                "raydo_tap_changes_count_text",
                len(text_changes) == 1
                and text_changes[0]["fields"]["text"] == {"old": "0", "new": "1"}
                and (changes or {}).get("added") == []
                and (changes or {}).get("removed") == []
                and (changes or {}).get("counts", {}).get("changed", 0) >= 1,
                {"text_changes": text_changes, "counts": (changes or {}).get("counts")},
            )
            # `diff: false` is the pre-FB3 reply: no `changes` key at all.
            no_diff = envelope(
                client.call_tool(
                    "raydo_tap",
                    {"session_id": sid, "text": tap_text, "diff": False},
                    timeout=args.timeout,
                )
            )
            check(
                "raydo_tap_diff_false",
                no_diff.get("status") == "pass"
                and no_diff.get("result", {}).get("accepted") is True
                and "changes" not in (no_diff.get("result") or {}),
                {
                    "status": no_diff.get("status"),
                    "result_keys": sorted((no_diff.get("result") or {}).keys()),
                    "error": no_diff.get("error"),
                },
            )
        elif args.mode == "refapp-search":
            # The search flow already proved its own state (`raydo_text_live` +
            # `refapp_search_results_after_typing`); nothing else is claimed here.
            pass
        else:
            if tap_text in tab_expect:
                # A tab press navigates and the new screen mounts on its own
                # frame: poll the tree (bounded, never forever) for the tab's own
                # content. A screen that never arrives still fails.
                expected = tab_expect[tap_text]
                names1 = named_texts(tree1)
                for _ in range(TAB_WAIT_SECONDS):
                    if expected in names1 and tap_text in names1:
                        break
                    time.sleep(1)
                    tree1 = envelope(
                        client.call_tool(
                            "raydo_observe_tree", {"session_id": sid}, timeout=args.timeout
                        )
                    )
                    texts1 = tree_texts(tree1)
                    names1 = named_texts(tree1)
                check(
                    "refapp_tab_screen_text",
                    tree1.get("status") == "pass"
                    and tap_text in names1
                    and expected in names1
                    and texts1 != texts0,
                    {
                        "tab": tap_text,
                        "expected_text": expected,
                        "before": texts0[:40],
                        "after": texts1[:40],
                    },
                )
            check(
                "refapp_tree_changed_after_tab",
                tree1.get("status") == "pass" and texts1 != texts0,
                {"before": texts0, "after": texts1},
            )

        if args.mode == "full":
            full_primary_extras(client, args, sid, full_tmp)

        if args.mode in {"counter", "full"}:
            reset = envelope(
                client.call_tool(
                    "raydo_reset",
                    {"session_id": sid, "scope": "app"},
                    timeout=args.timeout,
                )
            )
            reset_result = reset.get("result") or {}
            check(
                "raydo_reset",
                reset.get("status") == "pass"
                and reset_result.get("data_cleared") is True,
                {"status": reset.get("status"), "result": reset_result},
            )
            tree2 = envelope(
                client.call_tool(
                    "raydo_observe_tree", {"session_id": sid}, timeout=args.timeout
                )
            )
            texts2 = tree_texts(tree2)
            check(
                "observe_tree after reset",
                tree2.get("status") == "pass" and "0" in texts2,
                {"texts": texts2},
            )

        destroyed = envelope(
            client.call_tool("raydo_destroy", {"session_id": sid}, timeout=args.timeout)
        )
        check(
            "raydo_destroy",
            destroyed.get("status") == "pass"
            and destroyed.get("result", {}).get("destroyed") is True,
            {"status": destroyed.get("status"), "result": destroyed.get("result")},
        )
        # After destroy the id is gone: status must say so, never `live: true`.
        gone = envelope(
            client.call_tool("raydo_status", {"session_id": sid}, timeout=args.timeout)
        )
        check(
            "status_after_destroy",
            gone.get("status") != "pass"
            and (gone.get("error") or {}).get("code")
            in {"SESSION_NOT_FOUND", "UNSUPPORTED_BACKEND"},
            {
                "status": gone.get("status"),
                "code": (gone.get("error") or {}).get("code"),
                "result": gone.get("result"),
            },
        )
        sid = None

        if args.mode == "full":
            text_launched = envelope(
                client.call_tool(
                    "raydo_launch", {"apk": str(text_apk)}, timeout=args.timeout
                )
            )
            sid = text_launched.get("session_id") or (
                text_launched.get("result") or {}
            ).get("session_id")
            check(
                "full_text_launch",
                text_launched.get("status") == "pass" and bool(sid),
                {
                    "status": text_launched.get("status"),
                    "session_id": sid,
                    "error": text_launched.get("error"),
                },
            )
            full_text_actions(
                client, args, sid, full_tmp / "text-secret.txt", "full-text-secret"
            )
            sid = None

        if args.mode == "full" and not args.scenario:
            scratch_dir = Path(
                tempfile.mkdtemp(prefix="raydo-mcp-scenario-", dir=str(full_work_root()))
            )
            generated = scratch_dir / "mcp-full-smoke.scenario.yaml"
            generated.write_text(
                "\n".join(
                    [
                        "version: 1",
                        "name: mcp-full-smoke",
                        "app: " + str(apk),
                        "engine: native-preferred",
                        "fallback: report-and-escalate",
                        "api_level: 34",
                        "isolation: process",
                        "display:",
                        "  mode: offscreen",
                        "  width: 1080",
                        "  height: 2400",
                        "  density_dpi: 420",
                        "expectation: pass",
                        "budgets:",
                        "  memory_mib: 512",
                        "  wall_ms: 120000",
                        "steps:",
                        "  - launch:",
                        "      clear_state: true",
                        "  - wait_for:",
                        "      selector: {id: count}",
                        "      timeout_ms: 10000",
                        "  - assert_text:",
                        "      selector: {id: count}",
                        "      text: {exact: \"0\"}",
                    ]
                )
                + "\n",
                encoding="utf-8",
            )
            args.scenario = str(generated)

        if args.scenario:
            scenario = Path(args.scenario).resolve()
            artifacts = Path(args.artifacts or (Path.cwd() / "raydo-artifacts")).resolve()
            if not scenario.is_file():
                raise SmokeError(f"--scenario {scenario} is not a file")
            artifacts.mkdir(parents=True, exist_ok=True)
            if args.mode == "full":
                if scratch_dir is None:
                    scratch_dir = Path(
                        tempfile.mkdtemp(
                            prefix="raydo-mcp-scenario-", dir=str(full_work_root())
                        )
                    )
                run_scenario = scratch_dir / (scenario.stem + ".scenario.yaml")
            else:
                run_scenario = artifacts / (scenario.stem + ".scenario.yaml")
            text = scenario.read_text()
            scenario_apk = (
                Path(args.scenario_apk).resolve()
                if args.scenario_apk
                else apk
            )
            if not scenario_apk.is_file():
                raise SmokeError(f"--scenario-apk {scenario_apk} is not a file")
            # Rewrite only the `app:` line; every step and setting stays as
            # authored, so a pass still means what the original scenario means.
            lines = []
            replaced = False
            for line in text.splitlines():
                if line.startswith("app:"):
                    lines.append(f"app: {scenario_apk}")
                    replaced = True
                else:
                    lines.append(line)
            if not replaced:
                raise SmokeError(f"{scenario} has no top-level `app:` line")
            run_scenario.write_text("\n".join(lines) + "\n")
            emit(
                {
                    "scenario": str(run_scenario),
                    "scenario_app": str(scenario_apk),
                    "artifacts": str(artifacts),
                }
            )
            verified = envelope(
                client.call_tool(
                    "raydo_verify",
                    {
                        "scenario": str(run_scenario),
                        "artifacts": str(artifacts),
                        "apk": str(scenario_apk),
                        **(
                            {"engine": args.verify_engine}
                            if args.verify_engine
                            else {}
                        ),
                        "base": {"request_id": "rel1c_verify"},
                    },
                    timeout=args.timeout,
                )
            )
            verdict_path = artifacts / "verdict.json"
            verdict = (
                json.loads(verdict_path.read_text()) if verdict_path.is_file() else None
            )
            verdict_state = (
                None if verdict is None else (verdict.get("verdict") or verdict.get("status"))
            )
            check(
                "raydo_verify",
                verified.get("status") == "pass"
                and verdict_state == "pass"
                and verified.get("fidelity") == "art-reference"
                and (verdict or {}).get("engine") == "art",
                {
                    "status": verified.get("status"),
                    "fidelity": verified.get("fidelity"),
                    "verdict": verdict_state,
                    "engine": None if verdict is None else verdict.get("engine"),
                    "steps": None if verdict is None else len(verdict.get("steps", [])),
                    "error": verified.get("error"),
                },
            )

        if args.mode == "full":
            check(
                "full_mode_all_tools",
                FULL_MODE_TOOLS <= names and names <= client.called,
                {
                    "advertised_count": len(names),
                    "advertised": sorted(names),
                    "not_called": sorted(names - client.called),
                    "called_count": len(client.called),
                },
            )
            emit(
                {
                    "full_mode": {
                        "tools_advertised": len(names),
                        "tools_called": sorted(client.called),
                        "all_called": FULL_MODE_TOOLS <= client.called,
                    }
                }
            )

        emit({"smoke": "ok"})
        return 0
    except SmokeError as e:
        emit({"smoke": "fail", "error": str(e)})
        return 1
    finally:
        try:
            if sid:
                client.call_tool("raydo_destroy", {"session_id": sid}, timeout=120)
        except Exception as e:
            print(f"mcp_smoke: destroy during teardown failed: {e}", file=sys.stderr)
        for directory in (full_tmp, scratch_dir):
            if directory is not None:
                shutil.rmtree(directory, ignore_errors=True)
        client.close()


if __name__ == "__main__":
    sys.exit(main())
