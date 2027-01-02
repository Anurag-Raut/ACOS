#!/usr/bin/env python3
import argparse
import json
import os
import re
import shlex
import signal
import subprocess
import sys
import time
import urllib.parse
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
SESSION = "s_cli"
COMMAND_TIMEOUT = 60


def parse_scalar(text):
    text = text.strip()
    if len(text) >= 2 and text[0] == '"' and text[-1] == '"':
        try:
            return json.loads(text)
        except ValueError:
            return text[1:-1]
    if len(text) >= 2 and text[0] == "'" and text[-1] == "'":
        return text[1:-1]
    return text


def parse_xy(text):
    parts = text.split(",")
    if len(parts) != 2:
        raise ValueError("bad coordinates: %s" % text)
    return int(parts[0]), int(parts[1])


def parse_fraction(text):
    parts = text.split(",")
    if len(parts) != 2:
        raise ValueError("bad relative point: %s" % text)
    values = (float(parts[0]), float(parts[1]))
    if any(v < 0.0 or v > 1.0 for v in values):
        raise ValueError("relative point out of bounds: %s" % text)
    return values


SELECTOR_KINDS = ("text", "desc", "id", "descsub")


def parse_action(text):
    tokens = shlex.split(text)
    if not tokens:
        raise ValueError("empty action")
    name = tokens[0]
    if name == "launch" and len(tokens) == 1:
        return {"raw": text, "op": "launch"}
    if name == "wait" and len(tokens) == 2:
        return {"raw": text, "op": "wait", "seconds": float(tokens[1])}
    if name == "pick_tree" and len(tokens) == 2:
        return {"raw": text, "op": "pick_tree", "path": tokens[1]}
    if name == "type" and len(tokens) == 2:
        return {"raw": text, "op": "type", "value": tokens[1]}
    if name == "key" and len(tokens) == 2 and tokens[1] == "back":
        return {"raw": text, "op": "key", "key": tokens[1]}
    if name == "swipe" and len(tokens) == 2:
        parts = tokens[1].split(",")
        if len(parts) != 4:
            raise ValueError("bad swipe: %s" % text)
        return {"raw": text, "op": "swipe", "points": [int(p) for p in parts]}
    if name == "swipe" and len(tokens) == 6 and tokens[1] == "at" and tokens[2] in SELECTOR_KINDS:
        return {"raw": text, "op": "swipe_at", "kind": tokens[2], "value": tokens[3],
                "start": parse_fraction(tokens[4]), "end": parse_fraction(tokens[5])}
    if name == "fill_dialog" and len(tokens) == 3:
        return {"raw": text, "op": "fill_dialog", "row": tokens[1], "value": tokens[2]}
    if name == "tap" and len(tokens) >= 3:
        kind = tokens[1]
        if kind == "xy" and len(tokens) == 3:
            x, y = parse_xy(tokens[2])
            return {"raw": text, "op": "tap_xy", "x": x, "y": y}
        if kind in ("at", "right", "below") and len(tokens) >= 4 and tokens[2] in SELECTOR_KINDS:
            action = {"raw": text, "op": "tap_" + kind, "kind": tokens[2], "value": tokens[3]}
            rest = tokens[4:]
            if kind == "at":
                if len(rest) != 1:
                    raise ValueError("bad relative tap: %s" % text)
                action["point"] = parse_fraction(rest[0])
            elif rest:
                if len(rest) != 2 or rest[0] != "--index":
                    raise ValueError("bad tap options: %s" % text)
                action["index"] = int(rest[1])
            return action
        if kind in SELECTOR_KINDS:
            value = tokens[2]
            index = None
            rest = tokens[3:]
            if rest:
                if len(rest) != 2 or rest[0] != "--index":
                    raise ValueError("bad tap options: %s" % text)
                index = int(rest[1])
            return {"raw": text, "op": "tap_" + kind, "value": value, "index": index}
    if name == "fill" and len(tokens) == 4:
        kind = tokens[1]
        if kind == "text":
            return {"raw": text, "op": "fill_text", "hint": tokens[2], "value": tokens[3]}
        if kind == "xy":
            x, y = parse_xy(tokens[2])
            return {"raw": text, "op": "fill_xy", "x": x, "y": y, "value": tokens[3]}
    if name == "fill" and len(tokens) >= 5 and tokens[1] in ("at", "right", "below") and tokens[2] in SELECTOR_KINDS:
        action = {"raw": text, "op": "fill_" + tokens[1], "kind": tokens[2], "value": tokens[3]}
        if tokens[1] == "at":
            if len(tokens) != 6:
                raise ValueError("bad relative fill: %s" % text)
            action["point"] = parse_fraction(tokens[4])
            action["text"] = tokens[5]
        else:
            if len(tokens) != 5:
                raise ValueError("bad relative fill: %s" % text)
            action["text"] = tokens[4]
        return action
    raise ValueError("unknown action: %s" % text)


