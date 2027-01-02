#!/usr/bin/env python3
import argparse
import hashlib
import json
import os
import random
import re
import shutil
import subprocess
import sys
import urllib.parse
import urllib.request
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
INDEX_URL = "https://f-droid.org/repo/index-v2.json"
REPO_URL = "https://f-droid.org/repo"
SEED = 20261225
CUTOFF_MS = 1735084800000
MAX_APK_BYTES = 150_000_000


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def find_aapt2():
    sdk = os.environ.get("ANDROID_SDK_ROOT") or os.environ.get("ANDROID_HOME")
    roots = [Path(sdk)] if sdk else []
    roots.append(Path.home() / "Android/Sdk")
    candidates = []
    for root in roots:
        candidates.extend(root.glob("build-tools/*/aapt2"))
    return str(sorted(candidates)[-1]) if candidates else None


def package_from_url(url):
    name = Path(urllib.parse.urlparse(url).path).name
    match = re.match(r"^(.*)_\d+\.apk$", name)
    return match.group(1) if match else name[:-4] if name.endswith(".apk") else ""


def old_packages(manifest):
    result = set()
    lines = Path(manifest).read_text().splitlines()
    for line in lines[1:]:
        parts = line.split("\t")
        if len(parts) < 3:
            continue
        if parts[2].startswith("http"):
            pkg = package_from_url(parts[2])
            if pkg:
                result.add(pkg)
    return result


def localized(value, key="en-US"):
    if isinstance(value, str):
        return value
    if not isinstance(value, dict):
        return ""
    for lang in (key, "en", "en-GB"):
        if isinstance(value.get(lang), str) and value[lang].strip():
            return value[lang]
    for text in value.values():
        if isinstance(text, str) and text.strip():
            return text
    return ""


def suggested_version(entry):
    preferred = entry.get("metadata", {}).get("preferredSigner")
    versions = list(entry.get("versions", {}).values())
    if not versions:
        return None
    matching = [
        v for v in versions
        if not preferred
        or preferred in ((v.get("manifest") or {}).get("signer") or {}).get("sha256", [])
    ]
    if matching:
        versions = matching
    stable = [v for v in versions if not v.get("releaseChannels")]
    if stable:
        versions = stable
    return max(
        versions,
        key=lambda v: (
            int((v.get("manifest") or {}).get("versionCode") or 0),
            int(v.get("added") or 0),
        ),
    )


def is_arm_only(version, require_arm64=False):
    native = (version.get("manifest") or {}).get("nativecode") or []
    if require_arm64:
        return "arm64-v8a" in native and "x86_64" not in native
    return bool(native) and "x86_64" not in native


def launch_activity(aapt2, apk):
    if not aapt2:
        return None, "aapt2 not found"
    try:
        proc = subprocess.run(
            [aapt2, "dump", "badging", str(apk)],
            capture_output=True, text=True, timeout=60,
        )
    except (OSError, subprocess.SubprocessError) as exc:
        return None, "aapt2 failed: %s" % exc
    for line in (proc.stdout or "").splitlines():
        if line.startswith("launchable-activity: name='"):
            return line.split("'", 2)[1], None
    return None, "no launcher activity"


def detect_framework(apk):
    try:
        with zipfile.ZipFile(apk) as zf:
            names = zf.namelist()
            joined = "\n".join(names)
            if "assets/flutter_assets/" in joined or "libflutter.so" in joined:
                return "Flutter"
            if ("libhermes" in joined or "libreactnativejni" in joined
                    or "assets/index.android.bundle" in joined):
                return "React Native"
            game_markers = (
                "libunity.so", "libUE4.so", "libUnreal.so", "libgodot_android.so",
                "libcocos2d", "assets/bin/Data/",
            )
            if any(marker in joined for marker in game_markers):
                return "Game engine"
            compose = False
            webview_dex = False
            webview_layout = False
            for name in names:
                if name.startswith("classes") and name.endswith(".dex"):
                    data = zf.read(name)
                    if b"Landroidx/compose/" in data or b"androidx.compose.runtime.Composer" in data:
                        compose = True
                    if b"Landroid/webkit/WebView;" in data:
                        webview_dex = True
                elif name.startswith("res/layout") and name.endswith(".xml"):
                    try:
                        data = zf.read(name)
                    except (KeyError, OSError, RuntimeError):
                        continue
                    if b"WebView" in data:
                        webview_layout = True
            if compose:
                return "Jetpack Compose"
            if webview_layout or webview_dex:
                return "WebView"
            return "Views"
    except (OSError, zipfile.BadZipFile, RuntimeError):
        return "Views"


