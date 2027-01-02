#!/usr/bin/env python3
from __future__ import annotations

import argparse
import datetime
import fnmatch
import hashlib
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

SCHEMA = "raydo.workability.v1"
ROOT = Path(__file__).resolve().parents[2]
MANIFEST_PATH = ROOT / "tools" / "verify" / "suites" / "tier1-workability.yaml"
QUARANTINE_PATH = ROOT / "tools" / "verify" / "quarantine.yaml"
REQUIRED_BINARIES = ("raydo", "raydo-art", "raydo-mcp", "raydo-netd", "raydo-webview")
RUST_IGNORED_COUNTS = {"raydo-cli": 30, "raydo-mcp": 2}
WEBVIEW_SETTINGS_TESTS = 14
SKIP_ENV_VARS = ("RAYDO_ALLOW_ART_SKIP", "RAYDO_ALLOW_TEST_SKIP")
_BUDGET_DEADLINE = None
_INTERRUPTED_SIGNAL = None
_INTERRUPT_RAISE = True


class WorkabilityInterrupted(Exception):
    def __init__(self, reason):
        super().__init__(reason)
        self.reason = reason


def _signal_handler(signum, frame):
    global _INTERRUPTED_SIGNAL
    _INTERRUPTED_SIGNAL = signum
    if _INTERRUPT_RAISE:
        raise WorkabilityInterrupted(f"signal {signum}")


def budget_remaining():
    if _BUDGET_DEADLINE is None:
        return None
    return _BUDGET_DEADLINE - time.monotonic()


def utc_now():
    return datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds")


def stamp_now():
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ")


def sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def sha256_file(path):
    try:
        h = hashlib.sha256()
        with open(path, "rb") as f:
            while True:
                chunk = f.read(1024 * 1024)
                if not chunk:
                    break
                h.update(chunk)
        return h.hexdigest()
    except OSError:
        return None


def rel_path(path, root=ROOT):
    try:
        return str(Path(path).resolve().relative_to(Path(root).resolve()))
    except Exception:
        return str(path)


def target_root(root=ROOT):
    raw = os.environ.get("CARGO_TARGET_DIR")
    if not raw:
        return root / ".cache" / "target"
    p = Path(raw)
    if not p.is_absolute():
        p = root / p
    return p


def base_env(root=ROOT, target_dir=None, profile="debug"):
    env = os.environ.copy()
    target = Path(target_dir or target_root(root))
    env["CARGO_TARGET_DIR"] = str(target)
    env["RAYDO_BIN"] = str(target / profile / "raydo")
    env["RAYDO_ART_BIN"] = str(target / profile / "raydo-art")
    for key in SKIP_ENV_VARS:
        env.pop(key, None)
    return env


def git_info(root=ROOT):
    try:
        head = subprocess.run(
            ["git", "rev-parse", "HEAD"],
            cwd=root,
            capture_output=True,
            text=True,
            timeout=30,
        ).stdout.strip()
    except Exception:
        head = ""
    try:
        status = subprocess.run(
            ["git", "status", "--porcelain"],
            cwd=root,
            capture_output=True,
            text=True,
            timeout=30,
        ).stdout
        dirty = bool(status.strip())
        status_sha = sha256_bytes(status.encode("utf-8", errors="replace"))
    except Exception:
        status = ""
        dirty = False
        status_sha = None
    return {"git_head": head, "git_dirty": dirty, "git_status_porcelain_sha256": status_sha}


