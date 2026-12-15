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
import subprocess
import sys
import time
from pathlib import Path

SCHEMA = "acos.workability.v1"
ROOT = Path(__file__).resolve().parents[2]
MANIFEST_PATH = ROOT / "tools" / "verify" / "suites" / "tier1-workability.yaml"
QUARANTINE_PATH = ROOT / "tools" / "verify" / "quarantine.yaml"
REQUIRED_BINARIES = ("acos", "acos-art", "acos-mcp", "acos-netd", "acos-webview")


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
    env["CARGO_TARGET_DIR"] = str(target_dir or target_root(root))
    env.setdefault("ACOS_BIN", str(Path(env["CARGO_TARGET_DIR"]) / profile / "acos"))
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


def scan_scenario_files(root=ROOT):
    root = Path(root)
    files = []
    base = root / "scenarios"
    if not base.is_dir():
        return files
    for p in sorted(base.rglob("*.yaml")):
        try:
            text = p.read_text(errors="replace")
        except OSError:
            continue
        if re.search(r"(?m)^steps:\s*$", text):
            files.append(str(p.relative_to(root)))
    return files


def audit_scenario_apps(root=ROOT):
    root = Path(root).resolve()
    total = 0
    absolute = 0
    relative = 0
    errors = []
    for rel in scan_scenario_files(root):
        scenario = root / rel
        text = scenario.read_text(errors="replace")
        m = re.search(r"(?m)^app:\s*(.*)$", text)
        if not m or not m.group(1).strip():
            errors.append({"scenario": rel, "app": None, "error": "missing top-level app"})
            continue
        raw = m.group(1).strip()
        if len(raw) >= 2 and raw[0] in ("'", '"') and raw[-1] == raw[0]:
            raw = raw[1:-1]
        if not raw:
            errors.append({"scenario": rel, "app": raw, "error": "empty top-level app"})
            continue
        total += 1
        if os.path.isabs(raw):
            absolute += 1
            if not os.path.exists(raw):
                errors.append(
                    {"scenario": rel, "app": raw, "error": "absolute app path does not exist"}
                )
            continue
        relative += 1
        scenario_dir = os.path.dirname(str(scenario))
        candidates = []
        for base in (scenario_dir, str(root)):
            cand = os.path.normpath(os.path.join(base, raw))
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
    return {
        "total_scenarios": total,
        "relative_apps": relative,
        "absolute_apps": absolute,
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
    text = path.read_text(errors="replace")
    raw_entries = []
    in_entries = False
    current = None
    for raw_line in text.splitlines():
        line = raw_line.rstrip()
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        if re.match(r"^entries:\s*", line):
            in_entries = True
            rest = line.split(":", 1)[1].strip()
            if rest == "[]" or rest == "":
                if rest == "[]":
                    in_entries = False
                continue
            current = {}
            parsed = parse_inline_mapping(rest)
            if parsed is not None:
                raw_entries.append(parsed)
                current = None
            in_entries = False
            continue
        if not in_entries:
            continue
        if re.match(r"^[A-Za-z0-9_-]+:", line):
            in_entries = False
            current = None
            continue
        if re.match(r"^\s*-\s*", line):
            item_text = re.sub(r"^\s*-\s*", "", line, count=1).strip()
            if item_text.startswith("{") and item_text.endswith("}"):
                parsed = parse_inline_mapping(item_text)
                if parsed is not None:
                    raw_entries.append(parsed)
                current = None
                continue
            current = {}
            raw_entries.append(current)
            if item_text and ":" in item_text:
                k, v = item_text.split(":", 1)
                current[k.strip()] = v.strip().strip("'\"")
            continue
        if current is not None and re.match(r"^\s+[A-Za-z0-9_-]+:", line):
            k, v = stripped.split(":", 1)
            current[k.strip()] = v.strip().strip("'\"")
    info["entries"] = len(raw_entries)
    for entry in raw_entries:
        if not isinstance(entry, dict):
            info["errors"].append(f"invalid quarantine entry: {entry!r}")
            continue
        eid = str(entry.get("id") or "").strip()
        expires_raw = str(entry.get("expires") or "").strip()
        if not eid:
            info["errors"].append("quarantine entry missing id")
            continue
        if not expires_raw:
            info["errors"].append(f"{eid}: missing expires")
            continue
        try:
            expires = datetime.date.fromisoformat(expires_raw)
        except ValueError:
            info["errors"].append(f"{eid}: invalid expires date {expires_raw!r}")
            continue
        parsed_entry = {
            "id": eid,
            "reason": str(entry.get("reason") or ""),
            "owner": str(entry.get("owner") or ""),
            "expires": expires_raw,
            "_expires_date": expires,
        }
        if expires < today:
            info["expired"].append(eid)
        else:
            info["active"].append(eid)
            info["_parsed"].append(parsed_entry)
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
            if item_id == pattern or fnmatch.fnmatchcase(item_id, pattern):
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
    m = re.search(r"(?m)^%s:\s*(.*?)\s*$" % re.escape(name), text)
    if not m:
        return None
    return m.group(1).strip()


def parse_scenario_meta(path, rel=None):
    path = Path(path)
    if not path.is_absolute():
        path = ROOT / path
    rel = rel or rel_path(path)
    text = path.read_text(errors="replace")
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
    m = re.search(r"(?m)^expect_error:\s*\{([^}]*)\}\s*$", text)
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
            m = re.search(r"(?m)^expect_error:\s*(\S+)\s*$", text)
            if m:
                parsed["code"] = m.group(1).strip().strip("'\"")
    if parsed.get("code"):
        expect_error = parsed["code"]
    needs = []
    m = re.search(r"(?m)^needs_env:\s*\[(.*?)\]\s*$", text)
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


def classify_scenario_expected(expected, expect_error_code, outcome, error_code):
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
            if outcome in ("fail", "timeout", "unsupported", "error") and error_code == expect_error_code:
                return "FAIL(pinned)", False, None
            return (
                "FAIL",
                False,
                f"expected error code {expect_error_code}, got {error_code}",
            )
        if outcome == "unsupported":
            return "UNSUPPORTED", False, None
        if outcome in ("fail", "timeout"):
            return "FAIL(pinned)", False, None
        return "FAIL", False, None
    if expected == "unsupported":
        if outcome == "unsupported":
            if expect_error_code and error_code and error_code != expect_error_code:
                return (
                    "FAIL",
                    False,
                    f"expected error code {expect_error_code}, got {error_code}",
                )
            return "UNSUPPORTED", False, None
        return "FAIL", False, f"expected unsupported, got {outcome}"
    return "FAIL", False, f"unknown expectation {expected!r}"


def run_command(cmd, cwd, env, log_path, timeout=None):
    log_path = Path(log_path)
    log_path.parent.mkdir(parents=True, exist_ok=True)
    t0 = time.perf_counter()
    stdout = ""
    stderr = ""
    rc = None
    timed_out = False
    spawn_error = None
    try:
        proc = subprocess.run(
            [str(c) for c in cmd],
            cwd=str(cwd),
            env=env,
            capture_output=True,
            text=True,
            errors="replace",
            timeout=timeout,
        )
        rc = proc.returncode
        stdout = proc.stdout or ""
        stderr = proc.stderr or ""
    except subprocess.TimeoutExpired as exc:
        timed_out = True
        rc = 124
        out = exc.stdout or ""
        err = exc.stderr or ""
        stdout = out.decode(errors="replace") if isinstance(out, bytes) else str(out)
        stderr = err.decode(errors="replace") if isinstance(err, bytes) else str(err)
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
    m = re.search(r"(?m)^q: log\s+(.+?)\s*$", stdout or "")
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


def extract_scenario_error(doc):
    verdict = (doc.get("result") or {}).get("verdict") or {}
    failure = verdict.get("failure") or {}
    err = doc.get("error") or failure.get("error") or {}
    if not isinstance(err, dict):
        err = {}
    code = err.get("code") or failure.get("code")
    if not code:
        details = err.get("details")
        if isinstance(details, dict):
            code = details.get("art_code")
    message = err.get("message") or failure.get("message")
    return code, message


def doctor_capabilities(acos_bin, root, env):
    caps = {}
    try:
        proc = subprocess.run(
            [str(acos_bin), "doctor", "--json"],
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
            ctx["caps"] = doctor_capabilities(ctx["acos"], ROOT, ctx["env"])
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
        str(ctx["acos"]),
        "verify",
        rel,
        "--json",
        "--artifacts",
        str(adir),
        "--engine",
        "art",
    ]
    log_path = ctx["logs"] / ("scenario-" + safe + ".log")
    res = run_command(cmd, ROOT, ctx["env"], log_path, timeout=ctx["scenario_timeout"])
    item["wall_ms"] = res["wall_ms"]
    item["log"] = res["log"]
    if res.get("timed_out"):
        outcome = "timeout"
        code = "TIMEOUT"
        message = f"scenario exceeded timeout {ctx['scenario_timeout']}s"
        rc = res.get("rc")
    elif res.get("spawn_error"):
        outcome = "error"
        code = "COMMAND_ERROR"
        message = res.get("spawn_error")
        rc = res.get("rc")
    else:
        rc = res.get("rc")
        doc = parse_scenario_doc(res.get("stdout"))
        if doc is None:
            outcome = "error"
            code = "INTERNAL"
            message = f"no JSON envelope (rc={rc})"
        else:
            status_raw = doc.get("status") or (doc.get("result") or {}).get("verdict") or {}
            if isinstance(status_raw, dict):
                status_raw = status_raw.get("verdict")
            code, message = extract_scenario_error(doc)
            if status_raw == "pass":
                outcome = "pass"
                code = None
            elif status_raw == "fail":
                outcome = "fail"
            elif status_raw == "timeout":
                outcome = "timeout"
            elif status_raw == "unsupported":
                outcome = "unsupported"
            else:
                outcome = "error"
                code = code or "INTERNAL"
    item["outcome"] = outcome
    item["error_code"] = code
    status, false_pass, expectation_error = classify_scenario_expected(
        meta["expected"], meta["expect_error"], outcome, code
    )
    item["status"] = status
    item["false_pass"] = false_pass
    item["expectation_error"] = expectation_error
    item["detail"]["rc"] = rc
    item["detail"]["error_message"] = message
    return item


def run_check_command_item(item_id, cmd, ctx, timeout, error_code="CHECK_FAILED", env=None):
    item = base_item(item_id, "check")
    log_path = ctx["logs"] / (re.sub(r"[^A-Za-z0-9_.-]+", "-", item_id) + ".log")
    res = run_command(cmd, ROOT, env or ctx["env"], log_path, timeout=timeout)
    outcome, code = outcome_from_command(res, error_code)
    item["outcome"] = outcome
    item["error_code"] = code
    item["status"] = "PASS" if outcome == "pass" else "FAIL"
    item["wall_ms"] = res["wall_ms"]
    item["log"] = res["log"]
    item["detail"] = {
        "rc": res.get("rc"),
        "q_log": q_log_from_stdout(res.get("stdout")),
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
    env["ACOS_ALLOWED_ROOTS"] = str(ROOT)
    env["ACOS_ARTIFACTS_DIR"] = str(ctx["work_root"] / "mcp-artifacts-dir")
    cmd = [
        sys.executable,
        str(ROOT / "tools" / "release" / "mcp_smoke.py"),
        "--mode",
        "full",
        "--mcp-bin",
        str(ctx["target"] / ctx["profile"] / "acos-mcp"),
        "--apk",
        str(ROOT / "fixtures" / "build" / "apps" / "counter.apk"),
        "--text-apk",
        str(ROOT / "fixtures" / "build" / "apps" / "text-input.apk"),
        "--dex",
        str(ROOT / "fixtures" / "build" / "dexprogs" / "01_hello" / "classes.dex"),
        "--scenario",
        "scenarios/v2-art-counter.yaml",
        "--artifacts",
        str(artifacts),
        "--timeout",
        "240",
    ]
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


def run_rust_ignored_item(crate, ctx):
    item_id = "rust-ignored:" + crate
    item = base_item(item_id, "rust_ignored")
    cmd = ["tools/dev/q", "test", "--offline"]
    if ctx["profile"] == "release":
        cmd.append("--release")
    cmd += ["-p", crate, "--", "--ignored", "--test-threads=1"]
    env = ctx["env"].copy()
    env["ACOS_BIN"] = str(ctx["target"] / ctx["profile"] / "acos")
    env["ACOS_ART_BIN"] = str(ctx["target"] / ctx["profile"] / "acos-art")
    log_path = ctx["logs"] / (re.sub(r"[^A-Za-z0-9_.-]+", "-", item_id) + ".log")
    res = run_command(cmd, ROOT, env, log_path, timeout=ctx["rust_timeout"])
    outcome, code = outcome_from_command(res, "RUST_IGNORED_FAILED")
    item["outcome"] = outcome
    item["error_code"] = code
    item["status"] = "PASS" if outcome == "pass" else "FAIL"
    item["wall_ms"] = res["wall_ms"]
    item["log"] = res["log"]
    item["detail"] = {
        "crate": crate,
        "rc": res.get("rc"),
        "q_log": q_log_from_stdout(res.get("stdout")),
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
        "ACOS_HOME",
        "ACOS_BIN",
        "ACOS_SESSION_DAEMON",
        "ACOS_SESSION_SOCKET",
        "ACOS_RUNTIME_DIR",
        "ACOS_LAUNCHER_APK",
        "ACOS_SETTINGS_APK",
        "ACOS_PERMISSION_CONTROLLER_APK",
        "ACOS_SYSTEMUI_APK",
        "ACOS_ALLOWED_ROOTS",
    ):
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
        res = subprocess.run(
            install_cmd,
            cwd=str(ROOT),
            env=ctx["env"],
            capture_output=True,
            text=True,
            errors="replace",
            timeout=300,
        )
        logs.append("=== install ===\n" + (res.stdout or "") + (res.stderr or ""))
        steps.append({"step": "install", "rc": res.returncode})
        if res.returncode != 0:
            ok = False
            error_code = "INSTALL_FAILED"
        installed = prefix / "bin" / "acos"
        if ok:
            res = subprocess.run(
                [str(installed), "--version"],
                cwd="/tmp",
                env=env_clean,
                capture_output=True,
                text=True,
                errors="replace",
                timeout=60,
            )
            logs.append("=== version ===\n" + (res.stdout or "") + (res.stderr or ""))
            steps.append({"step": "version", "rc": res.returncode})
            if res.returncode != 0:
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
            res = subprocess.run(
                verify_cmd,
                cwd="/tmp",
                env=env_clean,
                capture_output=True,
                text=True,
                errors="replace",
                timeout=ctx["scenario_timeout"],
            )
            logs.append("=== verify ===\n" + (res.stdout or "") + (res.stderr or ""))
            doc = parse_scenario_doc(res.stdout)
            status = (doc or {}).get("status")
            steps.append(
                {
                    "step": "verify",
                    "rc": res.returncode,
                    "status": status,
                    "code": extract_scenario_error(doc)[0] if doc else None,
                }
            )
            if res.returncode != 0 or status != "pass":
                ok = False
                error_code = "INSTALLED_VERIFY_FAILED"
    except subprocess.TimeoutExpired:
        ok = False
        error_code = "TIMEOUT"
        steps.append({"step": "timeout"})
        logs.append("=== timeout ===")
    except OSError as exc:
        ok = False
        error_code = "COMMAND_ERROR"
        steps.append({"step": "spawn_error", "error": str(exc)})
        logs.append("=== spawn_error ===\n" + str(exc))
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
    if path.suffix == ".json":
        data = json.loads(path.read_text(errors="replace"))
        entries = data.get("scenarios", []) if isinstance(data, dict) else data
        for entry in entries:
            if isinstance(entry, str):
                scenarios.append(entry)
            elif isinstance(entry, dict):
                val = entry.get("scenario") or entry.get("path") or entry.get("id")
                if val:
                    scenarios.append(val)
                    if entry.get("pillar"):
                        pillar_by_scenario[val] = entry["pillar"]
        pillars = data.get("pillars", {}) if isinstance(data, dict) else {}
        if isinstance(pillars, dict):
            for pillar, entries in pillars.items():
                if isinstance(entries, list):
                    for entry in entries:
                        if isinstance(entry, str) and entry not in pillar_by_scenario:
                            pillar_by_scenario[entry] = pillar
        return scenarios, pillar_by_scenario
    text = path.read_text(errors="replace")
    mode = None
    current_pillar = None
    for raw_line in text.splitlines():
        line = raw_line.rstrip()
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        if re.match(r"^scenarios:\s*$", line):
            mode = "scenarios"
            continue
        if re.match(r"^pillars:\s*$", line):
            mode = "pillars"
            current_pillar = None
            continue
        if re.match(r"^[A-Za-z0-9_-]+:", line):
            mode = None
            current_pillar = None
            continue
        if mode == "scenarios":
            m = re.match(r"^\s*-\s*(.+?)\s*$", line)
            if m:
                val = m.group(1).strip().strip("'\"")
                if val:
                    scenarios.append(val)
        elif mode == "pillars":
            m = re.match(r"^\s{2}([A-Za-z0-9_-]+):\s*$", line)
            if m:
                current_pillar = m.group(1)
                continue
            m = re.match(r"^\s+-\s*(.+?)\s*$", line)
            if m and current_pillar:
                val = m.group(1).strip().strip("'\"")
                if val and val not in pillar_by_scenario:
                    pillar_by_scenario[val] = current_pillar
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

    def add(desc):
        if matches_only(only_patterns, desc["id"], desc.get("aliases")):
            plan.append(desc)

    add({"id": "check:layout", "kind": "check", "action": "check_cmd", "payload": ["bash", "tools/verify/check-layout.sh"], "timeout": 120})
    add({"id": "check:status", "kind": "check", "action": "check_cmd", "payload": ["bash", "tools/verify/status-check.sh"], "timeout": 60})
    add({"id": "check:silent-skips", "kind": "check", "action": "check_cmd", "payload": ["bash", "tools/verify/audit-silent-skips.sh"], "timeout": 120})
    protocol_cmd = ["tools/dev/q", "test", "--offline"]
    if profile == "release":
        protocol_cmd.append("--release")
    protocol_cmd += ["-p", "acos-protocol"]
    add({"id": "check:protocol-tests", "kind": "check", "action": "check_cmd", "payload": protocol_cmd, "timeout": 300, "allow_art_skip": True})

    mcp_cmd = ["tools/dev/q", "test", "--offline"]
    if profile == "release":
        mcp_cmd.append("--release")
    mcp_cmd += ["-p", "acos-mcp", "--test", "docs", "--test", "guide", "--test", "documentation_args"]
    add({"id": "check:mcp-docs-tests", "kind": "check", "action": "check_cmd", "payload": mcp_cmd, "timeout": 300, "acos_bin": True})

    services_cmd = ["tools/dev/q", "test", "--offline"]
    if profile == "release":
        services_cmd.append("--release")
    services_cmd += ["-p", "acos-services", "--test", "modules_doc", "--test", "module_kit"]
    add({"id": "check:services-doc-tests", "kind": "check", "action": "check_cmd", "payload": services_cmd, "timeout": 300})

    add({"id": "check:scenario-app-audit", "kind": "check", "action": "audit_apps", "timeout": 60})

    if tier >= 1:
        if not args.no_build:
            build_cmd = ["tools/dev/q", "build", "--offline"]
            if profile == "release":
                build_cmd.append("--release")
            build_cmd += ["-p", "acos-cli", "-p", "acos-mcp", "-p", "acos-art", "-p", "acos-netd", "-p", "acos-webview"]
            add({"id": "check:build", "kind": "check", "action": "build", "payload": build_cmd, "timeout": 900})
        add({"id": "check:binaries", "kind": "check", "action": "binaries", "timeout": 30})
        if tier == 1:
            manifest_scenarios, pillar_map = parse_manifest(resolve_repo_path(args.manifest))
            for rel in manifest_scenarios:
                add(
                    {
                        "id": scenario_item_id(rel),
                        "kind": "scenario",
                        "action": "scenario",
                        "payload": (rel, pillar_map.get(rel)),
                        "aliases": [rel],
                    }
                )
        else:
            pillar_map = {}
            if args.manifest:
                try:
                    manifest_scenarios, pillar_map = parse_manifest(resolve_repo_path(args.manifest))
                except ValueError:
                    manifest_scenarios = []
                del manifest_scenarios
            for rel in scan_scenario_files(ROOT):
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
        add({"id": "rust-ignored:acos-cli", "kind": "rust_ignored", "action": "rust_ignored", "payload": "acos-cli", "timeout": 2400})
        add({"id": "rust-ignored:acos-mcp", "kind": "rust_ignored", "action": "rust_ignored", "payload": "acos-mcp", "timeout": 1200})
        add({"id": "heavy:webview-heavy", "kind": "heavy_test", "action": "heavy", "payload": ("webview-heavy", "tools/art-runtime/test-webview-heavy.sh"), "timeout": 1800})
        add({"id": "heavy:s8-live", "kind": "heavy_test", "action": "heavy", "payload": ("s8-live", "tools/art-runtime/test-s8-live.sh"), "timeout": 1500})

    if args.with_install:
        add({"id": "install:smoke", "kind": "install_smoke", "action": "install_smoke", "timeout": 600})

    return plan


def build_summary(items, strict, partial, quarantine=None):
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
        "strict": bool(strict),
        "gates": gates,
        "ok": all(gates.values()),
    }
    return summary


def diff_reports(base, cand, strict=False):
    base_items = {}
    for item in base.get("items") or []:
        if isinstance(item, dict) and item.get("id"):
            base_items[str(item["id"])] = item
    cand_items = {}
    for item in cand.get("items") or []:
        if isinstance(item, dict) and item.get("id"):
            cand_items[str(item["id"])] = item
    hard_failures = []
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
        if b_status == "PASS" and c_status in ("FAIL", "SKIP", "UNSUPPORTED", "QUARANTINED"):
            hard_failures.append(f"status regression: {item_id}: PASS -> {c_status}")
        if b_status == "FAIL(pinned)" and c_status == "PASS":
            hard_failures.append(f"false pass: {item_id}: FAIL(pinned) -> PASS")
        if b_status == "FAIL(pinned)" and c_status in ("FAIL", "SKIP", "UNSUPPORTED", "QUARANTINED"):
            hard_failures.append(f"status regression: {item_id}: FAIL(pinned) -> {c_status}")
        if c.get("expectation_error"):
            expectation_ids.append(item_id)
            hard_failures.append(f"expectation error-code mismatch: {item_id}: {c.get('expectation_error')}")
        if (b.get("expect_error") or None) != (c.get("expect_error") or None):
            if item_id not in expectation_ids:
                expectation_ids.append(item_id)
            hard_failures.append(
                f"expectation error-code mismatch: {item_id}: baseline {b.get('expect_error')} != candidate {c.get('expect_error')}"
            )
    for item_id in sorted(cand_items):
        item = cand_items[item_id]
        if item.get("false_pass"):
            if item_id not in false_pass_ids:
                false_pass_ids.append(item_id)
            hard_failures.append(f"false_pass: {item_id}")
        if item.get("status") == "FAIL" and item_id not in missing:
            hard_failures.append(f"failed item: {item_id}")
    cand_summary = cand.get("summary") or {}
    if int(cand_summary.get("false_pass") or 0) > 0 and not false_pass_ids:
        hard_failures.append(
            f"false_pass: summary reports {cand_summary.get('false_pass')}"
        )
    if int(cand_summary.get("expectation_mismatch") or 0) > 0 and not expectation_ids:
        hard_failures.append(
            f"expectation error-code mismatch: summary reports {cand_summary.get('expectation_mismatch')}"
        )
    cand_quarantine = cand.get("quarantine") or {}
    expired = cand_quarantine.get("expired") or []
    if int(cand_summary.get("expired_quarantine") or 0) > 0 or expired:
        hard_failures.append(
            f"expired quarantine: {cand_summary.get('expired_quarantine') or expired}"
        )
    cand_provenance = cand.get("provenance") or {}
    partial = bool(cand_summary.get("partial") or cand_provenance.get("partial"))
    if strict and partial:
        hard_failures.append("partial run under --strict")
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
    }


