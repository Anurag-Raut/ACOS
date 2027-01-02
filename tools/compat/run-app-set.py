#!/usr/bin/env python3
import argparse
import hashlib
import json
import struct
import zlib
import os
import re
import shutil
import signal
import subprocess
import sys
import time
import urllib.parse
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent

# Original 10 control app SHA-256 hashes (selectable via --controls).
ORIGINAL_CONTROL_SHA256S = frozenset({
    "649bbc2a10ef9bf5fc94aa14e059f0f1ff067ec35a72bc37ee48e34e20b71d4b",  # RefApp dev-f52df4f (control)
    "70c18bd6cc9eafdfbdad3973cb3f728eadaead5548318002c13929c58aaa5824",  # Jerboa 0.0.88
    "e5139520d9d7d735389f2c85fc0f527ac2b9f2c7e9abfa59a66b1021cccb8e1f",  # Joplin 3.7.14
    "1369d817d426498715f8ccb6750baff19dadd78e85f707088e9bca43977570c0",  # Breezy Weather 6.2.2
    "2fe900bf43d725b655008d438f5ca46d0da0f301e3784403b5b96c3fc2df6e8a",  # Material Files 1.7.5
    "8154cabe67374f2e1f477fc4de8a44bbefe3cafdfa1b05495a6a9f762c6efd7d",  # Tusky 33.1
    "2d330eda61579d2ae499bc2accab6e4d6bb77de96d2877ff90e481fac96e1b76",  # Fossify Gallery 1.14.3
    "576228432fd261ab3d34b30ea9d5a23b3d53022e18c98f5b5e2e18b885988f05",  # NewPipe 0.29.3
    "033b632b0a8fe024f36fd099681a1cce9ae05131b9d3c6f1a04bd058ef933b3d",  # Aves 1.15.14
    "d784396550127c1acaf7813aacc2b96f15cd7af5fbb4d7edc2f709da5e669b3d",  # FluffyChat 2.11.6
})

SESSION_SUFFIX_MARKER = "compat-run/132572/sessions/"

ATTRIBUTION_KEYS = (
    "attribution_source",
    "failure_class",
    "failure_message",
    "top_frame",
    "outer_failure_class",
    "native_signal",
    "native_signal_name",
    "native_symbol",
    "warnings",
    "warning_count",
)


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def read_manifest(path):
    rows = []
    lines = Path(path).read_text().splitlines()
    for line in lines[1:]:
        if not line.strip():
            continue
        parts = line.split("\t")
        while len(parts) < 4:
            parts.append("")
        rows.append({
            "name": parts[0].strip(),
            "framework": parts[1].strip(),
            "url": parts[2].strip(),
            "sha256": parts[3].strip(),
            "license": parts[4].strip() if len(parts) > 4 else "",
        })
    return rows


FETCH_SHA_MISMATCH = "sha256 mismatch after fetch"


def resolve_apk(entry, apk_dir, fetch):
    url = entry["url"]
    if url.startswith(("http://", "https://")):
        target = Path(apk_dir) / Path(urllib.parse.urlparse(url).path).name
    else:
        target = Path(url)
        if not target.is_absolute():
            target = REPO / target
    if target.is_file():
        return target, None
    if not fetch or not url.startswith(("http://", "https://")):
        return None, "missing locally"
    try:
        target.parent.mkdir(parents=True, exist_ok=True)
        part = target.with_name(target.name + ".part")
        with urllib.request.urlopen(url, timeout=180) as resp, open(part, "wb") as out:
            shutil.copyfileobj(resp, out, length=1024 * 1024)
        if entry["sha256"] and sha256_file(part) != entry["sha256"]:
            part.unlink(missing_ok=True)
            return None, FETCH_SHA_MISMATCH
        part.replace(target)
        return target, None
    except Exception as exc:
        return None, "fetch failed: %s" % exc


def resolve_raydo(explicit):
    if explicit:
        return Path(explicit).resolve()
    if os.environ.get("RAYDO_BIN"):
        return Path(os.environ["RAYDO_BIN"]).resolve()
    roots = []
    if os.environ.get("CARGO_TARGET_DIR"):
        roots.append(Path(os.environ["CARGO_TARGET_DIR"]) / "release")
    roots.extend([REPO / ".cache/target/release", REPO / "target/release",
                  REPO / "target/debug"])
    for root in roots:
        candidate = root / "raydo"
        if candidate.is_file():
            return candidate.resolve()
    return (roots[0] / "raydo")


def run_cli(raydo, args, env, timeout):
    try:
        proc = subprocess.run([str(raydo), *args], env=env, capture_output=True,
                              text=True, timeout=timeout)
        out = proc.stdout or ""
        env_doc = None
        try:
            env_doc = json.loads(out)
        except ValueError:
            for line in reversed(out.splitlines()):
                line = line.strip()
                if line.startswith("{"):
                    try:
                        env_doc = json.loads(line)
                        break
                    except ValueError:
                        continue
        return proc.returncode, env_doc, proc.stderr or "", False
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
    details = error.get("details")
    if not message and isinstance(details, dict):
        message = details.get("message") or details.get("reason") or ""
    return False, str(code), str(message)


def one_line(text, limit=160):
    s = " ".join(str(text or "").split())
    if not s:
        return "-"
    if len(s) > limit:
        s = s[:limit - 3] + "..."
    return s.replace("|", "/")


def classify(code, message, default):
    c = (code or "").upper()
    m = (message or "").lower()
    if "TIMEOUT" in c or "HANG" in c:
        return "hang"
    if "UNSUPPORTED" in c or c in ("UNIMPLEMENTED", "NOT_IMPLEMENTED"):
        return "unsupported"
    if any(token in c for token in ("CRASH", "GUEST_EXIT", "EXITED", "ABORT", "KILLED")):
        return "crash"
    if "timeout" in m or "timed out" in m:
        return "hang"
    if "unsupported" in m and ("api" in m or "backend" in m):
        return "unsupported"
    if "fatal exception" in m or "crash" in m:
        return "crash"
    return default


def collect_nodes(obj, out, parent=None):
    if isinstance(obj, dict):
        if "bounds" in obj and any(k in obj for k in ("clickable", "class", "package")):
            index = len(out)
            node = dict(obj)
            node["_parent"] = parent
            out.append(node)
            for value in obj.values():
                collect_nodes(value, out, index)
            return
        for value in obj.values():
            collect_nodes(value, out, parent)
    elif isinstance(obj, list):
        for item in obj:
            collect_nodes(item, out, parent)


def tree_nodes(envelope):
    result = (envelope or {}).get("result")
    candidates = []
    if isinstance(result, dict):
        for key in ("tree", "nodes", "ui_tree"):
            if key in result:
                candidates.append(result[key])
        candidates.append(result)
    tree_path = None
    if isinstance(result, dict):
        tree_path = result.get("tree_path")
    for item in candidates:
        if isinstance(item, str) and Path(item).is_file():
            try:
                item = json.loads(Path(item).read_text())
            except (OSError, ValueError):
                continue
        nodes = []
        collect_nodes(item, nodes)
        if nodes:
            return nodes
    if isinstance(tree_path, str) and Path(tree_path).is_file():
        try:
            nodes = []
            collect_nodes(json.loads(Path(tree_path).read_text()), nodes)
            return nodes
        except (OSError, ValueError):
            return []
    return []


# Read every node of the observed tree from `tree_path`. An oversized `--full`
# reply falls back to a compact inline list that drops unlabelled non-clickable
# nodes, but `raydo session tap` still matches those. Returns [] when absent.
def full_tree_nodes(envelope):
    result = (envelope or {}).get("result")
    path = result.get("tree_path") if isinstance(result, dict) else None
    nodes = []
    if isinstance(path, str):
        try:
            tree = json.loads(Path(path).read_text())
        except (OSError, ValueError):
            return []
        collect_nodes(tree, nodes)
        attach_windows(nodes, tree)
    return nodes


def attach_windows(nodes, tree):
    """Set `_window` to `(z, rect)` on each node, from the `windows` list of `tree`."""
    windows = {}
    for window in (tree.get("windows") if isinstance(tree, dict) else None) or []:
        bounds = window.get("bounds")
        if isinstance(window.get("z"), int) and isinstance(bounds, list) and len(bounds) == 4:
            windows[window.get("id")] = (window["z"], tuple(bounds))
    for node in nodes:
        node["_window"] = windows.get(node.get("window_id"))
    return nodes


def paint_check_tree(envelope):
    """Return `(nodes, problem)` for the paint check.

    A reply over the size cap holds one compact page, so the complete tree is read from
    `tree_path`. `problem` says why the nodes are not the complete tree, else it is None.
    """
    result = (envelope or {}).get("result")
    result = result if isinstance(result, dict) else {}
    inline = result.get("tree")
    inline = inline if isinstance(inline, dict) else {}
    compact = inline.get("compact") is True
    nodes = full_tree_nodes(envelope)
    problem = None
    disk = {}
    if nodes:
        disk = json.loads(Path(result["tree_path"]).read_text())
        disk = disk if isinstance(disk, dict) else {}
    else:
        nodes = attach_windows(tree_nodes(envelope), inline)
        if compact:
            problem = "the reply is one compact page and the complete tree is not readable"
    if (result.get("tree_guest_truncated") is True or inline.get("guest_truncated") is True
            or disk.get("truncated") is True
            or (inline.get("truncated") is True and not compact)):
        problem = "the guest truncated the tree"
    return nodes, problem


BOUNDS_RE = re.compile(r"\[(-?\d+),(-?\d+)\]\[(-?\d+),(-?\d+)\]")


def parse_bounds(value):
    if not isinstance(value, str):
        return None
    m = BOUNDS_RE.fullmatch(value.strip())
    if not m:
        return None
    x1, y1, x2, y2 = (int(v) for v in m.groups())
    if x2 <= x1 or y2 <= y1:
        return None
    return x1, y1, x2, y2


def _paeth(a, b, c):
    p = a + b - c
    pa = abs(p - a)
    pb = abs(p - b)
    pc = abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    if pb <= pc:
        return b
    return c


def _png_rows(path):
    data = Path(path).read_bytes()
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError("not a PNG")
    pos = 8
    width = height = bit_depth = color_type = 0
    idat = bytearray()
    while pos + 8 <= len(data):
        length = struct.unpack(">I", data[pos:pos + 4])[0]
        kind = data[pos + 4:pos + 8]
        body = data[pos + 8:pos + 8 + length]
        pos += 12 + length
        if kind == b"IHDR":
            width, height, bit_depth, color_type = struct.unpack(">IIBB", body[:10])
        elif kind == b"IDAT":
            idat.extend(body)
        elif kind == b"IEND":
            break
    if bit_depth != 8 or color_type not in (2, 6):
        raise ValueError("unsupported PNG bit_depth=%s color_type=%s" % (bit_depth, color_type))
    bpp = 3 if color_type == 2 else 4
    raw = zlib.decompress(bytes(idat))
    stride = width * bpp
    if not width or not height or len(raw) < height * (stride + 1):
        raise ValueError("incomplete PNG")
    prev = bytearray(stride)
    rows = []
    off = 0
    for _ in range(height):
        filt = raw[off]
        off += 1
        row = bytearray(raw[off:off + stride])
        off += stride
        if filt == 1:
            for i in range(bpp, stride):
                row[i] = (row[i] + row[i - bpp]) & 0xFF
        elif filt == 2:
            for i in range(stride):
                row[i] = (row[i] + prev[i]) & 0xFF
        elif filt == 3:
            for i in range(stride):
                a = row[i - bpp] if i >= bpp else 0
                row[i] = (row[i] + ((a + prev[i]) >> 1)) & 0xFF
        elif filt == 4:
            for i in range(stride):
                a = row[i - bpp] if i >= bpp else 0
                b = prev[i]
                c = prev[i - bpp] if i >= bpp else 0
                row[i] = (row[i] + _paeth(a, b, c)) & 0xFF
        elif filt != 0:
            raise ValueError("unsupported PNG filter %d" % filt)
        rows.append(row)
        prev = row
    return width, height, bpp, rows


WEBVIEW_MIN_DISTINCT_COLORS = 3
WEBVIEW_MIN_PAGE_TEXT_COLORS = 8
WEBVIEW_NATIVE_UI_MIN_FRACTION = 0.10
TEXT_MIN_DISTINCT_COLORS = 2
MIN_NON_DOMINANT_FRACTION = 0.01
WEBVIEW_MIN_EXPOSED_FRACTION = 0.25
WEBVIEW_INSET_MAX_PX = 24
TEXT_MIN_INK_PIXELS = 32
TEXT_MIN_EDGE_PIXELS = 8
TEXT_MIN_EDGE_FRACTION = 0.005
EDGE_LUMA_DELTA = 48
# 8 dp at the Session's default 420 dpi. No line of text is this short.
MIN_GLYPH_LINE_PX = 21

TARGET_WAIT_SECS = 6.0
WEBVIEW_PAINT_WAIT_SECS = 8.0
TARGET_POLL_SECS = 0.25
PLACEHOLDER_SETTLE_TIMEOUT_MS = 3000
OBSERVATION_SETTLE_RETRIES = 6
OBSERVATION_SETTLE_WAIT_SECS = 10.0
OBSERVATION_SETTLE_POLL_SECS = 0.25
ENDLESS_ANIMATION_FRAME_COUNT = 3
ENDLESS_ANIMATION_MIN_SPAN_SECS = 2.0
ENDLESS_ANIMATION_ATTEMPTS = 2


