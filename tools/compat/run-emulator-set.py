#!/usr/bin/env python3
import argparse
import importlib.util
import json
import os
import re
import subprocess
import sys
import time
import xml.etree.ElementTree as ET
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent

ADB_PORT = 5154
SERIAL = "emulator-5556"
ADB_PREFIX = ["adb"]
AAPT2 = None
EMULATOR_PID_FILE = None


def load_compat():
    spec = importlib.util.spec_from_file_location(
        "run_app_set", HERE / "run-app-set.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


COMPAT = load_compat()


def adb_run(args, timeout=30, binary=False):
    env = dict(os.environ)
    env["ANDROID_ADB_SERVER_PORT"] = str(ADB_PORT)
    cmd = ADB_PREFIX + ["-s", SERIAL] + list(args)
    try:
        proc = subprocess.run(cmd, env=env, capture_output=True,
                              timeout=timeout)
    except subprocess.TimeoutExpired:
        return None, b"" if binary else "", "adb timeout"
    except OSError as exc:
        return None, b"" if binary else "", str(exc)
    if binary:
        return proc.returncode, proc.stdout, proc.stderr.decode("utf-8", "replace")
    return (proc.returncode, proc.stdout.decode("utf-8", "replace"),
            proc.stderr.decode("utf-8", "replace"))


def find_aapt2(explicit):
    if explicit:
        return explicit
    sdk = os.environ.get("ANDROID_SDK_ROOT") or os.environ.get("ANDROID_HOME")
    roots = [Path(sdk)] if sdk else []
    roots.append(Path.home() / "Android/Sdk")
    candidates = []
    for root in roots:
        candidates.extend(root.glob("build-tools/*/aapt2"))
    return str(sorted(candidates)[-1]) if candidates else None


def apk_identity(apk):
    proc = subprocess.run([AAPT2, "dump", "badging", str(apk)],
                          capture_output=True, text=True, timeout=60)
    package = activity = None
    for line in (proc.stdout or "").splitlines():
        if line.startswith("package: name='"):
            package = line.split("'", 2)[1]
        elif activity is None and line.startswith("launchable-activity: name='"):
            activity = line.split("'", 2)[1]
    return package, activity


def parse_ui_xml(xml_text):
    try:
        root = ET.fromstring(xml_text)
    except ET.ParseError:
        return []
    nodes = []

    def walk(element, parent):
        for child in element:
            if child.tag != "node":
                walk(child, parent)
                continue
            a = child.attrib
            index = len(nodes)
            bounds = a.get("bounds", "")
            rect = COMPAT.parse_bounds(bounds)
            clickable = a.get("clickable") == "true"
            text = a.get("text", "")
            sliver = (bool(text) and not clickable and rect is not None
                      and rect[3] - rect[1] < COMPAT.MIN_GLYPH_LINE_PX)
            nodes.append({
                "class": a.get("class", ""),
                "bounds": bounds,
                "text": text,
                "content_desc": a.get("content-desc", ""),
                "resource_id": a.get("resource-id", ""),
                "clickable": clickable,
                "visible": (a.get("visible-to-user", "true") != "false"
                            and rect is not None and not sliver),
                "package": a.get("package", ""),
                "_parent": parent,
            })
            walk(child, index)

    walk(root, None)
    return nodes


def dump_ui(out_dir, stem):
    last_err = "uiautomator dump failed"
    for attempt in range(3):
        rc, out, err = adb_run(
            ["shell", "uiautomator", "dump", "/sdcard/uidump.xml"], timeout=25)
        if rc == 0 and "dumped" in out:
            rc2, raw, err2 = adb_run(
                ["exec-out", "cat", "/sdcard/uidump.xml"], timeout=25, binary=True)
            if rc2 == 0 and raw:
                xml_text = raw.decode("utf-8", "replace")
                nodes = parse_ui_xml(xml_text)
                if nodes:
                    if out_dir is not None:
                        (out_dir / (stem + ".xml")).write_text(xml_text)
                        (out_dir / (stem + ".json")).write_text(
                            json.dumps(nodes, indent=1) + "\n")
                    return nodes, None
                last_err = "empty UI tree"
            else:
                last_err = COMPAT.one_line(err2 or "cannot read uidump.xml")
        else:
            last_err = COMPAT.one_line(err or out or "uiautomator failed")
        time.sleep(0.5)
    return None, last_err


def stable_ui(out_dir, stem, settle):
    time.sleep(settle)
    previous = None
    nodes = None
    for attempt in range(4):
        if attempt:
            time.sleep(0.4)
        nodes, problem = dump_ui(out_dir, stem)
        if nodes is None:
            return None, problem
        key = json.dumps(nodes)
        if key == previous:
            return nodes, None
        previous = key
    return nodes, None


def take_screenshot(out_dir, stem):
    rc, raw, err = adb_run(["exec-out", "screencap", "-p"], timeout=25, binary=True)
    if rc != 0 or not raw.startswith(b"\x89PNG"):
        return None, COMPAT.one_line(err or "screencap failed")
    path = out_dir / (stem + ".png") if out_dir is not None else None
    if path is not None:
        path.write_bytes(raw)
    else:
        import tempfile
        handle = tempfile.NamedTemporaryFile(suffix=".png", delete=False)
        handle.write(raw)
        handle.close()
        path = Path(handle.name)
    return path, None


def foreground_activity():
    rc, out, _ = adb_run(
        ["shell", "dumpsys", "activity", "activities"], timeout=20)
    if rc != 0:
        return None
    match = re.search(r"topResumedActivity=ActivityRecord\{\S+ \S+ ([\w.]+)/", out)
    if not match:
        match = re.search(r"mResumedActivity: ActivityRecord\{\S+ \S+ ([\w.]+)/", out)
    return match.group(1) if match else None


def logcat_text():
    rc, out, _ = adb_run(["logcat", "-d", "-v", "threadtime"], timeout=25)
    return out if rc == 0 else ""


def crash_reason(log_text, pkg):
    lines = log_text.splitlines()
    for i, line in enumerate(lines):
        if "FATAL EXCEPTION" in line:
            block = lines[i:i + 25]
            joined = "\n".join(block)
            if ("Process: " + pkg) in joined or (">>> " + pkg) in joined:
                message = None
                for row in block[1:]:
                    if row.startswith("Process:"):
                        continue
                    parts = row.split(": ", 1)
                    if len(parts) == 2 and re.search(
                            r"(Exception|Error|Throwable|FATAL)", parts[1]):
                        message = parts[1]
                        break
                if message is None:
                    for row in block:
                        if pkg in row:
                            message = row.split(":")[-1]
                            break
                return "crash", "APP_CRASHED", COMPAT.one_line(
                    message or "FATAL EXCEPTION"), i
    anr_re = re.compile(r"ANR in " + re.escape(pkg) + r"\b")
    for i, line in enumerate(lines):
        if anr_re.search(line):
            reason = ""
            for row in lines[i + 1:i + 8]:
                if "Reason:" in row:
                    reason = row.split("Reason:", 1)[1]
                    break
            return "hang", "APP_ANR", COMPAT.one_line(
                "ANR in %s %s" % (pkg, reason)), i
    for i, line in enumerate(lines):
        if pkg in line and any(token in line for token in (
                "has died", "Process " + pkg + " killed", "am_proc_died")):
            return "degraded", "APP_EXITED", COMPAT.one_line(line), i
    return None


def secure_window_active():
    rc, out, _ = adb_run(["shell", "dumpsys", "window", "windows"], timeout=20)
    return rc == 0 and bool(re.search(r"\bfl=[^\n]*\bSECURE\b", out))


def app_pid(pkg):
    rc, out, _ = adb_run(["shell", "pidof", pkg], timeout=15)
    if rc != 0:
        return None
    for token in out.split():
        if token.isdigit():
            return token
    return None


def app_memory(pkg):
    pid = app_pid(pkg)
    result = {"peak_rss_mib": None, "pss_mib": None}
    if pid:
        rc, out, _ = adb_run(["shell", "cat", "/proc/%s/status" % pid], timeout=15)
        if rc == 0:
            for line in out.splitlines():
                if line.startswith("VmHWM:"):
                    parts = line.split()
                    if len(parts) >= 2 and parts[1].isdigit():
                        result["peak_rss_mib"] = round(int(parts[1]) / 1024.0, 1)
                elif line.startswith("VmRSS:"):
                    parts = line.split()
                    if len(parts) >= 2 and parts[1].isdigit():
                        result["rss_mib"] = round(int(parts[1]) / 1024.0, 1)
    rc, out, _ = adb_run(["shell", "dumpsys", "meminfo", pkg], timeout=20)
    if rc == 0:
        match = re.search(r"TOTAL PSS:\s+(\d+)", out)
        if match:
            result["pss_mib"] = round(int(match.group(1)) / 1024.0, 1)
    if result["peak_rss_mib"] is None:
        result["peak_rss_mib"] = result["pss_mib"]
    return result


def emulator_host_rss():
    if not EMULATOR_PID_FILE:
        return None
    try:
        pid = int(Path(EMULATOR_PID_FILE).read_text().strip())
        out = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)],
                             capture_output=True, text=True, timeout=5)
        value = out.stdout.strip()
        return round(int(value) / 1024.0, 1) if value.isdigit() else None
    except (OSError, ValueError, subprocess.SubprocessError):
        return None