def parse_tasks(path):
    tasks = []
    current = None
    section = None
    for raw in Path(path).read_text().splitlines():
        if not raw.strip() or raw.lstrip().startswith("#"):
            continue
        indent = len(raw) - len(raw.lstrip(" "))
        stripped = raw.strip()
        if stripped == "tasks:":
            continue
        if indent == 2 and stripped.startswith("- app:"):
            current = {
                "app": parse_scalar(stripped[len("- app:"):].strip()),
                "framework": "",
                "final_text": "",
                "setup": [],
                "steps": [],
            }
            tasks.append(current)
            section = None
            continue
        if current is None:
            continue
        if indent == 4:
            if stripped.startswith("framework:"):
                current["framework"] = parse_scalar(stripped.split(":", 1)[1])
                section = None
            elif stripped.startswith("final_text:"):
                current["final_text"] = parse_scalar(stripped.split(":", 1)[1])
                section = None
            elif stripped == "setup:":
                section = "setup"
            elif stripped == "steps:":
                section = "steps"
            else:
                raise ValueError("unknown task field: %s" % stripped)
        elif indent >= 6 and stripped.startswith("- "):
            if section not in ("setup", "steps"):
                raise ValueError("action outside setup/steps: %s" % stripped)
            current[section].append(parse_action(stripped[2:].strip()))
        else:
            raise ValueError("unparsed line: %s" % raw)
    return tasks


def read_manifest(path):
    rows = {}
    lines = Path(path).read_text().splitlines()
    header = lines[0].split("\t")
    for line in lines[1:]:
        if not line.strip():
            continue
        parts = line.split("\t")
        while len(parts) < len(header):
            parts.append("")
        row = dict(zip(header, parts))
        rows[row["name"].strip()] = row
    return rows


def resolve_raydo(explicit):
    if explicit:
        return Path(explicit).resolve()
    if os.environ.get("RAYDO_BIN"):
        return Path(os.environ["RAYDO_BIN"]).resolve()
    roots = []
    if os.environ.get("CARGO_TARGET_DIR"):
        roots.append(Path(os.environ["CARGO_TARGET_DIR"]) / "release")
    roots.extend([REPO / ".cache/target/release", REPO / "target/release", REPO / "target/debug"])
    for root in roots:
        candidate = root / "raydo"
        if candidate.is_file():
            return candidate.resolve()
    return roots[0] / "raydo"


def run_cli(raydo, args, env, timeout=COMMAND_TIMEOUT):
    try:
        proc = subprocess.run([str(raydo), *args], env=env, capture_output=True,
                              text=True, timeout=timeout)
        out = proc.stdout or ""
        envelope = None
        try:
            envelope = json.loads(out)
        except ValueError:
            for line in reversed(out.splitlines()):
                line = line.strip()
                if line.startswith("{"):
                    try:
                        envelope = json.loads(line)
                        break
                    except ValueError:
                        continue
        return proc.returncode, envelope, proc.stderr or "", False
    except subprocess.TimeoutExpired as exc:
        out = exc.stdout if isinstance(exc.stdout, str) else (exc.stdout or b"").decode("utf-8", "replace")
        err = exc.stderr if isinstance(exc.stderr, str) else (exc.stderr or b"").decode("utf-8", "replace")
        return None, None, err or out, True


def env_status(envelope, timed_out):
    if timed_out:
        return False, "TIMEOUT", "command timed out"
    if not isinstance(envelope, dict):
        return False, "NO_JSON", "command produced no JSON envelope"
    error = envelope.get("error") or {}
    ok = envelope.get("ok")
    status = envelope.get("status")
    if ok is True and status not in ("fail", "error", "blocked"):
        return True, None, None
    code = error.get("code") or envelope.get("code") or "UNKNOWN"
    message = error.get("message") or error.get("hint") or ""
    if not message and isinstance(error.get("details"), dict):
        message = error["details"].get("message") or error["details"].get("reason") or ""
    return False, str(code), str(message)


def one_line(text, limit=200):
    value = " ".join(str(text or "").split())
    if not value:
        return "-"
    if len(value) > limit:
        value = value[:limit - 3] + "..."
    return value


def parse_bounds(value):
    match = re.match(r"\[(-?\d+),(-?\d+)\]\[(-?\d+),(-?\d+)\]", str(value or ""))
    if not match:
        return None
    return tuple(int(v) for v in match.groups())


def collect_nodes(obj, out):
    if isinstance(obj, dict):
        if "bounds" in obj and any(k in obj for k in ("clickable", "class", "text", "visible")):
            out.append(obj)
            for child in obj.get("children") or []:
                collect_nodes(child, out)
            return
        for value in obj.values():
            collect_nodes(value, out)
    elif isinstance(obj, list):
        for item in obj:
            collect_nodes(item, out)


def node_visible(node):
    return node.get("visible") is not False and node.get("occluded") is not True


def visible_nodes(nodes):
    return [n for n in nodes if node_visible(n)]