def _clip_rect(rect, width, height):
    x1, y1, x2, y2 = rect
    x1 = max(0, min(width, x1))
    x2 = max(0, min(width, x2))
    y1 = max(0, min(height, y1))
    y2 = max(0, min(height, y2))
    if x2 <= x1 or y2 <= y1:
        return None
    return x1, y1, x2, y2


def region_distinct_colors(path, rect, limit=2):
    width, height, bpp, rows = _png_rows(path)
    clipped = _clip_rect(rect, width, height)
    if clipped is None:
        return 0
    x1, y1, x2, y2 = clipped
    seen = set()
    for y in range(y1, y2):
        row = rows[y]
        for x in range(x1, x2):
            off = x * bpp
            if bpp == 4:
                px = (row[off], row[off + 1], row[off + 2], row[off + 3])
            else:
                px = (row[off], row[off + 1], row[off + 2])
            seen.add(px)
            if len(seen) >= limit:
                return len(seen)
    return len(seen)


def _rects_intersect(a, b):
    return a[0] < b[2] and b[0] < a[2] and a[1] < b[3] and b[1] < a[3]


def _merge_intervals(intervals):
    merged = []
    for start, end in sorted(intervals):
        if merged and start <= merged[-1][1]:
            if end > merged[-1][1]:
                merged[-1] = (merged[-1][0], end)
        else:
            merged.append((start, end))
    return merged


def _row_spans(x1, x2, excluded):
    if not excluded:
        return [(x1, x2)]
    spans = []
    cursor = x1
    for start, end in _merge_intervals(excluded):
        start = max(x1, start)
        end = min(x2, end)
        if end <= start:
            continue
        if start > cursor:
            spans.append((cursor, start))
        cursor = max(cursor, end)
    if cursor < x2:
        spans.append((cursor, x2))
    return spans


def pixel_region_stats(image, rect, masks=None):
    width, height, bpp, rows = image
    clipped = _clip_rect(rect, width, height)
    if clipped is None:
        return None
    x1, y1, x2, y2 = clipped
    excluded_rows = {}
    for mask in masks or ():
        clipped_mask = _clip_rect(mask, width, height)
        if clipped_mask is None or not _rects_intersect(clipped, clipped_mask):
            continue
        mx1, my1, mx2, my2 = clipped_mask
        for y in range(my1, my2):
            excluded_rows.setdefault(y, []).append((mx1, mx2))
    counts = {}
    total = 0
    edges = 0
    prev_lum = [None] * width
    prev_edge = [False] * width
    prev_edge_count = 0
    for y in range(y1, y2):
        row = rows[y]
        spans = _row_spans(x1, x2, excluded_rows.get(y))
        curr_lum = [None] * width
        for start, end in spans:
            for x in range(start, end):
                off = x * bpp
                r = row[off]
                g = row[off + 1]
                b = row[off + 2]
                if bpp == 4:
                    px = (r << 24) | (g << 16) | (b << 8) | row[off + 3]
                else:
                    px = (r << 16) | (g << 8) | b
                counts[px] = counts.get(px, 0) + 1
                total += 1
                curr_lum[x] = (299 * r + 587 * g + 114 * b) // 1000
        curr_edge = [False] * width
        curr_edge_count = 0
        for start, end in spans:
            for x in range(start, end):
                lum = curr_lum[x]
                if x > 0 and curr_lum[x - 1] is not None and abs(lum - curr_lum[x - 1]) >= EDGE_LUMA_DELTA:
                    if not curr_edge[x]:
                        curr_edge[x] = True
                        curr_edge_count += 1
                    if not curr_edge[x - 1]:
                        curr_edge[x - 1] = True
                        curr_edge_count += 1
                if prev_lum[x] is not None and abs(lum - prev_lum[x]) >= EDGE_LUMA_DELTA:
                    if not curr_edge[x]:
                        curr_edge[x] = True
                        curr_edge_count += 1
                    if not prev_edge[x]:
                        prev_edge[x] = True
                        prev_edge_count += 1
        edges += prev_edge_count
        prev_lum = curr_lum
        prev_edge = curr_edge
        prev_edge_count = curr_edge_count
    edges += prev_edge_count
    if total == 0:
        return None
    dominant = max(counts.values())
    ink = total - dominant
    return total, len(counts), ink / total, ink, edges


def node_bounds(node):
    if node.get("visible") is False or node.get("occluded") is True:
        return None
    for key in ("visible_bounds", "bounds"):
        rect = parse_bounds(node.get(key))
        if rect is not None:
            return rect
    return None


def is_webview_node(node):
    return isinstance(node, dict) and node.get("webview") is True


def _old_tree_webview_uncertain(nodes):
    if any(is_webview_node(node) for node in nodes):
        return False
    return any(
        isinstance(node, dict)
        and "webview" in str(node.get("class") or "").lower()
        for node in nodes
    )