def tap_selector(nodes, selector):
    flag, value = selector[0], selector[1]
    index = 0
    if len(selector) >= 4 and selector[2] == "--index":
        try:
            index = int(selector[3])
        except ValueError:
            return False, "bad index selector"
    matches = COMPAT.selector_matches(nodes, flag, value)
    if index >= len(matches):
        return False, "selector %s %r has %d match(es), index %d" % (
            flag, value, len(matches), index)
    node = matches[index]
    rect = COMPAT.parse_bounds(node.get("bounds"))
    if rect is None:
        return False, "selector node has no bounds"
    x = (rect[0] + rect[2]) // 2
    y = (rect[1] + rect[3]) // 2
    rc, out, err = adb_run(["shell", "input", "tap", str(x), str(y)], timeout=15)
    if rc != 0:
        return False, COMPAT.one_line(err or out or "input tap failed")
    return True, "%s %r at %d,%d" % (flag, COMPAT.one_line(value, 40), x, y)


def webview_blank_check(nodes, shot_path):
    webviews = [n for n in nodes
                if "webview" in str(n.get("class") or "").lower()]
    if not webviews:
        return None
    try:
        image = COMPAT._png_rows(shot_path)
    except (OSError, ValueError) as exc:
        return "degraded", "SCREENSHOT_FAILED", "%s: %s" % (type(exc).__name__, exc)
    width, height = image[0], image[1]
    for node in webviews:
        rect = COMPAT.node_bounds(node)
        if rect is None:
            return "degraded", "WEBVIEW_UNVERIFIED", "WebView rect has no bounds"
        clipped = COMPAT._clip_rect(rect, width, height)
        if clipped is None:
            return "degraded", "WEBVIEW_UNVERIFIED", "WebView rect is off-screen"
        interior = COMPAT._inset_rect(clipped)
        if interior is None:
            return "degraded", "WEBVIEW_UNVERIFIED", "WebView rect is too small"
        stats = COMPAT.pixel_region_stats(image, interior, [])
        if stats is None or stats[0] <= 0:
            return "degraded", "WEBVIEW_UNVERIFIED", "WebView region has no pixels"
        _total, distinct, fraction, ink, edges = stats
        if (distinct < COMPAT.WEBVIEW_MIN_DISTINCT_COLORS
                or fraction < COMPAT.MIN_NON_DOMINANT_FRACTION
                or ink < COMPAT.TEXT_MIN_INK_PIXELS):
            return "degraded", "BLANK_WEBVIEW", (
                "WebView rect %s is uniform (%d colours, %.2f%% non-dominant, "
                "%d ink px, %d edge px)" % (
                    node.get("bounds"), distinct, fraction * 100.0, ink, edges))
    return None


