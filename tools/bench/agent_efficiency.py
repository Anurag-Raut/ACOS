#!/usr/bin/env python3
import argparse
import json
import math
import os
import select
import subprocess
import sys
import time
from pathlib import Path

MAIN_ROOT = Path(subprocess.check_output(
    ["bash", str(Path(__file__).resolve().parents[2] / "tools/dev/main-root.sh")], text=True).strip())

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
sys.path.insert(0, str(HERE))

import benchlib

PROTOCOL_VERSION = "2025-03-26"
TOPICS = ("overview", "workflow", "cli", "scenarios", "errors", "limits", "mcp")
MAX_REPLY_BYTES = 20 * 1024
DEFAULT_PAGE_SIZE = 40
HARD_CEILINGS = {
    "mcp_counter_launch_bytes": (4096, "<"),
    "mcp_counter_launch_tokens": (1024, "<"),
    "mcp_counter_observe_bytes": (4096, "<"),
    "mcp_counter_tree_bytes": (8192, "<"),
    "mcp_counter_tap_bytes": (6144, "<"),
    "mcp_sequence_total_bytes": (12288, "<"),
    "mcp_sequence_total_tokens": (3072, "<"),
    "mcp_help_skeleton_bytes": (3072, "<"),
    "mcp_help_max_topic_bytes": (12800, "<="),
}
COUNTER_APK = REPO / "fixtures/build/apps/counter.apk"
COVERED_APK = REPO / "fixtures/build/apps/covered-screens.apk"
TREE_CAP_APK = REPO / "fixtures/build/apps/tree-cap.apk"


class EfficiencyError(RuntimeError):
    pass


def utc_now():
    return benchlib.utc_now()


def sha256_file(path):
    return benchlib.sha256_file(path)


def find_binary(explicit, env_name, candidates):
    if explicit:
        return Path(explicit).resolve()
    env_value = os.environ.get(env_name)
    if env_value:
        return Path(env_value).resolve()
    target = os.environ.get("CARGO_TARGET_DIR")
    paths = []
    if target:
        paths.extend([Path(target) / "release" / candidates[0],
                      Path(target) / "debug" / candidates[0]])
    for profile in ("release", "debug"):
        paths.append(REPO / "target" / profile / candidates[0])
    for path in paths:
        if path.is_file():
            return path.resolve()
    return paths[0].resolve()


def text_of(response):
    if not isinstance(response, dict):
        raise EfficiencyError("tool result is not an object: %r" % (response,))
    if "content" in response:
        content = response.get("content") or []
    else:
        content = (response.get("result") or {}).get("content") or []
    if not content or content[0].get("type") != "text":
        raise EfficiencyError("tool result has no text envelope: %r" % (response,))
    return content[0].get("text") or ""


def text_bytes(response):
    return len(text_of(response).encode("utf-8"))


def parse_envelope(response):
    raw = text_of(response)
    try:
        value = json.loads(raw)
    except ValueError as exc:
        raise EfficiencyError("tool text is not JSON: %s" % exc)
    if not isinstance(value, dict):
        raise EfficiencyError("tool envelope is not an object")
    return value


def require_pass(response, tool):
    envelope = parse_envelope(response)
    if envelope.get("status") != "pass" and envelope.get("ok") is not True:
        error = envelope.get("error") or {}
        raise EfficiencyError("%s failed: %s %s"
                              % (tool, error.get("code"), error.get("message")))
    return envelope