def _inset_rect(rect):
    x1, y1, x2, y2 = rect
    width = x2 - x1
    height = y2 - y1
    inset_x = min(WEBVIEW_INSET_MAX_PX, (width + 19) // 20)
    inset_y = min(WEBVIEW_INSET_MAX_PX, (height + 19) // 20)
    x1 += inset_x
    y1 += inset_y
    x2 -= inset_x
    y2 -= inset_y
    if x2 <= x1 or y2 <= y1:
        return None
    return x1, y1, x2, y2


def _node_text(node):
    text = node.get("text")
    return text.strip() if isinstance(text, str) else ""


def _ancestors(nodes, index):
    result = set()
    parent = nodes[index].get("_parent")
    while (isinstance(parent, int) and 0 <= parent < len(nodes)
           and parent not in result):
        result.add(parent)
        parent = nodes[parent].get("_parent")
    return result


def _webview_owner(nodes, index):
    parent = nodes[index].get("_parent")
    seen = set()
    while isinstance(parent, int) and 0 <= parent < len(nodes) and parent not in seen:
        seen.add(parent)
        if is_webview_node(nodes[parent]):
            return parent
        parent = nodes[parent].get("_parent")
    return None


def _painted_after(nodes, other_index, index):
    """Return True when `other_index` is drawn after `index` in the same window.

    Pre-order tree order is draw order: a node after `index` is either a descendant
    or in a later sibling subtree. Nodes in other windows follow window z.
    """
    other = nodes[other_index]
    node = nodes[index]
    other_window = other.get("_window")
    node_window = node.get("_window")
    if other_window is not None and node_window is not None:
        if other_window[0] != node_window[0]:
            return other_window[0] > node_window[0]
    if other.get("window_id") != node.get("window_id"):
        return True
    return other_index > index


def _node_visible(node):
    return node.get("visible") is not False and node.get("occluded") is not True


def _intersect_rects(a, b):
    x1 = max(a[0], b[0])
    y1 = max(a[1], b[1])
    x2 = min(a[2], b[2])
    y2 = min(a[3], b[3])
    if x2 <= x1 or y2 <= y1:
        return None
    return x1, y1, x2, y2


def _is_labelled(node):
    desc = node.get("content_desc")
    return bool(_node_text(node)) or (isinstance(desc, str) and bool(desc.strip()))


LAYOUT_CLASS_RE = re.compile(
    r"(Layout|ViewGroup|Container|Wrapper|Provider|ScrollView|RecyclerView|ReactSurfaceView)$"
    r"|^android\.view\.View$")
IMAGE_CLASS_RE = re.compile(r"(Image\w*|Surface\w*|Texture\w*|Video\w*)View$")
PAINTING_LEAF_CLASS_RE = re.compile(r"(Image|Button|Progress|Surface|Texture)", re.IGNORECASE)


def _is_layout_container(node):
    """Return True for an unlabelled, non-clickable node that only groups other nodes."""
    if _is_labelled(node) or node.get("clickable") or is_webview_node(node):
        return False
    if node.get("children") or LAYOUT_CLASS_RE.search(str(node.get("class") or "")):
        return True
    if node.get("virtual") is True or PAINTING_LEAF_CLASS_RE.search(
            str(node.get("class") or "")):
        return False
    hint = node.get("hint")
    if isinstance(hint, str) and hint.strip():
        return False
    return True


def _window_has_content(nodes, window_id):
    """Return True when a window holds a node that paints its own content."""
    return any(
        isinstance(other, dict) and other.get("window_id") == window_id
        and _node_visible(other) and not _is_layout_container(other)
        for other in nodes)


def _contains(outer, inner):
    return (outer[0] <= inner[0] and outer[1] <= inner[1]
            and outer[2] >= inner[2] and outer[3] >= inner[3])


def _rect_single_color(image, rect):
    width, height, bpp, rows = image
    clipped = _clip_rect(rect, width, height)
    if clipped is None:
        return None
    x1, y1, x2, y2 = clipped
    xs = sorted({x1, (x1 + x2) // 2, x2 - 1})
    ys = sorted({y1, (y1 + y2) // 2, y2 - 1})
    color = None
    for y in ys:
        row = rows[y]
        for x in xs:
            off = x * bpp
            pixel = bytes(row[off:off + bpp])
            if color is None:
                color = pixel
            elif pixel != color:
                return None
    return color


def _contains_point(rect, x, y):
    return rect[0] <= x < rect[2] and rect[1] <= y < rect[3]


def _window_paints_over(rect, lower_bounds, top_bounds, higher_bounds, image):
    width, height, _bpp, rows = image
    color = _rect_single_color(image, rect)
    if color is None:
        return False
    bpp = _bpp
    x1, y1, x2, y2 = top_bounds
    cx = (rect[0] + rect[2]) // 2
    cy = (rect[1] + rect[3]) // 2
    candidates = ((x1 - 2, cy), (x2 + 1, cy), (cx, y1 - 2), (cx, y2 + 1))
    references = []
    for x, y in candidates:
        if not (0 <= x < width and 0 <= y < height):
            continue
        if not _contains_point(lower_bounds, x, y):
            continue
        if _contains_point(top_bounds, x, y):
            continue
        if any(_contains_point(bounds, x, y) for bounds in higher_bounds):
            continue
        off = x * bpp
        references.append(bytes(rows[y][off:off + bpp]))
        if references[-1] == color:
            return False
    return len(references) >= 2


def covered_by_window(node, nodes, image):
    """Return True when the painted content of a higher window covers the text of `node`.

    The text must lie inside the box around the labelled nodes of the higher window, or
    the higher window must cover it with a background colour that the visible lower
    window does not show outside it. One of the labelled nodes must have ink of its own.
    Ink where a lower window has content is ignored, because a transparent window lets
    that content show through.
    """
    rect = node_bounds(node)
    window = node.get("_window")
    if rect is None or window is None:
        return False
    windows = {n["_window"] for n in nodes if n.get("_window")}
    for top in windows:
        if top[0] <= window[0]:
            continue
        labels = []
        below = []
        for other in nodes:
            bounds = node_bounds(other)
            if bounds is None or not other.get("_window"):
                continue
            if other["_window"] == top:
                if (_is_labelled(other) and not is_webview_node(other)
                        and other.get("virtual") is not True and not _contains(bounds, top[1])):
                    labels.append(bounds)
            elif other["_window"][0] < top[0] and (
                    _is_labelled(other) or not _is_layout_container(other) and (
                        IMAGE_CLASS_RE.search(str(other.get("class") or ""))
                        or not (other.get("clickable") or _contains(bounds, top[1])))):
                below.append(bounds)
        if not labels:
            continue
        painted = False
        for bounds in labels:
            clipped = _clip_rect(bounds, image[0], image[1])
            if clipped is None:
                continue
            stats = pixel_region_stats(image, clipped, below)
            area = (clipped[2] - clipped[0]) * (clipped[3] - clipped[1])
            if stats is not None and stats[0] >= area * 0.5 and _box_has_ink(stats):
                painted = True
                break
        if not painted:
            continue
        labels_box = (min(b[0] for b in labels), min(b[1] for b in labels),
                      max(b[2] for b in labels), max(b[3] for b in labels))
        if _contains(labels_box, rect):
            return True
        if not _contains(top[1], rect):
            continue
        higher_bounds = [other[1] for other in windows if other[0] > top[0]]
        if _window_paints_over(rect, window[1], top[1], higher_bounds, image):
            return True
    return False


def _text_is_uniform(stats):
    _total, distinct, fraction, ink, _edges = stats
    return distinct < TEXT_MIN_DISTINCT_COLORS or (
        fraction < MIN_NON_DOMINANT_FRACTION and ink < TEXT_MIN_INK_PIXELS)


def _box_has_ink(stats):
    total, _distinct, _fraction, _ink, edges = stats
    return edges >= TEXT_MIN_EDGE_PIXELS and edges >= total * TEXT_MIN_EDGE_FRACTION


def _box_has_page_text_ink(stats):
    if _box_has_ink(stats):
        return True
    _total, distinct, fraction, ink, _edges = stats
    return (distinct >= WEBVIEW_MIN_PAGE_TEXT_COLORS
            and fraction >= MIN_NON_DOMINANT_FRACTION
            and ink >= TEXT_MIN_INK_PIXELS)


def _union_area(rects):
    xs = sorted({r[0] for r in rects} | {r[2] for r in rects})
    ys = sorted({r[1] for r in rects} | {r[3] for r in rects})
    area = 0
    for xi in range(len(xs) - 1):
        for yi in range(len(ys) - 1):
            cell = (xs[xi], ys[yi], xs[xi + 1], ys[yi + 1])
            if any(_contains(r, cell) for r in rects):
                area += (cell[2] - cell[0]) * (cell[3] - cell[1])
    return area


def _native_sibling_ui_covers_webview(nodes, index, image, width, height, owners):
    """Return True when a textless WebView sits behind painted native form controls.

    The controls must be siblings, not descendants of the WebView, and together cover
    at least one tenth of the visible WebView area. One clickable control is required.
    """
    host = nodes[index]
    rect = node_bounds(host)
    clipped = _clip_rect(rect, width, height)
    if clipped is None:
        return False
    if any(
            isinstance(other, dict) and other.get("virtual") is True
            and owners.get(other_index) == index
            for other_index, other in enumerate(nodes)):
        return False
    ancestors = _ancestors(nodes, index)
    painted = []
    clickable = False
    for other_index, other in enumerate(nodes):
        if other_index == index or not isinstance(other, dict):
            continue
        if other_index in ancestors or index in _ancestors(nodes, other_index):
            continue
        if other.get("virtual") is True or is_webview_node(other):
            continue
        if not _node_visible(other) or not _is_labelled(other):
            continue
        other_rect = node_bounds(other)
        if other_rect is None:
            continue
        overlap = _intersect_rects(other_rect, clipped)
        if overlap is None:
            continue
        other_clipped = _clip_rect(other_rect, width, height)
        if other_clipped is None:
            continue
        stats = pixel_region_stats(image, other_clipped)
        area = ((other_clipped[2] - other_clipped[0])
                * (other_clipped[3] - other_clipped[1]))
        if stats is None or stats[0] < area * 0.5 or _text_is_uniform(stats):
            continue
        painted.append(overlap)
        if other.get("clickable"):
            clickable = True
    if len(painted) < 3 or not clickable:
        return False
    total = (clipped[2] - clipped[0]) * (clipped[3] - clipped[1])
    return _union_area(painted) >= total * WEBVIEW_NATIVE_UI_MIN_FRACTION


# Return True when `node` is only the uncovered strip of a text that other nodes
# cover, so the strip cannot hold readable ink. Compose cuts covered areas out of
# the bounds it reports. All of these must hold in the complete tree:
#   1. The strip is shorter than one line of text.
#   2. A later node starts exactly where the strip is cut, and spans its width.
#   3. Another later node contains the strip and extends past that cut.
#   4. Another labelled node in the same window has ink, so the screen is painted.
# Rules 2 and 3 use only nodes that are not ancestors or descendants.
def covered_text_strip(node, full_nodes, image):
    strip = node_bounds(node)
    if strip is None or strip[3] - strip[1] >= MIN_GLYPH_LINE_PX:
        return False
    matches = [
        i for i, other in enumerate(full_nodes)
        if _node_visible(other) and _node_text(other) == _node_text(node)
        and node_bounds(other) == strip
    ]
    if len(matches) != 1:
        return False
    index = matches[0]
    window = full_nodes[index].get("window_id")
    ancestors = _ancestors(full_nodes, index)
    x1, y1, x2, y2 = strip
    later = []
    for i in range(index + 1, len(full_nodes)):
        other = full_nodes[i]
        rect = node_bounds(other)
        if (rect is not None and other.get("window_id") == window
                and rect[0] <= x1 and rect[2] >= x2
                and index not in _ancestors(full_nodes, i)):
            later.append(rect)
    cut_below = (any(r[1] == y2 and r[3] - y2 >= MIN_GLYPH_LINE_PX for r in later)
                 and any(r[1] <= y1 and r[3] >= y2 + MIN_GLYPH_LINE_PX for r in later))
    cut_above = (any(r[3] == y1 and y1 - r[1] >= MIN_GLYPH_LINE_PX for r in later)
                 and any(r[3] >= y2 and r[1] <= y1 - MIN_GLYPH_LINE_PX for r in later))
    if not cut_below and not cut_above:
        return False
    for i, other in enumerate(full_nodes):
        if i == index or i in ancestors or other.get("window_id") != window:
            continue
        if (is_webview_node(other) or other.get("virtual") is True
                or _webview_owner(full_nodes, i) is not None):
            continue
        desc = other.get("content_desc")
        if not _node_text(other) and not (isinstance(desc, str) and desc.strip()):
            continue
        rect = node_bounds(other)
        if rect is None or rect[3] - rect[1] < MIN_GLYPH_LINE_PX:
            continue
        stats = pixel_region_stats(image, rect)
        if stats is not None and _box_has_ink(stats):
            return True
    return False


VIEWPORT_CLASS_RE = re.compile(r"(ScrollView|RecyclerView|ListView|GridView|ViewPager\w*)$")


# Return True when `node` is only the strip of a text cut by a scrolling
# viewport edge and the viewport holds another labelled node with ink. Compose
# clips the bounds it reports, so the strip can be shorter than one line and
# hold no glyph pixels.
def clipped_text_by_viewport(node, full_nodes, image):
    strip = node_bounds(node)
    if strip is None or strip[3] - strip[1] >= MIN_GLYPH_LINE_PX:
        return False
    window = node.get("window_id")
    x1, y1, x2, y2 = strip
    viewport = None
    for other in full_nodes:
        if other is node or other.get("window_id") != window:
            continue
        if not _node_visible(other):
            continue
        if not VIEWPORT_CLASS_RE.search(str(other.get("class") or "")):
            continue
        rect = node_bounds(other)
        if rect is None or rect[0] > x1 or rect[2] < x2:
            continue
        if ((rect[3] == y2 and rect[1] <= y1 - MIN_GLYPH_LINE_PX)
                or (rect[1] == y1 and rect[3] >= y2 + MIN_GLYPH_LINE_PX)):
            viewport = rect
            break
    if viewport is None:
        return False
    for other in full_nodes:
        if other is node or other.get("window_id") != window:
            continue
        if not _node_visible(other):
            continue
        if is_webview_node(other) or other.get("virtual") is True:
            continue
        desc = other.get("content_desc")
        if not _node_text(other) and not (isinstance(desc, str) and desc.strip()):
            continue
        rect = node_bounds(other)
        if rect is None or rect[3] - rect[1] < MIN_GLYPH_LINE_PX:
            continue
        if not _contains(viewport, rect):
            continue
        stats = pixel_region_stats(image, rect)
        if stats is not None and _box_has_ink(stats):
            return True
    return False


def covered_text_by_later_painted_view(node, full_nodes, image):
    strip = node_bounds(node)
    if strip is None or strip[3] - strip[1] >= MIN_GLYPH_LINE_PX:
        return False
    matches = [
        i for i, other in enumerate(full_nodes)
        if _node_visible(other) and _node_text(other) == _node_text(node)
        and node_bounds(other) == strip
    ]
    if len(matches) != 1:
        return False
    index = matches[0]
    window = full_nodes[index].get("window_id")
    ancestors = _ancestors(full_nodes, index)
    x1, y1, x2, y2 = strip
    for i in range(index + 1, len(full_nodes)):
        other = full_nodes[i]
        if other.get("window_id") != window or i in ancestors:
            continue
        if is_webview_node(other) or other.get("virtual") is True:
            continue
        if _webview_owner(full_nodes, i) is not None:
            continue
        rect = node_bounds(other)
        if rect is None or _descendants(full_nodes, i):
            continue
        if rect[0] > x1 or rect[2] < x2 or rect[1] != y1:
            continue
        if rect[3] < y2 + MIN_GLYPH_LINE_PX:
            continue
        stats = pixel_region_stats(image, rect)
        if stats is None:
            continue
        if stats[1] >= TEXT_MIN_DISTINCT_COLORS and stats[2] >= MIN_NON_DOMINANT_FRACTION:
            return True
    return False


# Check native text and WebViews for paint. Return None or a (code, reason) pair.
# `full_nodes` is the complete tree when `nodes` is a compact list. Text that
# `covered_text_strip` skips is appended to `unchecked`. The tree cannot prove that
# the cover is opaque, so such text yields TEXT_UNVERIFIED when all else passes.
def webview_key(node):
    return node.get("window_id"), node.get("bounds")


def uniform_regions(nodes, shot_path, full_nodes=None, unchecked=None, other_window=None,
                    ignored_uniform=None, seen_webviews=()):
    unchecked = [] if unchecked is None else unchecked
    other_window = [] if other_window is None else other_window
    image = _png_rows(shot_path)
    width, height = image[0], image[1]
    owners = {
        index: _webview_owner(nodes, index)
        for index, node in enumerate(nodes)
        if isinstance(node, dict) and node.get("virtual") is True
    }
    visible_webviews = [
        index for index, node in enumerate(nodes)
        if isinstance(node, dict) and is_webview_node(node) and _node_visible(node)
    ]
    geometries = {}
    host_failures = {}
    for index in visible_webviews:
        node = nodes[index]
        rect = node_bounds(node)
        if rect is None:
            host_failures[index] = (
                "WEBVIEW_UNVERIFIED",
                "WebView rect %r has no checkable bounds" % (node.get("bounds"),))
            continue
        clipped = _clip_rect(rect, width, height)
        if clipped is None:
            host_failures[index] = (
                "WEBVIEW_UNVERIFIED",
                "WebView present but no unoccluded on-screen region was checked")
            continue
        interior = _inset_rect(clipped)
        if interior is None:
            host_failures[index] = (
                "WEBVIEW_UNVERIFIED",
                "WebView present but no unoccluded on-screen region was checked")
            continue
        ancestors = _ancestors(nodes, index)
        has_parents = any(
            isinstance(other, dict) and other.get("_parent") is not None
            for other in nodes)
        # Only nodes drawn after the WebView can cover it. A layout container is not a
        # mask by itself: a tree has many transparent ones over a painted page. Its
        # background can still paint over part of the page, so page text there is not
        # evidence.
        masks = []
        container_masks = []
        for other_index, other in enumerate(nodes):
            if other_index == index or not isinstance(other, dict):
                continue
            if other_index in ancestors:
                continue
            if other.get("virtual") is True and owners.get(other_index) == index:
                continue
            if has_parents and not _painted_after(nodes, other_index, index):
                continue
            other_rect = node_bounds(other)
            if other_rect is not None:
                dilated = (
                    other_rect[0] - WEBVIEW_INSET_MAX_PX,
                    other_rect[1] - WEBVIEW_INSET_MAX_PX,
                    other_rect[2] + WEBVIEW_INSET_MAX_PX,
                    other_rect[3] + WEBVIEW_INSET_MAX_PX,
                )
                if not _rects_intersect(dilated, clipped):
                    continue
                if not _is_layout_container(other):
                    masks.append(dilated)
                elif other.get("window_id") != node.get("window_id"):
                    # A higher window's content nodes paint over the WebView; its
                    # full-window layout containers are transparent. If the window has
                    # no content, the container itself is the only cover.
                    if not _window_has_content(nodes, other.get("window_id")):
                        container_masks.append(dilated)
                elif not _contains(other_rect, clipped):
                    container_masks.append(dilated)
        text_ok = False
        for other_index, other in enumerate(nodes):
            if not isinstance(other, dict):
                continue
            if other.get("virtual") is not True or owners.get(other_index) != index:
                continue
            if not _node_visible(other) or not _node_text(other):
                continue
            text_rect = node_bounds(other)
            if text_rect is None:
                continue
            box = _intersect_rects(text_rect, rect)
            if box is None:
                continue
            box_clipped = _clip_rect(box, width, height)
            if box_clipped is None:
                continue
            box_area = (box_clipped[2] - box_clipped[0]) * (box_clipped[3] - box_clipped[1])
            stats = pixel_region_stats(image, box_clipped, masks + container_masks)
            if stats is None or stats[0] <= 0:
                continue
            if stats[0] < box_area * 0.5:
                continue
            if _box_has_page_text_ink(stats):
                text_ok = True
        geometries[index] = {
            "rect": rect,
            "clipped": clipped,
            "interior": interior,
            "masks": masks,
            "text_ok": text_ok,
            "native_ui_ok": (not text_ok and _native_sibling_ui_covers_webview(
                nodes, index, image, width, height, owners)),
        }

    native_failures = {}
    native_painted_by_window = {}
    native_uniform_by_window = {}
    for index, node in enumerate(nodes):
        if not isinstance(node, dict):
            continue
        if not _node_visible(node):
            continue
        if is_webview_node(node):
            continue
        text = _node_text(node)
        if not text:
            continue
        label = "text %r" % text[:24]
        owner = None
        parent = node.get("_parent")
        seen = set()
        while (isinstance(parent, int) and 0 <= parent < len(nodes)
               and parent not in seen):
            seen.add(parent)
            if parent in geometries:
                owner = parent
                break
            parent = nodes[parent].get("_parent")
        if owner is not None:
            continue
        rect = node_bounds(node)
        if rect is None:
            if parse_bounds(node.get("bounds")) is None and parse_bounds(node.get("visible_bounds")) is None:
                native_failures[index] = "%s rect %r has no checkable bounds" % (
                    label, node.get("bounds"))
            continue
        visible_rect = parse_bounds(node.get("visible_bounds"))
        full_rect = parse_bounds(node.get("bounds"))
        if (visible_rect is not None and full_rect is not None
                and visible_rect != full_rect
                and visible_rect[3] - visible_rect[1] < MIN_GLYPH_LINE_PX):
            continue
        clipped = _clip_rect(rect, width, height)
        if clipped is None:
            continue
        stats = pixel_region_stats(image, clipped)
        if stats is None:
            continue
        win_key = node.get("window_id")
        if _text_is_uniform(stats):
            if covered_by_window(node, full_nodes or nodes, image):
                other_window.append("%s rect %s" % (label, node.get("bounds")))
                continue
            if clipped_text_by_viewport(node, full_nodes or nodes, image):
                continue
            if covered_text_strip(node, full_nodes or nodes, image):
                if covered_text_by_later_painted_view(
                        node, full_nodes or nodes, image):
                    continue
                unchecked.append("%s rect %s" % (label, node.get("bounds")))
                continue
            _total, distinct, fraction, ink, edges = stats
            native_failures[index] = "%s rect %s is uniform (%d colours, %.2f%% non-dominant, %d ink px, %d edge px)" % (
                label, node.get("bounds"), distinct, fraction * 100.0, ink, edges)
            native_uniform_by_window.setdefault(win_key, []).append(index)
        else:
            native_painted_by_window[win_key] = native_painted_by_window.get(win_key, 0) + 1

    for win_key, uniform_indices in native_uniform_by_window.items():
        painted = native_painted_by_window.get(win_key, 0)
        total_texts = painted + len(uniform_indices)
        if painted >= 5 and len(uniform_indices) * 4 < total_texts:
            for idx in uniform_indices:
                native_failures.pop(idx, None)
                if ignored_uniform is not None:
                    node = nodes[idx]
                    label = "text %r" % _node_text(node)[:24]
                    ignored_uniform.append("%s rect %s" % (label, node.get("bounds")))

    for index, node in enumerate(nodes):
        if isinstance(node, dict) and index in native_failures:
            return "BLANK_WEBVIEW", native_failures[index]

    host_results = []
    for index in visible_webviews:
        node = nodes[index]
        if index in host_failures:
            host_results.append(host_failures[index])
            continue
        geometry = geometries[index]
        interior = geometry["interior"]
        masks = geometry["masks"]
        stats = pixel_region_stats(image, interior, masks)
        total = stats[0] if stats is not None else 0
        interior_area = (interior[2] - interior[0]) * (interior[3] - interior[1])
        if total < interior_area * WEBVIEW_MIN_EXPOSED_FRACTION:
            if webview_key(node) in seen_webviews:
                host_results.append(("WORKS", None))
                continue
            exposed_pct = (total * 100.0 / interior_area) if interior_area else 0.0
            host_results.append((
                "WEBVIEW_UNVERIFIED",
                "WebView rect %s has only %.1f%% of its inset area exposed"
                % (node.get("bounds"), exposed_pct)))
            continue
        _total, distinct, fraction, ink, edges = stats
        if (distinct < WEBVIEW_MIN_DISTINCT_COLORS
                or fraction < MIN_NON_DOMINANT_FRACTION
                or ink < TEXT_MIN_INK_PIXELS):
            host_results.append((
                "BLANK_WEBVIEW",
                "WebView rect %s is uniform (%d colours, %.2f%% non-dominant, %d ink px, %d edge px)"
                % (node.get("bounds"), distinct, fraction * 100.0, ink, edges)))
            continue
        if not geometry["text_ok"] and not geometry["native_ui_ok"]:
            host_results.append((
                "WEBVIEW_UNVERIFIED",
                "WebView rect %s has no exposed inked virtual page text"
                % (node.get("bounds"),)))
            continue
        host_results.append(("WORKS", None))
    for code, reason in host_results:
        if code == "BLANK_WEBVIEW":
            return code, reason
    for code, reason in host_results:
        if code == "WEBVIEW_UNVERIFIED":
            return code, reason
    if unchecked:
        return "TEXT_UNVERIFIED", "%d covered text(s) not checked, first: %s" % (
            len(unchecked), unchecked[0])
    full_stats = pixel_region_stats(image, (0, 0, width, height))
    if full_stats is not None and full_stats[1] < 2:
        return "UNIFORM_SCREEN", "screenshot %dx%d is one colour" % (width, height)
    return None

CHROMIUM_ERROR_MARKERS = (
    "webpage not available",
    "this site can't be reached",
    "this site can\u2019t be reached",
    "this page isn't working",
    "this page isn\u2019t working",
    "this site is having trouble",
    "your connection was interrupted",
    "the connection was reset",
    "no internet connection",
)
CHROMIUM_ERROR_RE = re.compile(r"(?:net::)?\berr_[a-z0-9_]+\b|\bdns_probe_[a-z0-9_]+\b", re.IGNORECASE)


def _chromium_error_text(node):
    for key in ("text", "content_desc"):
        value = node.get(key)
        if not isinstance(value, str):
            continue
        stripped = value.strip()
        if not stripped:
            continue
        lowered = stripped.lower()
        if any(marker in lowered for marker in CHROMIUM_ERROR_MARKERS) or CHROMIUM_ERROR_RE.search(stripped):
            return stripped[:120]
    return None


def chromium_error_page(nodes):
    if not any(isinstance(node, dict) and is_webview_node(node) for node in nodes):
        return None
    owners = {
        index: _webview_owner(nodes, index)
        for index, node in enumerate(nodes)
        if isinstance(node, dict) and node.get("virtual") is True
    }
    for host_index, host in enumerate(nodes):
        if not isinstance(host, dict) or not is_webview_node(host):
            continue
        if not _node_visible(host):
            continue
        found = _chromium_error_text(host)
        if found:
            return found
        for other_index, other in enumerate(nodes):
            if other_index == host_index or not isinstance(other, dict):
                continue
            if other.get("virtual") is not True or owners.get(other_index) != host_index:
                continue
            found = _chromium_error_text(other)
            if found:
                return found
    return None

def blank_webview_outcome(nodes, shot_path, full_nodes=None, unchecked=None, other_window=None,
                          ignored_uniform=None, seen_webviews=()):
    """Return a bad outcome, or None when every checked WebView and text is painted.

    `seen_webviews` holds the `webview_key` of pages that an earlier screenshot of the
    same Session proved. Such a page passes when the app's own views now cover it.
    """
    if _old_tree_webview_uncertain(nodes):
        return "degraded", "WEBVIEW_UNVERIFIED", (
            "tree has WebView-like classes without the webview marker")
    error_text = chromium_error_page(nodes)
    if error_text is not None:
        return "degraded", "CHROMIUM_ERROR_PAGE", "Chromium error page text %r" % error_text
    try:
        result = uniform_regions(nodes, shot_path, full_nodes, unchecked, other_window,
                                 ignored_uniform, seen_webviews)
    except (OSError, ValueError, zlib.error, struct.error) as exc:
        return "degraded", "SCREENSHOT_FAILED", "%s: %s" % (type(exc).__name__, exc)
    if result is not None:
        return "degraded", result[0], result[1]
    return None


def has_placeholder_frame(value):
    if isinstance(value, dict):
        if value.get("placeholder") is True or value.get("placeholder_suspect") is True:
            return True
        if value.get("meaningful") is False:
            return True
        return any(has_placeholder_frame(v) for v in value.values())
    if isinstance(value, list):
        return any(has_placeholder_frame(v) for v in value)
    return False


def settle_unsettled_problem(result, label):
    if not isinstance(result, dict):
        return "%s has no result" % label
    settle = result.get("settle")
    if not isinstance(settle, dict):
        return "%s has no settle block" % label
    settled = settle.get("settled")
    if not isinstance(settled, bool):
        return "%s settle block has no settled flag" % label
    if settled:
        return None
    endless = (
        settle.get("animating") is True
        or bool(settle.get("infinite_animators"))
        or bool(settle.get("active_view_animations"))
    )
    if endless:
        return None
    reason = settle.get("reason") or settle.get("frame_block") or "unsettled"
    return "%s is not settled (%s)" % (label, reason)


def reobserve_placeholder_problem(envelope, node_count, placeholder):
    if placeholder:
        return "placeholder frame after a second observation"
    if node_count == 0:
        return "empty tree after a second observation"
    return settle_unsettled_problem((envelope or {}).get("result"),
                                    "the second observation")


def result_has_bound_frame(result):
    if not isinstance(result, dict):
        return False
    settle = result.get("settle")
    frame = result.get("frame")
    screenshot = result.get("screenshot")
    frame_seq = frame.get("frame_seq") if isinstance(frame, dict) else None
    return (
        isinstance(settle, dict)
        and settle.get("frame_bound") is not False
        and isinstance(frame, dict)
        and isinstance(frame_seq, int)
        and not isinstance(frame_seq, bool)
        and frame_seq > 0
        and isinstance(frame.get("md5"), str)
        and bool(frame.get("md5"))
        and frame.get("meaningful") is not False
        and frame.get("placeholder") is not True
        and isinstance(screenshot, dict)
        and isinstance(screenshot.get("frame_seq"), int)
        and not isinstance(screenshot.get("frame_seq"), bool)
        and screenshot.get("frame_seq") > 0
        and isinstance(screenshot.get("width"), int)
        and not isinstance(screenshot.get("width"), bool)
        and screenshot.get("width") > 0
        and isinstance(screenshot.get("height"), int)
        and not isinstance(screenshot.get("height"), bool)
        and screenshot.get("height") > 0
        and isinstance(screenshot.get("bytes"), int)
        and not isinstance(screenshot.get("bytes"), bool)
        and screenshot.get("bytes") > 0
    )


def last_observation_only_unsettled(envelope):
    result = (envelope or {}).get("result")
    if not isinstance(result, dict):
        return False
    if not result_has_bound_frame(result):
        return False
    if has_placeholder_frame(result):
        return False
    settle = result.get("settle")
    if not isinstance(settle, dict) or settle.get("settled") is not False:
        return False
    if (settle.get("animating") is True
            or bool(settle.get("infinite_animators"))
            or bool(settle.get("active_view_animations"))):
        return False
    return True


def last_observation_problem(envelope):
    result = (envelope or {}).get("result")
    if not isinstance(result, dict):
        return "the last observation has no result"
    settle = result.get("settle")
    if not isinstance(settle, dict):
        return "the last observation has no settle block"
    settled = settle.get("settled")
    if not isinstance(settled, bool):
        return "the last observation settle block has no settled flag"
    if not result_has_bound_frame(result):
        return "the last observation has no bound frame"
    return settle_unsettled_problem(result, "the last observation")


def normalized_tree_nodes(nodes, ignored_bounds=None):
    normalized = []
    for index, node in enumerate(nodes):
        if not isinstance(node, dict):
            continue
        cls = node.get("class")
        text = node.get("text")
        desc = node.get("content_desc")
        bounds = node.get("bounds")
        if ignored_bounds and index in ignored_bounds:
            bounds = ""
        normalized.append((
            cls if isinstance(cls, str) else "",
            text.strip() if isinstance(text, str) else "",
            desc.strip() if isinstance(desc, str) else "",
            bounds if isinstance(bounds, str) else "",
            _node_visible(node),
        ))
    return normalized


def _descendants(nodes, index):
    return [
        other for other in range(len(nodes))
        if other != index and index in _ancestors(nodes, other)
    ]


def _surface_view_node(node):
    cls = str(node.get("class") or "")
    short = cls.rsplit(".", 1)[-1]
    return (short.endswith(("SurfaceView", "TextureView"))
            and not LAYOUT_CLASS_RE.search(cls))


def _endless_animation_node(nodes, index, width, height):
    node = nodes[index]
    if not isinstance(node, dict) or not _node_visible(node):
        return None
    rect = node_bounds(node)
    if rect is None:
        return None
    clipped = _clip_rect(rect, width, height)
    if clipped is None:
        return None
    if _node_text(node):
        return None
    descendants = _descendants(nodes, index)
    if any(_node_text(nodes[other]) for other in descendants):
        return None
    cls = str(node.get("class") or "")
    short = cls.rsplit(".", 1)[-1]
    if _surface_view_node(node):
        return clipped, rect, node
    if short.endswith("ImageView") and not LAYOUT_CLASS_RE.search(cls):
        return clipped, rect, node
    if short == "ProgressBar":
        return clipped, rect, node
    if (short.endswith("View")
            and not LAYOUT_CLASS_RE.search(cls)
            and not is_webview_node(node)
            and not descendants):
        return clipped, rect, node
    return None


def changed_pixel_bbox(images):
    if not images:
        return None
    width, height, bpp, rows = images[0]
    changed = False
    min_x, min_y = width, height
    max_x = max_y = -1
    for other in images[1:]:
        if other[0] != width or other[1] != height or other[2] != bpp:
            return None
        other_rows = other[3]
        for y in range(height):
            base = rows[y]
            row = other_rows[y]
            if row == base:
                continue
            for x in range(width):
                off = x * bpp
                if row[off:off + bpp] != base[off:off + bpp]:
                    changed = True
                    if x < min_x:
                        min_x = x
                    if x > max_x:
                        max_x = x
                    if y < min_y:
                        min_y = y
                    if y > max_y:
                        max_y = y
    if not changed:
        return None
    return min_x, min_y, max_x + 1, max_y + 1


def _has_visible_content(nodes):
    for node in nodes:
        if not isinstance(node, dict) or not _node_visible(node):
            continue
        if _node_text(node) or node.get("content_desc"):
            return True
        if node.get("clickable") is True:
            return True
    return False


def prove_endless_animation(samples):
    if len(samples) != ENDLESS_ANIMATION_FRAME_COUNT:
        return None
    try:
        images = [_png_rows(path) for _nodes, path, _env in samples]
    except (OSError, ValueError, zlib.error, struct.error):
        return None
    width, height = images[0][0], images[0][1]
    eligible_sets = []
    for nodes, _path, _env in samples:
        indices = set()
        for index in range(len(nodes)):
            if _endless_animation_node(nodes, index, width, height) is not None:
                indices.add(index)
        eligible_sets.append(indices)
    ignored_bounds = set.intersection(*eligible_sets) if eligible_sets else set()
    trees = [
        normalized_tree_nodes(nodes, ignored_bounds)
        for nodes, _path, _env in samples
    ]
    if any(tree != trees[0] for tree in trees[1:]):
        return None
    bbox = changed_pixel_bbox(images)
    if bbox is None:
        return None
    if any(changed_pixel_bbox(pair) is None for pair in zip(images, images[1:])):
        return None
    nodes = samples[-1][0]
    has_content = _has_visible_content(nodes)
    candidates = []
    for index, _node in enumerate(nodes):
        if index not in ignored_bounds:
            continue
        eligible = _endless_animation_node(nodes, index, width, height)
        if eligible is None:
            continue
        clipped, rect, node = eligible
        if not _contains(clipped, bbox):
            continue
        area = (clipped[2] - clipped[0]) * (clipped[3] - clipped[1])
        if area * 2 >= width * height:
            if not has_content:
                continue
            if clipped != (0, 0, width, height) and not _surface_view_node(node):
                continue
        candidates.append((area, index, node, rect))
    if not candidates:
        return None
    candidates.sort(key=lambda item: (item[0], item[1]))
    _area, _index, node, rect = candidates[0]
    bounds = node.get("bounds")
    if not isinstance(bounds, str) or parse_bounds(bounds) is None:
        bounds = "[%d,%d][%d,%d]" % rect
    return {
        "node": str(node.get("class") or ""),
        "bounds": bounds,
        "frames": len(samples),
    }


def prove_periodic_queue(samples):
    if len(samples) != ENDLESS_ANIMATION_FRAME_COUNT:
        return None
    trees = [normalized_tree_nodes(nodes) for nodes, _path, _env in samples]
    if any(tree != trees[0] for tree in trees[1:]):
        return None
    if not _has_visible_content(samples[-1][0]):
        return None
    for _nodes, _path, sample_env in samples:
        result = (sample_env or {}).get("result")
        if not isinstance(result, dict):
            result = sample_env
        settle = result.get("settle") if isinstance(result, dict) else None
        if (not isinstance(settle, dict) or settle.get("settled") is not False
                or settle.get("reason") != "queue"):
            return None
    try:
        images = [_png_rows(path) for _nodes, path, _env in samples]
    except (OSError, ValueError, zlib.error, struct.error):
        return None
    first = images[0]
    if any(image[0] != first[0] or image[1] != first[1] or image[2] != first[2]
           or image[3] != first[3] for image in images[1:]):
        return None
    return {"frames": len(samples), "reason": "queue"}


def sample_endless_animation_frames(raydo, env, entry, timeout):
    samples = []
    for index in range(ENDLESS_ANIMATION_FRAME_COUNT):
        if index:
            time.sleep(
                ENDLESS_ANIMATION_MIN_SPAN_SECS
                / (ENDLESS_ANIMATION_FRAME_COUNT - 1)
            )
        path = screenshot_path(env, entry.get("name"))
        path.unlink(missing_ok=True)
        _rc, sample_env, _err, sample_to = run_cli(
            raydo, ["session", "observe", "--session", "s_cli", "--screenshot",
                   str(path), "--tree", "--full", "--json"], env,
            min(timeout, 120))
        ok, _code, _message = env_status(sample_env, sample_to)
        if not ok:
            return None
        result = sample_env.get("result")
        if not result_has_bound_frame(result) or has_placeholder_frame(result):
            return None
        nodes, problem = paint_check_tree(sample_env)
        if problem is not None:
            return None
        samples.append((nodes, path, sample_env))
    return samples


def endless_animation_last_problem(sample):
    _nodes, path, sample_env = sample
    nodes, problem = paint_check_tree(sample_env)
    bad = initial_outcome(len(nodes), has_placeholder_frame(
        sample_env.get("result", sample_env)))
    if bad is not None:
        return bad
    if problem:
        return "degraded", "TEXT_UNVERIFIED", problem
    return blank_webview_outcome(nodes, path, None, [], [])


def initial_outcome(node_count, placeholder):
    if placeholder:
        return "degraded", "PLACEHOLDER_CONTENT", "placeholder frame"
    if node_count == 0:
        return "degraded", "EMPTY_TREE", "empty tree (0 nodes)"
    return None


def final_outcome(node_count, placeholder, taps):
    bad = initial_outcome(node_count, placeholder)
    if bad is not None:
        return bad
    if taps == 0:
        return "launched", "-", "no tappable targets"
    return "works", "-", "launched, tree %d nodes, %d tap(s) OK" % (node_count, taps)


# Return the nodes `raydo session tap` matches for an unindexed selector. This
# mirrors Selector::accepts_node and UiTree::find_all in raydo-protocol/src/ui.rs:
# user-visible nodes only, exact field match, document order. The position in
# this list is the 0-based `--index` value.
def selector_matches(nodes, flag, value):
    def matches(node):
        if flag == "--text":
            return value in (node.get("text"), node.get("hint"))
        if flag == "--content-desc":
            return node.get("content_desc") == value
        if flag == "--id":
            rid = node.get("resource_id") or ""
            return rid == value or ("/" in rid and rid.rsplit("/", 1)[1] == value)
        return node.get("bounds") == value

    return [node for node in nodes if _node_visible(node) and matches(node)]


# Return `args` as is when it names one visible node, else add the `--index` of
# `target`. A compact node can carry a label that belongs to its child; `target`
# does not match that label itself, so its own bounds are used instead.
def unambiguous_selector(full_nodes, target, args, bounds):
    if len(selector_matches(full_nodes, *args)) <= 1:
        return args
    for selector in (args, ["--bounds", bounds]):
        matched = selector_matches(full_nodes, *selector)
        for index, node in enumerate(matched):
            if node is target:
                return selector + (["--index", str(index)] if len(matched) > 1 else [])
    return args


# Pick up to two tap selectors, largest clickable node first. `full_nodes` is the
# tree `raydo session tap` resolves against. The compact list keeps every visible
# clickable node in document order, so the n-th one is the same node in both.
# `None` means that `nodes` is the complete tree. An empty list means that the
# complete tree is unknown: no `--index` is computed, and an ambiguous selector
# fails in the CLI as AMBIGUOUS_SELECTOR.
def clickable_targets(nodes, full_nodes=None):
    if full_nodes is None:
        full_nodes = nodes
    full_clickable = [n for n in full_nodes if _node_visible(n) and n.get("clickable")]
    ordinal = 0
    candidates = []
    for order, node in enumerate(nodes):
        if node.get("visible") is False:
            continue
        if not node.get("clickable"):
            continue
        bounds = node.get("bounds")
        if not isinstance(bounds, str):
            continue
        text = node.get("text")
        desc = node.get("content_desc")
        rid = node.get("resource_id")
        has_text = isinstance(text, str) and bool(text.strip())
        if has_text:
            selector = (["--text", text], "text:" + text)
        elif isinstance(desc, str) and desc.strip():
            selector = (["--content-desc", desc], "desc:" + desc)
        elif isinstance(rid, str) and rid.strip():
            selector = (["--id", rid], "id:" + rid)
        else:
            selector = (["--bounds", bounds], "bounds:" + bounds)
        area = 0
        match = re.match(r"\[(-?\d+),(-?\d+)\]\[(-?\d+),(-?\d+)\]", bounds)
        if match:
            x1, y1, x2, y2 = (int(v) for v in match.groups())
            area = max(0, x2 - x1) * max(0, y2 - y1)
        args, key = selector
        if _node_visible(node):
            target = full_clickable[ordinal] if ordinal < len(full_clickable) else {}
            ordinal += 1
            if (target.get("class"), target.get("bounds")) == (node.get("class"), bounds):
                args = unambiguous_selector(full_nodes, target, args, bounds)
        candidates.append((-area, order, (args, key)))
    candidates.sort(key=lambda item: (item[0], item[1]))
    targets = []
    seen = set()
    for _rank, _order, (args, key) in candidates:
        if key in seen:
            continue
        seen.add(key)
        targets.append(args)
        if len(targets) >= 2:
            break
    return targets


def process_has_runtime(pid, runtime):
    try:
        env = Path("/proc/%d/environ" % int(pid)).read_bytes()
    except OSError:
        return False
    return ("RAYDO_RUNTIME_DIR=" + str(runtime)).encode() in env.split(b"\0")


def serve_pids(runtime):
    """Return the PIDs of every `raydo serve` that uses this sweep's runtime directory.

    A launch client that times out can auto-start a daemon without reporting its PID.
    Host helpers such as `raydo-netd serve` inherit the variable but serve other
    sweeps too, so only the `raydo` program counts.
    """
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
    """Stop this sweep's daemons: SIGTERM, then SIGKILL after 5 s. Wait for the exit."""
    pids = {pid for pid in set(pids) | serve_pids(runtime) if pid}
    for sig, wait_secs in ((signal.SIGTERM, 5.0), (signal.SIGKILL, 2.0)):
        for pid in pids:
            if process_has_runtime(pid, runtime):
                try:
                    os.kill(int(pid), sig)
                except OSError:
                    pass
        deadline = time.time() + wait_secs
        while any(process_has_runtime(pid, runtime) for pid in pids):
            if time.time() >= deadline:
                break
            time.sleep(0.1)
        else:
            return


def start_daemon(raydo, env, pids):
    _rc, reply, _err, _timed_out = run_cli(
        raydo, ["serve", "--detach", "--json", "--engine", "art",
               "--idle-timeout", "120"], env, 60)
    if isinstance(reply, dict):
        for key in ("pid", "daemon_pid"):
            if reply.get(key):
                pids.add(int(reply[key]))


def launch_may_be_pending(code, timed_out):
    """Return True when a failed launch can still register its Session later.

    The daemon finishes a launch after its client is gone, and `session destroy`
    answers `already_absent` until then.
    """
    return timed_out or "TIMEOUT" in str(code) or code in ("NO_JSON", "INTERNAL")


def end_session(raydo, env, pids, pending=False):
    """Destroy the Session. Restart the daemon if a launch is pending or destroy fails."""
    if not pending:
        try:
            _rc, reply, _err, timed_out = run_cli(
                raydo, ["session", "destroy", "--session", "s_cli", "--json"], env, 60)
            if env_status(reply, timed_out)[0]:
                return
        except Exception:
            pass
    stop_daemon(pids, env["RAYDO_RUNTIME_DIR"])
    pids.clear()
    start_daemon(raydo, env, pids)


def screenshot_path(env, app_name):
    base = Path(env.get("RAYDO_RUNTIME_DIR") or (REPO / ".cache"))
    base.mkdir(parents=True, exist_ok=True)
    safe = re.sub(r"[^A-Za-z0-9_.-]+", "_", str(app_name or "app")).strip("._") or "app"
    return base / ("observe-%d-%s-%d.png" % (os.getpid(), safe[:40], time.time_ns()))


def first_frame_ms(envelope):
    if not isinstance(envelope, dict):
        return None
    result = envelope.get("result")
    if not isinstance(result, dict):
        return None
    stages = result.get("stages")
    if isinstance(stages, list):
        for stage in stages:
            if isinstance(stage, dict) and stage.get("stage") == "first_frame" and stage.get("ok"):
                ms = stage.get("ms")
                if isinstance(ms, (int, float)):
                    return int(round(ms))
    ff = result.get("first_frame")
    if isinstance(ff, dict):
        for key in ("waited_ms", "ms"):
            ms = ff.get(key)
            if isinstance(ms, (int, float)):
                return int(round(ms))
    return None


def peak_rss_mib(exit_doc):
    if not isinstance(exit_doc, dict):
        return None
    match = re.search(r"peak=(\d+)MiB", str(exit_doc.get("cgroup") or ""))
    return int(match.group(1)) if match else None


def split_exception(text):
    if not isinstance(text, str) or not text:
        return None, None
    match = re.search(
        r"((?:[A-Za-z_$][\w$]*\.)+(?:[A-Za-z_$][\w$]*(?:Exception|Error|Throwable)))",
        text)
    exc_class = match.group(1) if match else None
    frame = re.search(r"(?m)^\s*at\s+([^\r\n]+)", text)
    top_frame = frame.group(1).strip() if frame else None
    return exc_class, top_frame


def envelope_text(envelope):
    if not isinstance(envelope, dict):
        return ""
    parts = []
    error = envelope.get("error")
    if not isinstance(error, dict):
        return ""
    for key in ("message", "hint"):
        if isinstance(error.get(key), str):
            parts.append(error[key])
    details = error.get("details")
    if isinstance(details, dict):
        for key in ("message", "reason","stderr_tail","logd_tail"):
            value = details.get(key)
            if isinstance(value, str):
                parts.append(value)
        for key in ("launch_failure", "session_exit"):
            nested = details.get(key)
            if isinstance(nested, dict):
                for nkey in ("logd_tail", "reason", "stderr_tail","logd_tail_last"):
                    value = nested.get(nkey)
                    if isinstance(value, str):
                        parts.append(value)
                    elif isinstance(value, list):
                        parts.extend(str(item) for item in value[-40:])
    return "\n".join(parts)


def _clean_message(text, limit=240):
    if not isinstance(text, str):
        return None
    s = " ".join(text.split())
    if not s:
        return None
    if len(s) > limit:
        s = s[:limit - 3] + "..."
    return s.replace("|", "/")


def _first_frame(stack):
    if not isinstance(stack, list):
        return None
    for frame in stack:
        if isinstance(frame, str) and frame.strip():
            return frame.strip()
    return None


def _log_entries(doc, keys=("logd_tail", "error_logs", "stderr_tail")):
    for key in keys:
        value = doc.get(key)
        if isinstance(value, str) and value:
            yield key, value
        elif isinstance(value, list):
            for item in value:
                if item is not None:
                    text = str(item)
                    if text:
                        yield key, text


def parse_acoslaunch_json(text):
    if not isinstance(text, str) or "RAYDOLAUNCH " not in text:
        return None
    idx = text.find("RAYDOLAUNCH ")
    brace = text.find("{", idx)
    if brace < 0:
        return None
    try:
        obj, _ = json.JSONDecoder().raw_decode(text, brace)
    except ValueError:
        return None
    return obj if isinstance(obj, dict) else None


def parse_acoscrash_json(text):
    if not isinstance(text, str) or "RAYDOCRASH " not in text:
        return None
    idx = text.find("RAYDOCRASH ")
    brace = text.find("{", idx)
    if brace < 0:
        return None
    try:
        obj, _ = json.JSONDecoder().raw_decode(text, brace)
    except ValueError:
        return None
    return obj if isinstance(obj, dict) else None


def extract_acoslaunch_cause(detail, source="guest_crash_detail"):
    if not isinstance(detail, dict):
        return None
    outer_exc = detail.get("exception")
    outer_exc = outer_exc.strip() if isinstance(outer_exc, str) and outer_exc.strip() else None
    causes = detail.get("causes") if isinstance(detail.get("causes"), list) else []
    target = None
    for cause in reversed(causes):
        if isinstance(cause, dict):
            cls = cause.get("class") or cause.get("exception")
            if isinstance(cls, str) and cls.strip():
                target = cause
                break
    if target is None:
        target = detail
    failure_class = target.get("class") or target.get("exception") or outer_exc
    failure_class = failure_class.strip() if isinstance(failure_class, str) and failure_class.strip() else None
    if not failure_class:
        return None
    failure_message = _clean_message(target.get("message") or detail.get("message"))
    top_frame = _first_frame(target.get("stack"))
    if not top_frame:
        for cause in reversed(causes):
            if isinstance(cause, dict):
                top_frame = _first_frame(cause.get("stack"))
                if top_frame:
                    break
    if not top_frame:
        top_frame = _first_frame(detail.get("stack"))
    out = {
        "attribution_source": source,
        "failure_class": failure_class,
        "failure_message": failure_message,
        "top_frame": top_frame,
    }
    if outer_exc and outer_exc != failure_class:
        out["outer_failure_class"] = outer_exc
    return out


def _signal_name(sig):
    if sig is None:
        return None
    try:
        return signal.Signals(int(sig)).name
    except (ValueError, TypeError):
        return None


_TOMBSTONE_FRAME_RE = re.compile(r"#\d+\s+pc\s+[0-9a-fA-F]+\s+(\S+)(?:\s+\(([^)]+)\))?")
_FATAL_SIGNAL_RE = re.compile(r"Fatal signal\s+(\d+)(?:\s+\(([A-Z0-9_]+)\))?")


def _tombstone_symbol(doc, frame_map=None):
    best = (None, None)
    for _, entry in _log_entries(doc):
        for line in entry.splitlines():
            m = _TOMBSTONE_FRAME_RE.search(line)
            if not m:
                continue
            cand_map, cand_sym = m.group(1), m.group(2)
            if cand_sym and cand_sym.startswith("BuildId:"):
                cand_sym = None
            if frame_map and cand_map == frame_map and cand_sym:
                return cand_map, cand_sym
            if best == (None, None) and cand_sym:
                best = (cand_map, cand_sym)
    return best


def extract_native_crash(doc):
    nc = doc.get("native_crash") if isinstance(doc, dict) else None
    acoscrash = None
    if not isinstance(nc, dict):
        for _, entry in _log_entries(doc):
            parsed = parse_acoscrash_json(entry)
            if parsed:
                acoscrash = parsed
                break
    sig = None
    sig_name = None
    frame_map = None
    sym = None
    summary = None
    if isinstance(nc, dict):
        sig = nc.get("signal")
        sig_name = nc.get("signal_name") if isinstance(nc.get("signal_name"), str) else None
        summary = _clean_message(nc.get("summary"))
        frames = nc.get("frames") if isinstance(nc.get("frames"), list) else []
        if frames and isinstance(frames[0], dict):
            frame_map = frames[0].get("map") if isinstance(frames[0].get("map"), str) else None
            raw_sym = frames[0].get("symbol") if isinstance(frames[0].get("symbol"), str) else None
            if raw_sym and not raw_sym.startswith("BuildId:"):
                sym = raw_sym
            else:
                _, log_sym = _tombstone_symbol(doc, frame_map)
                sym = log_sym or raw_sym
    elif acoscrash:
        sig = acoscrash.get("signal")
        t_map, t_sym = _tombstone_symbol(doc)
        frame_map = t_map
        sym = t_sym
    elif doc.get("guest_signal") is not None:
        sig = doc.get("guest_signal")
        t_map, t_sym = _tombstone_symbol(doc)
        frame_map = t_map
        sym = t_sym
    else:
        for _, entry in _log_entries(doc):
            m = _FATAL_SIGNAL_RE.search(entry)
            if m:
                sig = int(m.group(1))
                sig_name = m.group(2) or None
                t_map, t_sym = _tombstone_symbol(doc)
                frame_map = t_map
                sym = t_sym
                break
        else:
            return None
    if sig is not None:
        try:
            sig = int(sig)
        except (ValueError, TypeError):
            sig = None
    if not sig_name and sig is not None:
        sig_name = _signal_name(sig)
    if frame_map and sym:
        top_frame = "%s (%s)" % (frame_map, sym)
    else:
        top_frame = frame_map or sym
    failure_class = sig_name or ("signal %d" % sig if sig is not None else "native_crash")
    if not summary:
        if sig is not None and sig_name:
            summary = "Fatal signal %d (%s)" % (sig, sig_name)
        elif sig is not None:
            summary = "Fatal signal %d" % sig
        else:
            summary = "native crash"
    return {
        "attribution_source": "native_crash",
        "failure_class": failure_class,
        "failure_message": summary,
        "top_frame": top_frame,
        "native_signal": sig,
        "native_signal_name": sig_name,
        "native_symbol": sym,
    }


def _is_explicit_fatal_log(text):
    if not isinstance(text, str) or not text:
        return False
    first = text.splitlines()[0].strip()
    if "FATAL EXCEPTION:" in first:
        return True
    if first.startswith(("E/ACRA: ACRA caught a ", "ACRA caught a ")):
        return True
    if re.match(r"^#?\s*Fatal error in:", first):
        return True
    if re.match(r"^F/[^:]*:", first):
        exc_class, _ = split_exception(text)
        if exc_class or _FATAL_SIGNAL_RE.search(text):
            return True
    return False


def _is_tombstone_line(text):
    first = text.splitlines()[0].strip() if text else ""
    return (
        "RAYDOCRASH " in text
        or _FATAL_SIGNAL_RE.search(text) is not None
        or _TOMBSTONE_FRAME_RE.search(first) is not None
        or "*** *** ***" in first
    )


def _extract_block_exception(text):
    # Prefer the deepest Caused by: section when present.
    parts = re.split(r"(?m)^\s*Caused by:\s*", text)
    outer_class, outer_frame = split_exception(parts[0])
    chosen = parts[-1] if len(parts) > 1 else parts[0]
    exc_class, top_frame = split_exception(chosen)
    if not exc_class:
        exc_class, top_frame = outer_class, outer_frame
    elif not top_frame:
        top_frame = outer_frame
    msg = None
    if exc_class:
        m = re.search(re.escape(exc_class) + r":\s*([^\r\n]+)", chosen)
        if m:
            msg = _clean_message(m.group(1))
    if not msg:
        msg = _clean_message(text.splitlines()[0])
    return exc_class, msg, top_frame, outer_class


def extract_fatal_log(doc):
    for _, entry in _log_entries(doc):
        if not _is_explicit_fatal_log(entry):
            continue
        exc_class, msg, top_frame, outer_class = _extract_block_exception(entry)
        if exc_class:
            out = {
                "attribution_source": "fatal_log",
                "failure_class": exc_class,
                "failure_message": msg,
                "top_frame": top_frame,
            }
            if outer_class and outer_class != exc_class:
                out["outer_failure_class"] = outer_class
            return out
        if entry.lstrip().startswith(("# Fatal error in:", "Fatal error in:")):
            return {
                "attribution_source": "fatal_log",
                "failure_class": "fatal_error",
                "failure_message": _clean_message(entry.splitlines()[0]),
                "top_frame": None,
            }
    return None


def collect_caught_warnings(doc, limit=20):
    if not isinstance(doc, dict):
        return []
    seen = set()
    warnings = []
    for source, entry in _log_entries(doc):
        if _is_explicit_fatal_log(entry) or _is_tombstone_line(entry):
            continue
        exc_class, top_frame = split_exception(entry)
        if not exc_class:
            continue
        key = (exc_class, top_frame)
        if key in seen:
            continue
        seen.add(key)
        warnings.append({
            "class": exc_class,
            "top_frame": top_frame,
            "source": source,
        })
        if len(warnings) >= limit:
            break
    return warnings


def _is_crash_exit(doc, result=None):
    if result == "crash":
        return True
    if not isinstance(doc, dict):
        return False
    if doc.get("outcome") == "crash":
        return True
    if isinstance(doc.get("guest_crash_detail"), dict):
        return True
    if isinstance(doc.get("native_crash"), dict):
        return True
    if doc.get("guest_crash"):
        return True
    if doc.get("guest_signal") is not None:
        return True
    guest_exit = doc.get("guest_exit")
    if isinstance(guest_exit, int) and guest_exit != 0:
        return True
    return False


def apply_exit_attribution(evidence, doc, result=None):
    """Apply authoritative crash attribution from a session-exit.json document.

    Priority:
      1. Structured RAYDOLAUNCH payload (guest_crash_detail, then guest_crash JSON)
      2. Native crash signal and symbol (native_crash, RAYDOCRASH, guest_signal, tombstone)
      3. Explicit fatal log block (FATAL EXCEPTION, E/ACRA, F/..., Fatal error in)
      4. Unknown abnormal exit (preserves exit without guessing from warnings)

    Non-crash exits never receive failure_class/top_frame from caught warnings;
    caught exceptions are stored separately in warnings/warning_count.
    """
    for key in ATTRIBUTION_KEYS:
        evidence.pop(key, None)
    warnings = collect_caught_warnings(doc)
    if warnings:
        evidence["warnings"] = warnings
        evidence["warning_count"] = len(warnings)
    if not _is_crash_exit(doc, result=result):
        return
    attr = None
    if isinstance(doc.get("guest_crash_detail"), dict):
        attr = extract_acoslaunch_cause(doc["guest_crash_detail"], "guest_crash_detail")
    if attr is None:
        parsed = parse_acoslaunch_json(doc.get("guest_crash"))
        if parsed is not None:
            attr = extract_acoslaunch_cause(parsed, "acoslaunch")
    if attr is None:
        attr = extract_native_crash(doc)
    if attr is None:
        attr = extract_fatal_log(doc)
    if attr is None:
        gx = doc.get("guest_exit")
        if isinstance(gx, int) and gx != 0:
            msg = "guest exited with status %d" % gx
        elif doc.get("code"):
            msg = str(doc["code"])
        else:
            msg = "unknown exit"
        attr = {
            "attribution_source": "unknown_exit",
            "failure_class": None,
            "failure_message": msg,
            "top_frame": None,
        }
    for key, value in attr.items():
        if value is not None:
            evidence[key] = value


def record_envelope(evidence, envelope, code, message):
    if code:
        evidence["error_code"] = str(code)
    if message:
        evidence["error_message"] = one_line(message)
    if isinstance(envelope, dict):
        error = envelope.get("error")
        if isinstance(error, dict) and error.get("class"):
            evidence["error_class"] = str(error["class"])
        details = error.get("details") if isinstance(error, dict) else None
        if isinstance(details, dict) and not evidence.get("error_message"):
            launch_failure = details.get("launch_failure")
            classification = (launch_failure or {}).get("classification") if isinstance(launch_failure, dict) else None
            for value in (
                details.get("message"), details.get("reason"),
                classification.get("reason") if isinstance(classification, dict) else None,
            ):
                if isinstance(value, str) and value:
                    evidence["error_message"] = one_line(value)
                    break
    parsed = parse_acoslaunch_json(envelope_text(envelope))
    if parsed is not None and not evidence.get("attribution_source"):
        attr = extract_acoslaunch_cause(parsed, "acoslaunch")
        if attr is not None:
            for key, value in attr.items():
                if value is not None:
                    evidence[key] = value


# Return "hit", "built", "fallback" or another state that `raydo-art` recorded in
# live-session.json. The lean launch reply omits it. Return None when unknown.
def boot_image_cache_state(path):
    try:
        steps = json.loads(path.read_text())["steps"]
        for step in steps:
            if isinstance(step.get("boot_image"), dict):
                return step["boot_image"].get("cache")
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        pass
    return None


def uses_shared_fixed_image(env):
    mode = env.get("RAYDO_ART_BOOT_IMAGE", "shared-fixed").strip().lower()
    return mode == "shared-fixed" and "RAYDO_SHARED_BOOT_IMAGE" not in env


def warm_boot_image(raydo, apk, env, timeout, pids):
    """Launch and destroy one unmeasured Session, so no measured app builds the image.

    Only `raydo-art` can validate the image. The warm-up is complete when the returned
    `boot_image_cache` is `hit` or `built`, even if the app itself failed.
    """
    evidence = {}
    start = time.perf_counter()
    try:
        _rc, launch_env, err, timed_out = run_cli(
            raydo, ["launch", str(apk), "--engine", "art", "--keep", "--json"], env, timeout)
        ok, code, message = env_status(launch_env, timed_out)
        result = launch_env.get("result") if isinstance(launch_env, dict) else None
        result = result if isinstance(result, dict) else {}
        if result.get("daemon_pid"):
            pids.add(int(result["daemon_pid"]))
        end_session(raydo, env, pids, not ok and launch_may_be_pending(code, timed_out))
        collect_exit_evidence(evidence, launch_env, result.get("artifacts_dir"))
        message = message or err
    except Exception as exc:
        ok, code, message = False, "HARNESS_ERROR", "%s: %s" % (type(exc).__name__, exc)
    return {
        "apk": Path(apk).name, "ok": ok, "code": code,
        "message": None if ok else one_line(message),
        "wall_ms": int(round((time.perf_counter() - start) * 1000)),
        "boot_image_cache": evidence.get("boot_image_cache"),
    }


def collect_exit_evidence(evidence, launch_env, artifacts_dir, result=None):
    candidates = []
    if artifacts_dir:
        candidates.append(Path(artifacts_dir) / "art-frames" / "session-exit.json")
    if isinstance(launch_env, dict):
        details = (launch_env.get("error") or {}).get("details")
        if isinstance(details, dict):
            for key in ("session_exit_path",):
                if isinstance(details.get(key), str):
                    candidates.append(Path(details[key]))
            nested = details.get("session_exit")
            if isinstance(nested, dict) and isinstance(nested.get("path"), str):
                candidates.append(Path(nested["path"]))
    doc = None
    chosen = None
    for path in candidates:
        try:
            candidate = path if path.is_absolute() else REPO / path
            if candidate.is_file():
                doc = json.loads(candidate.read_text())
                chosen = candidate
                break
        except (OSError, ValueError):
            continue
    if doc is None:
        return
    evidence["session_exit_path"] = str(chosen)
    cache = boot_image_cache_state(chosen.with_name("live-session.json"))
    if cache:
        evidence["boot_image_cache"] = cache
    evidence["peak_rss_mib"] = peak_rss_mib(doc)
    for key in ("guest_exit", "guest_signal", "guest_crash"):
        value = doc.get(key)
        if value is not None:
            evidence[key] = value
    apis = doc.get("unsupported_apis")
    if isinstance(apis, list):
        evidence["unsupported_api_count"] = len(apis)
        evidence["unsupported_apis"] = apis[:100]
    apply_exit_attribution(evidence, doc, result=result)


def resolve_evidence_exit_path(record, evidence_root):
    raw = record.get("session_exit_path")
    if not raw and record.get("artifacts_dir"):
        raw = str(Path(record["artifacts_dir"]) / "art-frames" / "session-exit.json")
    if not isinstance(raw, str) or not raw:
        raise FileNotFoundError("missing session_exit_path for %s" % record.get("name", "<unknown>"))
    root = Path(evidence_root).resolve()
    idx = raw.find(SESSION_SUFFIX_MARKER)
    if idx != -1:
        candidate = (root / raw[idx:]).resolve()
    else:
        p = Path(raw)
        if p.is_absolute():
            raise FileNotFoundError(
                "session_exit_path missing %s suffix for %s: %s"
                % (SESSION_SUFFIX_MARKER, record.get("name", "<unknown>"), raw)
            )
        candidate = (root / p).resolve()
    try:
        candidate.relative_to(root)
    except ValueError:
        raise FileNotFoundError("resolved exit path escapes evidence root for %s: %s"
                                % (record.get("name", "<unknown>"), candidate))
    if not candidate.is_file():
        raise FileNotFoundError("missing exit JSON for %s: %s" % (record.get("name", "<unknown>"), candidate))
    return candidate


def reclassify_sweep(input_path, evidence_root, json_out):
    """Offline re-attribution of an archived sweep JSON without launching or fetching.

    Resolves each record's session-exit.json under evidence_root by the
    compat-run/132572/sessions/<id> suffix, rejects missing files and duplicate
    SHA-256 hashes, preserves original outcomes/SHAs/visual findings/measurements,
    and recomputes crash attribution using apply_exit_attribution.
    """
    src = Path(input_path)
    if not src.is_file():
        raise FileNotFoundError("missing input JSON: %s" % src)
    data = json.loads(src.read_text())
    if not isinstance(data, dict) or not isinstance(data.get("apps"), list):
        raise ValueError("input JSON must be an object with an 'apps' list")
    seen_hashes = set()
    for entry in data["apps"]:
        if not isinstance(entry, dict):
            raise ValueError("each entry in 'apps' must be an object")
        sha = entry.get("sha256")
        if not isinstance(sha, str) or not sha.strip():
            raise ValueError("missing sha256 for %s" % entry.get("name", "<unknown>"))
        if sha in seen_hashes:
            raise ValueError("duplicate sha256 %s (entry %s)" % (sha, entry.get("name", "<unknown>")))
        seen_hashes.add(sha)
    updated_apps = []
    for entry in data["apps"]:
        exit_path = resolve_evidence_exit_path(entry, evidence_root)
        exit_doc = json.loads(exit_path.read_text())
        if not isinstance(exit_doc, dict):
            raise ValueError("malformed exit JSON (expected object): %s" % exit_path)
        record = dict(entry)
        apply_exit_attribution(record, exit_doc, result=record.get("result"))
        updated_apps.append(record)
    out_doc = dict(data)
    out_doc["apps"] = updated_apps
    out = Path(json_out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(out_doc, indent=2) + "\n")
    return out_doc


def run_app(raydo, entry, apk, env, timeout, pids, evidence=None):
    evidence = {} if evidence is None else evidence
    inspect_rc, inspect_env, inspect_err, inspect_to = run_cli(
        raydo, ["inspect", str(apk), "--json"], env, min(timeout, 90))
    ok, code, message = env_status(inspect_env, inspect_to)
    if not ok:
        record_envelope(evidence, inspect_env, code, message or inspect_err)
        result = classify(code, message, "unsupported")
        return result, code, one_line(message or inspect_err)

    launch_start = time.perf_counter()
    rc, launch_env, launch_err, launch_to = run_cli(
        raydo, ["launch", str(apk), "--engine", "art", "--keep", "--json"],
        env, timeout)
    evidence["launch_wall_ms"] = int(round((time.perf_counter() - launch_start) * 1000))
    artifacts_dir = None
    if isinstance(launch_env, dict):
        result = launch_env.get("result") or {}
        if isinstance(result, dict):
            artifacts_dir = result.get("artifacts_dir")
            if result.get("daemon_pid"):
                pids.add(int(result["daemon_pid"]))
    evidence["first_frame_ms"] = first_frame_ms(launch_env)
    if artifacts_dir:
        evidence["artifacts_dir"] = str(artifacts_dir)
    ok, code, message = env_status(launch_env, launch_to)
    if not ok:
        record_envelope(evidence, launch_env, code, message or launch_err)
        result = classify(code, message, "crash")
        end_session(raydo, env, pids, launch_may_be_pending(code, launch_to))
        collect_exit_evidence(evidence, launch_env, artifacts_dir, result=result)
        return result, code, one_line(message or launch_err)
    launch_result = launch_env.get("result") or {}
    # `relaunch` and `restarted_finished_task` restart the guest but keep its app data.
    if any(launch_result.get(key) is True for key in (
            "reused_live_session", "relaunch", "restarted_finished_task")):
        evidence["first_frame_ms"] = None
        end_session(raydo, env, pids)
        return "degraded", "SESSION_REUSED", "launch returned the Session of an earlier launch"

    reobserve_placeholder = has_placeholder_frame(launch_env.get("result", launch_env))
    placeholder = False
    if reobserve_placeholder:
        evidence["second_observation_needed"] = True
    final_result = None

    # Observe the full tree. Return (bad outcome or None, tap selectors).
    seen_webviews = set()

    def note_painted_webviews():
        shot_path = screenshot_path(env, entry.get("name"))
        shot_path.unlink(missing_ok=True)
        _rc, shot_env, _err, shot_to = run_cli(
            raydo, ["session", "observe", "--session", "s_cli", "--screenshot",
                   str(shot_path), "--tree", "--full", "--json"], env, min(timeout, 120))
        if not env_status(shot_env, shot_to)[0] or last_observation_problem(shot_env) is not None:
            return
        nodes, problem = paint_check_tree(shot_env)
        if problem is None and blank_webview_outcome(nodes, shot_path) is None:
            seen_webviews.update(webview_key(node) for node in nodes
                                 if is_webview_node(node) and _node_visible(node))

    def wait_for_painted_webviews():
        deadline = time.monotonic() + WEBVIEW_PAINT_WAIT_SECS
        while True:
            note_painted_webviews()
            if seen_webviews or time.monotonic() >= deadline:
                return
            time.sleep(TARGET_POLL_SECS)

    def observe_targets():
        nonlocal placeholder, reobserve_placeholder
        obs_args = ["session", "observe", "--session", "s_cli", "--tree", "--full",
                    "--json"]
        if reobserve_placeholder:
            obs_args += ["--settle-timeout-ms", str(PLACEHOLDER_SETTLE_TIMEOUT_MS)]
        _rc, obs_env, obs_err, obs_to = run_cli(
            raydo, obs_args, env, min(timeout, 120))
        ok, code, message = env_status(obs_env, obs_to)
        if not ok:
            record_envelope(evidence, obs_env, code, message or obs_err)
            return (classify(code, message, "degraded"), code,
                    one_line(message or obs_err)), []
        obs_placeholder = has_placeholder_frame(obs_env.get("result", obs_env))
        nodes = tree_nodes(obs_env)
        if reobserve_placeholder:
            reobserve_placeholder = False
            problem = reobserve_placeholder_problem(obs_env, len(nodes), obs_placeholder)
            if problem is not None:
                return ("degraded", "PLACEHOLDER_CONTENT", problem), []
        placeholder = placeholder or obs_placeholder
        bad = initial_outcome(len(nodes), placeholder)
        if bad is not None:
            return bad, []
        full_nodes = full_tree_nodes(obs_env)
        if any(is_webview_node(node) and _node_visible(node)
               and webview_key(node) not in seen_webviews for node in full_nodes):
            wait_for_painted_webviews()
        return None, clickable_targets(nodes, full_nodes)

    try:
        bad, targets = observe_targets()
        if bad is None and not targets:
            # An entrance animation can hide every target. Poll for a bounded time.
            wait_start = time.monotonic()
            polls = 0
            while bad is None and not targets and time.monotonic() - wait_start < TARGET_WAIT_SECS:
                time.sleep(TARGET_POLL_SECS)
                bad, targets = observe_targets()
                polls += 1
            evidence["target_polls"] = polls
            evidence["target_wait_ms"] = int(round((time.monotonic() - wait_start) * 1000))
        if bad is not None:
            final_result = bad[0]
            return bad
        taps = 0
        for _ in range(2):
            if not targets:
                break
            selector = targets[0]
            rc, tap_env, tap_err, tap_to = run_cli(
                raydo, ["session", "tap", "--session", "s_cli", *selector,
                       "--settle", "content", "--json"], env, min(timeout, 120))
            ok, code, message = env_status(tap_env, tap_to)
            if not ok:
                record_envelope(evidence, tap_env, code, message or tap_err)
                final_result = classify(code, message, "degraded")
                return final_result, code, one_line(message or tap_err)
            taps += 1
            if taps == 2:
                break
            bad, targets = observe_targets()
            if bad is not None:
                final_result = bad[0]
                return bad
        settle_retries_used = 0
        settle_wait_started = None
        while True:
            shot_path = screenshot_path(env, entry.get("name"))
            shot_path.unlink(missing_ok=True)
            rc, shot_env, shot_err, shot_to = run_cli(
                raydo, ["session", "observe", "--session", "s_cli", "--screenshot",
                       str(shot_path), "--tree", "--full", "--json"], env,
                min(timeout, 120))
            ok, code, message = env_status(shot_env, shot_to)
            if not ok:
                record_envelope(evidence, shot_env, code, message or shot_err)
                final_result = "degraded"
                return "degraded", classify(code, message, "degraded"), one_line(
                    message or shot_err)
            observation_problem = last_observation_problem(shot_env)
            unsettled_only = (
                observation_problem is not None and last_observation_only_unsettled(shot_env))
            if observation_problem is not None and not unsettled_only:
                final_result = "degraded"
                return "degraded", "OBSERVATION_UNSETTLED", observation_problem
            placeholder = placeholder or has_placeholder_frame(
                shot_env.get("result", shot_env))
            shot_nodes = tree_nodes(shot_env)
            bad = initial_outcome(len(shot_nodes), placeholder)
            if bad is not None:
                final_result = bad[0]
                return bad
            unchecked = []
            other_window = []
            ignored_uniform = []
            paint_nodes, problem = paint_check_tree(shot_env)
            bad = blank_webview_outcome(
                paint_nodes, shot_path, None, unchecked, other_window, ignored_uniform,
                seen_webviews)
            if unchecked:
                evidence["native_text_unchecked"] = unchecked
            else:
                evidence.pop("native_text_unchecked", None)
            if other_window:
                evidence["native_text_in_covered_window"] = other_window
            else:
                evidence.pop("native_text_in_covered_window", None)
            if ignored_uniform:
                evidence["native_uniform_ignored"] = ignored_uniform
            else:
                evidence.pop("native_uniform_ignored", None)
            if bad is None and problem:
                bad = "degraded", "TEXT_UNVERIFIED", problem
            if bad is not None:
                final_result = bad[0]
                return bad
            if not unsettled_only:
                break
            now = time.monotonic()
            if settle_wait_started is None:
                settle_wait_started = now
            if (settle_retries_used < OBSERVATION_SETTLE_RETRIES
                    and now - settle_wait_started < OBSERVATION_SETTLE_WAIT_SECS):
                settle_retries_used += 1
                if OBSERVATION_SETTLE_POLL_SECS > 0:
                    time.sleep(OBSERVATION_SETTLE_POLL_SECS)
                continue
            for _ in range(ENDLESS_ANIMATION_ATTEMPTS):
                samples = sample_endless_animation_frames(raydo, env, entry, timeout)
                animation = prove_endless_animation(samples) if samples else None
                periodic = None
                if animation is None and samples:
                    periodic = prove_periodic_queue(samples)
                if animation is not None or periodic is not None:
                    break
            if (animation is None and periodic is None) or samples is None \
                    or endless_animation_last_problem(samples[-1]) is not None:
                final_result = "degraded"
                return "degraded", "OBSERVATION_UNSETTLED", observation_problem
            if animation is not None:
                evidence["endless_animation"] = animation
            else:
                evidence["periodic_queue"] = periodic
            outcome = final_outcome(len(shot_nodes), placeholder, taps)
            if animation is not None:
                outcome = outcome[0], outcome[1], "%s; endless animation: %s %s (%d frames)" % (
                    outcome[2], animation["node"], animation["bounds"], animation["frames"])
            else:
                outcome = outcome[0], outcome[1], (
                    "%s; static UI with periodic app queue (%d frames)" % (
                        outcome[2], periodic["frames"]))
            final_result = outcome[0]
            return outcome
        outcome = final_outcome(len(shot_nodes), placeholder, taps)
        final_result = outcome[0]
        return outcome
    finally:
        end_session(raydo, env, pids)
        collect_exit_evidence(evidence, launch_env, artifacts_dir, result=final_result)


def run_attempts(raydo, entry, apk, env, timeout, pids, retries, image):
    """Run one app up to `retries` + 1 times and stop at the first `works`.

    Return the last attempt's record, with the first result and every earlier attempt.
    An attempt that built the boot image is recorded in `image["warmups"]` and is run
    again, at most once per app. If it crashed, the crash stays the first result. A
    `hang` before the image is ready is marked, unless the image falls back to LZ4.
    """
    failed = []
    rebuilt = False
    while True:
        evidence = {}
        try:
            result, code, cause = run_app(raydo, entry, apk, env, timeout, pids, evidence)
        except Exception as exc:
            result, code, cause = "crash", "HARNESS_ERROR", one_line("%s: %s" % (type(exc).__name__, exc))
        attempt = {"result": result, "code": code or None, "cause": one_line(cause)}
        attempt.update(evidence)
        state = evidence.get("boot_image_cache")
        image["ready"] = image["ready"] or state in ("hit", "built")
        if state == "built" and not rebuilt:
            rebuilt = True
            image["warmups"].append(dict(
                attempt, apk=Path(apk).name, ok=result == "works", measured_attempt=True))
            if result == "crash":
                failed.append(attempt)
                retries += 1
            continue
        if result == "hang" and not image["ready"] and not any(
                w["boot_image_cache"] == "fallback" for w in image["warmups"]):
            attempt["boot_image_unready"] = True
        if result == "works" or len(failed) >= retries:
            break
        failed.append(attempt)
    record = dict(attempt)
    record["first_attempt_result"] = (failed or [attempt])[0]["result"]
    record["attempt_count"] = len(failed) + 1
    if failed:
        record["failed_attempts"] = failed
    return record


# Count `works` rows on the first attempt and after retries. An app that never
# ran (SHA256_MISMATCH) stays in the total as a failure.
def sweep_summary(records, retries):
    total = len(records)
    first = sum(r.get("first_attempt_result") == "works" for r in records)
    final = sum(r["result"] == "works" for r in records)
    return {
        "apps": total,
        "retries": retries,
        "first_attempt_works": first,
        "first_attempt_pass_rate": round(first / total, 4) if total else None,
        "final_works": final,
        "final_pass_rate": round(final / total, 4) if total else None,
        "app_hangs": sum(r["result"] == "hang" and not r.get("boot_image_unready")
                         for r in records),
        "boot_image_unready": sum(r.get("boot_image_unready") is True for r in records),
        "text_unverified": sum(r.get("code") == "TEXT_UNVERIFIED" for r in records),
        "works_only_after_retry": [
            r["name"] for r in records
            if r["result"] == "works" and r.get("first_attempt_result") != "works"],
    }


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="Raydo real-app compatibility runner and offline crash re-attributor",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=(
            "Modes:\n"
            "  Online run:  run-app-set.py [--raydo PATH] [--manifest TSV] [--apk-dir DIR]\n"
            "               [--fetch] [--controls] [--only SUBSTR,...] [--json-out FILE]\n"
            "               [--timeout SEC] [--retries N] [--keep-scratch]\n"
            "  Offline reclassify (no launch, no fetch):\n"
            "               run-app-set.py --reclassify INPUT.json --evidence-root ROOT\n"
            "               --json-out OUTPUT.json\n"
        ),
    )
    parser.add_argument("--raydo", help="raydo binary path (default: RAYDO_BIN or target/release/raydo)")
    parser.add_argument("--manifest", default=str(HERE / "apps.tsv"),
                        help="TSV manifest of pinned apps (default: tools/compat/apps.tsv)")
    parser.add_argument("--apk-dir", default=str(REPO / ".cache/compat-apks"),
                        help="directory holding cached APKs (default: .cache/compat-apks)")
    parser.add_argument("--fetch", action="store_true",
                        help="download missing HTTP(S) APKs and verify sha256")
    parser.add_argument("--controls", action="store_true",
                        help="restrict manifest selection to the original 10 control SHA-256 hashes")
    parser.add_argument("--only", help="comma-separated case-insensitive name substrings")
    parser.add_argument("--json-out", help="write per-app measurements and attribution JSON")
    parser.add_argument("--reclassify", metavar="INPUT",
                        help="offline mode: recompute crash attribution from INPUT sweep JSON without launching or fetching")
    parser.add_argument("--evidence-root", metavar="ROOT",
                        help="root directory containing compat-run/132572/sessions/<id> for --reclassify")
    parser.add_argument("--timeout", type=int, default=180,
                        help="per-app launch timeout in seconds (default: 180)")
    parser.add_argument("--retries", type=int, default=0,
                        help="extra attempts for an app that does not work; the first result is always recorded (default: 0)")
    parser.add_argument("--keep-scratch", action="store_true",
                        help="keep temporary runtime and artifact scratch directory after run")
    args = parser.parse_args(argv)
    if args.retries < 0:
        parser.error("--retries must be 0 or more")

    if args.reclassify:
        if not args.evidence_root or not args.json_out:
            parser.error("--reclassify requires both --evidence-root and --json-out")
        try:
            reclassify_sweep(args.reclassify, args.evidence_root, args.json_out)
        except (OSError, ValueError) as exc:
            print("compat: reclassify failed: %s" % exc, file=sys.stderr)
            return 1
        return 0

    raydo = resolve_raydo(args.raydo)
    entries = read_manifest(args.manifest)
    if args.controls:
        entries = [e for e in entries if e["sha256"] in ORIGINAL_CONTROL_SHA256S]
    if args.only:
        needles = [n.strip().lower() for n in args.only.split(",") if n.strip()]
        entries = [e for e in entries if any(n in e["name"].lower() for n in needles)]
    scratch = REPO / ".cache" / "compat-run" / str(os.getpid())
    runtime = scratch / "runtime"
    runtime.mkdir(parents=True, exist_ok=True)
    try:
        os.chmod(runtime, 0o700)
    except OSError:
        pass
    env = dict(os.environ)
    env["RAYDO_RUNTIME_DIR"] = str(runtime)
    env["RAYDO_CACHE_DIR"] = str(scratch / "cache")
    # Every sweep on this checkout shares one boot image, which is read-only to
    # guests. It is outside the scratch directory. App data stays per Session.
    boot_cache = Path(env.get("RAYDO_BOOT_IMAGE_CACHE")
                      or REPO / ".cache" / "compat-boot-image").absolute()
    boot_cache.mkdir(mode=0o700, parents=True, exist_ok=True)
    env["RAYDO_BOOT_IMAGE_CACHE"] = str(boot_cache)
    env["RAYDO_SERVE_ARTIFACTS"] = str(scratch / "sessions")
    # These select another daemon, or the Session directories of another Zygote.
    for key in list(env):
        if key in ("RAYDO_NO_DAEMON", "RAYDO_SESSION_SOCKET") or key.startswith("RAYDO_ZYGOTE_"):
            del env[key]
    pids = set()
    records = []
    skipped = []
    image = {"ready": not uses_shared_fixed_image(env), "warmups": []}
    print("| App | Framework | Result | First failure code | Cause |")
    print("|---|---|---|---|---|")
    try:
        if raydo.is_file():
            start_daemon(raydo, env, pids)
        for entry in entries:
            apk, problem = resolve_apk(entry, args.apk_dir, args.fetch)
            if apk is None and problem != FETCH_SHA_MISMATCH:
                print("compat: skip %s: %s" % (entry["name"], problem or "APK missing"),
                      file=sys.stderr)
                skipped.append(entry["name"])
                continue
            mismatch = problem
            if apk is not None and entry["sha256"]:
                got = sha256_file(apk)
                if got != entry["sha256"]:
                    mismatch = "manifest sha256 %s != %s" % (entry["sha256"][:12], got[:12])
            if mismatch:
                records.append({
                    "name": entry["name"], "framework": entry["framework"],
                    "license": entry.get("license", ""), "sha256": entry["sha256"],
                    "result": "unsupported", "code": "SHA256_MISMATCH", "cause": mismatch,
                })
                print("| %s | %s | unsupported | SHA256_MISMATCH | %s |" % (
                    entry["name"].replace("|", "/"), entry["framework"].replace("|", "/"),
                    mismatch), flush=True)
                continue
            if not image["ready"]:
                warmup = warm_boot_image(raydo, apk, env, args.timeout, pids)
                image["warmups"].append(warmup)
                image["ready"] = warmup["boot_image_cache"] in ("hit", "built")
            record = {
                "name": entry["name"], "framework": entry["framework"],
                "license": entry.get("license", ""), "sha256": entry["sha256"],
            }
            record.update(run_attempts(
                raydo, entry, apk, env, args.timeout, pids, args.retries, image))
            records.append(record)
            cause = record["cause"]
            if record["attempt_count"] > 1:
                cause = "%s (attempt %d; first: %s)" % (
                    cause, record["attempt_count"], record["first_attempt_result"])
            if record.get("boot_image_unready"):
                cause += " (boot image not ready)"
            print("| %s | %s | %s | %s | %s |" % (
                entry["name"].replace("|", "/"), entry["framework"].replace("|", "/"),
                record["result"], record["code"] or "-", cause),
                flush=True)
    finally:
        stop_daemon(pids, runtime)
        if not args.keep_scratch:
            shutil.rmtree(scratch, ignore_errors=True)
    summary = sweep_summary(records, args.retries)
    summary["skipped"] = skipped
    print("\nFirst attempt: %d/%d works. After up to %d retries: %d/%d works. "
          "App hangs: %d. Timed out before the boot image was ready: %d. "
          "TEXT_UNVERIFIED: %d. Skipped (not in the totals): %d." % (
              summary["first_attempt_works"], summary["apps"], args.retries,
              summary["final_works"], summary["apps"],
              summary["app_hangs"], summary["boot_image_unready"],
              summary["text_unverified"], len(skipped)))
    if args.json_out:
        out = Path(args.json_out)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps({
            "summary": summary, "boot_image_warmups": image["warmups"], "apps": records,
        }, indent=2) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