def blank_outcome(nodes, shot_path):
    wv_nodes = []
    native_nodes = []
    for node in nodes:
        if "webview" in str(node.get("class") or "").lower():
            marked = dict(node)
            marked["webview"] = True
            wv_nodes.append(marked)
        else:
            native_nodes.append(node)
    if wv_nodes:
        error_text = COMPAT.chromium_error_page(wv_nodes)
        if error_text is not None:
            return "degraded", "CHROMIUM_ERROR_PAGE", (
                "Chromium error page text %r" % error_text)
    outcome = COMPAT.blank_webview_outcome(native_nodes, shot_path)
    if outcome is not None:
        return outcome
    return webview_blank_check(nodes, shot_path)


def run_attempt(entry, apk, out_dir, timeout, settle, package, launch_activity):
    started = time.perf_counter()
    evidence = {"taps": [], "attempt_errors": []}
    pkg = evidence["package"] = package

    def finish(result, code, cause):
        if out_dir is not None and not (out_dir / "logcat.txt").exists():
            (out_dir / "logcat.txt").write_text(logcat_text())
        evidence["wall_ms"] = int(round((time.perf_counter() - started) * 1000))
        record = {
            "name": entry["name"],
            "framework": entry["framework"],
            "license": entry.get("license", ""),
            "sha256": entry["sha256"],
            "result": result,
            "code": code or None,
            "cause": COMPAT.one_line(cause),
        }
        record.update(evidence)
        return record

    adb_run(["logcat", "-b", "all", "-c"], timeout=15)
    t0 = time.perf_counter()
    rc, out, err = adb_run(["install", "-r", str(apk)], timeout=120)
    evidence["install_ms"] = int(round((time.perf_counter() - t0) * 1000))
    if rc != 0 or "Success" not in out:
        if "INSTALL_FAILED_TEST_ONLY" in out or "INSTALL_FAILED_TEST_ONLY" in err:
            rc, out, err = adb_run(["install", "-r", "-t", str(apk)], timeout=120)
    if rc != 0 or "Success" not in out:
        failure = COMPAT.one_line(out + " " + err)
        code = "INSTALL_FAILED"
        result = "degraded"
        match = re.search(r"(INSTALL_FAILED_[A-Z_]+|INSTALL_PARSE_FAILED_[A-Z_]+)", failure)
        if match:
            code = match.group(1)
            if any(token in code for token in ("NO_MATCHING_ABIS", "CPU_ABI_INCOMPATIBLE")):
                result = "unsupported"
        log = logcat_text()
        if out_dir is not None:
            (out_dir / "logcat.txt").write_text(log)
        return finish(result, code, failure)

    if not pkg:
        return finish("degraded", "BAD_APK", "cannot read package name")
    activity = None
    rc, out, _ = adb_run(
        ["shell", "cmd", "package", "resolve-activity", "--brief",
         "-c", "android.intent.category.LAUNCHER", pkg], timeout=20)
    if rc == 0:
        for line in out.splitlines():
            match = re.match(r"([\w.]+)/(\S+)\s*$", line.strip())
            if match and match.group(1) == pkg:
                activity = match.group(2)
                break
    if not activity:
        activity = launch_activity
    evidence["activity"] = activity
    if not activity:
        return finish("degraded", "BAD_APK", "cannot resolve launchable activity")
    component = pkg + "/" + activity
    t0 = time.perf_counter()
    rc, out, err = adb_run(
        ["shell", "am", "start", "-S", "-n", component], timeout=30)
    if rc != 0 or "Error" in out:
        log = logcat_text()
        if out_dir is not None:
            (out_dir / "logcat.txt").write_text(log)
        return finish("crash", "START_FAILED",
                      COMPAT.one_line(out + " " + err or "am start failed"))
    displayed_re = re.compile(r"Displayed ")
    deadline = time.perf_counter() + 15.0
    first_frame = None
    seen_displayed = False
    while time.perf_counter() < deadline:
        log = logcat_text()
        for line in log.splitlines():
            if displayed_re.search(line):
                shown = re.search(r"\+((?:(\d+)s)?(\d+)ms)", line)
                if shown:
                    first_frame = (int(shown.group(2) or 0) * 1000
                                   + int(shown.group(3)))
                seen_displayed = True
                break
        if seen_displayed:
            break
        if crash_reason(log, pkg) is not None:
            break
        if app_pid(pkg) is None and time.perf_counter() - t0 > 2.0:
            break
        time.sleep(0.25)
    evidence["launch_wall_ms"] = int(round((time.perf_counter() - t0) * 1000))
    evidence["first_frame_ms"] = first_frame
    time.sleep(settle)
    evidence["foreground"] = foreground_activity()

    log = logcat_text()
    state = crash_reason(log, pkg)
    if state is not None:
        result, code, cause, _line = state
        return finish_crash(out_dir, evidence, pkg, log, result, code, cause, finish)

    nodes, problem = stable_ui(out_dir, "tree-start", settle)
    if nodes is None:
        log = logcat_text()
        return finish("degraded", "TREE_FAILED", problem)
    evidence["start_nodes"] = len(nodes)
    bad = COMPAT.initial_outcome(len(nodes), False)
    if bad is not None:
        log = logcat_text()
        return finish(bad[0], bad[1], bad[2])
    targets = COMPAT.clickable_targets(nodes, nodes)
    taps = 0
    for _ in range(2):
        if not targets:
            break
        selector = targets[0]
        ok, detail = tap_selector(nodes, selector)
        if not ok:
            log = logcat_text()
            return finish("degraded", "TAP_FAILED", detail)
        taps += 1
        evidence["taps"].append(detail)
        time.sleep(settle)
        log = logcat_text()
        state = crash_reason(log, pkg)
        if state is not None:
            result, code, cause, _line = state
            return finish_crash(out_dir, evidence, pkg, log, result, code, cause, finish)
        if taps == 2:
            break
        nodes, problem = stable_ui(out_dir, "tree-tap1", settle)
        if nodes is None:
            log = logcat_text()
            return finish("degraded", "TREE_FAILED", problem)
        bad = COMPAT.initial_outcome(len(nodes), False)
        if bad is not None:
            log = logcat_text()
            return finish(bad[0], bad[1], bad[2])
        targets = COMPAT.clickable_targets(nodes, nodes)

    log = logcat_text()
    state = crash_reason(log, pkg)
    if state is not None:
        result, code, cause, _line = state
        return finish_crash(out_dir, evidence, pkg, log, result, code, cause, finish)

    shot_nodes, problem = stable_ui(out_dir, "tree-final", settle)
    if shot_nodes is None:
        log = logcat_text()
        return finish("degraded", "TREE_FAILED", problem)
    shot_path, problem = take_screenshot(out_dir, "shot")
    if shot_path is None:
        if secure_window_active():
            problem = "screencap failed: FLAG_SECURE window blocks screenshots"
        log = logcat_text()
        return finish("degraded", "SCREENSHOT_FAILED", problem)
    evidence["screenshot"] = shot_path.name if out_dir is not None else None
    evidence["final_nodes"] = len(shot_nodes)
    evidence["webview_nodes"] = sum(
        1 for n in shot_nodes if "webview" in str(n.get("class") or "").lower())
    bad = COMPAT.initial_outcome(len(shot_nodes), False)
    if bad is not None:
        log = logcat_text()
        return finish(bad[0], bad[1], bad[2])
    outcome = blank_outcome(shot_nodes, shot_path)
    if outcome is not None:
        log = logcat_text()
        return finish(outcome[0], outcome[1], outcome[2])
    result, code, cause = COMPAT.final_outcome(len(shot_nodes), False, taps)
    memory = app_memory(pkg)
    evidence.update(memory)
    evidence["emulator_host_rss_mib"] = emulator_host_rss()
    log = logcat_text()
    if out_dir is not None:
        (out_dir / "logcat.txt").write_text(log)
    evidence["foreground"] = foreground_activity()
    return finish(result, code, cause)