def ordered_visible_nodes(nodes):
    indexed = list(enumerate(visible_nodes(nodes)))
    indexed.sort(key=lambda pair: (
        -(pair[1].get("window_z") if isinstance(pair[1].get("window_z"), int) else 0),
        pair[0],
    ))
    return [node for _, node in indexed]


def selector_matches(nodes, op, value):
    matches = []
    for node in ordered_visible_nodes(nodes):
        if op == "tap_text":
            matched = value in (node.get("text"), node.get("hint"))
        elif op == "tap_desc":
            matched = node.get("content_desc") == value
        elif op == "tap_id":
            rid = node.get("resource_id") or ""
            matched = rid == value or ("/" in rid and rid.rsplit("/", 1)[1] == value)
        elif op == "tap_descsub":
            matched = value in str(node.get("content_desc") or "")
        else:
            matched = False
        if matched:
            matches.append(node)
    return matches


def tap_point(node):
    rect = parse_bounds(node.get("visible_bounds")) or parse_bounds(node.get("bounds"))
    if not rect:
        return None
    x1, y1, x2, y2 = rect
    return (x1 + x2) // 2, (y1 + y2) // 2


def node_rect(node):
    return parse_bounds(node.get("visible_bounds")) or parse_bounds(node.get("bounds"))


def relative_point(node, fraction):
    rect = node_rect(node)
    if not rect:
        return None
    x1, y1, x2, y2 = rect
    fx, fy = fraction
    return int(round(x1 + (x2 - x1) * fx)), int(round(y1 + (y2 - y1) * fy))


def is_editable(node):
    return "EditText" in str(node.get("class") or "") or node.get("editable") is True


def target_right(anchor, nodes, editable):
    a = node_rect(anchor)
    if not a:
        return None
    ax1, ay1, ax2, ay2 = a
    best = None
    for node in ordered_visible_nodes(nodes):
        if node is anchor:
            continue
        if editable and not is_editable(node):
            continue
        if not editable and not node.get("clickable"):
            continue
        r = node_rect(node)
        if not r:
            continue
        x1, y1, x2, y2 = r
        if x1 < ax2:
            continue
        vertical_gap = max(0, y1 - ay2, ay1 - y2)
        if vertical_gap > 160:
            continue
        key = (vertical_gap, x1 - ax2, abs((y1 + y2) - (ay1 + ay2)))
        if best is None or key < best[0]:
            best = (key, node)
    return best[1] if best else None


def target_below(anchor, nodes, editable):
    a = node_rect(anchor)
    if not a:
        return None
    ax1, ay1, ax2, ay2 = a
    best = None
    for node in ordered_visible_nodes(nodes):
        if node is anchor:
            continue
        if editable and not is_editable(node):
            continue
        if not editable and not node.get("clickable"):
            continue
        r = node_rect(node)
        if not r:
            continue
        x1, y1, x2, y2 = r
        if y1 < ay2:
            continue
        if min(x2, ax2) <= max(x1, ax1):
            continue
        key = (y1 - ay2, abs((x1 + x2) - (ax1 + ax2)))
        if best is None or key < best[0]:
            best = (key, node)
    return best[1] if best else None


def visible_texts(nodes):
    texts = []
    for node in visible_nodes(nodes):
        for field in ("text", "content_desc"):
            value = node.get(field)
            if isinstance(value, str) and value.strip():
                texts.append(value)
    return texts


def process_has_runtime(pid, runtime):
    try:
        raw = Path("/proc/%d/environ" % int(pid)).read_bytes()
    except OSError:
        return False
    return ("RAYDO_RUNTIME_DIR=" + str(runtime)).encode() in raw.split(b"\0")


def serve_pids(runtime):
    """Return the PIDs of this run's `raydo serve`, not of the `raydo-netd serve` all runs share."""
    pids = set()
    for proc in Path("/proc").glob("[0-9]*"):
        try:
            argv = (proc / "cmdline").read_bytes().split(b"\0")
        except OSError:
            continue
        if (os.path.basename(argv[0]) == b"raydo" and b"serve" in argv[1:]
                and process_has_runtime(proc.name, runtime)):
            pids.add(int(proc.name))
    return pids


def stop_daemon(pids, runtime):
    targets = {pid for pid in set(pids) | serve_pids(runtime) if pid}
    for sig, wait_secs in ((signal.SIGTERM, 5.0), (signal.SIGKILL, 2.0)):
        for pid in targets:
            if process_has_runtime(pid, runtime):
                try:
                    os.kill(int(pid), sig)
                except OSError:
                    pass
        deadline = time.time() + wait_secs
        while any(process_has_runtime(pid, runtime) for pid in targets):
            if time.time() >= deadline:
                break
            time.sleep(0.1)
        else:
            return
    pids.clear()


def start_daemon(raydo, env, pids):
    _rc, reply, _err, _to = run_cli(
        raydo, ["serve", "--detach", "--json", "--engine", "art", "--idle-timeout", "600"], env)
    if isinstance(reply, dict):
        for key in ("pid", "daemon_pid"):
            if reply.get(key):
                pids.add(int(reply[key]))