def download(url, dest, timeout):
    dest.parent.mkdir(parents=True, exist_ok=True)
    part = dest.with_name(dest.name + ".part")
    req = urllib.request.Request(url, headers={"User-Agent": "raydo-compat-picker"})
    with urllib.request.urlopen(req, timeout=timeout) as resp, open(part, "wb") as out:
        shutil.copyfileobj(resp, out, length=1024 * 1024)
    return part


def main(argv=None):
    parser = argparse.ArgumentParser(description="Pick a seeded random F-Droid app sample")
    parser.add_argument("--index", default=str(REPO / ".cache/compat-index/index-v2.json"))
    parser.add_argument("--manifest", default=str(HERE / "apps-new-100.tsv"))
    parser.add_argument("--apk-dir", default=str(REPO / ".cache/compat-apks-new"))
    parser.add_argument("--old-manifest", action="append", default=None)
    parser.add_argument("--seed", type=int, default=SEED)
    parser.add_argument("--arm-only", action="store_true",
                        help="select only apps with arm64-v8a native code and no x86_64")
    parser.add_argument("--count", type=int, default=100)
    parser.add_argument("--timeout", type=int, default=180)
    parser.add_argument("--stats-out")
    parser.add_argument("--aapt2")
    args = parser.parse_args(argv)

    index_path = Path(args.index)
    if not index_path.is_file():
        index_path.parent.mkdir(parents=True, exist_ok=True)
        part = index_path.with_name(index_path.name + ".part")
        print("fetching %s" % INDEX_URL, file=sys.stderr)
        with urllib.request.urlopen(INDEX_URL, timeout=300) as resp, open(part, "wb") as out:
            shutil.copyfileobj(resp, out, length=1024 * 1024)
        part.replace(index_path)

    index = json.loads(index_path.read_text())
    packages = index.get("packages") or {}
    old_manifests = args.old_manifest or [str(HERE / "apps.tsv")]
    old = set()
    for manifest in old_manifests:
        old.update(old_packages(manifest))
    aapt2 = args.aapt2 or find_aapt2()

    stats = {
        "index_packages": len(packages),
        "old_manifest_packages": len(old),
        "seed": args.seed,
        "cutoff_ms": CUTOFF_MS,
        "counts": {},
    }

    after_base = {}
    reasons = {}
    for pkg, entry in packages.items():
        meta = entry.get("metadata") or {}
        version = suggested_version(entry)
        if version is None:
            reasons["no_suggested_version"] = reasons.get("no_suggested_version", 0) + 1
            continue
        manifest = version.get("manifest") or {}
        uses_sdk = manifest.get("usesSdk") or {}
        min_sdk = uses_sdk.get("minSdkVersion")
        try:
            min_sdk = int(min_sdk) if min_sdk is not None else 1
        except (TypeError, ValueError):
            min_sdk = 1
        if min_sdk > 34:
            reasons["min_sdk"] = reasons.get("min_sdk", 0) + 1
            continue
        last_updated = meta.get("lastUpdated")
        if not isinstance(last_updated, (int, float)) or int(last_updated) < CUTOFF_MS:
            reasons["old"] = reasons.get("old", 0) + 1
            continue
        file_info = version.get("file") or {}
        size = int(file_info.get("size") or 0)
        if size <= 0 or size > MAX_APK_BYTES:
            reasons["size"] = reasons.get("size", 0) + 1
            continue
        if pkg in old:
            reasons["old_manifest"] = reasons.get("old_manifest", 0) + 1
            continue
        after_base[pkg] = (entry, version)

    arm_only = [
        pkg for pkg, (_entry, version) in after_base.items()
        if is_arm_only(version, args.arm_only)
    ]
    if args.arm_only:
        eligible = {pkg: item for pkg, item in after_base.items()
                    if is_arm_only(item[1], True)}
    else:
        eligible = {
            pkg: item for pkg, item in after_base.items()
            if not is_arm_only(item[1])
        }
    stats["counts"] = {
        "after_base_filters": len(after_base),
        "arm_only_dropped": len(arm_only),
        "arm_only_share": round(len(arm_only) / len(after_base), 4) if after_base else None,
        "eligible_abi": len(eligible),
        "filter_reasons": reasons,
    }
    print(json.dumps(stats["counts"], indent=2), file=sys.stderr)

    pool = sorted(eligible)
    rng = random.Random(args.seed)
    rng.shuffle(pool)

    apk_dir = Path(args.apk_dir)
    apk_dir.mkdir(parents=True, exist_ok=True)
    rows = []
    replacements = []
    inspected = 0
    for pkg in pool:
        if len(rows) >= args.count:
            break
        inspected += 1
        entry, version = eligible[pkg]
        meta = entry.get("metadata") or {}
        manifest = version.get("manifest") or {}
        file_info = version.get("file") or {}
        remote = str(file_info.get("name") or "").lstrip("/")
        url = "%s/%s" % (REPO_URL, remote)
        want = str(file_info.get("sha256") or "")
        dest = apk_dir / Path(remote).name
        reason = None
        if dest.is_file() and want and sha256_file(dest) == want:
            pass
        else:
            try:
                part = download(url, dest, args.timeout)
            except Exception as exc:
                replacements.append({
                    "package": pkg, "name": localized(meta.get("name")),
                    "version": manifest.get("versionName"), "reason": "download failed: %s" % exc,
                })
                print("replace %s: download failed: %s" % (pkg, exc), file=sys.stderr)
                continue
            got = sha256_file(part)
            if got != want:
                part.unlink(missing_ok=True)
                dest.unlink(missing_ok=True)
                replacements.append({
                    "package": pkg, "name": localized(meta.get("name")),
                    "version": manifest.get("versionName"),
                    "reason": "sha256 mismatch: %s != %s" % (want, got),
                })
                print("replace %s: sha256 mismatch" % pkg, file=sys.stderr)
                continue
            part.replace(dest)
        activity, problem = launch_activity(aapt2, dest)
        if not activity:
            dest.unlink(missing_ok=True)
            replacements.append({
                "package": pkg, "name": localized(meta.get("name")),
                "version": manifest.get("versionName"),
                "reason": "no launcher activity (%s)" % problem,
            })
            print("replace %s: %s" % (pkg, problem), file=sys.stderr)
            continue
        framework = detect_framework(dest)
        display = localized(meta.get("name")) or pkg
        version_name = manifest.get("versionName") or str(manifest.get("versionCode") or "")
        name = " ".join(("%s %s" % (display, version_name)).split())
        license_name = str(meta.get("license") or "").replace("\t", " ").strip()
        rows.append({
            "name": name.replace("\t", " "),
            "framework": framework,
            "url": url,
            "sha256": want,
            "license": license_name,
            "package": pkg,
            "version_code": manifest.get("versionCode"),
        })
        print("%3d %s | %s | %s" % (len(rows), name, framework, pkg), file=sys.stderr)

    if len(rows) < args.count:
        print("only %d apps accepted" % len(rows), file=sys.stderr)
    manifest_path = Path(args.manifest)
    manifest_path.parent.mkdir(parents=True, exist_ok=True)
    lines = ["name\tframework\turl\tsha256\tlicense"]
    for row in rows:
        lines.append("\t".join([
            row["name"], row["framework"], row["url"], row["sha256"], row["license"],
        ]))
    manifest_path.write_text("\n".join(lines) + "\n")
    stats["sampled"] = len(rows)
    stats["inspected"] = inspected
    stats["replacements"] = replacements
    if args.stats_out:
        out = Path(args.stats_out)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(stats, indent=2) + "\n")
    print(json.dumps({
        "sampled": len(rows), "inspected": inspected,
        "replacements": len(replacements),
        "arm_only_dropped": len(arm_only),
        "arm_only_share": stats["counts"]["arm_only_share"],
    }, indent=2))
    return 0 if len(rows) == args.count else 1


if __name__ == "__main__":
    raise SystemExit(main())