def finish_crash(out_dir, evidence, pkg, log, result, code, cause, finish):
    if out_dir is not None:
        (out_dir / "logcat.txt").write_text(log)
    try:
        shot_path, _problem = take_screenshot(out_dir, "shot")
        if shot_path is not None and out_dir is not None:
            evidence["screenshot"] = shot_path.name
    except Exception:
        pass
    try:
        nodes, _problem = dump_ui(out_dir, "tree-crash")
        if nodes:
            evidence["final_nodes"] = len(nodes)
    except Exception:
        pass
    memory = app_memory(pkg)
    evidence.update(memory)
    evidence["emulator_host_rss_mib"] = emulator_host_rss()
    evidence["foreground"] = foreground_activity()
    return finish(result, code, cause)


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="Run the compat app manifest on a stock Android emulator "
                    "with the same classification rules as run-app-set.py")
    parser.add_argument("--serial", default="emulator-5556")
    parser.add_argument("--adb-port", type=int, default=5154)
    parser.add_argument("--manifest", default=str(HERE / "apps.tsv"))
    parser.add_argument("--apk-dir", default=str(REPO / ".cache/compat-apks"))
    parser.add_argument("--only", help="comma-separated case-insensitive name substrings")
    parser.add_argument("--limit", type=int, default=0)
    parser.add_argument("--out", help="raw evidence directory")
    parser.add_argument("--json-out", help="write per-app result JSON")
    parser.add_argument("--timeout", type=int, default=150)
    parser.add_argument("--settle", type=float, default=0.8)
    parser.add_argument("--retries", type=int, default=1)
    parser.add_argument("--aapt2", help="path to aapt2")
    parser.add_argument("--emulator-pid-file", help="file holding the emulator PID")
    args = parser.parse_args(argv)

    global ADB_PORT, SERIAL, AAPT2, EMULATOR_PID_FILE
    ADB_PORT = args.adb_port
    SERIAL = args.serial
    EMULATOR_PID_FILE = args.emulator_pid_file
    AAPT2 = find_aapt2(args.aapt2)
    if not AAPT2:
        print("emulator-compat: aapt2 not found", file=sys.stderr)
        return 2

    entries = COMPAT.read_manifest(args.manifest)
    if args.only:
        needles = [n.strip().lower() for n in args.only.split(",") if n.strip()]
        entries = [e for e in entries
                   if any(n in e["name"].lower() for n in needles)]
    if args.limit:
        entries = entries[:args.limit]
    out_root = Path(args.out) if args.out else None
    if out_root is not None:
        out_root.mkdir(parents=True, exist_ok=True)
    for key in ("window_animation_scale", "transition_animation_scale",
                "animator_duration_scale"):
        adb_run(["shell", "settings", "put", "global", key, "0"], timeout=15)

    records = []
    print("| App | Framework | Result | First failure code | Cause |")
    print("|---|---|---|---|---|")
    for entry in entries:
        apk, problem = COMPAT.resolve_apk(entry, args.apk_dir, False)
        if apk is None:
            print("emulator-compat: skip %s: %s" % (entry["name"], problem or "APK missing"),
                  file=sys.stderr)
            continue
        if entry["sha256"] and COMPAT.sha256_file(apk) != entry["sha256"]:
            record = {
                "name": entry["name"], "framework": entry["framework"],
                "license": entry.get("license", ""), "sha256": entry["sha256"],
                "result": "unsupported", "code": "SHA256_MISMATCH",
                "cause": "manifest sha256 does not match APK",
            }
            records.append(record)
            print("| %s | %s | unsupported | SHA256_MISMATCH | sha256 mismatch |" % (
                entry["name"].replace("|", "/"), entry["framework"].replace("|", "/")),
                flush=True)
            continue
        package, launch_activity = apk_identity(apk)
        attempts = []
        record = None
        for attempt in range(1 + max(0, args.retries)):
            stem = re.sub(r"[^A-Za-z0-9_.-]+", "_", entry["name"]).strip("_")
            app_dir = None
            if out_root is not None:
                app_dir = out_root / ("%s-run%d" % (stem, attempt + 1))
                app_dir.mkdir(parents=True, exist_ok=True)
            try:
                record = run_attempt(entry, apk, app_dir, args.timeout, args.settle,
                                     package, launch_activity)
            except Exception as exc:
                record = {
                    "name": entry["name"], "framework": entry["framework"],
                    "license": entry.get("license", ""), "sha256": entry["sha256"],
                    "result": "crash", "code": "HARNESS_ERROR",
                    "cause": COMPAT.one_line("%s: %s" % (type(exc).__name__, exc)),
                    "package": package,
                }
            finally:
                adb_run(["shell", "am", "force-stop", package or "none"], timeout=15)
                adb_run(["uninstall", package or "none"], timeout=60)
            attempts.append(record)
            if record["result"] == "works":
                break
        if len(attempts) > 1:
            record["attempt_history"] = attempts[:-1]
        records.append(record)
        print("| %s | %s | %s | %s | %s |" % (
            entry["name"].replace("|", "/"), entry["framework"].replace("|", "/"),
            record["result"], record["code"] or "-", record["cause"]), flush=True)

    summary = {}
    for record in records:
        summary[record["result"]] = summary.get(record["result"], 0) + 1
    if args.json_out:
        out = Path(args.json_out)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps({"apps": records, "summary": summary}, indent=2) + "\n")
    print("summary:", json.dumps(summary, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