def close_session(raydo, env, pids, runtime):
    _rc, reply, _err, timed_out = run_cli(
        raydo, ["session", "destroy", "--session", SESSION, "--json"], env)
    if env_status(reply, timed_out)[0]:
        return
    stop_daemon(pids, runtime)
    start_daemon(raydo, env, pids)


def slug(text, limit=48):
    value = re.sub(r"[^A-Za-z0-9_.-]+", "_", str(text)).strip("._")
    return (value or "step")[:limit]


def observe_and_save(raydo, env, attempt_dir, stem):
    png = attempt_dir / (stem + ".png")
    png.unlink(missing_ok=True)
    args = ["session", "observe", "--session", SESSION, "--screenshot", str(png),
            "--tree", "--full", "--json"]
    _rc, envelope, err, timed_out = run_cli(raydo, args, env)
    if isinstance(envelope, dict):
        (attempt_dir / (stem + ".observe.json")).write_text(
            json.dumps(envelope, indent=2) + "\n")
    ok, code, message = env_status(envelope, timed_out)
    if not ok:
        fallback = env_status(envelope, timed_out)
        if not timed_out and envelope is not None:
            _rc2, frame_env, frame_err, frame_to = run_cli(
                raydo, ["session", "observe", "--session", SESSION, "--screenshot",
                       str(png), "--json"], env)
            if isinstance(frame_env, dict):
                (attempt_dir / (stem + ".frame.json")).write_text(
                    json.dumps(frame_env, indent=2) + "\n")
            _rc3, tree_env, tree_err, tree_to = run_cli(
                raydo, ["session", "observe", "--session", SESSION, "--tree", "--full",
                       "--json"], env)
            if isinstance(tree_env, dict):
                (attempt_dir / (stem + ".tree-fallback.json")).write_text(
                    json.dumps(tree_env, indent=2) + "\n")
                result = tree_env.get("result") or {}
                tree_doc = None
                tree_path = result.get("tree_path")
                if isinstance(tree_path, str) and Path(tree_path).is_file():
                    try:
                        tree_doc = json.loads(Path(tree_path).read_text())
                    except (OSError, ValueError):
                        tree_doc = None
                if tree_doc is None and isinstance(result.get("tree"), (dict, list)):
                    tree_doc = result["tree"]
                if tree_doc is not None:
                    (attempt_dir / (stem + ".tree.json")).write_text(
                        json.dumps(tree_doc, indent=2) + "\n")
        return {"ok": False, "error": "%s: %s" % (code, one_line(message or err)),
                "nodes": [], "png": str(png)}
    result = envelope.get("result") or {}
    tree_doc = None
    tree_path = result.get("tree_path")
    if isinstance(tree_path, str) and Path(tree_path).is_file():
        try:
            tree_doc = json.loads(Path(tree_path).read_text())
        except (OSError, ValueError):
            tree_doc = None
    if tree_doc is None:
        inline = result.get("tree")
        if isinstance(inline, str) and Path(inline).is_file():
            try:
                tree_doc = json.loads(Path(inline).read_text())
            except (OSError, ValueError):
                tree_doc = None
        elif isinstance(inline, (dict, list)):
            tree_doc = inline
    if tree_doc is not None:
        (attempt_dir / (stem + ".tree.json")).write_text(
            json.dumps(tree_doc, indent=2) + "\n")
    nodes = []
    if tree_doc is not None:
        collect_nodes(tree_doc, nodes)
    if tree_doc is None:
        return {"ok": False, "error": "observation had no tree", "nodes": [], "png": str(png)}
    if not png.is_file() or png.stat().st_size == 0:
        return {"ok": False, "error": "observation had no screenshot", "nodes": nodes, "png": str(png)}
    return {"ok": True, "error": None, "nodes": nodes, "png": str(png)}


def tap_center(raydo, env, node):
    point = tap_point(node)
    if point is None:
        return False, "node has no bounds"
    x, y = point
    _rc, envelope, err, timed_out = run_cli(
        raydo, ["session", "tap", "--session", SESSION, str(x), str(y),
               "--settle", "content", "--json"], env)
    ok, code, message = env_status(envelope, timed_out)
    if not ok:
        return False, "%s: %s" % (code, one_line(message or err))
    return True, "%d,%d" % (x, y)


def type_text(raydo, env, value):
    _rc, envelope, err, timed_out = run_cli(
        raydo, ["session", "text", "--session", SESSION, "--clear", "--text", value,
               "--settle", "content", "--json"], env)
    ok, code, message = env_status(envelope, timed_out)
    if not ok:
        return False, "%s: %s" % (code, one_line(message or err))
    return True, "typed %d chars" % len(value)