class McpClient:
    def __init__(self, bin_path, env, timeout=120.0):
        self.timeout = timeout
        self.next_id = 0
        self.buffer = b""
        self.proc = subprocess.Popen(
            [str(bin_path)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            env=env,
            bufsize=0,
        )

    def _read_line(self, deadline):
        while b"\n" not in self.buffer:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise EfficiencyError("timeout waiting for MCP frame")
            ready, _, _ = select.select([self.proc.stdout], [], [], remaining)
            if not ready:
                raise EfficiencyError("timeout waiting for MCP frame")
            chunk = os.read(self.proc.stdout.fileno(), 1 << 20)
            if not chunk:
                raise EfficiencyError("MCP server closed stdout (exit %s)"
                                      % self.proc.poll())
            self.buffer += chunk
        line, self.buffer = self.buffer.split(b"\n", 1)
        line = line.strip()
        if not line:
            return None
        try:
            return json.loads(line)
        except ValueError as exc:
            raise EfficiencyError("MCP server wrote non-JSON: %s" % exc)

    def request(self, method, params=None, timeout=None):
        self.next_id += 1
        rid = self.next_id
        frame = {"jsonrpc": "2.0", "id": rid, "method": method}
        if params is not None:
            frame["params"] = params
        assert self.proc.stdin is not None
        self.proc.stdin.write((json.dumps(frame) + "\n").encode("utf-8"))
        self.proc.stdin.flush()
        deadline = time.monotonic() + (timeout or self.timeout)
        while True:
            reply = self._read_line(deadline)
            if reply is None:
                continue
            if reply.get("id") == rid:
                if "error" in reply:
                    raise EfficiencyError("%s returned JSON-RPC error: %s"
                                          % (method, reply["error"]))
                return reply.get("result") or {}

    def notify(self, method, params=None):
        frame = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            frame["params"] = params
        assert self.proc.stdin is not None
        self.proc.stdin.write((json.dumps(frame) + "\n").encode("utf-8"))
        self.proc.stdin.flush()

    def initialize(self):
        self.request("initialize", {
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {"name": "agent-efficiency", "version": "1"},
        })
        self.notify("notifications/initialized")

    def call_tool(self, name, arguments, timeout=None):
        return self.request("tools/call", {"name": name, "arguments": arguments},
                            timeout=timeout)

    def close(self):
        try:
            if self.proc.stdin:
                self.proc.stdin.close()
        except OSError:
            pass
        try:
            self.proc.wait(timeout=20)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait()


def mcp_env(raydo_bin, artifacts_dir, extra_roots=()):
    env = dict(os.environ)
    env["RAYDO_BIN"] = str(raydo_bin)
    roots = [str(REPO), str(artifacts_dir)]
    roots.extend(str(p) for p in extra_roots)
    env["RAYDO_ALLOWED_ROOTS"] = os.pathsep.join(roots)
    env["RAYDO_ARTIFACTS_DIR"] = str(artifacts_dir)
    env["RAYDO_MCP_QUIET"] = "1"
    for key in ("RAYDO_RUNTIME_DIR", "RAYDO_SESSION_SOCKET", "RAYDO_SESSION_DAEMON"):
        env.pop(key, None)
    if not env.get("RAYDO_FONT_DIR"):
        fallback = MAIN_ROOT / ".cache/boot/android-34/fonts"
        if fallback.is_dir():
            env["RAYDO_FONT_DIR"] = str(fallback)
    return env


def guide_text(envelope):
    result = envelope.get("result") or {}
    guide = result.get("guide")
    if isinstance(guide, str):
        return guide
    return ""


def guide_bytes(envelope):
    return len(guide_text(envelope).encode("utf-8"))


def find_key(value, key):
    if isinstance(value, dict):
        if key in value:
            return value[key]
        for item in value.values():
            found = find_key(item, key)
            if found is not None:
                return found
    elif isinstance(value, list):
        for item in value:
            found = find_key(item, key)
            if found is not None:
                return found
    return None


def count_tree_nodes(value):
    if isinstance(value, list):
        return sum(count_tree_nodes(item) for item in value)
    if isinstance(value, dict):
        total = 1 if ("class" in value or "text" in value or "children" in value) else 0
        for child in value.get("children") or []:
            total += count_tree_nodes(child)
        return total
    return 0


def covered_metrics(compact_nodes, occluded_hidden):
    compact_nodes = int(compact_nodes)
    occluded_hidden = int(occluded_hidden)
    denom = compact_nodes + occluded_hidden
    ratio = (float(occluded_hidden) / denom) if denom else None
    hard_ok = occluded_hidden >= 4 and compact_nodes == 2
    reasons = []
    if occluded_hidden < 4:
        reasons.append("occluded_hidden=%d (<4)" % occluded_hidden)
    if compact_nodes != 2:
        reasons.append("compact_nodes=%d (expected 2)" % compact_nodes)
    return {
        "value": ratio,
        "ratio": ratio,
        "compact_nodes": compact_nodes,
        "occluded_hidden": occluded_hidden,
        "hard_ok": hard_ok,
        "reasons": reasons,
    }


def tree_cap_metrics(serialized_bytes, page_size, tree_path_nodes,
                     tree_path_readable, violations=None):
    extra = list(violations or [])
    if serialized_bytes > MAX_REPLY_BYTES:
        extra.append("serialized_bytes=%d > %d" % (serialized_bytes, MAX_REPLY_BYTES))
    if page_size > DEFAULT_PAGE_SIZE:
        extra.append("page_size=%d > %d" % (page_size, DEFAULT_PAGE_SIZE))
    if not tree_path_readable:
        extra.append("tree_path unreadable")
    if tree_path_nodes is None or tree_path_nodes <= 100:
        extra.append("tree_path_nodes=%r (need >100)" % (tree_path_nodes,))
    ok = not extra
    return {
        "value": 1.0 if ok else 0.0,
        "compliance": 1.0 if ok else 0.0,
        "serialized_bytes": serialized_bytes,
        "page_size": page_size,
        "page_limit": DEFAULT_PAGE_SIZE,
        "reply_limit_bytes": MAX_REPLY_BYTES,
        "tree_path_nodes": tree_path_nodes,
        "tree_path_readable": bool(tree_path_readable),
        "violations": extra,
        "hard_ok": ok,
    }


def _metric(value, unit, category="agent_efficiency", direction="lower",
            metric_type="deterministic", samples=None, method=None, **extra):
    block = {
        "value": value,
        "samples": list(samples) if samples is not None else ([value] if value is not None else []),
        "unit": unit,
        "category": category,
        "direction": direction,
        "metric_type": metric_type,
        "state": "deterministic",
        "method": method or "",
        "n": len(samples) if samples is not None else (1 if value is not None else 0),
    }
    block.update(extra)
    return block


def evaluate_observations(obs):
    failures = []
    metrics = {}
    counter = obs.get("counter") or {}
    for key, ceiling in (
        ("mcp_counter_launch_bytes", 4096),
        ("mcp_counter_observe_bytes", 4096),
        ("mcp_counter_tree_bytes", 8192),
        ("mcp_counter_tap_bytes", 6144),
    ):
        value = counter.get(key)
        hard_ok = value is not None and value < ceiling
        metrics[key] = _metric(
            value, "bytes", hard_ceiling=ceiling, hard_mode="<",
            hard_ok=hard_ok,
            method="content[0].text UTF-8 bytes of the default raydo-mcp reply",
        )
        if not hard_ok:
            failures.append("%s=%r violates < %d" % (key, value, ceiling))
    seq_bytes = counter.get("mcp_sequence_total_bytes")
    if seq_bytes is None and all(
        counter.get(k) is not None
        for k in (
            "mcp_counter_launch_bytes",
            "mcp_counter_observe_bytes",
            "mcp_counter_tree_bytes",
            "mcp_counter_tap_bytes",
        )
    ):
        seq_bytes = (
            counter["mcp_counter_launch_bytes"]
            + counter["mcp_counter_observe_bytes"]
            + counter["mcp_counter_tree_bytes"]
            + counter["mcp_counter_tap_bytes"]
        )
    seq_bytes_ok = seq_bytes is not None and seq_bytes < 12288
    metrics["mcp_sequence_total_bytes"] = _metric(
        seq_bytes, "bytes", hard_ceiling=12288, hard_mode="<",
        hard_ok=seq_bytes_ok,
        method="launch + observe + tree + tap UTF-8 bytes",
    )
    if not seq_bytes_ok:
        failures.append("mcp_sequence_total_bytes=%r violates < 12288" % (seq_bytes,))
    seq_tokens = counter.get("mcp_sequence_total_tokens")
    if seq_tokens is None:
        seq_tokens = int(math.ceil(seq_bytes / 4.0)) if seq_bytes is not None else None
    seq_tok_ok = seq_tokens is not None and seq_tokens < 3072
    metrics["mcp_sequence_total_tokens"] = _metric(
        seq_tokens, "tokens", hard_ceiling=3072, hard_mode="<",
        hard_ok=seq_tok_ok,
        method="ceil((launch + observe + tree + tap bytes) / 4)",
    )
    if not seq_tok_ok:
        failures.append("mcp_sequence_total_tokens=%r violates < 3072" % (seq_tokens,))
    launch_bytes = counter.get("mcp_counter_launch_bytes") or 0
    tokens = counter.get("mcp_counter_launch_tokens")
    if tokens is None and launch_bytes:
        tokens = math.ceil(len(counter.get("mcp_counter_launch_text", "")) / 4.0) if counter.get("mcp_counter_launch_text") else math.ceil(launch_bytes / 4.0)
    if counter.get("mcp_counter_launch_text") is not None:
        tokens = math.ceil(len(counter["mcp_counter_launch_text"]) / 4.0)
    hard_tokens = tokens is not None and tokens < 1024
    metrics["mcp_counter_launch_tokens"] = _metric(
        tokens, "tokens", hard_ceiling=1024, hard_mode="<", hard_ok=hard_tokens,
        method="ceil(chars/4) of the raydo_launch lean reply",
    )
    if not hard_tokens:
        failures.append("mcp_counter_launch_tokens=%r violates < 1024" % (tokens,))
    help_obs = obs.get("help") or {}
    for key, ceiling, mode in (
        ("mcp_help_skeleton_bytes", 3072, "<"),
        ("mcp_help_max_topic_bytes", 12800, "<="),
    ):
        value = help_obs.get(key)
        if mode == "<":
            hard_ok = value is not None and value < ceiling
        else:
            hard_ok = value is not None and value <= ceiling
        metrics[key] = _metric(
            value, "bytes", hard_ceiling=ceiling, hard_mode=mode, hard_ok=hard_ok,
            method="raydo_help guide text UTF-8 bytes",
        )
        if not hard_ok:
            failures.append("%s=%r violates %s %d" % (key, value, mode, ceiling))
    metrics["mcp_help_max_topic_bytes"]["topic_max"] = help_obs.get("max_topic_name")
    metrics["mcp_help_max_topic_bytes"]["topics"] = help_obs.get("topics") or {}
    covered = obs.get("covered") or {}
    cov = covered_metrics(covered.get("compact_nodes", 0),
                          covered.get("occluded_hidden", 0))
    metrics["covered_occlusion_ratio"] = _metric(
        cov["value"], "ratio", direction="higher", hard_ok=cov["hard_ok"],
        method="occluded_hidden / (compact_nodes + occluded_hidden) on covered-screens mode=covered",
        compact_nodes=cov["compact_nodes"],
        occluded_hidden=cov["occluded_hidden"],
        hard_reasons=cov["reasons"],
    )
    if not cov["hard_ok"]:
        failures.append("covered_occlusion_ratio: " + "; ".join(cov["reasons"]))
    tree_cap = obs.get("tree_cap") or {}
    tr = tree_cap_metrics(
        int(tree_cap.get("serialized_bytes") or 0),
        int(tree_cap.get("page_size") or 0),
        tree_cap.get("tree_path_nodes"),
        bool(tree_cap.get("tree_path_readable")),
        tree_cap.get("violations"),
    )
    metrics["tree_cap_compliance"] = _metric(
        tr["value"], "fraction", direction="higher",
        hard_ceiling=1.0, hard_mode=">=", hard_ok=tr["hard_ok"],
        violations=tr["violations"],
        method="default raydo_observe_tree reply <=20 KiB, page <=40, tree_path >100 raw nodes",
        serialized_bytes=tr["serialized_bytes"],
        page_size=tr["page_size"],
        tree_path_nodes=tr["tree_path_nodes"],
        tree_path_readable=tr["tree_path_readable"],
    )
    if not tr["hard_ok"]:
        failures.append("tree_cap_compliance: " + "; ".join(tr["violations"]))
    overhead = obs.get("overhead")
    if obs.get("skip_overhead"):
        pass
    elif overhead:
        samples = [float(v) for v in overhead.get("samples") or [] if v is not None]
        median = overhead.get("median")
        if median is None and samples:
            median = benchlib.percentile(samples, 50)
        metrics["mcp_overhead_ms"] = _metric(
            median, "ms", category="latency", direction="lower",
            metric_type="latency", samples=samples,
            method="median(raydo-mcp raydo_inspect) - median(bare raydo inspect --json)",
            baseline_cli_median_ms=overhead.get("cli_median_ms"),
            mcp_median_ms=overhead.get("mcp_median_ms"),
            cli_samples=overhead.get("cli_samples"),
            mcp_samples=overhead.get("mcp_samples"),
            iterations=overhead.get("iterations"),
            state="warm",
        )
    else:
        failures.append("mcp_overhead_ms not measured")
    refapp = obs.get("refapp")
    if refapp:
        value = refapp.get("inspect_bytes")
        hard_ok = value is not None and value < 4096
        metrics["mcp_refapp_inspect_bytes"] = _metric(
            value, "bytes", hard_ceiling=4096, hard_mode="<", hard_ok=hard_ok,
            method="optional RAYDO_REFAPP_APK raydo_inspect reply bytes",
        )
        if not hard_ok:
            failures.append("mcp_refapp_inspect_bytes=%r violates < 4096" % (value,))
    for key, block in list(metrics.items()):
        if block.get("value") is None:
            failures.append("%s missing value" % key)
    return metrics, sorted(set(failures))


def measure_counter(client, apk):
    session_id = "c%x" % (os.getpid() & 0xFFFF)
    out = {}
    failures = []
    try:
        launch = client.call_tool("raydo_launch", {
            "apk": str(apk), "base": {"session_id": session_id}, "settle": "fast"})
        require_pass(launch, "raydo_launch")
        raw = text_of(launch)
        out["mcp_counter_launch_bytes"] = len(raw.encode("utf-8"))
        out["mcp_counter_launch_text"] = raw
        observe = client.call_tool("raydo_observe", {"session_id": session_id})
        require_pass(observe, "raydo_observe")
        out["mcp_counter_observe_bytes"] = text_bytes(observe)
        tree = client.call_tool("raydo_observe_tree", {"session_id": session_id})
        tree_env = require_pass(tree, "raydo_observe_tree")
        tree_result = tree_env.get("result") or {}
        compact = (tree_result.get("tree") or {}).get("compact")
        if compact is not True:
            failures.append("counter default raydo_observe_tree is not compact")
        out["mcp_counter_tree_bytes"] = text_bytes(tree)
        tap = client.call_tool("raydo_tap", {"session_id": session_id, "id": "inc"})
        tap_env = require_pass(tap, "raydo_tap")
        tap_result = tap_env.get("result") or {}
        if tap_result.get("state_changed") is False:
            failures.append("counter tap reported state_changed=false")
        out["mcp_counter_tap_bytes"] = text_bytes(tap)
        seq_total = (
            out["mcp_counter_launch_bytes"]
            + out["mcp_counter_observe_bytes"]
            + out["mcp_counter_tree_bytes"]
            + out["mcp_counter_tap_bytes"]
        )
        out["mcp_sequence_total_bytes"] = seq_total
        out["mcp_sequence_total_tokens"] = int(math.ceil(seq_total / 4.0))
    finally:
        try:
            destroy = client.call_tool("raydo_destroy", {"session_id": session_id})
            parse_envelope(destroy)
        except Exception:
            pass
    if failures:
        raise EfficiencyError("; ".join(failures))
    return out


def measure_help(client):
    skeleton_reply = client.call_tool("raydo_help", {})
    skeleton_env = require_pass(skeleton_reply, "raydo_help")
    skeleton_raw = text_of(skeleton_reply)
    skeleton_guide = guide_bytes(skeleton_env)
    skeleton_bytes = skeleton_guide if skeleton_guide else len(skeleton_raw.encode("utf-8"))
    result = skeleton_env.get("result") or {}
    topics = result.get("guide_topics")
    if not isinstance(topics, list) or not topics:
        topics = list(TOPICS)
    topics = [str(t) for t in topics if str(t) != "all"]
    per_topic = {}
    max_name = None
    max_bytes = None
    for topic in topics:
        reply = client.call_tool("raydo_help", {"topic": topic})
        env = require_pass(reply, "raydo_help topic=%s" % topic)
        gbytes = guide_bytes(env)
        if not gbytes:
            gbytes = text_bytes(reply)
        per_topic[topic] = gbytes
        if max_bytes is None or gbytes > max_bytes:
            max_bytes = gbytes
            max_name = topic
    return {
        "mcp_help_skeleton_bytes": skeleton_bytes,
        "mcp_help_skeleton_reply_bytes": len(skeleton_raw.encode("utf-8")),
        "mcp_help_max_topic_bytes": max_bytes,
        "max_topic_name": max_name,
        "topics": per_topic,
    }


def measure_covered(client, apk):
    session_id = "eff-covered-%d" % os.getpid()
    try:
        launch = client.call_tool("raydo_launch", {
            "apk": str(apk),
            "base": {"session_id": session_id},
            "extras": {"mode": "covered"},
            "settle": "strict",
        })
        env = require_pass(launch, "raydo_launch covered-screens")
        result = env.get("result") or {}
        tree = result.get("tree") or {}
        compact_nodes = result.get("node_count")
        if compact_nodes is None:
            compact_nodes = tree.get("node_count")
        if compact_nodes is None:
            compact_nodes = len(tree.get("nodes") or [])
        occluded_hidden = find_key(result, "occluded_hidden")
        if occluded_hidden is None:
            occluded_hidden = 0
        return {
            "compact_nodes": int(compact_nodes),
            "occluded_hidden": int(occluded_hidden),
        }
    finally:
        try:
            destroy = client.call_tool("raydo_destroy", {"session_id": session_id})
            parse_envelope(destroy)
        except Exception:
            pass


def measure_tree_cap(client, apk):
    session_id = "eff-treecap-%d" % os.getpid()
    try:
        launch = client.call_tool("raydo_launch", {
            "apk": str(apk),
            "base": {"session_id": session_id},
            "settle": "strict",
        })
        require_pass(launch, "raydo_launch tree-cap")
        reply = client.call_tool("raydo_observe_tree", {"session_id": session_id})
        env = require_pass(reply, "raydo_observe_tree tree-cap")
        result = env.get("result") or {}
        tree = result.get("tree") or {}
        nodes = tree.get("nodes") or []
        page_size = tree.get("returned")
        if not isinstance(page_size, int):
            page_size = len(nodes)
        tree_path = result.get("tree_path") or tree.get("tree_path")
        readable = False
        raw_nodes = None
        if isinstance(tree_path, str) and tree_path:
            try:
                doc = json.loads(Path(tree_path).read_text())
                raw_nodes = count_tree_nodes(doc.get("nodes"))
                readable = True
            except (OSError, ValueError):
                readable = False
        return {
            "serialized_bytes": text_bytes(reply),
            "page_size": page_size,
            "tree_path": tree_path,
            "tree_path_readable": readable,
            "tree_path_nodes": raw_nodes,
            "compact": tree.get("compact"),
            "node_count": result.get("node_count"),
            "tree_complete": result.get("tree_complete"),
            "violations": [],
        }
    finally:
        try:
            destroy = client.call_tool("raydo_destroy", {"session_id": session_id})
            parse_envelope(destroy)
        except Exception:
            pass


def measure_overhead(client, raydo_bin, apk, iterations=20, warmup=3, timeout=120.0):
    def bare_once():
        start = time.perf_counter()
        proc = subprocess.run(
            [str(raydo_bin), "inspect", str(apk), "--json"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=timeout,
        )
        elapsed = (time.perf_counter() - start) * 1000.0
        if proc.returncode != 0:
            raise EfficiencyError("bare raydo inspect exited %d" % proc.returncode)
        return elapsed

    def mcp_once(index):
        start = time.perf_counter()
        response = client.call_tool(
            "raydo_inspect",
            {"base": {"request_id": "eff-inspect-%d" % index}, "apk": str(apk)},
            timeout=timeout,
        )
        elapsed = (time.perf_counter() - start) * 1000.0
        require_pass(response, "raydo_inspect")
        return elapsed

    for i in range(warmup):
        bare_once()
        mcp_once(i)
    cli_samples = []
    mcp_samples = []
    for i in range(int(iterations)):
        cli_samples.append(round(bare_once(), 4))
        mcp_samples.append(round(mcp_once(warmup + i), 4))
    out = overhead_summary(cli_samples, mcp_samples)
    out["iterations"] = int(iterations)
    out["warmup"] = int(warmup)
    return out


def overhead_summary(cli_samples, mcp_samples):
    paired = [round(m - c, 4) for m, c in zip(mcp_samples, cli_samples)]
    cli_median = benchlib.percentile(cli_samples, 50)
    mcp_median = benchlib.percentile(mcp_samples, 50)
    overhead = round(mcp_median - cli_median, 4)
    return {
        "samples": [overhead],
        "paired_samples": paired,
        "median": overhead,
        "cli_median_ms": round(cli_median, 4),
        "mcp_median_ms": round(mcp_median, 4),
        "cli_samples": list(cli_samples),
        "mcp_samples": list(mcp_samples),
        "raw_samples": [overhead],
    }


def measure_refapp(client, apk):
    response = client.call_tool("raydo_inspect", {
        "apk": str(apk), "base": {"request_id": "eff-refapp-inspect"}})
    require_pass(response, "raydo_inspect refapp")
    return {"inspect_bytes": text_bytes(response), "apk": str(apk)}


def host_snapshot():
    if benchlib.isolation_mode():
        info = benchlib.isolation_info()
        some = ((info.get("cpu_pressure") or {}).get("some") or {})
        return {
            "utc": utc_now(),
            "isolation": info.get("mode"),
            "mem_available_gib": info.get("memory_available_gib"),
            "mem_total_gib": info.get("memory_total_gib"),
            "memory_headroom_gib": info.get("memory_headroom_gib"),
            "cpu_pressure_some_avg10": some.get("avg10"),
            "cpu_affinity": info.get("cpu_affinity"),
            "cpuset_cpus_effective": info.get("cpuset_cpus_effective"),
        }
    return {**benchlib.read_meminfo(), **benchlib.read_loadavg(), "utc": utc_now()}


def run_live(args, mcp_bin, raydo_bin):
    artifacts = Path(args.artifacts).resolve()
    artifacts.mkdir(parents=True, exist_ok=True)
    roots = []
    for apk in (args.counter_apk, args.covered_apk, args.tree_cap_apk,
                args.refapp_apk):
        if apk:
            p = Path(apk).resolve()
            if not str(p).startswith(str(REPO) + os.sep):
                roots.append(p.parent)
    env = mcp_env(raydo_bin, artifacts, extra_roots=roots)
    host_before = host_snapshot()
    client = McpClient(mcp_bin, env, timeout=args.timeout)
    try:
        client.initialize()
        help_obs = measure_help(client)
        counter_obs = measure_counter(client, Path(args.counter_apk).resolve())
        covered_obs = measure_covered(client, Path(args.covered_apk).resolve())
        tree_obs = measure_tree_cap(client, Path(args.tree_cap_apk).resolve())
        overhead = None
        if not args.skip_overhead:
            overhead = measure_overhead(client, raydo_bin,
                                        Path(args.counter_apk).resolve(),
                                        iterations=args.overhead_reps,
                                        timeout=args.timeout)
        refapp_obs = None
        refapp_path = args.refapp_apk or os.environ.get("RAYDO_REFAPP_APK")
        if refapp_path and Path(refapp_path).is_file():
            try:
                refapp_obs = measure_refapp(client, Path(refapp_path).resolve())
            except Exception as exc:
                refapp_obs = {"error": str(exc), "inspect_bytes": None}
    finally:
        client.close()
    host_after = host_snapshot()
    return {
        "help": help_obs,
        "counter": counter_obs,
        "covered": covered_obs,
        "tree_cap": tree_obs,
        "overhead": overhead,
        "skip_overhead": bool(args.skip_overhead),
        "refapp": refapp_obs,
        "host_before": host_before,
        "host_after": host_after,
        "artifacts": str(artifacts),
    }


def build_report(args, mcp_bin, raydo_bin, observations):
    metrics, failures = evaluate_observations(observations)
    hard_ok = not failures
    ok = hard_ok
    return {
        "schema": "raydo-agent-efficiency/1",
        "phase": "agent_efficiency",
        "utc": utc_now(),
        "tool": "tools/bench/agent_efficiency.py",
        "mcp_bin": str(mcp_bin),
        "raydo_bin": str(raydo_bin),
        "mcp_binary_sha256": sha256_file(mcp_bin) if Path(mcp_bin).is_file() else None,
        "binary_sha256": sha256_file(raydo_bin) if Path(raydo_bin).is_file() else None,
        "artifacts": observations.get("artifacts"),
        "env": {
            "RAYDO_REFAPP_APK": os.environ.get("RAYDO_REFAPP_APK"),
            "overhead_reps": args.overhead_reps,
        },
        "host_before": observations.get("host_before"),
        "host_after": observations.get("host_after"),
        "checks": {
            "counter": {k: v for k, v in (observations.get("counter") or {}).items()
                        if k != "mcp_counter_launch_text"},
            "help": observations.get("help"),
            "covered": observations.get("covered"),
            "tree_cap": observations.get("tree_cap"),
            "overhead": {k: v for k, v in (observations.get("overhead") or {}).items()
                         if k not in ("samples", "cli_samples", "mcp_samples", "raw_samples")}
            if observations.get("overhead") else None,
            "refapp": observations.get("refapp"),
        },
        "metrics": metrics,
        "hard_ok": hard_ok,
        "ok": ok,
        "overall_verdict": "PASS" if ok else "REGRESSION",
        "failures": failures,
        "errors": [],
    }


def default_apk(path, default):
    return str(Path(path).resolve()) if path else str(default.resolve())


def main(argv=None):
    parser = argparse.ArgumentParser(description="Raydo agent efficiency benchmark")
    parser.add_argument("--mcp-bin")
    parser.add_argument("--raydo", "--raydo-bin", dest="raydo")
    parser.add_argument("--counter-apk", default=str(COUNTER_APK))
    parser.add_argument("--covered-apk", default=str(COVERED_APK))
    parser.add_argument("--tree-cap-apk", default=str(TREE_CAP_APK))
    parser.add_argument("--refapp-apk")
    parser.add_argument("--artifacts",
                        default=str(REPO / (".cache/metrics/agent-efficiency/%d" % os.getpid())))
    parser.add_argument("--overhead-reps", type=int, default=20)
    parser.add_argument("--skip-overhead", action="store_true")
    parser.add_argument("--timeout", type=float, default=120.0)
    parser.add_argument("--out")
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args(argv)
    args.counter_apk = default_apk(args.counter_apk, COUNTER_APK)
    args.covered_apk = default_apk(args.covered_apk, COVERED_APK)
    args.tree_cap_apk = default_apk(args.tree_cap_apk, TREE_CAP_APK)
    if args.refapp_apk:
        args.refapp_apk = str(Path(args.refapp_apk).resolve())
    mcp_bin = find_binary(args.mcp_bin, "RAYDO_MCP_BIN", ["raydo-mcp"])
    raydo_bin = find_binary(args.raydo, "RAYDO_BIN", ["raydo"])
    missing = [str(p) for p in (mcp_bin, raydo_bin) if not Path(p).is_file()]
    missing.extend(str(p) for p in (args.counter_apk, args.covered_apk,
                                    args.tree_cap_apk) if not Path(p).is_file())
    if missing:
        print("agent_efficiency: missing prerequisite(s): %s" % ", ".join(missing),
              file=sys.stderr)
        return 2
    try:
        observations = run_live(args, mcp_bin, raydo_bin)
        report = build_report(args, mcp_bin, raydo_bin, observations)
    except Exception as exc:
        report = {
            "schema": "raydo-agent-efficiency/1",
            "phase": "agent_efficiency",
            "utc": utc_now(),
            "tool": "tools/bench/agent_efficiency.py",
            "mcp_bin": str(mcp_bin),
            "raydo_bin": str(raydo_bin),
            "metrics": {},
            "hard_ok": False,
            "ok": False,
            "overall_verdict": "REGRESSION",
            "failures": [],
            "errors": ["%s: %s" % (type(exc).__name__, exc)],
        }
    if args.out:
        Path(args.out).parent.mkdir(parents=True, exist_ok=True)
        Path(args.out).write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
    if args.json:
        print(json.dumps(report, indent=2, sort_keys=True))
    else:
        print("agent_efficiency: %s hard_ok=%s ok=%s"
              % (report["overall_verdict"], report["hard_ok"], report["ok"]))
        for key in sorted(report.get("metrics") or {}):
            block = report["metrics"][key]
            print("  %-32s %s %s" % (key, block.get("value"), block.get("unit") or ""))
        for failure in report.get("failures") or []:
            print("  FAIL %s" % failure)
        for error in report.get("errors") or []:
            print("  ERROR %s" % error)
    return 0 if report.get("ok") else 1


if __name__ == "__main__":
    raise SystemExit(main())
