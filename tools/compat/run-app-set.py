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
        })
    return rows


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
            return None, "sha256 mismatch after fetch"
        part.replace(target)
        return target, None
    except Exception as exc:
        return None, "fetch failed: %s" % exc


def resolve_acos(explicit):
    if explicit:
        return Path(explicit).resolve()
    if os.environ.get("ACOS_BIN"):
        return Path(os.environ["ACOS_BIN"]).resolve()
    roots = []
    if os.environ.get("CARGO_TARGET_DIR"):
        roots.append(Path(os.environ["CARGO_TARGET_DIR"]) / "release")
    roots.extend([REPO / ".cache/target/release", REPO / "target/release",
                  REPO / "target/debug"])
    for root in roots:
        candidate = root / "acos"
        if candidate.is_file():
            return candidate.resolve()
    return (roots[0] / "acos")


def run_cli(acos, args, env, timeout):
    try:
        proc = subprocess.run([str(acos), *args], env=env, capture_output=True,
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
TEXT_MIN_DISTINCT_COLORS = 2
MIN_NON_DOMINANT_FRACTION = 0.01
WEBVIEW_MIN_EXPOSED_FRACTION = 0.25
WEBVIEW_INSET_MAX_PX = 24
TEXT_MIN_INK_PIXELS = 32
TEXT_MIN_EDGE_PIXELS = 8
TEXT_MIN_EDGE_FRACTION = 0.005
EDGE_LUMA_DELTA = 48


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
    return _raw_bounds(node)


def _raw_bounds(node):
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


def _text_is_uniform(stats):
    _total, distinct, fraction, ink, _edges = stats
    return distinct < TEXT_MIN_DISTINCT_COLORS or (
        fraction < MIN_NON_DOMINANT_FRACTION and ink < TEXT_MIN_INK_PIXELS)


def _box_has_ink(stats):
    total, _distinct, _fraction, _ink, edges = stats
    return edges >= TEXT_MIN_EDGE_PIXELS and edges >= total * TEXT_MIN_EDGE_FRACTION


def uniform_regions(nodes, shot_path):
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
        masks = []
        for other_index, other in enumerate(nodes):
            if other_index == index or not isinstance(other, dict):
                continue
            if other_index in ancestors:
                continue
            if other.get("virtual") is True and owners.get(other_index) == index:
                continue
            other_rect = _raw_bounds(other)
            if other_rect is not None:
                dilated = (
                    other_rect[0] - WEBVIEW_INSET_MAX_PX,
                    other_rect[1] - WEBVIEW_INSET_MAX_PX,
                    other_rect[2] + WEBVIEW_INSET_MAX_PX,
                    other_rect[3] + WEBVIEW_INSET_MAX_PX,
                )
                if _rects_intersect(dilated, clipped):
                    masks.append(dilated)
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
            stats = pixel_region_stats(image, box_clipped, masks)
            if stats is None or stats[0] <= 0:
                continue
            if stats[0] < box_area * 0.5:
                continue
            if _box_has_ink(stats):
                text_ok = True
        geometries[index] = {
            "rect": rect,
            "clipped": clipped,
            "interior": interior,
            "masks": masks,
            "text_ok": text_ok,
        }

    native_failures = {}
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
        clipped = _clip_rect(rect, width, height)
        if clipped is None:
            continue
        stats = pixel_region_stats(image, clipped)
        if stats is None:
            continue
        if _text_is_uniform(stats):
            _total, distinct, fraction, ink, edges = stats
            native_failures[index] = "%s rect %s is uniform (%d colours, %.2f%% non-dominant, %d ink px, %d edge px)" % (
                label, node.get("bounds"), distinct, fraction * 100.0, ink, edges)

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
            exposed_pct = (total * 100.0 / interior_area) if interior_area else 0.0
            host_results.append((
                "WEBVIEW_UNVERIFIED",
                "WebView rect %s has only %.1f%% of its inset area exposed"
                % (node.get("bounds"), exposed_pct)))
            continue
        _total, distinct, fraction, ink, edges = stats
        if (distinct < WEBVIEW_MIN_DISTINCT_COLORS or fraction < MIN_NON_DOMINANT_FRACTION
                or not _box_has_ink(stats)):
            host_results.append((
                "BLANK_WEBVIEW",
                "WebView rect %s is uniform (%d colours, %.2f%% non-dominant, %d ink px, %d edge px)"
                % (node.get("bounds"), distinct, fraction * 100.0, ink, edges)))
            continue
        if not geometry["text_ok"]:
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
        host_rect = _raw_bounds(host)
        if host_rect is None:
            continue
        for other_index, other in enumerate(nodes):
            if other_index == host_index or not isinstance(other, dict):
                continue
            if other.get("virtual") is not True or owners.get(other_index) != host_index:
                continue
            rect = _raw_bounds(other)
            if rect is None or not _rects_intersect(rect, host_rect):
                continue
            found = _chromium_error_text(other)
            if found:
                return found
    return None

def blank_webview_outcome(nodes, shot_path):
    if _old_tree_webview_uncertain(nodes):
        return "degraded", "WEBVIEW_UNVERIFIED", (
            "tree has WebView-like classes without the webview marker")
    error_text = chromium_error_page(nodes)
    if error_text is not None:
        return "degraded", "CHROMIUM_ERROR_PAGE", "Chromium error page text %r" % error_text
    try:
        result = uniform_regions(nodes, shot_path)
    except (OSError, ValueError, zlib.error) as exc:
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


def clickable_targets(nodes):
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
        candidates.append((-area, order, selector))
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
    return ("ACOS_RUNTIME_DIR=" + str(runtime)).encode() in env.split(b"\0")


def stop_daemon(pids, runtime):
    for pid in pids:
        if not pid or not process_has_runtime(pid, runtime):
            continue
        try:
            os.kill(int(pid), signal.SIGTERM)
        except OSError:
            continue
    deadline = time.time() + 5.0
    while time.time() < deadline:
        alive = [p for p in pids if p and process_has_runtime(p, runtime)]
        if not alive:
            break
        time.sleep(0.1)
    for pid in pids:
        if pid and process_has_runtime(pid, runtime):
            try:
                os.kill(int(pid), signal.SIGKILL)
            except OSError:
                pass


def screenshot_path(env, app_name):
    base = Path(env.get("ACOS_RUNTIME_DIR") or (REPO / ".cache"))
    base.mkdir(parents=True, exist_ok=True)
    safe = re.sub(r"[^A-Za-z0-9_.-]+", "_", str(app_name or "app")).strip("._") or "app"
    return base / ("observe-%d-%s-%d.png" % (os.getpid(), safe[:40], time.time_ns()))


def run_app(acos, entry, apk, env, timeout, pids):
    inspect_rc, inspect_env, inspect_err, inspect_to = run_cli(
        acos, ["inspect", str(apk), "--json"], env, min(timeout, 90))
    ok, code, message = env_status(inspect_env, inspect_to)
    if not ok:
        result = classify(code, message, "unsupported")
        return result, code, one_line(message or inspect_err)

    rc, launch_env, launch_err, launch_to = run_cli(
        acos, ["launch", str(apk), "--engine", "art", "--keep", "--json"],
        env, timeout)
    if isinstance(launch_env, dict):
        result = launch_env.get("result") or {}
        if isinstance(result, dict) and result.get("daemon_pid"):
            pids.add(int(result["daemon_pid"]))
    ok, code, message = env_status(launch_env, launch_to)
    if not ok:
        result = classify(code, message, "crash")
        try:
            run_cli(acos, ["session", "destroy", "--session", "s_cli", "--json"],
                    env, 60)
        except Exception:
            pass
        return result, code, one_line(message or launch_err)

    launch_placeholder = has_placeholder_frame(launch_env.get("result", launch_env))
    try:
        rc, obs_env, obs_err, obs_to = run_cli(
            acos, ["session", "observe", "--session", "s_cli", "--tree", "--full",
                   "--json"], env, min(timeout, 120))
        ok, code, message = env_status(obs_env, obs_to)
        if not ok:
            result = classify(code, message, "degraded")
            return result, code, one_line(message or obs_err)

        placeholder = launch_placeholder or has_placeholder_frame(obs_env.get("result", obs_env))
        nodes = tree_nodes(obs_env)
        bad = initial_outcome(len(nodes), placeholder)
        if bad is not None:
            return bad
        targets = clickable_targets(nodes)
        taps = 0
        for _ in range(2):
            if not targets:
                break
            selector = targets[0]
            rc, tap_env, tap_err, tap_to = run_cli(
                acos, ["session", "tap", "--session", "s_cli", *selector,
                       "--settle", "content", "--json"], env, min(timeout, 120))
            ok, code, message = env_status(tap_env, tap_to)
            if not ok:
                result = "hang" if classify(code, message, "degraded") == "hang" else "degraded"
                return result, code, one_line(message or tap_err)
            taps += 1
            if taps == 2:
                break
            rc, obs_env, obs_err, obs_to = run_cli(
                acos, ["session", "observe", "--session", "s_cli", "--tree", "--full",
                       "--json"], env, min(timeout, 120))
            ok, code, message = env_status(obs_env, obs_to)
            if not ok:
                result = classify(code, message, "degraded")
                return result, code, one_line(message or obs_err)
            placeholder = placeholder or has_placeholder_frame(
                obs_env.get("result", obs_env))
            nodes = tree_nodes(obs_env)
            bad = initial_outcome(len(nodes), placeholder)
            if bad is not None:
                return bad
            targets = clickable_targets(nodes)
        if not placeholder:
            shot_path = screenshot_path(env, entry.get("name"))
            shot_path.unlink(missing_ok=True)
            rc, shot_env, shot_err, shot_to = run_cli(
                acos, ["session", "observe", "--session", "s_cli", "--screenshot",
                       str(shot_path), "--tree", "--full", "--json"], env,
                min(timeout, 120))
            ok, code, message = env_status(shot_env, shot_to)
            if not ok:
                return "degraded", classify(code, message, "degraded"), one_line(
                    message or shot_err)
            placeholder = placeholder or has_placeholder_frame(
                shot_env.get("result", shot_env))
            shot_nodes = tree_nodes(shot_env)
            bad = initial_outcome(len(shot_nodes), placeholder)
            if bad is not None:
                return bad
            bad = blank_webview_outcome(shot_nodes, shot_path)
            if bad is not None:
                return bad
            nodes = shot_nodes
        return final_outcome(len(nodes), placeholder, taps)
    finally:
        try:
            run_cli(acos, ["session", "destroy", "--session", "s_cli", "--json"],
                    env, 60)
        except Exception:
            pass


def main(argv=None):
    parser = argparse.ArgumentParser(description="ACOS real-app compatibility report")
    parser.add_argument("--acos", help="acos binary path")
    parser.add_argument("--manifest", default=str(HERE / "apps.tsv"))
    parser.add_argument("--apk-dir", default=str(REPO / ".cache/compat-apks"))
    parser.add_argument("--fetch", action="store_true")
    parser.add_argument("--only", help="comma-separated name substrings")
    parser.add_argument("--timeout", type=int, default=180)
    parser.add_argument("--keep-scratch", action="store_true")
    args = parser.parse_args(argv)

    acos = resolve_acos(args.acos)
    entries = read_manifest(args.manifest)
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
    env["ACOS_RUNTIME_DIR"] = str(runtime)
    env["ACOS_CACHE_DIR"] = str(scratch / "cache")
    env["ACOS_SERVE_ARTIFACTS"] = str(scratch / "sessions")
    env.pop("ACOS_NO_DAEMON", None)
    pids = set()
    rows = []
    print("| App | Framework | Result | First failure code | Cause |")
    print("|---|---|---|---|---|")
    try:
        if acos.is_file():
            rc, det, err, to = run_cli(
                acos, ["serve", "--detach", "--json", "--engine", "art",
                       "--idle-timeout", "120"], env, 60)
            if isinstance(det, dict):
                for key in ("pid", "daemon_pid"):
                    if det.get(key):
                        pids.add(int(det[key]))
            if not pids:
                sock = Path(env["ACOS_RUNTIME_DIR"]) / "session.sock"
                if sock.exists():
                    pass
        for entry in entries:
            apk, problem = resolve_apk(entry, args.apk_dir, args.fetch)
            if apk is None:
                print("compat: skip %s: %s" % (entry["name"], problem or "APK missing"),
                      file=sys.stderr)
                continue
            if entry["sha256"]:
                got = sha256_file(apk)
                if got != entry["sha256"]:
                    rows.append((entry, "unsupported", "SHA256_MISMATCH",
                                 "manifest sha256 %s != %s" % (entry["sha256"][:12], got[:12])))
                    continue
            try:
                result, code, cause = run_app(acos, entry, apk, env, args.timeout, pids)
            except Exception as exc:
                result, code, cause = "crash", "HARNESS_ERROR", one_line("%s: %s" % (type(exc).__name__, exc))
            rows.append((entry, result, code, cause))
            print("| %s | %s | %s | %s | %s |" % (
                entry["name"].replace("|", "/"), entry["framework"].replace("|", "/"),
                result, code or "-", one_line(cause)),
                flush=True)
    finally:
        stop_daemon(pids, runtime)
        if not args.keep_scratch:
            shutil.rmtree(scratch, ignore_errors=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