def print_report_summary(report, out_path):
    s = report["summary"]
    print(
        "workability: tier=%s profile=%s ok=%s total=%s passed=%s pinned_failed=%s failed=%s skipped=%s unsupported=%s quarantined=%s false_pass=%s expectation_mismatch=%s"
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
        description="Unified tiered ACOS workability regression suite.",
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
    parser.add_argument("--manifest", default=str(MANIFEST_PATH))
    return parser.parse_args(argv)


def main(argv=None):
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
        "acos": target / profile / "acos",
        "logs": logs_dir,
        "artifacts": artifacts_dir,
        "work_root": work_root,
        "caps": None,
        "scenario_timeout": 300,
        "mcp_timeout": 600,
        "smoke_timeout": 360,
        "rust_timeout": 2400,
        "heavy_timeout": 1800,
    }
    started_utc = utc_now()
    items = []
    total = len(plan)
    for idx, desc in enumerate(plan, 1):
        print(f"workability: [{idx}/{total}] {desc['id']}", file=sys.stderr, flush=True)
        action = desc["action"]
        if action == "check_cmd":
            check_env = env
            if desc.get("acos_bin") or desc.get("allow_art_skip"):
                check_env = env.copy()
                if desc.get("acos_bin"):
                    check_env["ACOS_BIN"] = str(ctx["acos"])
                if desc.get("allow_art_skip"):
                    check_env["ACOS_ALLOW_ART_SKIP"] = "1"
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
            items.append(run_rust_ignored_item(desc["payload"], ctx))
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

    quarantine = load_quarantine(QUARANTINE_PATH)
    apply_quarantine(items, quarantine)
    summary = build_summary(items, args.strict, partial, quarantine)
    git = git_info(ROOT)
    manifest_path = resolve_repo_path(args.manifest)
    provenance = {
        "utc": started_utc,
        "git_head": git["git_head"],
        "git_status_porcelain_sha256": git["git_status_porcelain_sha256"],
        "git_dirty": git["git_dirty"],
        "profile": profile,
        "tier": args.tier,
        "strict": bool(args.strict),
        "partial": partial,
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