def run_action(raydo, env, action, nodes):
    op = action["op"]
    if op == "wait":
        time.sleep(action["seconds"])
        return True, "waited %ss" % action["seconds"]
    if op == "launch":
        _rc, envelope, err, timed_out = run_cli(
            raydo, ["session", "reset", "--session", SESSION, "--scope", "task", "--json"], env)
        ok, code, message = env_status(envelope, timed_out)
        if not ok:
            return False, "%s: %s" % (code, one_line(message or err))
        return True, "session reset scope task"
    if op == "pick_tree":
        _rc, envelope, err, timed_out = run_cli(
            raydo, ["session", "ctl", "--session", SESSION, "--module", "intents",
                   "--op", "pick_tree", "--args", json.dumps({"path": action["path"]}),
                   "--json"], env)
        ok, code, message = env_status(envelope, timed_out)
        if not ok:
            return False, "%s: %s" % (code, one_line(message or err))
        return True, "picked tree %r" % action["path"]
    if op == "type":
        return type_text(raydo, env, action["value"])
    if op == "key":
        _rc, envelope, err, timed_out = run_cli(
            raydo, ["session", "key", "--session", SESSION, action["key"],
                   "--settle", "content", "--json"], env)
        ok, code, message = env_status(envelope, timed_out)
        if not ok:
            return False, "%s: %s" % (code, one_line(message or err))
        return True, "key %s" % action["key"]
    if op == "swipe":
        x1, y1, x2, y2 = action["points"]
        _rc, envelope, err, timed_out = run_cli(
            raydo, ["session", "swipe", "--session", SESSION, str(x1), str(y1),
                   str(x2), str(y2), "--settle", "content", "--json"], env)
        ok, code, message = env_status(envelope, timed_out)
        if not ok:
            return False, "%s: %s" % (code, one_line(message or err))
        return True, "swiped %d,%d to %d,%d" % (x1, y1, x2, y2)
    if op == "swipe_at":
        matches = selector_matches(nodes, "tap_" + action["kind"], action["value"])
        if not matches:
            return False, "swipe anchor %s %r matched 0 node(s)" % (
                action["kind"], action["value"])
        anchor = matches[0]
        start = relative_point(anchor, action["start"])
        end = relative_point(anchor, action["end"])
        if start is None or end is None:
            return False, "swipe anchor %s %r has no bounds" % (
                action["kind"], action["value"])
        _rc, envelope, err, timed_out = run_cli(
            raydo, ["session", "swipe", "--session", SESSION, str(start[0]), str(start[1]),
                   str(end[0]), str(end[1]), "--settle", "content", "--json"], env)
        ok, code, message = env_status(envelope, timed_out)
        if not ok:
            return False, "%s: %s" % (code, one_line(message or err))
        return True, "swiped %d,%d to %d,%d within %s %r" % (
            start[0], start[1], end[0], end[1], action["kind"], action["value"])
    if op == "tap_xy":
        _rc, envelope, err, timed_out = run_cli(
            raydo, ["session", "tap", "--session", SESSION, str(action["x"]),
                   str(action["y"]), "--settle", "content", "--json"], env)
        ok, code, message = env_status(envelope, timed_out)
        if not ok:
            return False, "%s: %s" % (code, one_line(message or err))
        return True, "tapped %d,%d" % (action["x"], action["y"])
    if op in ("tap_at", "tap_right", "tap_below"):
        matches = selector_matches(nodes, "tap_" + action["kind"], action["value"])
        if not matches:
            return False, "%s anchor %s %r matched 0 node(s)" % (
                op, action["kind"], action["value"])
        index = action.get("index") if action.get("index") is not None else 0
        if index >= len(matches):
            return False, "%s anchor %s %r index %d out of range" % (
                op, action["kind"], action["value"], index)
        anchor = matches[index]
        if op == "tap_at":
            point = relative_point(anchor, action["point"])
        else:
            node = target_right(anchor, nodes, False) if op == "tap_right" else target_below(anchor, nodes, False)
            point = tap_point(node) if node is not None else None
        if point is None:
            return False, "%s found no target for %s %r" % (
                op, action["kind"], action["value"])
        _rc, envelope, err, timed_out = run_cli(
            raydo, ["session", "tap", "--session", SESSION, str(point[0]),
                   str(point[1]), "--settle", "content", "--json"], env)
        ok, code, message = env_status(envelope, timed_out)
        if not ok:
            return False, "%s: %s" % (code, one_line(message or err))
        return True, "%s %s %r at %d,%d" % (
            op, action["kind"], action["value"], point[0], point[1])
    if op in ("tap_text", "tap_desc", "tap_id", "tap_descsub"):
        matches = selector_matches(nodes, op, action["value"])
        index = action.get("index") if action.get("index") is not None else 0
        if index >= len(matches):
            return False, "%s %r matched %d node(s), index %d" % (
                op, action["value"], len(matches), index)
        node = matches[index]
        ok, detail = tap_center(raydo, env, node)
        if not ok:
            return False, detail
        return True, "%s %r%s at %s" % (
            op, action["value"],
            "" if action.get("index") is None else " index %d" % index, detail)
    if op == "fill_text":
        hint = action["hint"]
        vis = ordered_visible_nodes(nodes)
        matches = [n for n in vis if str(n.get("hint") or "") == hint]
        if not matches:
            matches = [n for n in vis if str(n.get("text") or "") == hint]
        if not matches:
            matches = [n for n in vis if str(n.get("content_desc") or "") == hint]
        if not matches:
            return False, "no visible node with hint or text %r" % hint
        ok, detail = tap_center(raydo, env, matches[0])
        if not ok:
            return False, detail
        ok, typed = type_text(raydo, env, action["value"])
        if not ok:
            return False, typed
        return True, "field %r at %s, %s" % (hint, detail, typed)
    if op == "fill_xy":
        _rc, envelope, err, timed_out = run_cli(
            raydo, ["session", "tap", "--session", SESSION, str(action["x"]),
                   str(action["y"]), "--settle", "content", "--json"], env)
        ok, code, message = env_status(envelope, timed_out)
        if not ok:
            return False, "%s: %s" % (code, one_line(message or err))
        ok, typed = type_text(raydo, env, action["value"])
        if not ok:
            return False, typed
        return True, "tapped %d,%d, %s" % (action["x"], action["y"], typed)
    if op in ("fill_at", "fill_right", "fill_below"):
        matches = selector_matches(nodes, "tap_" + action["kind"], action["value"])
        if not matches:
            return False, "%s anchor %s %r matched 0 node(s)" % (
                op, action["kind"], action["value"])
        anchor = matches[0]
        if op == "fill_at":
            point = relative_point(anchor, action["point"])
        else:
            node = target_right(anchor, nodes, True) if op == "fill_right" else target_below(anchor, nodes, True)
            point = tap_point(node) if node is not None else None
        if point is None:
            return False, "%s found no editable field for %s %r" % (
                op, action["kind"], action["value"])
        _rc, envelope, err, timed_out = run_cli(
            raydo, ["session", "tap", "--session", SESSION, str(point[0]),
                   str(point[1]), "--settle", "content", "--json"], env)
        ok, code, message = env_status(envelope, timed_out)
        if not ok:
            return False, "%s: %s" % (code, one_line(message or err))
        ok, typed = type_text(raydo, env, action["text"])
        if not ok:
            return False, typed
        return True, "%s %s %r at %d,%d, %s" % (
            op, action["kind"], action["value"], point[0], point[1], typed)
    if op == "fill_dialog":
        vis = ordered_visible_nodes(nodes)
        matches = [n for n in vis if str(n.get("text") or "") == action["row"]]
        if not matches:
            matches = [n for n in vis if str(n.get("content_desc") or "") == action["row"]]
        if not matches:
            return False, "no visible row %r" % action["row"]
        ok, detail = tap_center(raydo, env, matches[0])
        if not ok:
            return False, detail
        ok, typed = type_text(raydo, env, action["value"])
        if not ok:
            return False, typed
        _rc, envelope, err, timed_out = run_cli(
            raydo, ["session", "tap", "--session", SESSION, "--text", "OK",
                   "--settle", "content", "--json"], env)
        ok, code, message = env_status(envelope, timed_out)
        if not ok:
            return False, "OK tap: %s: %s" % (code, one_line(message or err))
        return True, "row %r at %s, %s, OK" % (action["row"], detail, typed)
    return False, "unsupported action %s" % op