def host_info():
    loadavg1 = None
    mem_mib = None
    try:
        loadavg1 = float(Path("/proc/loadavg").read_text().split()[0])
    except Exception:
        pass
    try:
        for line in Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemAvailable:"):
                mem_mib = int(int(line.split()[1]) // 1024)
                break
    except Exception:
        pass
    return {"loadavg1": loadavg1, "mem_available_mib": mem_mib}


def binaries_provenance(root=ROOT, target_dir=None, profile="release"):
    target = Path(target_dir or target_root(root))
    out = []
    for name in REQUIRED_BINARIES:
        p = target / profile / name
        exists = p.is_file()
        out.append(
            {
                "name": name,
                "path": rel_path(p, root),
                "exists": exists,
                "sha256": sha256_file(p) if exists else None,
            }
        )
    return out


def strip_yaml_comment(text):
    quote = None
    i = 0
    while i < len(text):
        ch = text[i]
        if quote:
            if ch == "\\" and quote == '"':
                i += 2
                continue
            if ch == quote:
                quote = None
        else:
            if ch in ("'", '"'):
                quote = ch
            elif ch == "#":
                return text[:i].rstrip()
        i += 1
    return text.rstrip()


def unquote_scalar(value):
    value = value.strip()
    if len(value) >= 2 and value[0] in ("'", '"') and value[-1] == value[0]:
        return value[1:-1]
    return value


def scan_scenario_files(root=ROOT):
    root = Path(root)
    files = []
    base = root / "scenarios"
    if not base.is_dir():
        return files
    for p in sorted(base.rglob("*.yaml")):
        try:
            text = p.read_text(errors="replace")
        except OSError as exc:
            raise ValueError(f"unreadable scenario {p}: {exc}") from exc
        if re.search(r"(?m)^steps[ \t]*:", text):
            files.append(str(p.relative_to(root)))
    return files


def parse_top_level_list(text, field):
    entries = []
    m = re.search(r"(?m)^%s:[ \t]*(.*)$" % re.escape(field), text)
    if not m:
        return entries
    raw = strip_yaml_comment(m.group(1)).strip()
    if raw:
        if raw.startswith("[") and raw.endswith("]"):
            body = raw[1:-1]
            for part in body.split(","):
                val = unquote_scalar(strip_yaml_comment(part))
                if val:
                    entries.append(val)
        else:
            val = unquote_scalar(raw)
            if val:
                entries.append(val)
        return entries
    for raw_line in text[m.end():].splitlines():
        line = strip_yaml_comment(raw_line)
        if not line.strip():
            continue
        if not line[0].isspace():
            break
        lm = re.match(r"^[ \t]*-[ \t]*(.*?)[ \t]*$", line)
        if lm:
            val = unquote_scalar(lm.group(1))
            if val:
                entries.append(val)
        else:
            break
    return entries


def audit_scenario_apps(root=ROOT):
    root = Path(root).resolve()
    total = 0
    absolute = 0
    relative = 0
    extra_total = 0
    errors = []
    base = root / "scenarios"
    if not base.is_dir():
        return {
            "total_scenarios": total,
            "relative_apps": relative,
            "absolute_apps": absolute,
            "extra_apks": extra_total,
            "errors": errors,
        }
    checked = []
    for scenario in sorted(base.rglob("*.yaml")):
        rel = str(scenario.relative_to(root))
        try:
            text = scenario.read_text()
        except OSError as exc:
            errors.append(
                {"scenario": rel, "app": None, "error": f"unreadable scenario: {exc}"}
            )
            continue
        if re.search(r"(?m)^steps[ \t]*:", text):
            checked.append((rel, scenario, text))
    for rel, scenario, text in checked:
        m = re.search(r"(?m)^app:[ \t]*(.*)$", text)
        if not m or not m.group(1).strip():
            errors.append({"scenario": rel, "app": None, "error": "missing top-level app"})
            continue
        raw = unquote_scalar(strip_yaml_comment(m.group(1)))
        if not raw:
            errors.append({"scenario": rel, "app": raw, "error": "empty top-level app"})
            continue
        total += 1
        if os.path.isabs(raw):
            absolute += 1
            if not (os.path.isfile(raw) or os.path.isdir(raw)):
                errors.append(
                    {"scenario": rel, "app": raw, "error": "absolute app path does not exist"}
                )
        else:
            relative += 1
            scenario_dir = os.path.dirname(str(scenario))
            candidates = []
            for base_dir in (scenario_dir, str(root)):
                cand = os.path.normpath(os.path.join(base_dir, raw))
                try:
                    common = os.path.commonpath([str(root), cand])
                except ValueError:
                    continue
                if common == str(root):
                    candidates.append(cand)
            if not candidates:
                errors.append(
                    {
                        "scenario": rel,
                        "app": raw,
                        "error": "relative app path escapes repo root",
                    }
                )
            elif not any(os.path.isfile(cand) or os.path.isdir(cand) for cand in candidates):
                errors.append(
                    {"scenario": rel, "app": raw, "error": "relative app path does not exist"}
                )
        for extra in parse_top_level_list(text, "extra_apks"):
            extra_total += 1
            if os.path.isabs(extra):
                if not os.path.isfile(extra):
                    errors.append(
                        {
                            "scenario": rel,
                            "field": "extra_apks",
                            "app": extra,
                            "error": "absolute extra_apks path does not exist",
                        }
                    )
                continue
            scenario_dir = os.path.dirname(str(scenario))
            candidates = []
            for base_dir in (scenario_dir, str(root)):
                cand = os.path.normpath(os.path.join(base_dir, extra))
                try:
                    common = os.path.commonpath([str(root), cand])
                except ValueError:
                    continue
                if common == str(root):
                    candidates.append(cand)
            if not candidates:
                errors.append(
                    {
                        "scenario": rel,
                        "field": "extra_apks",
                        "app": extra,
                        "error": "relative extra_apks path escapes repo root",
                    }
                )
            elif not any(os.path.isfile(cand) for cand in candidates):
                errors.append(
                    {
                        "scenario": rel,
                        "field": "extra_apks",
                        "app": extra,
                        "error": "relative extra_apks path does not exist",
                    }
                )
    return {
        "total_scenarios": total,
        "relative_apps": relative,
        "absolute_apps": absolute,
        "extra_apks": extra_total,
        "errors": errors,
    }


def parse_inline_mapping(text):
    text = text.strip()
    if not (text.startswith("{") and text.endswith("}")):
        return None
    out = {}
    for part in text[1:-1].split(","):
        if ":" not in part:
            continue
        k, v = part.split(":", 1)
        out[k.strip()] = v.strip().strip("'\"")
    return out


def load_quarantine(path=QUARANTINE_PATH, today=None):
    path = Path(path)
    if today is None:
        today = datetime.datetime.now(datetime.timezone.utc).date()
    info = {
        "path": rel_path(path),
        "entries": 0,
        "active": [],
        "expired": [],
        "errors": [],
        "_parsed": [],
    }
    if not path.is_file():
        info["errors"].append(f"quarantine file missing: {path}")
        return info
    try:
        text = path.read_text()
    except OSError as exc:
        info["errors"].append(f"failed to read quarantine file: {exc}")
        return info
    raw_entries = []
    errors = []
    in_entries = False
    entries_seen = False
    current = None
    block_scalar = False
    seen_top = set()
    allowed_top = {"version", "schema", "description", "entries"}
    allowed_fields = ("id", "reason", "owner", "expires")
    for lineno, raw_line in enumerate(text.splitlines(), 1):
        line = strip_yaml_comment(raw_line)
        if not line.strip():
            continue
        stripped = line.strip()
        indent = len(line) - len(line.lstrip(" "))
        if indent == 0:
            current = None
            block_scalar = False
            m = re.match(r"^([A-Za-z0-9_-]+):(?:\s*(.*))?$", stripped)
            if not m:
                errors.append(f"line {lineno}: malformed top-level line: {stripped}")
                in_entries = False
                continue
            key = m.group(1)
            val = (m.group(2) or "").strip()
            if key not in allowed_top:
                errors.append(f"line {lineno}: unknown top-level key {key!r}")
                in_entries = False
                continue
            if key in seen_top:
                errors.append(f"line {lineno}: duplicate top-level key {key!r}")
            seen_top.add(key)
            in_entries = False
            if key == "entries":
                if entries_seen:
                    errors.append(f"line {lineno}: duplicate entries section")
                entries_seen = True
                if val == "[]":
                    continue
                if val != "":
                    errors.append(f"line {lineno}: flow-style entries are not allowed")
                    continue
                in_entries = True
                continue
            if key in ("version", "schema"):
                scalar = unquote_scalar(val)
                if key == "version" and scalar != "1":
                    errors.append(f"line {lineno}: unsupported version {scalar!r}")
                if key == "schema" and scalar != "raydo.workability-quarantine.v1":
                    errors.append(f"line {lineno}: unsupported schema {scalar!r}")
            elif key == "description" and val in (">", ">-", ">+", "|", "|-", "|+"):
                block_scalar = True
            continue
        if not in_entries:
            if block_scalar:
                continue
            errors.append(f"line {lineno}: unexpected indented line: {stripped}")
            continue
        if stripped.startswith("-"):
            item_text = stripped[1:].strip()
            if item_text.startswith(("{", "[")):
                errors.append(f"line {lineno}: flow-style entries are not allowed")
                current = None
                continue
            current = {}
            raw_entries.append(current)
            if not item_text:
                continue
            if ":" not in item_text:
                errors.append(f"line {lineno}: malformed quarantine entry line: {stripped}")
                continue
            k, v = item_text.split(":", 1)
            k = k.strip()
            v = v.strip()
            if k not in allowed_fields:
                errors.append(f"line {lineno}: unknown quarantine field {k!r}")
                continue
            if v.startswith(("{", "[")):
                errors.append(f"line {lineno}: flow-style values are not allowed")
                continue
            current[k] = unquote_scalar(v)
            continue
        if current is None:
            errors.append(f"line {lineno}: unexpected line outside entry: {stripped}")
            continue
        m = re.match(r"^([A-Za-z0-9_-]+):(?:\s*(.*))?$", stripped)
        if not m:
            errors.append(f"line {lineno}: malformed quarantine line: {stripped}")
            continue
        k = m.group(1)
        v = (m.group(2) or "").strip()
        if k not in allowed_fields:
            errors.append(f"line {lineno}: unknown quarantine field {k!r}")
            continue
        if k in current:
            errors.append(f"line {lineno}: duplicate quarantine field {k!r}")
            continue
        if v.startswith(("{", "[")):
            errors.append(f"line {lineno}: flow-style values are not allowed")
            continue
        current[k] = unquote_scalar(v)
    if not entries_seen:
        errors.append("quarantine missing entries section")
    info["entries"] = len(raw_entries)
    for idx, entry in enumerate(raw_entries, 1):
        eid = str(entry.get("id") or "").strip()
        reason = str(entry.get("reason") or "").strip()
        owner = str(entry.get("owner") or "").strip()
        expires_raw = str(entry.get("expires") or "").strip()
        missing = [
            name
            for name, value in (
                ("id", eid),
                ("reason", reason),
                ("owner", owner),
                ("expires", expires_raw),
            )
            if not value
        ]
        if missing:
            errors.append(
                f"quarantine entry {idx} missing " + ", ".join(missing)
            )
            continue
        if any(ch in eid for ch in "*?["):
            errors.append(f"{eid}: glob patterns are not allowed in quarantine ids")
            continue
        if eid.startswith("check:"):
            errors.append(f"{eid}: check items cannot be quarantined")
            continue
        try:
            expires = datetime.date.fromisoformat(expires_raw)
        except ValueError:
            errors.append(f"{eid}: invalid expires date {expires_raw!r}")
            continue
        parsed_entry = {
            "id": eid,
            "reason": reason,
            "owner": owner,
            "expires": expires_raw,
            "_expires_date": expires,
        }
        if expires < today:
            info["expired"].append(eid)
        else:
            info["active"].append(eid)
            info["_parsed"].append(parsed_entry)
    if errors:
        info["errors"].extend(errors)
    return info


def quarantine_report(qinfo):
    return {
        "path": qinfo.get("path", ""),
        "entries": qinfo.get("entries", 0),
        "active": list(qinfo.get("active", [])),
        "expired": list(qinfo.get("expired", [])),
        "errors": list(qinfo.get("errors", [])),
    }


def apply_quarantine(items, quarantine):
    active = quarantine.get("_parsed") or []
    for item in items:
        if item.get("status") != "FAIL" or item.get("expectation_error"):
            continue
        item_id = str(item.get("id") or "")
        for entry in active:
            pattern = str(entry.get("id") or "")
            if item_id == pattern:
                item["status"] = "QUARANTINED"
                item["quarantine"] = {
                    "id": pattern,
                    "reason": entry.get("reason", ""),
                    "owner": entry.get("owner", ""),
                    "expires": entry.get("expires", ""),
                }
                break
    return items


def field_value(text, name):
    m = re.search(r"(?m)^%s:[ \t]*(.*?)[ \t]*$" % re.escape(name), text)
    if not m:
        return None
    return m.group(1).strip()


def parse_scenario_meta(path, rel=None):
    path = Path(path)
    if not path.is_absolute():
        path = ROOT / path
    rel = rel or rel_path(path)
    text = "\n".join(
        strip_yaml_comment(line)
        for line in path.read_text(errors="replace").splitlines()
    )
    raw_expect = field_value(text, "expectation")
    if raw_expect is None:
        raw_expect = "fail" if "/negative/" in rel.replace(os.sep, "/") else "pass"
    raw_expect = raw_expect.strip().strip("'\"")
    expected = {
        "pass": "pass",
        "fail": "fail",
        "non_pass": "fail",
        "unsupported": "unsupported",
    }.get(raw_expect, "pass")
    expect_error = None
    m = re.search(r"(?m)^expect_error:[ \t]*\{([^}]*)\}[ \t]*$", text)
    parsed = {}
    if m:
        for part in m.group(1).split(","):
            if ":" in part:
                k, v = part.split(":", 1)
                parsed[k.strip()] = v.strip().strip("'\"")
    else:
        m = re.search(r"(?m)^expect_error:\s*\n((?:[ \t]+\w+:.*\n?)+)", text)
        if m:
            for line in m.group(1).splitlines():
                if ":" in line:
                    k, v = line.split(":", 1)
                    parsed[k.strip()] = v.strip().strip("'\"")
        else:
            m = re.search(r"(?m)^expect_error:[ \t]*(\S+)[ \t]*$", text)
            if m:
                parsed["code"] = m.group(1).strip().strip("'\"")
    if parsed.get("code"):
        expect_error = parsed["code"]
    needs = []
    m = re.search(r"(?m)^needs_env:[ \t]*\[(.*?)\][ \t]*$", text)
    if m:
        needs = [w.strip().strip("'\"") for w in m.group(1).split(",") if w.strip()]
    else:
        m = re.search(r"(?m)^needs_env:\s*\n((?:[ \t]+-[ \t]+.*\n?)+)", text)
        if m:
            needs = [
                line.split("-", 1)[1].strip().strip("'\"")
                for line in m.group(1).splitlines()
                if "-" in line
            ]
    return {
        "name": field_value(text, "name") or path.stem,
        "app": field_value(text, "app"),
        "expectation_raw": raw_expect,
        "expected": expected,
        "expect_error": expect_error,
        "expect_error_reason": parsed.get("reason"),
        "needs_env": needs,
    }


def classify_scenario_expected(
    expected,
    expect_error_code,
    outcome,
    error_code,
    expect_error_reason=None,
    error_reason=None,
):
    if error_code == "INFRA_TIMEOUT":
        return "FAIL", False, "harness timeout (INFRA_TIMEOUT)"
    if expected == "pass":
        if outcome == "pass":
            return "PASS", False, None
        if outcome == "skip":
            return "SKIP", False, None
        if outcome == "unsupported":
            return "UNSUPPORTED", False, None
        return "FAIL", False, None
    if expected == "fail":
        if outcome == "pass":
            return "PASS", True, None
        if outcome == "skip":
            return "SKIP", False, None
        if expect_error_code:
            if error_code != expect_error_code:
                return (
                    "FAIL",
                    False,
                    f"expected error code {expect_error_code}, got {error_code}",
                )
            if expect_error_reason and error_reason != expect_error_reason:
                return (
                    "FAIL",
                    False,
                    f"expected error reason {expect_error_reason}, got {error_reason}",
                )
            if outcome in ("fail", "timeout", "unsupported", "error"):
                return "FAIL(pinned)", False, None
            return "FAIL", False, f"expected fail, got {outcome}"
        if outcome == "unsupported":
            return "UNSUPPORTED", False, None
        if outcome in ("fail", "timeout"):
            return "FAIL(pinned)", False, None
        return "FAIL", False, None
    if expected == "unsupported":
        if outcome != "unsupported":
            return "FAIL", False, f"expected unsupported, got {outcome}"
        if not expect_error_code:
            return "FAIL", False, "expected unsupported requires expect_error.code"
        if error_code != expect_error_code:
            return (
                "FAIL",
                False,
                f"expected error code {expect_error_code}, got {error_code}",
            )
        if expect_error_reason and error_reason != expect_error_reason:
            return (
                "FAIL",
                False,
                f"expected error reason {expect_error_reason}, got {error_reason}",
            )
        return "UNSUPPORTED", False, None
    return "FAIL", False, f"unknown expectation {expected!r}"


def terminate_proc(proc):
    if proc.poll() is not None:
        return
    try:
        os.killpg(proc.pid, signal.SIGTERM)
    except OSError:
        try:
            proc.terminate()
        except OSError:
            pass
    try:
        proc.wait(timeout=3)
        return
    except subprocess.TimeoutExpired:
        pass
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except OSError:
        try:
            proc.kill()
        except OSError:
            pass
    try:
        proc.wait(timeout=3)
    except subprocess.TimeoutExpired:
        pass


def run_command(cmd, cwd, env, log_path, timeout=None):
    log_path = Path(log_path)
    log_path.parent.mkdir(parents=True, exist_ok=True)
    t0 = time.perf_counter()
    stdout = ""
    stderr = ""
    rc = None
    timed_out = False
    spawn_error = None
    proc = None
    try:
        proc = subprocess.Popen(
            [str(c) for c in cmd],
            cwd=str(cwd),
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            errors="replace",
            start_new_session=True,
        )
        deadline = time.monotonic() + timeout if timeout is not None else None
        while True:
            if _INTERRUPTED_SIGNAL:
                raise WorkabilityInterrupted(f"signal {_INTERRUPTED_SIGNAL}")
            rem_budget = budget_remaining()
            if rem_budget is not None and rem_budget <= 0:
                raise WorkabilityInterrupted("budget")
            wait = 0.2
            if deadline is not None:
                rem = deadline - time.monotonic()
                if rem <= 0:
                    timed_out = True
                    terminate_proc(proc)
                    try:
                        out, err = proc.communicate(timeout=5)
                        stdout = out or stdout
                        stderr = err or stderr
                    except Exception:
                        pass
                    rc = 124
                    break
                wait = min(wait, max(0.01, rem))
            if rem_budget is not None:
                wait = min(wait, max(0.01, rem_budget))
            try:
                out, err = proc.communicate(timeout=wait)
                stdout = out or ""
                stderr = err or ""
                rc = proc.returncode
                break
            except subprocess.TimeoutExpired:
                continue
    except WorkabilityInterrupted:
        if proc is not None:
            terminate_proc(proc)
            try:
                out, err = proc.communicate(timeout=2)
                stdout = out or stdout
                stderr = err or stderr
            except Exception:
                pass
            if rc is None:
                rc = proc.returncode
        wall_ms = int(round((time.perf_counter() - t0) * 1000))
        try:
            log_path.write_text(
                stdout
                + ("\n--- stderr ---\n" + stderr if stderr else "")
                + "\n--- interrupted ---\n",
                errors="replace",
            )
        except OSError:
            pass
        raise
    except OSError as exc:
        spawn_error = str(exc)
        rc = 127
        stderr = spawn_error
    wall_ms = int(round((time.perf_counter() - t0) * 1000))
    try:
        log_path.write_text(
            stdout + ("\n--- stderr ---\n" + stderr if stderr else ""),
            errors="replace",
        )
    except OSError:
        pass
    return {
        "rc": rc,
        "stdout": stdout,
        "stderr": stderr,
        "timed_out": timed_out,
        "spawn_error": spawn_error,
        "wall_ms": wall_ms,
        "log": rel_path(log_path),
    }


def wrap_exclusive(cmd, task, mem, timeout):
    return [
        "bash",
        str(ROOT / "tools" / "art-runtime" / "run-exclusive.sh"),
        "--task",
        task,
        "--",
        "bash",
        str(ROOT / "tools" / "guard" / "guarded.sh"),
        "--mem",
        mem,
        "--time",
        str(int(timeout)),
        "--",
    ] + [str(c) for c in cmd]


def base_item(item_id, kind, expected="pass", expect_error=None, pillar=None):
    return {
        "id": item_id,
        "kind": kind,
        "pillar": pillar,
        "expected": expected,
        "expect_error": expect_error,
        "status": "FAIL",
        "outcome": "error",
        "error_code": None,
        "false_pass": False,
        "expectation_error": None,
        "quarantine": None,
        "wall_ms": None,
        "artifacts": None,
        "log": None,
        "detail": None,
    }


def outcome_from_command(res, error_code):
    if res.get("timed_out"):
        return "timeout", "TIMEOUT"
    if res.get("spawn_error"):
        return "error", "COMMAND_ERROR"
    if res.get("rc") == 0:
        return "pass", None
    return "fail", error_code


def q_log_from_stdout(stdout):
    m = re.search(r"(?m)^q: log[ \t]+(.+?)[ \t]*$", stdout or "")
    return m.group(1) if m else None


def parse_scenario_doc(stdout):
    text = (stdout or "").strip()
    if not text:
        return None
    try:
        doc = json.loads(text)
        if isinstance(doc, dict):
            return doc
    except Exception:
        pass
    for line in reversed(text.splitlines()):
        line = line.strip()
        if not line:
            continue
        try:
            doc = json.loads(line)
            if isinstance(doc, dict):
                return doc
        except Exception:
            continue
    return None


def resolve_result_verdict(doc):
    result = doc.get("result") if isinstance(doc, dict) else None
    if not isinstance(result, dict):
        result = {}
    verdict = result.get("verdict")
    if isinstance(verdict, dict):
        return result, verdict
    verdict_path = result.get("verdict_path")
    if isinstance(verdict_path, str) and verdict_path:
        try:
            loaded = json.loads(Path(verdict_path).read_text(errors="replace"))
            if isinstance(loaded, dict):
                return result, loaded
        except (OSError, ValueError):
            pass
    return result, {}


def extract_scenario_error(doc):
    if not isinstance(doc, dict):
        return None, None, None
    result, verdict = resolve_result_verdict(doc)
    failure = verdict.get("failure")
    if not isinstance(failure, dict):
        failure = {}
    err = failure.get("error") or doc.get("error") or {}
    if not isinstance(err, dict):
        err = {}
    code = err.get("code") or failure.get("code")
    details = err.get("details")
    if not code and isinstance(details, dict):
        code = details.get("art_code")
    reason = details.get("reason") if isinstance(details, dict) else None
    if not reason:
        top_err = doc.get("error")
        top_details = top_err.get("details") if isinstance(top_err, dict) else None
        if isinstance(top_details, dict):
            reason = top_details.get("reason")
    message = err.get("message") or failure.get("summary") or failure.get("message")
    return code, message, reason


def interpret_scenario_result(meta, res, scenario_timeout=300):
    if res.get("timed_out"):
        return {
            "outcome": "timeout",
            "error_code": "INFRA_TIMEOUT",
            "error_message": f"scenario exceeded timeout {scenario_timeout}s",
            "error_reason": None,
            "rc": res.get("rc"),
        }
    if res.get("spawn_error"):
        return {
            "outcome": "error",
            "error_code": "COMMAND_ERROR",
            "error_message": res.get("spawn_error"),
            "error_reason": None,
            "rc": res.get("rc"),
        }
    rc = res.get("rc")
    if rc == 124:
        return {
            "outcome": "timeout",
            "error_code": "INFRA_TIMEOUT",
            "error_message": f"scenario exceeded timeout {scenario_timeout}s",
            "error_reason": None,
            "rc": rc,
        }
    doc = parse_scenario_doc(res.get("stdout"))
    if doc is None:
        return {
            "outcome": "error",
            "error_code": "INTERNAL",
            "error_message": f"no JSON envelope (rc={rc})",
            "error_reason": None,
            "rc": rc,
        }
    result, verdict = resolve_result_verdict(doc)
    vstatus = verdict.get("verdict")
    status_raw = doc.get("status") or vstatus
    code, message, reason = extract_scenario_error(doc)
    if status_raw == "pass":
        problems = []
        if rc != 0:
            problems.append(f"rc={rc}")
        if doc.get("ok") is not True:
            problems.append(f"ok={doc.get('ok')!r}")
        if doc.get("status") != "pass":
            problems.append(f"status={doc.get('status')!r}")
        if doc.get("fidelity") != "art-reference":
            problems.append(f"fidelity={doc.get('fidelity')!r}")
        if vstatus != "pass":
            problems.append(f"verdict={vstatus!r}")
        if verdict.get("fidelity") != "art-reference":
            problems.append(f"verdict.fidelity={verdict.get('fidelity')!r}")
        if verdict.get("engine") != "art":
            problems.append(f"verdict.engine={verdict.get('engine')!r}")
        if doc.get("error") is not None:
            problems.append("error present")
        if verdict.get("failure") not in (None, {}):
            problems.append("failure present")
        if code is not None:
            problems.append(f"error_code={code!r}")
        if problems:
            return {
                "outcome": "error",
                "error_code": "INVALID_PASS_EVIDENCE",
                "error_message": "invalid pass envelope: " + ", ".join(problems),
                "error_reason": reason,
                "rc": rc,
            }
        return {
            "outcome": "pass",
            "error_code": None,
            "error_message": None,
            "error_reason": None,
            "rc": rc,
        }
    if status_raw in ("fail", "crash", "timeout", "unsupported", "blocked", "error"):
        if rc == 0:
            return {
                "outcome": "error",
                "error_code": "INVALID_FAILURE_ENVELOPE",
                "error_message": f"non-pass status {status_raw!r} with rc=0",
                "error_reason": reason,
                "rc": rc,
            }
        if status_raw in ("fail", "crash"):
            outcome = "fail"
        elif status_raw == "timeout":
            outcome = "timeout"
        elif status_raw == "unsupported":
            outcome = "unsupported"
        else:
            outcome = "error"
        if outcome == "error" and not code:
            code = "INTERNAL"
        return {
            "outcome": outcome,
            "error_code": code,
            "error_message": message,
            "error_reason": reason,
            "rc": rc,
        }
    return {
        "outcome": "error",
        "error_code": code or "INTERNAL",
        "error_message": message or f"unknown envelope status {status_raw!r}",
        "error_reason": reason,
        "rc": rc,
    }


def doctor_capabilities(raydo_bin, root, env):
    caps = {}
    try:
        proc = subprocess.run(
            [str(raydo_bin), "doctor", "--json"],
            cwd=str(root),
            env=env,
            capture_output=True,
            text=True,
            timeout=120,
        )
        report = json.loads(proc.stdout or "{}")
        for check in report.get("checks") or []:
            if isinstance(check, dict):
                caps[check.get("name")] = check.get("status") == "ok"
    except Exception:
        pass
    return caps


def run_scenario_item(rel, pillar, ctx):
    meta = parse_scenario_meta(ROOT / rel, rel)
    item_id = scenario_item_id(rel)
    item = base_item(
        item_id,
        "scenario",
        expected=meta["expected"],
        expect_error=meta["expect_error"],
        pillar=pillar,
    )
    item["detail"] = {
        "scenario": rel,
        "expectation": meta["expectation_raw"],
        "expect_error_reason": meta.get("expect_error_reason"),
        "needs_env": meta["needs_env"],
    }
    missing_env = []
    if meta["needs_env"]:
        if ctx["caps"] is None:
            ctx["caps"] = doctor_capabilities(ctx["raydo"], ROOT, ctx["env"])
        missing_env = [name for name in meta["needs_env"] if not ctx["caps"].get(name)]
    if missing_env:
        item["status"] = "SKIP"
        item["outcome"] = "skip"
        item["error_code"] = None
        item["wall_ms"] = 0
        item["detail"]["missing_env"] = missing_env
        return item
    safe = re.sub(r"[^A-Za-z0-9_.-]+", "__", rel[:-5])
    adir = ctx["artifacts"] / "scenarios" / safe
    adir.parent.mkdir(parents=True, exist_ok=True)
    if adir.exists():
        shutil.rmtree(adir, ignore_errors=True)
    item["artifacts"] = rel_path(adir)
    cmd = [
        str(ctx["raydo"]),
        "verify",
        rel,
        "--json",
        "--artifacts",
        str(adir),
        "--engine",
        "art",
    ]
    cmd = wrap_exclusive(
        cmd,
        "workability-scenario",
        "6G",
        ctx["scenario_timeout"],
    )
    log_path = ctx["logs"] / ("scenario-" + safe + ".log")
    res = run_command(cmd, ROOT, ctx["env"], log_path, timeout=ctx["scenario_timeout"])
    item["wall_ms"] = res["wall_ms"]
    item["log"] = res["log"]
    interpreted = interpret_scenario_result(meta, res, ctx["scenario_timeout"])
    outcome = interpreted["outcome"]
    code = interpreted["error_code"]
    message = interpreted["error_message"]
    reason = interpreted["error_reason"]
    rc = interpreted["rc"]
    item["outcome"] = outcome
    item["error_code"] = code
    status, false_pass, expectation_error = classify_scenario_expected(
        meta["expected"],
        meta["expect_error"],
        outcome,
        code,
        meta.get("expect_error_reason"),
        reason,
    )
    item["status"] = status
    item["false_pass"] = false_pass
    item["expectation_error"] = expectation_error
    item["detail"]["rc"] = rc
    item["detail"]["error_message"] = message
    item["detail"]["error_reason"] = reason
    return item


def read_q_log(stdout):
    q_log = q_log_from_stdout(stdout)
    if not q_log:
        return None, None
    path = Path(q_log)
    if not path.is_absolute():
        path = ROOT / path
    try:
        return str(q_log), path.read_text(errors="replace")
    except OSError:
        return str(q_log), None


def has_skip_summary(text):
    return bool(text) and "SKIP SUMMARY:" in text


def detect_skip_lines(text):
    if not text:
        return []
    return [
        line.strip()
        for line in text.splitlines()
        if line.startswith("SKIP ") or line.startswith("SKIP SUMMARY:")
    ]


def parse_test_result_counts(text):
    passed = 0
    failed = 0
    ignored = 0
    lines = 0
    if not text:
        return {"passed": 0, "failed": 0, "ignored": 0, "result_lines": 0}
    for m in re.finditer(
        r"(?m)^test result: \S+\. (\d+) passed; (\d+) failed; (\d+) ignored;",
        text,
    ):
        lines += 1
        passed += int(m.group(1))
        failed += int(m.group(2))
        ignored += int(m.group(3))
    return {
        "passed": passed,
        "failed": failed,
        "ignored": ignored,
        "result_lines": lines,
    }


def run_check_command_item(item_id, cmd, ctx, timeout, error_code="CHECK_FAILED", env=None):
    item = base_item(item_id, "check")
    log_path = ctx["logs"] / (re.sub(r"[^A-Za-z0-9_.-]+", "-", item_id) + ".log")
    res = run_command(cmd, ROOT, env or ctx["env"], log_path, timeout=timeout)
    outcome, code = outcome_from_command(res, error_code)
    q_log, q_text = read_q_log(res.get("stdout"))
    skip_summary = has_skip_summary(q_text)
    if skip_summary:
        outcome = "fail"
        code = "SKIP_SUMMARY_PRESENT"
    elif outcome == "pass" and q_log and q_text is None:
        outcome = "error"
        code = "Q_LOG_UNREADABLE"
    item["outcome"] = outcome
    item["error_code"] = code
    item["status"] = "PASS" if outcome == "pass" else "FAIL"
    item["wall_ms"] = res["wall_ms"]
    item["log"] = res["log"]
    item["detail"] = {
        "rc": res.get("rc"),
        "q_log": q_log,
        "skip_summary": skip_summary,
        "stdout_tail": (res.get("stdout") or "")[-2000:],
        "stderr_tail": (res.get("stderr") or "")[-2000:],
    }
    return item


def run_audit_apps_item(ctx):
    t0 = time.perf_counter()
    item = base_item("check:scenario-app-audit", "check")
    result = audit_scenario_apps(ROOT)
    log_path = ctx["logs"] / "scenario-app-audit.log"
    log_path.parent.mkdir(parents=True, exist_ok=True)
    log_path.write_text(json.dumps(result, indent=2, sort_keys=True) + "\n")
    item["wall_ms"] = int(round((time.perf_counter() - t0) * 1000))
    item["log"] = rel_path(log_path)
    item["detail"] = result
    if result["errors"]:
        item["outcome"] = "fail"
        item["error_code"] = "SCENARIO_APP_AUDIT_FAILED"
        item["status"] = "FAIL"
    else:
        item["outcome"] = "pass"
        item["error_code"] = None
        item["status"] = "PASS"
    return item


def run_binaries_item(ctx):
    item = base_item("check:binaries", "check")
    target = ctx["target"]
    profile = ctx["profile"]
    missing = []
    for name in REQUIRED_BINARIES:
        p = target / profile / name
        if not p.is_file() or not os.access(p, os.X_OK):
            missing.append(str(p))
    item["wall_ms"] = 0
    item["detail"] = {"target": str(target), "profile": profile, "missing": missing}
    if missing:
        item["outcome"] = "fail"
        item["error_code"] = "MISSING_BINARY"
        item["status"] = "FAIL"
    else:
        item["outcome"] = "pass"
        item["error_code"] = None
        item["status"] = "PASS"
    return item


def run_mcp_full_item(ctx):
    item = base_item("mcp:full", "mcp_full")
    artifacts = ctx["work_root"] / "mcp-artifacts"
    log_path = ctx["logs"] / "mcp-full.log"
    env = ctx["env"].copy()
    allowed_roots = [str(ROOT)]
    fixtures_root = (ROOT / "fixtures" / "build").resolve()
    try:
        fixtures_root.relative_to(ROOT.resolve())
    except ValueError:
        if fixtures_root.is_dir():
            allowed_roots.append(str(fixtures_root))
    env["RAYDO_ALLOWED_ROOTS"] = os.pathsep.join(allowed_roots)
    env["RAYDO_ARTIFACTS_DIR"] = str(ctx["work_root"] / "mcp-artifacts-dir")
    cmd = [
        sys.executable,
        str(ROOT / "tools" / "release" / "mcp_smoke.py"),
        "--mode",
        "full",
        "--mcp-bin",
        str(ctx["target"] / ctx["profile"] / "raydo-mcp"),
        "--apk",
        str(ROOT / "fixtures" / "build" / "apps" / "counter.apk"),
        "--text-apk",
        str(ROOT / "fixtures" / "build" / "apps" / "text-input.apk"),
        "--dex",
        str(ROOT / "fixtures" / "build" / "dexprogs" / "01_hello" / "classes.dex"),
        "--test-app-apk",
        str(ROOT / "fixtures" / "build" / "apps" / "testlab.apk"),
        "--test-apk",
        str(ROOT / "fixtures" / "build" / "apps" / "testlab-android-test.apk"),
        "--scenario",
        "scenarios/v2-art-counter.yaml",
        "--artifacts",
        str(artifacts),
        "--timeout",
        "240",
    ]
    cmd = wrap_exclusive(cmd, "workability-mcp-full", "6G", ctx["mcp_timeout"])
    res = run_command(cmd, ROOT, env, log_path, timeout=ctx["mcp_timeout"])
    item["wall_ms"] = res["wall_ms"]
    item["log"] = res["log"]
    item["artifacts"] = rel_path(artifacts)
    smoke_ok = False
    smoke_fail = None
    for line in (res.get("stdout") or "").splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            obj = json.loads(line)
        except Exception:
            continue
        if isinstance(obj, dict):
            if obj.get("smoke") == "ok":
                smoke_ok = True
            elif obj.get("smoke") == "fail":
                smoke_fail = obj.get("error")
    if res.get("timed_out"):
        item["outcome"] = "timeout"
        item["error_code"] = "TIMEOUT"
    elif res.get("spawn_error"):
        item["outcome"] = "error"
        item["error_code"] = "COMMAND_ERROR"
    elif res.get("rc") == 0 and smoke_ok:
        item["outcome"] = "pass"
        item["error_code"] = None
    elif res.get("rc") == 0 and not smoke_ok:
        item["outcome"] = "error"
        item["error_code"] = "MCP_SMOKE_MALFORMED"
    else:
        item["outcome"] = "fail"
        item["error_code"] = "MCP_SMOKE_FAILED"
    item["status"] = "PASS" if item["outcome"] == "pass" else "FAIL"
    item["detail"] = {
        "rc": res.get("rc"),
        "smoke_ok": smoke_ok,
        "smoke_error": smoke_fail,
    }
    return item


def run_smoke_system_item(ctx):
    item = base_item("smoke:system-apps", "smoke_system_apps")
    log_path = ctx["logs"] / "smoke-system-apps.log"
    cmd = [
        "bash",
        "tools/release/smoke-system-apps.sh",
        "--from-target",
        str(ctx["target"]),
        "--profile",
        ctx["profile"],
    ]
    cmd = wrap_exclusive(cmd, "workability-smoke-system", "6G", ctx["smoke_timeout"])
    res = run_command(cmd, ROOT, ctx["env"], log_path, timeout=ctx["smoke_timeout"])
    item["wall_ms"] = res["wall_ms"]
    item["log"] = res["log"]
    if res.get("timed_out"):
        item["outcome"] = "timeout"
        item["error_code"] = "TIMEOUT"
    elif res.get("spawn_error"):
        item["outcome"] = "error"
        item["error_code"] = "COMMAND_ERROR"
    elif res.get("rc") == 0 and "PASS:" in (res.get("stdout") or ""):
        item["outcome"] = "pass"
        item["error_code"] = None
    else:
        item["outcome"] = "fail"
        item["error_code"] = "SMOKE_SYSTEM_APPS_FAILED"
    item["status"] = "PASS" if item["outcome"] == "pass" else "FAIL"
    item["detail"] = {
        "rc": res.get("rc"),
        "stdout_tail": (res.get("stdout") or "")[-2000:],
        "stderr_tail": (res.get("stderr") or "")[-2000:],
    }
    return item


def run_rust_ignored_item(crate, ctx, timeout=None):
    item_id = "rust-ignored:" + crate
    item = base_item(item_id, "rust_ignored")
    timeout = timeout or ctx["rust_timeout"]
    cmd = ["tools/dev/q", "test", "--offline"]
    if ctx["profile"] == "release":
        cmd.append("--release")
    cmd += ["-p", crate, "--", "--ignored", "--test-threads=1"]
    env = ctx["env"].copy()
    env["RAYDO_BIN"] = str(ctx["target"] / ctx["profile"] / "raydo")
    env["RAYDO_ART_BIN"] = str(ctx["target"] / ctx["profile"] / "raydo-art")
    cmd = wrap_exclusive(cmd, "workability-rust-" + crate, "8G", timeout)
    log_path = ctx["logs"] / (re.sub(r"[^A-Za-z0-9_.-]+", "-", item_id) + ".log")
    res = run_command(cmd, ROOT, env, log_path, timeout=timeout)
    outcome, code = outcome_from_command(res, "RUST_IGNORED_FAILED")
    q_log, q_text = read_q_log(res.get("stdout"))
    counts = parse_test_result_counts(q_text)
    skip_lines = detect_skip_lines(q_text)
    skip_summary = has_skip_summary(q_text)
    executed = counts["passed"] + counts["failed"]
    expected = RUST_IGNORED_COUNTS.get(crate)
    if outcome == "pass":
        if not q_log or q_text is None:
            outcome = "error"
            code = "Q_LOG_UNREADABLE"
        elif skip_lines or skip_summary:
            outcome = "error"
            code = "RUST_IGNORED_SKIPPED"
        elif executed == 0 or (expected is not None and executed != expected) or counts["failed"] != 0:
            outcome = "error"
            code = "RUST_IGNORED_COUNT_MISMATCH"
    item["outcome"] = outcome
    item["error_code"] = code
    item["status"] = "PASS" if outcome == "pass" else "FAIL"
    item["wall_ms"] = res["wall_ms"]
    item["log"] = res["log"]
    item["detail"] = {
        "crate": crate,
        "rc": res.get("rc"),
        "q_log": q_log,
        "expected_tests": expected,
        "executed_tests": executed,
        "passed": counts["passed"],
        "failed": counts["failed"],
        "ignored": counts["ignored"],
        "result_lines": counts["result_lines"],
        "skip_summary": skip_summary,
        "skipped_lines": skip_lines,
        "stdout_tail": (res.get("stdout") or "")[-2000:],
        "stderr_tail": (res.get("stderr") or "")[-2000:],
    }
    return item


def run_webview_settings_item(ctx):
    item_id = "webview:wv-settings"
    item = base_item(item_id, "webview_settings")
    env = ctx["env"].copy()
    env["RAYDO_WEBVIEW_TEST"] = "1"
    cache = Path(env.get("RAYDO_WEBVIEW_CACHE") or (ROOT / ".cache" / "wv"))
    cache.mkdir(parents=True, exist_ok=True)
    env["RAYDO_WEBVIEW_CACHE"] = str(cache)
    cmd = ["tools/dev/q", "test", "--offline"]
    if ctx["profile"] == "release":
        cmd.append("--release")
    cmd += ["-p", "raydo-webview", "--test", "wv_settings", "--", "--test-threads=1"]
    timeout = ctx["webview_timeout"]
    cmd = wrap_exclusive(cmd, "workability-wv-settings", "8G", timeout)
    log_path = ctx["logs"] / "webview-wv-settings.log"
    res = run_command(cmd, ROOT, env, log_path, timeout=timeout)
    outcome, code = outcome_from_command(res, "WEBVIEW_SETTINGS_FAILED")
    q_log, q_text = read_q_log(res.get("stdout"))
    counts = parse_test_result_counts(q_text)
    skip_lines = detect_skip_lines(q_text)
    skip_summary = has_skip_summary(q_text)
    executed = counts["passed"] + counts["failed"]
    if outcome == "pass":
        if not q_log or q_text is None:
            outcome = "error"
            code = "Q_LOG_UNREADABLE"
        elif skip_lines or skip_summary:
            outcome = "error"
            code = "SKIP_SUMMARY_PRESENT"
        elif executed != WEBVIEW_SETTINGS_TESTS or counts["failed"] != 0:
            outcome = "error"
            code = "WEBVIEW_SETTINGS_COUNT_MISMATCH"
    item["outcome"] = outcome
    item["error_code"] = code
    item["status"] = "PASS" if outcome == "pass" else "FAIL"
    item["wall_ms"] = res["wall_ms"]
    item["log"] = res["log"]
    item["detail"] = {
        "crate": "raydo-webview",
        "rc": res.get("rc"),
        "q_log": q_log,
        "expected_tests": WEBVIEW_SETTINGS_TESTS,
        "executed_tests": executed,
        "passed": counts["passed"],
        "failed": counts["failed"],
        "ignored": counts["ignored"],
        "result_lines": counts["result_lines"],
        "skip_summary": skip_summary,
        "skipped_lines": skip_lines,
        "webview_cache": rel_path(cache),
        "stdout_tail": (res.get("stdout") or "")[-2000:],
        "stderr_tail": (res.get("stderr") or "")[-2000:],
    }
    return item


def run_heavy_item(name, script, ctx):
    item_id = "heavy:" + name
    item = base_item(item_id, "heavy_test")
    cmd = ["bash", script, "workability"]
    log_path = ctx["logs"] / ("heavy-" + name + ".log")
    res = run_command(cmd, ROOT, ctx["env"], log_path, timeout=ctx["heavy_timeout"])
    outcome, code = outcome_from_command(res, "HEAVY_TEST_FAILED")
    item["outcome"] = outcome
    item["error_code"] = code
    item["status"] = "PASS" if outcome == "pass" else "FAIL"
    item["wall_ms"] = res["wall_ms"]
    item["log"] = res["log"]
    item["detail"] = {
        "rc": res.get("rc"),
        "stdout_tail": (res.get("stdout") or "")[-3000:],
        "stderr_tail": (res.get("stderr") or "")[-3000:],
    }
    return item


def run_install_smoke_item(ctx):
    item = base_item("install:smoke", "install_smoke")
    t0 = time.perf_counter()
    prefix = ctx["work_root"] / "install-prefix"
    artifacts = ctx["work_root"] / "install-artifacts"
    log_path = ctx["logs"] / "install-smoke.log"
    logs = []
    steps = []
    ok = True
    error_code = None
    env_clean = os.environ.copy()
    for key in (
        "RAYDO_HOME",
        "RAYDO_BIN",
        "RAYDO_ART_BIN",
        "RAYDO_SESSION_DAEMON",
        "RAYDO_SESSION_SOCKET",
        "RAYDO_RUNTIME_DIR",
        "RAYDO_LAUNCHER_APK",
        "RAYDO_SETTINGS_APK",
        "RAYDO_PERMISSION_CONTROLLER_APK",
        "RAYDO_SYSTEMUI_APK",
        "RAYDO_ALLOWED_ROOTS",
    ) + SKIP_ENV_VARS:
        env_clean.pop(key, None)
    try:
        if prefix.exists():
            shutil.rmtree(prefix, ignore_errors=True)
        if artifacts.exists():
            shutil.rmtree(artifacts, ignore_errors=True)
        install_cmd = [
            "bash",
            "tools/release/install.sh",
            "--prefix",
            str(prefix),
            "--profile",
            ctx["profile"],
            "--from-target",
            str(ctx["target"]),
        ]
        install_cmd = wrap_exclusive(
            install_cmd, "workability-install", "4G", 300
        )
        res = run_command(
            install_cmd,
            ROOT,
            ctx["env"],
            ctx["logs"] / "install-step-install.log",
            timeout=300,
        )
        logs.append("=== install ===\n" + (res["stdout"] or "") + (res["stderr"] or ""))
        steps.append({"step": "install", "rc": res["rc"]})
        if res.get("timed_out"):
            ok = False
            error_code = "TIMEOUT"
        elif res.get("spawn_error"):
            ok = False
            error_code = "COMMAND_ERROR"
        elif res.get("rc") != 0:
            ok = False
            error_code = "INSTALL_FAILED"
        installed = prefix / "bin" / "raydo"
        if ok:
            res = run_command(
                [str(installed), "--version"],
                "/tmp",
                env_clean,
                ctx["logs"] / "install-step-version.log",
                timeout=60,
            )
            logs.append("=== version ===\n" + (res["stdout"] or "") + (res["stderr"] or ""))
            steps.append({"step": "version", "rc": res["rc"]})
            if res.get("timed_out"):
                ok = False
                error_code = "TIMEOUT"
            elif res.get("spawn_error"):
                ok = False
                error_code = "COMMAND_ERROR"
            elif res.get("rc") != 0:
                ok = False
                error_code = "INSTALLED_VERSION_FAILED"
        if ok:
            verify_cmd = [
                str(installed),
                "verify",
                str(ROOT / "scenarios" / "v2-art-counter.yaml"),
                "--apk",
                str(ROOT / "fixtures" / "build" / "apps" / "counter.apk"),
                "--json",
                "--artifacts",
                str(artifacts),
                "--engine",
                "art",
            ]
            verify_cmd = wrap_exclusive(
                verify_cmd,
                "workability-install-verify",
                "6G",
                ctx["scenario_timeout"],
            )
            res = run_command(
                verify_cmd,
                "/tmp",
                env_clean,
                ctx["logs"] / "install-step-verify.log",
                timeout=ctx["scenario_timeout"],
            )
            logs.append("=== verify ===\n" + (res["stdout"] or "") + (res["stderr"] or ""))
            doc = parse_scenario_doc(res["stdout"])
            status = (doc or {}).get("status")
            steps.append(
                {
                    "step": "verify",
                    "rc": res["rc"],
                    "status": status,
                    "code": extract_scenario_error(doc)[0] if doc else None,
                }
            )
            interpreted = interpret_scenario_result(
                {"expected": "pass", "expect_error": None, "expect_error_reason": None},
                res,
                ctx["scenario_timeout"],
            )
            if interpreted["outcome"] != "pass" or res.get("rc") != 0 or status != "pass":
                ok = False
                if interpreted["outcome"] == "timeout":
                    error_code = "TIMEOUT"
                else:
                    error_code = "INSTALLED_VERIFY_FAILED"
    finally:
        if prefix.exists():
            shutil.rmtree(prefix, ignore_errors=True)
    log_path.parent.mkdir(parents=True, exist_ok=True)
    log_path.write_text("\n".join(logs))
    item["wall_ms"] = int(round((time.perf_counter() - t0) * 1000))
    item["log"] = rel_path(log_path)
    item["artifacts"] = rel_path(artifacts)
    item["outcome"] = "pass" if ok else ("timeout" if error_code == "TIMEOUT" else "fail")
    item["error_code"] = error_code
    item["status"] = "PASS" if ok else "FAIL"
    item["detail"] = {"steps": steps}
    return item


def parse_manifest(path=MANIFEST_PATH):
    path = Path(path)
    if not path.is_file():
        raise ValueError(f"suite manifest not found: {path}")
    scenarios = []
    pillar_by_scenario = {}
    allowed_top = {"version", "schema", "name", "description", "pillars", "scenarios"}
    if path.suffix.lower() == ".json":
        try:
            data = json.loads(path.read_text(errors="replace"))
        except Exception as exc:
            raise ValueError(f"invalid JSON manifest: {exc}") from exc
        if not isinstance(data, dict):
            raise ValueError("suite manifest must be an object")
        for key in data:
            if key not in allowed_top:
                raise ValueError(f"unknown suite manifest key {key!r}")
        if "version" in data and data["version"] != 1:
            raise ValueError(f"unsupported suite manifest version {data['version']!r}")
        if "schema" in data and data["schema"] != "raydo.workability-suite.v1":
            raise ValueError(f"unsupported suite manifest schema {data['schema']!r}")
        entries = data.get("scenarios")
        if not isinstance(entries, list) or not entries:
            raise ValueError("suite manifest has no scenarios")
        seen = set()
        for entry in entries:
            if isinstance(entry, str):
                val = entry.strip()
                entry_pillar = None
            elif isinstance(entry, dict):
                unknown = set(entry) - {"scenario", "path", "id", "pillar"}
                if unknown:
                    raise ValueError(
                        f"unknown suite manifest entry key {sorted(unknown)[0]!r}"
                    )
                val = entry.get("scenario") or entry.get("path") or entry.get("id")
                if not isinstance(val, str):
                    raise ValueError("suite manifest entry missing scenario")
                val = val.strip()
                entry_pillar = entry.get("pillar")
                if entry_pillar is not None and not isinstance(entry_pillar, str):
                    raise ValueError("suite manifest entry pillar must be a string")
            else:
                raise ValueError("suite manifest scenario entries must be strings or objects")
            if not val:
                raise ValueError("suite manifest has an empty scenario entry")
            if val in seen:
                raise ValueError(f"duplicate scenario in suite manifest: {val}")
            seen.add(val)
            scenarios.append(val)
            if entry_pillar:
                pillar_by_scenario[val] = entry_pillar
        pillars = data.get("pillars", {})
        if not isinstance(pillars, dict):
            raise ValueError("suite manifest pillars must be an object")
        seen_pillar = set()
        for pillar, plist in pillars.items():
            if not isinstance(pillar, str) or not pillar:
                raise ValueError("suite manifest pillar name must be non-empty")
            if not isinstance(plist, list) or not plist:
                raise ValueError(f"suite manifest pillar {pillar!r} has no scenarios")
            for rel in plist:
                if not isinstance(rel, str) or not rel.strip():
                    raise ValueError(f"suite manifest pillar {pillar!r} has an empty entry")
                rel = rel.strip()
                if rel in seen_pillar:
                    raise ValueError(f"duplicate pillar scenario in suite manifest: {rel}")
                seen_pillar.add(rel)
                if rel not in seen:
                    raise ValueError(f"pillar scenario not in scenarios list: {rel}")
                pillar_by_scenario.setdefault(rel, pillar)
        return scenarios, pillar_by_scenario

    text = path.read_text(errors="replace")
    mode = None
    current_pillar = None
    block_scalar = False
    top_seen = set()
    seen_pillar = set()
    def line_error(lineno, message):
        raise ValueError(f"suite manifest line {lineno}: {message}")

    for lineno, raw_line in enumerate(text.splitlines(), 1):
        line = strip_yaml_comment(raw_line)
        if not line.strip():
            continue
        indent = len(line) - len(line.lstrip(" "))
        stripped = line.strip()
        if block_scalar:
            if indent > 0:
                continue
            block_scalar = False
        if indent == 0:
            m = re.match(r"^([A-Za-z0-9_-]+):(?:\s*(.*))?$", stripped)
            if not m:
                line_error(lineno, f"malformed top-level line: {stripped}")
            key = m.group(1)
            val = (m.group(2) or "").strip()
            if key not in allowed_top:
                line_error(lineno, f"unknown top-level key {key!r}")
            if key in top_seen:
                line_error(lineno, f"duplicate top-level key {key!r}")
            top_seen.add(key)
            mode = None
            current_pillar = None
            if key in ("version", "schema"):
                scalar = unquote_scalar(val)
                if key == "version" and scalar != "1":
                    line_error(lineno, f"unsupported version {scalar!r}")
                if key == "schema" and scalar != "raydo.workability-suite.v1":
                    line_error(lineno, f"unsupported schema {scalar!r}")
                continue
            if key == "description":
                if val in (">", ">-", ">+", "|", "|-", "|+"):
                    block_scalar = True
                elif val.startswith(("{", "[")):
                    line_error(lineno, "flow-style description is not allowed")
                continue
            if key in ("name",):
                if val.startswith(("{", "[")):
                    line_error(lineno, "flow-style value is not allowed")
                continue
            if key == "scenarios":
                if val:
                    line_error(lineno, "flow-style or inline scenarios are not allowed")
                mode = "scenarios"
                continue
            if key == "pillars":
                if val:
                    line_error(lineno, "flow-style or inline pillars are not allowed")
                mode = "pillars"
                continue
            continue
        if mode is None:
            line_error(lineno, f"unexpected indented line: {stripped}")
        if mode == "scenarios":
            lm = re.match(r"^\s*-\s*(.*)$", line)
            if not lm:
                line_error(lineno, f"malformed scenario line: {stripped}")
            item_text = lm.group(1).strip()
            if not item_text:
                line_error(lineno, "empty scenario entry")
            if item_text.startswith(("{", "[")):
                line_error(lineno, "flow-style scenario entries are not allowed")
            val = unquote_scalar(item_text)
            if not val:
                line_error(lineno, "empty scenario entry")
            if val in scenarios:
                line_error(lineno, f"duplicate scenario {val}")
            scenarios.append(val)
            continue
        if mode == "pillars":
            lm = re.match(r"^\s*-\s*(.*)$", line)
            if lm:
                if not current_pillar:
                    line_error(lineno, "pillar entry before pillar name")
                item_text = lm.group(1).strip()
                if not item_text:
                    line_error(lineno, "empty pillar entry")
                if item_text.startswith(("{", "[")):
                    line_error(lineno, "flow-style pillar entries are not allowed")
                val = unquote_scalar(item_text)
                if not val:
                    line_error(lineno, "empty pillar entry")
                if val in seen_pillar:
                    line_error(lineno, f"duplicate pillar scenario {val}")
                seen_pillar.add(val)
                pillar_by_scenario[val] = current_pillar
                continue
            pm = re.match(r"^([A-Za-z0-9_-]+):(?:\s*(.*))?$", stripped)
            if not pm:
                line_error(lineno, f"malformed pillar line: {stripped}")
            if pm.group(2):
                line_error(lineno, "flow-style or inline pillar is not allowed")
            current_pillar = pm.group(1)
            continue
    if "scenarios" not in top_seen:
        raise ValueError("suite manifest missing scenarios section")
    if not scenarios:
        raise ValueError("suite manifest has no scenarios")
    scenario_set = set(scenarios)
    for rel in pillar_by_scenario:
        if rel not in scenario_set:
            raise ValueError(f"pillar scenario not in scenarios list: {rel}")
    return scenarios, pillar_by_scenario


def parse_only_patterns(values):
    patterns = []
    for value in values or []:
        for part in str(value).split(","):
            part = part.strip()
            if part:
                patterns.append(part)
    return patterns


def scenario_item_id(rel):
    norm = str(rel).replace("\\", "/")
    if norm.startswith("scenarios/"):
        norm = norm[len("scenarios/"):]
    if norm.endswith(".yaml"):
        norm = norm[:-5]
    return "scenario:" + norm


def resolve_repo_path(raw):
    p = Path(raw)
    return p if p.is_absolute() else ROOT / p


def matches_only(patterns, item_id, aliases=None):
    if not patterns:
        return True
    values = [item_id] + [a for a in (aliases or []) if a]
    for pattern in patterns:
        for value in values:
            if fnmatch.fnmatchcase(value, pattern):
                return True
            if "*" not in pattern and "?" not in pattern and pattern in value:
                return True
            if "*" not in pattern and "?" not in pattern and fnmatch.fnmatchcase(value, "*" + pattern + "*"):
                return True
    return False


def build_plan(args, only_patterns):
    profile = args.profile
    tier = args.tier
    plan = []
    manifest_path = resolve_repo_path(args.manifest or MANIFEST_PATH)

    def add(desc):
        if matches_only(only_patterns, desc["id"], desc.get("aliases")):
            plan.append(desc)

    add({"id": "check:layout", "kind": "check", "action": "check_cmd", "payload": ["bash", "tools/verify/check-layout.sh"], "timeout": 120})
    add({"id": "check:status", "kind": "check", "action": "check_cmd", "payload": ["bash", "tools/verify/status-check.sh"], "timeout": 60})
    add({"id": "check:silent-skips", "kind": "check", "action": "check_cmd", "payload": ["bash", "tools/verify/audit-silent-skips.sh"], "timeout": 120})
    protocol_cmd = ["tools/dev/q", "test", "--offline"]
    if profile == "release":
        protocol_cmd.append("--release")
    protocol_cmd += [
        "-p", "raydo-protocol",
        "--lib",
        "--test", "golden",
        "--test", "invariants",
        "--test", "roundtrip",
        "--test", "schemas",
        "--test", "services_block",
    ]
    add({"id": "check:protocol-tests", "kind": "check", "action": "check_cmd", "payload": protocol_cmd, "timeout": 300})

    if not args.no_build:
        build_cmd = ["tools/dev/q", "build", "--offline"]
        if profile == "release":
            build_cmd.append("--release")
        if tier == 0:
            build_cmd += ["-p", "raydo-cli"]
        else:
            build_cmd += ["-p", "raydo-cli", "-p", "raydo-mcp", "-p", "raydo-art", "-p", "raydo-netd", "-p", "raydo-webview"]
        add({"id": "check:build", "kind": "check", "action": "build", "payload": build_cmd, "timeout": 900})

    mcp_cmd = ["tools/dev/q", "test", "--offline"]
    if profile == "release":
        mcp_cmd.append("--release")
    mcp_cmd += ["-p", "raydo-mcp", "--test", "docs", "--test", "guide", "--test", "documentation_args"]
    add({"id": "check:mcp-docs-tests", "kind": "check", "action": "check_cmd", "payload": mcp_cmd, "timeout": 300, "raydo_bin": True})

    services_cmd = ["tools/dev/q", "test", "--offline"]
    if profile == "release":
        services_cmd.append("--release")
    services_cmd += ["-p", "raydo-services", "--test", "modules_doc", "--test", "module_kit"]
    add({"id": "check:services-doc-tests", "kind": "check", "action": "check_cmd", "payload": services_cmd, "timeout": 300})

    add({"id": "check:scenario-app-audit", "kind": "check", "action": "audit_apps", "timeout": 60})

    if tier >= 1:
        add({"id": "check:binaries", "kind": "check", "action": "binaries", "timeout": 30})
        manifest_scenarios, pillar_map = parse_manifest(manifest_path)
        if tier == 1:
            scenario_list = manifest_scenarios
        else:
            scenario_list = scan_scenario_files(ROOT)
        for rel in scenario_list:
            add(
                {
                    "id": scenario_item_id(rel),
                    "kind": "scenario",
                    "action": "scenario",
                    "payload": (rel, pillar_map.get(rel)),
                    "aliases": [rel],
                }
            )
        add({"id": "mcp:full", "kind": "mcp_full", "action": "mcp_full", "timeout": 600})
        add({"id": "smoke:system-apps", "kind": "smoke_system_apps", "action": "smoke_system", "timeout": 360})

    if tier >= 2:
        add({"id": "rust-ignored:raydo-cli", "kind": "rust_ignored", "action": "rust_ignored", "payload": "raydo-cli", "timeout": 2400})
        add({"id": "rust-ignored:raydo-mcp", "kind": "rust_ignored", "action": "rust_ignored", "payload": "raydo-mcp", "timeout": 1200})
        add({"id": "webview:wv-settings", "kind": "webview_settings", "action": "webview_settings", "aliases": ["wv_settings", "wv_settings.rs"], "timeout": 1800})
        add({"id": "heavy:webview-heavy", "kind": "heavy_test", "action": "heavy", "payload": ("webview-heavy", "tools/art-runtime/test-webview-heavy.sh"), "timeout": 1800})
        add({"id": "heavy:s8-live", "kind": "heavy_test", "action": "heavy", "payload": ("s8-live", "tools/art-runtime/test-s8-live.sh"), "timeout": 1500})

    if args.with_install:
        add({"id": "install:smoke", "kind": "install_smoke", "action": "install_smoke", "timeout": 600})

    return plan


def build_summary(items, strict, partial, quarantine=None, interrupted=False):
    partial = bool(partial or interrupted)
    passed = sum(1 for item in items if item.get("status") == "PASS")
    pinned_failed = sum(1 for item in items if item.get("status") == "FAIL(pinned)")
    failed = sum(1 for item in items if item.get("status") == "FAIL")
    skipped = sum(1 for item in items if item.get("status") == "SKIP")
    unsupported = sum(1 for item in items if item.get("status") == "UNSUPPORTED")
    quarantined = sum(1 for item in items if item.get("status") == "QUARANTINED")
    false_pass = sum(1 for item in items if item.get("false_pass"))
    expectation_mismatch = sum(1 for item in items if item.get("expectation_error"))
    expired = len((quarantine or {}).get("expired", []))
    q_errors = len((quarantine or {}).get("errors", []))
    unexpected_unsupported = sum(
        1
        for item in items
        if item.get("status") == "UNSUPPORTED" and item.get("expected") != "unsupported"
    )
    gates = {
        "non_empty": len(items) > 0,
        "false_pass_zero": false_pass == 0,
        "expectation_mismatch_zero": expectation_mismatch == 0,
        "failed_zero": failed == 0,
        "expired_quarantine_zero": expired == 0,
        "quarantine_errors_zero": q_errors == 0,
        "unexpected_unsupported_zero": unexpected_unsupported == 0,
        "not_interrupted": not interrupted,
    }
    if strict:
        gates["strict_no_partial"] = not partial
        gates["strict_no_skipped"] = skipped == 0
    summary = {
        "total": len(items),
        "passed": passed,
        "pinned_failed": pinned_failed,
        "failed": failed,
        "skipped": skipped,
        "unsupported": unsupported,
        "quarantined": quarantined,
        "false_pass": false_pass,
        "expectation_mismatch": expectation_mismatch,
        "expired_quarantine": expired,
        "quarantine_errors": q_errors,
        "partial": bool(partial),
        "interrupted": bool(interrupted),
        "strict": bool(strict),
        "gates": gates,
        "ok": all(gates.values()),
    }
    return summary


VALID_KINDS = {
    "check",
    "scenario",
    "mcp_full",
    "smoke_system_apps",
    "rust_ignored",
    "heavy_test",
    "install_smoke",
    "webview_settings",
}
VALID_STATUSES = {"PASS", "FAIL", "FAIL(pinned)", "SKIP", "UNSUPPORTED", "QUARANTINED"}
VALID_OUTCOMES = {"pass", "fail", "skip", "unsupported", "error", "timeout"}
VALID_EXPECTED = {"pass", "fail", "unsupported"}


def is_int_value(value):
    return isinstance(value, int) and not isinstance(value, bool)


def is_number_value(value):
    return isinstance(value, (int, float)) and not isinstance(value, bool)


def validate_report(report, label):
    errors = []
    if not isinstance(report, dict):
        return [f"{label}: report is not an object"]
    if report.get("schema") != SCHEMA:
        errors.append(f"{label}: invalid schema {report.get('schema')!r}")
    provenance = report.get("provenance")
    if not isinstance(provenance, dict) or not provenance:
        errors.append(f"{label}: provenance missing or empty")
    else:
        if not isinstance(provenance.get("utc"), str):
            errors.append(f"{label}: provenance.utc must be a string")
        if not isinstance(provenance.get("git_head"), str):
            errors.append(f"{label}: provenance.git_head must be a string")
        if not isinstance(provenance.get("git_dirty"), bool):
            errors.append(f"{label}: provenance.git_dirty must be a boolean")
        if provenance.get("profile") not in ("debug", "release"):
            errors.append(f"{label}: provenance.profile invalid")
        if not is_int_value(provenance.get("tier")) or provenance.get("tier") not in (0, 1, 2):
            errors.append(f"{label}: provenance.tier invalid")
        if not isinstance(provenance.get("strict"), bool):
            errors.append(f"{label}: provenance.strict must be a boolean")
        if not isinstance(provenance.get("partial"), bool):
            errors.append(f"{label}: provenance.partial must be a boolean")
        if "interrupted" in provenance and not isinstance(
            provenance.get("interrupted"), bool
        ):
            errors.append(f"{label}: provenance.interrupted must be a boolean")
        if "interruption_reason" in provenance and provenance.get(
            "interruption_reason"
        ) is not None and not isinstance(provenance.get("interruption_reason"), str):
            errors.append(
                f"{label}: provenance.interruption_reason must be a string or null"
            )
        host = provenance.get("host")
        if not isinstance(host, dict) or not host:
            errors.append(f"{label}: provenance.host missing or empty")
        else:
            if host.get("loadavg1") is not None and not is_number_value(host.get("loadavg1")):
                errors.append(f"{label}: provenance.host.loadavg1 invalid")
            if host.get("mem_available_mib") is not None and not is_int_value(
                host.get("mem_available_mib")
            ):
                errors.append(f"{label}: provenance.host.mem_available_mib invalid")
    summary = report.get("summary")
    if not isinstance(summary, dict) or not summary:
        errors.append(f"{label}: summary missing or empty")
    else:
        for key in (
            "total",
            "passed",
            "pinned_failed",
            "failed",
            "skipped",
            "unsupported",
            "quarantined",
            "false_pass",
            "expectation_mismatch",
            "expired_quarantine",
        ):
            value = summary.get(key)
            if not is_int_value(value) or value < 0:
                errors.append(f"{label}: summary.{key} must be a non-negative integer")
        for key in ("partial", "strict", "ok"):
            if not isinstance(summary.get(key), bool):
                errors.append(f"{label}: summary.{key} must be a boolean")
        if "interrupted" in summary and not isinstance(
            summary.get("interrupted"), bool
        ):
            errors.append(f"{label}: summary.interrupted must be a boolean")
        if not isinstance(summary.get("gates"), dict):
            errors.append(f"{label}: summary.gates must be an object")
    items = report.get("items")
    if not isinstance(items, list):
        errors.append(f"{label}: items must be a list")
        items = []
    elif not items:
        errors.append(f"{label}: items is empty")
    seen = set()
    for idx, item in enumerate(items):
        where = f"{label}: items[{idx}]"
        if not isinstance(item, dict):
            errors.append(f"{where}: item is not an object")
            continue
        item_id = item.get("id")
        if not isinstance(item_id, str) or not item_id:
            errors.append(f"{where}: id must be a non-empty string")
        elif item_id in seen:
            errors.append(f"{label}: duplicate item id {item_id}")
        else:
            seen.add(item_id)
        if item.get("kind") not in VALID_KINDS:
            errors.append(f"{where}: invalid kind {item.get('kind')!r}")
        if item.get("expected") not in VALID_EXPECTED:
            errors.append(f"{where}: invalid expected {item.get('expected')!r}")
        if item.get("status") not in VALID_STATUSES:
            errors.append(f"{where}: invalid status {item.get('status')!r}")
        if item.get("outcome") not in VALID_OUTCOMES:
            errors.append(f"{where}: invalid outcome {item.get('outcome')!r}")
        if "expect_error" in item and item.get("expect_error") is not None and not isinstance(
            item.get("expect_error"), str
        ):
            errors.append(f"{where}: expect_error must be a string or null")
        if "error_code" in item and item.get("error_code") is not None and not isinstance(
            item.get("error_code"), str
        ):
            errors.append(f"{where}: error_code must be a string or null")
        if not isinstance(item.get("false_pass"), bool):
            errors.append(f"{where}: false_pass must be a boolean")
        if "expectation_error" in item and item.get(
            "expectation_error"
        ) is not None and not isinstance(item.get("expectation_error"), str):
            errors.append(f"{where}: expectation_error must be a string or null")
        if item.get("wall_ms") is not None and not is_int_value(item.get("wall_ms")):
            errors.append(f"{where}: wall_ms must be an integer or null")
        if item.get("status") == "FAIL(pinned)" and not item.get("expect_error"):
            errors.append(f"{where}: FAIL(pinned) requires expect_error")
    quarantine = report.get("quarantine")
    if quarantine is not None:
        if not isinstance(quarantine, dict):
            errors.append(f"{label}: quarantine must be an object or null")
        else:
            q_errors = quarantine.get("errors")
            if q_errors is not None and not isinstance(q_errors, list):
                errors.append(f"{label}: quarantine.errors must be a list")
            elif q_errors:
                errors.append(f"{label}: quarantine errors: {q_errors}")
    return errors


def recompute_item_counts(items):
    counts = {
        "total": 0,
        "passed": 0,
        "pinned_failed": 0,
        "failed": 0,
        "skipped": 0,
        "unsupported": 0,
        "quarantined": 0,
        "false_pass": 0,
        "expectation_mismatch": 0,
        "expired_quarantine": 0,
        "quarantine_errors": 0,
    }
    if not isinstance(items, list):
        return counts
    for item in items:
        if not isinstance(item, dict):
            continue
        counts["total"] += 1
        status = item.get("status")
        if status == "PASS":
            counts["passed"] += 1
        elif status == "FAIL(pinned)":
            counts["pinned_failed"] += 1
        elif status == "FAIL":
            counts["failed"] += 1
        elif status == "SKIP":
            counts["skipped"] += 1
        elif status == "UNSUPPORTED":
            counts["unsupported"] += 1
        elif status == "QUARANTINED":
            counts["quarantined"] += 1
        if item.get("false_pass"):
            counts["false_pass"] += 1
        expect_error = item.get("expect_error") or None
        mismatch = bool(item.get("expectation_error")) or (
            expect_error is not None and item.get("error_code") != expect_error
        )
        if mismatch:
            counts["expectation_mismatch"] += 1
    return counts


def validate_summary_counts(report, label):
    errors = []
    if not isinstance(report, dict):
        return errors
    summary = report.get("summary")
    if not isinstance(summary, dict):
        return errors
    counts = recompute_item_counts(report.get("items"))
    quarantine = report.get("quarantine")
    if isinstance(quarantine, dict):
        expired = quarantine.get("expired")
        counts["expired_quarantine"] = len(expired) if isinstance(expired, list) else 0
        q_errors = quarantine.get("errors")
        if isinstance(q_errors, list):
            counts["quarantine_errors"] = len(q_errors)
            if q_errors:
                errors.append(f"{label}: quarantine errors: {q_errors}")
    for key in (
        "total",
        "passed",
        "pinned_failed",
        "failed",
        "skipped",
        "unsupported",
        "quarantined",
        "false_pass",
        "expectation_mismatch",
        "expired_quarantine",
        "quarantine_errors",
    ):
        if key == "expired_quarantine" and not isinstance(quarantine, dict):
            continue
        reported = summary.get(key)
        if is_int_value(reported) and reported != counts[key]:
            errors.append(
                f"{label}: summary {key} mismatch: reported {reported}, recomputed {counts[key]}"
            )
    return errors


def diff_reports(base, cand, strict=False):
    validation_errors = []
    validation_errors.extend(validate_report(base, "base"))
    validation_errors.extend(validate_report(cand, "candidate"))
    validation_errors.extend(validate_summary_counts(base, "base"))
    validation_errors.extend(validate_summary_counts(cand, "candidate"))

    def collect_items(report):
        out = {}
        if isinstance(report, dict) and isinstance(report.get("items"), list):
            for item in report["items"]:
                if isinstance(item, dict) and isinstance(item.get("id"), str) and item.get("id"):
                    out.setdefault(item["id"], item)
        return out

    base_items = collect_items(base)
    cand_items = collect_items(cand)
    hard_failures = list(validation_errors)
    missing = sorted(set(base_items) - set(cand_items))
    added = sorted(set(cand_items) - set(base_items))
    for item_id in missing:
        hard_failures.append(f"missing item: {item_id}")
    transitions = []
    false_pass_ids = []
    expectation_ids = []
    for item_id in sorted(set(base_items) & set(cand_items)):
        b = base_items[item_id]
        c = cand_items[item_id]
        b_status = b.get("status")
        c_status = c.get("status")
        if b_status != c_status:
            transitions.append({"id": item_id, "from": b_status, "to": c_status})
        if b_status == "PASS" and c_status != "PASS":
            hard_failures.append(f"status regression: {item_id}: PASS -> {c_status}")
        elif b_status == "FAIL(pinned)" and c_status != "FAIL(pinned)":
            if c_status == "PASS":
                hard_failures.append(f"false pass: {item_id}: FAIL(pinned) -> PASS")
            else:
                hard_failures.append(
                    f"status regression: {item_id}: FAIL(pinned) -> {c_status}"
                )
        elif c_status in ("SKIP", "UNSUPPORTED", "QUARANTINED") and b_status != c_status:
            hard_failures.append(
                f"status regression: {item_id}: {b_status} -> {c_status}"
            )
        if (b.get("expect_error") or None) != (c.get("expect_error") or None):
            if item_id not in expectation_ids:
                expectation_ids.append(item_id)
            hard_failures.append(
                f"expectation error-code mismatch: {item_id}: baseline {b.get('expect_error')} != candidate {c.get('expect_error')}"
            )
    for item_id in added:
        c = cand_items[item_id]
        c_status = c.get("status")
        if strict and c_status in ("SKIP", "UNSUPPORTED", "QUARANTINED"):
            hard_failures.append(
                f"strict added item: {item_id}: {c_status}"
            )
        hard_failures.append(f"added item: {item_id}")
    for item_id in sorted(cand_items):
        item = cand_items[item_id]
        expected = item.get("expected")
        status = item.get("status")
        outcome = item.get("outcome")
        is_false_pass = (
            bool(item.get("false_pass"))
            or (expected != "pass" and (status == "PASS" or outcome == "pass"))
        )
        if is_false_pass:
            if item_id not in false_pass_ids:
                false_pass_ids.append(item_id)
            hard_failures.append(f"false_pass: {item_id}")
        if status == "PASS" and outcome is not None and outcome != "pass":
            hard_failures.append(
                f"contradictory status/outcome: {item_id}: status={status} outcome={outcome}"
            )
        if status == "FAIL(pinned)" and outcome in ("pass", "infra_timeout", "skip"):
            hard_failures.append(
                f"contradictory status/outcome: {item_id}: status={status} outcome={outcome}"
            )
        if status == "UNSUPPORTED" and outcome is not None and outcome != "unsupported":
            hard_failures.append(
                f"contradictory status/outcome: {item_id}: status={status} outcome={outcome}"
            )
        expect_error = item.get("expect_error") or None
        error_code = item.get("error_code")
        if expect_error is not None and error_code != expect_error:
            if item_id not in expectation_ids:
                expectation_ids.append(item_id)
            hard_failures.append(
                f"expectation error-code mismatch: {item_id}: expected {expect_error}, got {error_code}"
            )
        if item.get("expectation_error"):
            if item_id not in expectation_ids:
                expectation_ids.append(item_id)
            hard_failures.append(
                f"expectation error-code mismatch: {item_id}: {item.get('expectation_error')}"
            )
        if status == "FAIL(pinned)" and not expect_error:
            if item_id not in expectation_ids:
                expectation_ids.append(item_id)
            hard_failures.append(
                f"expectation error-code mismatch: {item_id}: FAIL(pinned) without expect_error"
            )
        if status == "FAIL":
            hard_failures.append(f"failed item: {item_id}")
    cand_summary = (
        cand.get("summary") if isinstance(cand, dict) and isinstance(cand.get("summary"), dict) else {}
    )
    cand_quarantine = (
        cand.get("quarantine")
        if isinstance(cand, dict) and isinstance(cand.get("quarantine"), dict)
        else {}
    )
    expired = cand_quarantine.get("expired") or []
    if (
        (is_int_value(cand_summary.get("expired_quarantine")) and cand_summary.get("expired_quarantine") > 0)
        or expired
    ):
        hard_failures.append(
            f"expired quarantine: {cand_summary.get('expired_quarantine') or expired}"
        )
    q_errors = cand_quarantine.get("errors") or []
    if q_errors:
        hard_failures.append(f"quarantine errors: {q_errors}")
    cand_provenance = (
        cand.get("provenance")
        if isinstance(cand, dict) and isinstance(cand.get("provenance"), dict)
        else {}
    )
    partial = bool(cand_summary.get("partial") or cand_provenance.get("partial"))
    if strict and partial:
        hard_failures.append("partial run under --strict")
    interrupted = bool(
        cand.get("interrupted")
        or cand_summary.get("interrupted")
        or cand_provenance.get("interrupted")
    )
    if interrupted:
        hard_failures.append("candidate run interrupted")
    hard_failures = sorted(set(hard_failures))
    return {
        "ok": not hard_failures,
        "hard_failures": hard_failures,
        "missing": missing,
        "added": added,
        "transitions": transitions,
        "false_pass": false_pass_ids,
        "expectation_mismatch": expectation_ids,
        "partial": partial,
        "strict": bool(strict),
        "baseline_items": len(base_items),
        "candidate_items": len(cand_items),
        "validation_errors": sorted(set(validation_errors)),
    }


def print_report_summary(report, out_path):
    s = report["summary"]
    print(
        "workability: tier=%s profile=%s ok=%s total=%s passed=%s pinned_failed=%s failed=%s skipped=%s unsupported=%s quarantined=%s false_pass=%s expectation_mismatch=%s partial=%s interrupted=%s"
        % (
            report["provenance"]["tier"],
            report["provenance"]["profile"],
            s["ok"],
            s["total"],
            s["passed"],
            s.get("pinned_failed", 0),
            s["failed"],
            s["skipped"],
            s["unsupported"],
            s["quarantined"],
            s["false_pass"],
            s["expectation_mismatch"],
            s.get("partial", False),
            s.get("interrupted", False),
        )
    )
    for item in report["items"]:
        if item["status"] not in ("PASS", "FAIL(pinned)"):
            print(
                "workability: %s %s%s"
                % (
                    item["status"],
                    item["id"],
                    (
                        f" ({item.get('error_code')})"
                        if item.get("error_code")
                        else (" (" + item.get("expectation_error") + ")" if item.get("expectation_error") else "")
                    ),
                )
            )
    if report.get("baseline_diff") is not None:
        bd = report["baseline_diff"]
        print(
            "workability: baseline_diff ok=%s hard_failures=%s"
            % (bd["ok"], len(bd["hard_failures"]))
        )
        for failure in bd["hard_failures"]:
            print("workability: baseline " + failure)
    print("workability: report " + str(out_path))


def parse_args(argv=None):
    parser = argparse.ArgumentParser(
        prog="workability",
        description="Unified tiered Raydo workability regression suite.",
    )
    parser.add_argument("--tier", type=int, choices=[0, 1, 2], default=0)
    parser.add_argument("--strict", action="store_true")
    parser.add_argument("--profile", choices=["debug", "release"], default="release")
    parser.add_argument("--baseline")
    parser.add_argument("--diff-only", nargs=2, metavar=("BASE", "CAND"))
    parser.add_argument("--only", action="append", default=[])
    parser.add_argument("--list", action="store_true")
    parser.add_argument("--no-build", action="store_true")
    parser.add_argument("--with-install", action="store_true")
    parser.add_argument("--out")
    parser.add_argument("--manifest")
    return parser.parse_args(argv)


def main(argv=None):
    global _BUDGET_DEADLINE, _INTERRUPT_RAISE
    args = parse_args(argv)
    only_patterns = parse_only_patterns(args.only)
    if args.diff_only:
        base_path = Path(args.diff_only[0])
        cand_path = Path(args.diff_only[1])
        try:
            base = json.loads(base_path.read_text(errors="replace"))
            cand = json.loads(cand_path.read_text(errors="replace"))
        except Exception as exc:
            print(f"workability: failed to read diff reports: {exc}", file=sys.stderr)
            return 2
        diff = diff_reports(base, cand, strict=args.strict)
        text = json.dumps(diff, indent=2, sort_keys=True) + "\n"
        if args.out:
            out_path = Path(args.out)
            if not out_path.is_absolute():
                out_path = ROOT / out_path
            out_path.parent.mkdir(parents=True, exist_ok=True)
            out_path.write_text(text)
        else:
            sys.stdout.write(text)
        return 0 if diff["ok"] else 1

    try:
        plan = build_plan(args, only_patterns)
    except ValueError as exc:
        print(f"workability: {exc}", file=sys.stderr)
        return 2
    if args.list:
        for desc in plan:
            print(desc["id"])
        return 0

    baseline_path = None
    baseline_sha = None
    baseline_report = None
    if args.baseline:
        baseline_path = Path(args.baseline)
        if not baseline_path.is_absolute():
            baseline_path = ROOT / baseline_path
        if not baseline_path.is_file():
            print(f"workability: baseline not found: {baseline_path}", file=sys.stderr)
            return 2
        try:
            baseline_report = json.loads(baseline_path.read_text(errors="replace"))
        except Exception as exc:
            print(f"workability: failed to parse baseline {baseline_path}: {exc}", file=sys.stderr)
            return 2
        baseline_sha = sha256_file(baseline_path)

    stamp = stamp_now()
    work_root = ROOT / ".cache" / "verify" / stamp
    if work_root.exists():
        work_root = ROOT / ".cache" / "verify" / f"{stamp}-{os.getpid()}"
    logs_dir = work_root / "logs"
    artifacts_dir = work_root / "artifacts"
    logs_dir.mkdir(parents=True, exist_ok=True)
    artifacts_dir.mkdir(parents=True, exist_ok=True)

    target = target_root(ROOT)
    profile = args.profile
    env = base_env(ROOT, target, profile)
    partial = bool(only_patterns)
    if args.out:
        out_path = Path(args.out)
        if not out_path.is_absolute():
            out_path = ROOT / out_path
    else:
        out_path = ROOT / ".cache" / "verify" / f"workability-{stamp}.json"

    ctx = {
        "target": target,
        "profile": profile,
        "env": env,
        "raydo": target / profile / "raydo",
        "logs": logs_dir,
        "artifacts": artifacts_dir,
        "work_root": work_root,
        "caps": None,
        "scenario_timeout": 300,
        "mcp_timeout": 600,
        "smoke_timeout": 360,
        "rust_timeout": 2400,
        "heavy_timeout": 1800,
        "webview_timeout": 1800,
    }
    budget_raw = os.environ.get("RAYDO_WORKABILITY_BUDGET_S")
    if budget_raw:
        try:
            budget_s = float(budget_raw)
        except ValueError:
            print(
                f"workability: invalid RAYDO_WORKABILITY_BUDGET_S: {budget_raw!r}",
                file=sys.stderr,
            )
            return 2
        if budget_s <= 0:
            print(
                f"workability: invalid RAYDO_WORKABILITY_BUDGET_S: {budget_raw!r}",
                file=sys.stderr,
            )
            return 2
        _BUDGET_DEADLINE = time.monotonic() + budget_s
    signal.signal(signal.SIGTERM, _signal_handler)
    signal.signal(signal.SIGINT, _signal_handler)
    started_utc = utc_now()
    items = []
    total = len(plan)
    interrupted = False
    interruption_reason = None
    current_desc = None
    try:
        for idx, desc in enumerate(plan, 1):
            current_desc = desc
            print(f"workability: [{idx}/{total}] {desc['id']}", file=sys.stderr, flush=True)
            action = desc["action"]
            if action == "check_cmd":
                check_env = env
                if desc.get("raydo_bin"):
                    check_env = env.copy()
                    check_env["RAYDO_BIN"] = str(ctx["raydo"])
                items.append(
                    run_check_command_item(
                        desc["id"], desc["payload"], ctx, desc.get("timeout"), env=check_env
                    )
                )
            elif action == "audit_apps":
                items.append(run_audit_apps_item(ctx))
            elif action == "binaries":
                items.append(run_binaries_item(ctx))
            elif action == "build":
                items.append(
                    run_check_command_item(
                        desc["id"],
                        desc["payload"],
                        ctx,
                        desc.get("timeout"),
                        error_code="BUILD_FAILED",
                    )
                )
            elif action == "scenario":
                rel, pillar = desc["payload"]
                items.append(run_scenario_item(rel, pillar, ctx))
            elif action == "mcp_full":
                items.append(run_mcp_full_item(ctx))
            elif action == "smoke_system":
                items.append(run_smoke_system_item(ctx))
            elif action == "rust_ignored":
                items.append(
                    run_rust_ignored_item(desc["payload"], ctx, desc.get("timeout"))
                )
            elif action == "webview_settings":
                items.append(run_webview_settings_item(ctx))
            elif action == "heavy":
                name, script = desc["payload"]
                items.append(run_heavy_item(name, script, ctx))
            elif action == "install_smoke":
                items.append(run_install_smoke_item(ctx))
            else:
                item = base_item(desc["id"], desc["kind"])
                item["outcome"] = "error"
                item["error_code"] = "UNKNOWN_ACTION"
                items.append(item)
            current_desc = None
    except WorkabilityInterrupted as exc:
        _INTERRUPT_RAISE = False
        interrupted = True
        interruption_reason = exc.reason
        if current_desc is not None and (
            not items or items[-1].get("id") != current_desc["id"]
        ):
            item = base_item(current_desc["id"], current_desc["kind"])
            item["outcome"] = "timeout" if exc.reason == "budget" else "error"
            item["error_code"] = "INTERRUPTED"
            items.append(item)
        print(
            f"workability: interrupted ({exc.reason})",
            file=sys.stderr,
            flush=True,
        )

    if interrupted:
        partial = True
    quarantine = load_quarantine(QUARANTINE_PATH)
    if not interrupted:
        apply_quarantine(items, quarantine)
    summary = build_summary(
        items, args.strict, partial, quarantine, interrupted=interrupted
    )
    git = git_info(ROOT)
    manifest_path = resolve_repo_path(args.manifest or MANIFEST_PATH)
    provenance = {
        "utc": started_utc,
        "git_head": git["git_head"],
        "git_status_porcelain_sha256": git["git_status_porcelain_sha256"],
        "git_dirty": git["git_dirty"],
        "profile": profile,
        "tier": args.tier,
        "strict": bool(args.strict),
        "partial": partial,
        "interrupted": bool(interrupted),
        "interruption_reason": interruption_reason,
        "only": ",".join(only_patterns) if only_patterns else None,
        "with_install": bool(args.with_install),
        "no_build": bool(args.no_build),
        "manifest_sha256": sha256_file(manifest_path),
        "quarantine_sha256": sha256_file(QUARANTINE_PATH),
        "baseline": rel_path(baseline_path, ROOT) if baseline_path else None,
        "baseline_sha256": baseline_sha,
        "host": host_info(),
        "binaries": binaries_provenance(ROOT, target, profile),
    }
    report = {
        "schema": SCHEMA,
        "provenance": provenance,
        "summary": summary,
        "items": items,
        "quarantine": quarantine_report(quarantine),
        "baseline_diff": None,
    }
    if baseline_report is not None:
        diff = diff_reports(baseline_report, report, strict=args.strict)
        report["baseline_diff"] = diff
        report["summary"]["gates"]["baseline_diff_ok"] = diff["ok"]
        report["summary"]["ok"] = all(report["summary"]["gates"].values())
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
    print_report_summary(report, out_path)
    return 0 if report["summary"]["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
