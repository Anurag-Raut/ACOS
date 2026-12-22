#!/usr/bin/env python3
"""Append files/directories to an existing zip/APK without adding entries
that would interfere with APK signing (no synthetic META-INF/MANIFEST.MF).

Usage:
    apk_append.py <apk> <src>[:<arcname>] [<src>[:<arcname>] ...]

For a directory <src>, every file below it is added with its path relative to
<src> (prefixed by <arcname> when given). For a file, <arcname> defaults to the
basename. ``:`` in an argument is treated as the separator; paths are otherwise
used verbatim.
"""
import os
import sys
import zipfile

FIXED_TIMESTAMP = (2024, 1, 1, 0, 0, 0)


def normalize_name(name):
    path = name.replace(os.sep, "/")
    if path.startswith("/"):
        raise ValueError(f"absolute archive path is not allowed: {name!r}")
    raw_parts = path.split("/")
    if any(part == ".." for part in raw_parts):
        raise ValueError(f"parent path component is not allowed: {name!r}")
    parts = [part for part in raw_parts if part and part != "."]
    if not parts:
        raise ValueError(f"empty archive entry name: {name!r}")
    return "/".join(parts)


def add_entry(entries, added_sources, name, data, compress_type):
    normalized = normalize_name(name)
    previous = added_sources.get(normalized)
    if previous is not None and previous != name:
        raise ValueError(
            f"archive entry collision: {name!r} and {previous!r} "
            f"both normalize to {normalized!r}"
        )
    added_sources[normalized] = name
    entries[normalized] = (data, compress_type)


def normalize_entry(name, data, compress_type):
    info = zipfile.ZipInfo(name.replace(os.sep, "/"), date_time=FIXED_TIMESTAMP)
    info.compress_type = compress_type
    info.create_system = 3
    info.external_attr = 0o100644 << 16
    info.flag_bits = 0
    return info, data


def main() -> int:
    if len(sys.argv) < 3:
        print(__doc__, file=sys.stderr)
        return 2
    apk = sys.argv[1]
    if not os.path.isfile(apk):
        print(f"apk_append: no such APK: {apk}", file=sys.stderr)
        return 2
    entries = {}
    with zipfile.ZipFile(apk, "r") as zin:
        for info in zin.infolist():
            entries[info.filename] = (zin.read(info.filename), info.compress_type)
    added_sources = {}
    try:
        for arg in sys.argv[2:]:
            src, sep, arc = arg.partition(":")
            if not os.path.exists(src):
                print(f"apk_append: no such source: {src}", file=sys.stderr)
                return 2
            if os.path.isdir(src):
                for root, _dirs, files in os.walk(src):
                    for f in sorted(files):
                        full = os.path.join(root, f)
                        rel = os.path.relpath(full, src)
                        name = os.path.join(arc, rel) if sep and arc else rel
                        with open(full, "rb") as handle:
                            data = handle.read()
                        add_entry(entries, added_sources, name, data, zipfile.ZIP_DEFLATED)
            else:
                name = arc if sep and arc else os.path.basename(src)
                with open(src, "rb") as handle:
                    data = handle.read()
                add_entry(entries, added_sources, name, data, zipfile.ZIP_DEFLATED)
    except ValueError as e:
        print(f"apk_append: {e}", file=sys.stderr)
        return 2
    tmp = apk + ".tmp"
    with zipfile.ZipFile(tmp, "w") as zout:
        for name in sorted(entries):
            data, compress_type = entries[name]
            if compress_type not in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED):
                compress_type = zipfile.ZIP_DEFLATED
            info, payload = normalize_entry(name, data, compress_type)
            zout.writestr(info, payload, compress_type=compress_type)
    os.replace(tmp, apk)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