def run_attempt(raydo, env, task, apk, attempt_dir, pids, runtime):
    started = time.perf_counter()
    attempt_dir.mkdir(parents=True, exist_ok=True)
    record = {
        "pass": False,
        "seconds": 0.0,
        "error": None,
        "failed_step": None,
        "final_matched": None,
        "final_texts": [],
        "steps_run": 0,
        "attempt_dir": str(attempt_dir),
        "steps": [],
    }
    close_session(raydo, env, pids, runtime)
    launch_started = time.perf_counter()
    _rc, launch_env, launch_err, launch_to = run_cli(
        raydo, ["launch", str(apk), "--engine", "art", "--keep", "--session", SESSION,
               "--json"], env)
    record["launch_wall_ms"] = int(round((time.perf_counter() - launch_started) * 1000))
    if isinstance(launch_env, dict):
        (attempt_dir / "launch.json").write_text(json.dumps(launch_env, indent=2) + "\n")
        result = launch_env.get("result") or {}
        if result.get("daemon_pid"):
            pids.add(int(result["daemon_pid"]))
    ok, code, message = env_status(launch_env, launch_to)
    if not ok:
        record["error"] = "launch: %s: %s" % (code, one_line(message or launch_err))
        record["seconds"] = round(time.perf_counter() - started, 1)
        attempt_dir.joinpath("logs.json").write_text(json.dumps(
            run_cli(raydo, ["logs", "--session", SESSION, "--min-priority", "V", "--json"], env)[1],
            indent=2) + "\n")
        close_session(raydo, env, pids, runtime)
        return record
    launch_result = launch_env.get("result") or {}
    if any(launch_result.get(key) is True for key in
           ("reused_live_session", "relaunch", "restarted_finished_task")):
        record["error"] = "launch reused an existing session"
        record["seconds"] = round(time.perf_counter() - started, 1)
        close_session(raydo, env, pids, runtime)
        return record
    obs = observe_and_save(raydo, env, attempt_dir, "00-initial")
    record["steps"].append({"name": "00-initial", "action": "initial", "ok": obs["ok"],
                            "error": obs["error"]})
    if not obs["ok"]:
        record["error"] = "initial observation: %s" % obs["error"]
        record["failed_step"] = "00-initial"
        record["seconds"] = round(time.perf_counter() - started, 1)
        attempt_dir.joinpath("logs.json").write_text(json.dumps(
            run_cli(raydo, ["logs", "--session", SESSION, "--min-priority", "V", "--json"], env)[1],
            indent=2) + "\n")
        close_session(raydo, env, pids, runtime)
        return record
    nodes = obs["nodes"]
    last_obs = obs
    for section_name, steps in (("setup", task["setup"]), ("step", task["steps"])):
        for number, action in enumerate(steps, 1):
            step_started = time.perf_counter()
            prefix = "setup-%02d" % number if section_name == "setup" else "step-%02d" % number
            stem = "%s-%s" % (prefix, slug(action["raw"], 40))
            ok, detail = run_action(raydo, env, action, nodes)
            entry = {"name": stem, "action": action["raw"], "ok": ok, "detail": detail,
                     "seconds": round(time.perf_counter() - step_started, 2)}
            record["steps"].append(entry)
            if not ok:
                record["failed_step"] = stem
                record["error"] = "%s: %s" % (stem, detail)
                failed_obs = observe_and_save(raydo, env, attempt_dir, stem)
                entry["observe_ok"] = failed_obs["ok"]
                entry["observe_error"] = failed_obs["error"]
                record["seconds"] = round(time.perf_counter() - started, 1)
                logs_env = run_cli(raydo, ["logs", "--session", SESSION, "--min-priority", "V", "--json"], env)[1]
                attempt_dir.joinpath("logs.json").write_text(json.dumps(logs_env, indent=2) + "\n")
                close_session(raydo, env, pids, runtime)
                return record
            record["steps_run"] += 1
            obs = observe_and_save(raydo, env, attempt_dir, stem)
            entry["observe_ok"] = obs["ok"]
            entry["observe_error"] = obs["error"]
            entry["seconds"] = round(time.perf_counter() - step_started, 2)
            if not obs["ok"]:
                record["failed_step"] = stem
                record["error"] = "%s: observation: %s" % (stem, obs["error"])
                record["seconds"] = round(time.perf_counter() - started, 1)
                logs_env = run_cli(raydo, ["logs", "--session", SESSION, "--min-priority", "V", "--json"], env)[1]
                attempt_dir.joinpath("logs.json").write_text(json.dumps(logs_env, indent=2) + "\n")
                close_session(raydo, env, pids, runtime)
                return record
            nodes = obs["nodes"]
            last_obs = obs
    texts = visible_texts(last_obs["nodes"])
    record["final_texts"] = texts
    matched = None
    wanted = task["final_text"]
    for node in visible_nodes(last_obs["nodes"]):
        for field in ("text", "content_desc"):
            value = node.get(field)
            if isinstance(value, str) and any(w in value for w in wanted.split("|")):
                matched = value
                break
        if matched is not None:
            break
    record["final_matched"] = matched
    if matched is None:
        record["error"] = "final_text %r not visible in live tree" % wanted
        record["failed_step"] = "final"
        logs_env = run_cli(raydo, ["logs", "--session", SESSION, "--min-priority", "V", "--json"], env)[1]
        attempt_dir.joinpath("logs.json").write_text(json.dumps(logs_env, indent=2) + "\n")
    else:
        record["pass"] = True
    record["seconds"] = round(time.perf_counter() - started, 1)
    close_session(raydo, env, pids, runtime)
    return record


