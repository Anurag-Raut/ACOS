#!/usr/bin/env python3
"""Stage the AndroidX pieces needed by the drag-recyclerview fixture.

Reads the local Gradle module cache (read-only), merges the pinned AndroidX
classes into one jar, and extracts the RecyclerView and core resources so the
fixture build can compile them with aapt2 and generate their R classes.
"""
import argparse
import io
import os
import shutil
import sys
import zipfile

MODULES = [
    ("androidx.recyclerview/recyclerview", "1.2.1"),
    ("androidx.customview/customview", "1.0.0"),
    ("androidx.core/core", "1.13.0"),
    ("androidx.annotation/annotation", "1.3.0"),
    ("androidx.collection/collection", "1.1.0"),
]

RES_EXTRACT = [
    ("androidx.recyclerview/recyclerview", "1.2.1", "res-recyclerview"),
    ("androidx.core/core", "1.13.0", "res-core"),
]


def find_artifact(cache: str, module: str, version: str):
    group, name = module.split("/", 1)
    base = os.path.join(cache, group, name, version)
    if not os.path.isdir(base):
        return None
    for root, _dirs, files in os.walk(base):
        for f in sorted(files):
            if f.endswith((".aar", ".jar")) and not f.endswith(("-sources.jar", "-javadoc.jar")):
                return os.path.join(root, f)
    return None


def classes_jar(path: str):
    if path.endswith(".aar"):
        with zipfile.ZipFile(path) as za:
            return io.BytesIO(za.read("classes.jar"))
    return path


def extract_res(aar: str, dest: str):
    if os.path.isdir(dest):
        shutil.rmtree(dest)
    os.makedirs(dest)
    with zipfile.ZipFile(aar) as za:
        for n in za.namelist():
            if not n.startswith("res/") or n.endswith("/"):
                continue
            out = os.path.join(dest, n[4:])
            os.makedirs(os.path.dirname(out), exist_ok=True)
            with open(out, "wb") as f:
                f.write(za.read(n))


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("out_dir")
    ap.add_argument("--gradle-cache", default=os.path.expanduser("~/.gradle/caches/modules-2/files-2.1"))
    args = ap.parse_args()
    if not os.path.isdir(args.gradle_cache):
        print(f"recyclerview_androidx: no Gradle cache at {args.gradle_cache}", file=sys.stderr)
        return 2
    os.makedirs(args.out_dir, exist_ok=True)
    jar_out = os.path.join(args.out_dir, "androidx.jar")
    seen = set()
    with zipfile.ZipFile(jar_out, "w", zipfile.ZIP_DEFLATED) as zo:
        for module, version in MODULES:
            path = find_artifact(args.gradle_cache, module, version)
            if not path:
                print(f"recyclerview_androidx: missing {module}:{version}", file=sys.stderr)
                return 2
            src = classes_jar(path)
            with zipfile.ZipFile(src) as zi:
                for n in zi.namelist():
                    if n.endswith("/") or n.startswith("META-INF/") or n in seen:
                        continue
                    seen.add(n)
                    zo.writestr(n, zi.read(n))
    for module, version, dirname in RES_EXTRACT:
        path = find_artifact(args.gradle_cache, module, version)
        if not path or not path.endswith(".aar"):
            print(f"recyclerview_androidx: missing AAR for {module}:{version}", file=sys.stderr)
            return 2
        extract_res(path, os.path.join(args.out_dir, dirname))
    print(f"recyclerview_androidx: wrote {jar_out} ({len(seen)} entries)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