def main(argv=None):
    parser = argparse.ArgumentParser()
    parser.add_argument("--raydo")
    parser.add_argument("--yaml", default=str(HERE / "long-use-30.yaml"))
    parser.add_argument("--manifest", default=str(HERE / "apps-new-100-set2.tsv"))
    parser.add_argument("--apk-dir", default=str(REPO / ".cache/set2-apks"))
    parser.add_argument("--out", default=str(REPO / ".cache/raydo-long-use"))
    parser.add_argument("--only", default="")
    parser.add_argument("--retries", type=int, default=1)
    parser.add_argument("--no-retry", action="store_true")
    args = parser.parse_args(argv)
    raydo = resolve_raydo(args.raydo)
    if not raydo.is_file():
        print("compat: missing raydo binary: %s" % raydo, file=sys.stderr)
        return 2
    tasks = parse_tasks(args.yaml)
    manifest = read_manifest(args.manifest)
    if args.only:
        needles = [n.strip().lower() for n in args.only.split(",") if n.strip()]
        tasks = [t for t in tasks if any(n in t["app"].lower() for n in needles)]
    runtime = Path(os.environ.get("RAYDO_RUNTIME_DIR")
                   or (REPO / ".cache/raydo-long-use-runtime")).resolve()
    runtime.mkdir(parents=True, exist_ok=True)
    try:
        os.chmod(runtime, 0o700)
    except OSError:
        pass
    env = dict(os.environ)
    env["RAYDO_RUNTIME_DIR"] = str(runtime)
    for key in list(env):
        if key in ("RAYDO_NO_DAEMON", "RAYDO_SESSION_SOCKET") or key.startswith("RAYDO_ZYGOTE_"):
            del env[key]
    out_root = Path(args.out).resolve()
    out_root.mkdir(parents=True, exist_ok=True)
    pids = set()
    records = []
    first_pass_seconds = 0.0
    retry_seconds = 0.0
    print("| # | App | Framework | First run | Retry | Final | Final text | Time (s) |", flush=True)
    print("|---:|---|---|---|---|---|---|---:|", flush=True)
    try:
        stop_daemon(set(), runtime)
        start_daemon(raydo, env, pids)
        for index, task in enumerate(tasks, 1):
            name = task["app"]
            row = manifest.get(name)
            if not row:
                rec = {"index": index, "app": name, "framework": task["framework"],
                       "steps": len(task["steps"]), "final_text": task["final_text"],
                       "first": {"pass": False, "seconds": 0.0,
                                 "error": "app missing in manifest"},
                       "retry": None}
                records.append(rec)
                print("| %d | %s | %s | fail | - | fail | %s | 0.0 |" % (
                    index, name, task["framework"], task["final_text"]), flush=True)
                continue
            apk = Path(args.apk_dir) / Path(urllib.parse.urlparse(row["url"]).path).name
            rec = {"index": index, "app": name, "framework": task["framework"],
                   "steps": len(task["steps"]), "setup_steps": len(task["setup"]),
                   "final_text": task["final_text"], "apk": str(apk),
                   "first": None, "retry": None}
            if not apk.is_file():
                rec["first"] = {"pass": False, "seconds": 0.0,
                                "error": "apk missing: %s" % apk}
            else:
                attempt_dir = out_root / "run-1" / ("%02d-%s" % (index, slug(name)))
                rec["first"] = run_attempt(raydo, env, task, apk, attempt_dir, pids, runtime)
            first_pass_seconds += rec["first"]["seconds"]
            print("| %d | %s | %s | %s | - | %s | %s | %.1f |" % (
                index, name, task["framework"],
                "pass" if rec["first"]["pass"] else "fail",
                "pass" if rec["first"]["pass"] else "fail",
                task["final_text"], rec["first"]["seconds"]), flush=True)
            records.append(rec)
            (out_root / "results.json").write_text(json.dumps({
                "raydo": str(raydo), "records": records,
            }, indent=2) + "\n")
        retries_allowed = 0 if args.no_retry else args.retries
        for round_no in range(2, 2 + retries_allowed):
            failed = [r for r in records if not r["first"]["pass"] and r["retry"] is None]
            for rec in failed:
                task = next(t for t in tasks if t["app"] == rec["app"])
                apk = Path(rec["apk"])
                attempt_dir = out_root / ("run-%d" % round_no) / (
                    "%02d-%s" % (rec["index"], slug(rec["app"])))
                rec["retry"] = run_attempt(raydo, env, task, apk, attempt_dir, pids, runtime)
                retry_seconds += rec["retry"]["seconds"]
                print("retry %d %s: %s %.1fs %s" % (
                    rec["index"], rec["app"], "pass" if rec["retry"]["pass"] else "fail",
                    rec["retry"]["seconds"], rec["retry"].get("error") or ""), flush=True)
                (out_root / "results.json").write_text(json.dumps({
                    "raydo": str(raydo), "records": records,
                }, indent=2) + "\n")
        first_ok = sum(1 for r in records if r["first"]["pass"])
        attempted_retry = [r for r in records if r["retry"] is not None]
        retry_ok = sum(1 for r in attempted_retry if r["retry"]["pass"])
        final_ok = sum(1 for r in records if r["first"]["pass"] or (
            r["retry"] is not None and r["retry"]["pass"]))
        summary = {
            "tasks": len(records),
            "first_pass": first_ok,
            "first_pass_seconds": round(first_pass_seconds, 1),
            "retry_attempted": len(attempted_retry),
            "retry_pass": retry_ok,
            "retry_seconds": round(retry_seconds, 1),
            "final_pass": final_ok,
        }
        (out_root / "results.json").write_text(json.dumps({
            "raydo": str(raydo), "summary": summary, "records": records,
        }, indent=2) + "\n")
        print("\nFirst run: %d/%d pass. Retry run: %d/%d pass. Final: %d/%d pass. "
              "First-run time %.1f s, retry time %.1f s." % (
                  first_ok, len(records), retry_ok, len(attempted_retry), final_ok,
                  len(records), first_pass_seconds, retry_seconds), flush=True)
    finally:
        stop_daemon(pids, runtime)
    return 0


if __name__ == "__main__":
    sys.exit(main())
