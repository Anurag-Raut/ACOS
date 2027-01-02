#!/usr/bin/env python3
"""Build the large-APK benchmark fixture: a small signed fixture plus padding.

Usage:
    make-large-apk.py [--base counter.apk] [--out counter-large.apk]
                      [--size-mib 100] [--keystore debug.p12]

The app code and resources stay those of the base APK, so a launch-time
difference between the two comes from the file size only. The padding is
deterministic, incompressible and STORED. The output is build output under
fixtures/build/ and is never committed.
"""
import argparse
import hashlib
import io
import os
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools/build"))
from apk_append import normalize_entry  # noqa: E402

APPS = ROOT / "fixtures/build/apps"
MIB = 1024 * 1024
PAD_NAME = "assets/raydo-padding/%05d.bin"
CHUNK = 4 * MIB
# Local header + central directory record + the entry name in both.
ENTRY_OVERHEAD = 30 + 46 + 2 * len(PAD_NAME % 0)
SIGNATURE_SUFFIXES = (".SF", ".RSA", ".DSA", ".EC")
KEY_ALIAS = "androiddebugkey"
KEY_PASS = "android"


def is_signature_entry(name):
    upper = name.upper()
    return upper == "META-INF/MANIFEST.MF" or (
        upper.startswith("META-INF/") and upper.endswith(SIGNATURE_SUFFIXES))


def write_padded(base, out, target_bytes):
    """Write an unsigned ZIP of exactly `target_bytes`: base entries + padding.

    The base signature is dropped (the caller signs again). Returns the number
    of padding bytes. Raises ValueError when the target cannot hold any padding.
    """
    with zipfile.ZipFile(base) as zin:
        entries = [(i.filename, zin.read(i), i.compress_type) for i in zin.infolist()
                   if not i.is_dir() and not is_signature_entry(i.filename)]

    def write_base(archive):
        for name, data, compress_type in sorted(entries):
            info, payload = normalize_entry(name, data, compress_type)
            archive.writestr(info, payload)

    unpadded = io.BytesIO()
    with zipfile.ZipFile(unpadded, "w") as archive:
        write_base(archive)
    room = target_bytes - unpadded.getbuffer().nbytes
    count = -(-room // (CHUNK + ENTRY_OVERHEAD))
    padding = room - count * ENTRY_OVERHEAD
    if padding <= 0:
        raise ValueError("target of %d bytes leaves no room for padding" % target_bytes)
    with zipfile.ZipFile(out, "w") as archive:
        write_base(archive)
        for i in range(count):
            # Even split: the first `padding % count` entries hold one more byte.
            size = padding // count + (1 if i < padding % count else 0)
            name = PAD_NAME % i
            data = hashlib.shake_256(b"raydo-large-apk-v1:%d" % i).digest(size)
            info, payload = normalize_entry(name, data, zipfile.ZIP_STORED)
            archive.writestr(info, payload)
    return padding


def build(base, out, size_mib, keystore, build_tools):
    """Pad, align, sign and verify; `out` appears only when every step passed."""
    if not keystore.is_file():
        subprocess.run([sys.executable, str(ROOT / "tools/build/gen-debug-keystore.py"),
                        str(keystore), KEY_ALIAS, KEY_PASS], check=True)
    apksigner = str(build_tools / "apksigner")
    target = size_mib * MIB
    with tempfile.TemporaryDirectory(prefix=".large-apk-", dir=out.parent) as tmp:
        padded, aligned, signed = (Path(tmp) / n for n in ("padded", "aligned", "signed"))
        padding = write_padded(base, padded, target)
        subprocess.run([str(build_tools / "zipalign"), "-f", "4", str(padded), str(aligned)],
                       check=True)
        padded.unlink()
        # Same key and schemes as tools/build/build-apps.sh, without the v4 sidecar.
        subprocess.run([apksigner, "sign", "--ks", str(keystore),
                        "--ks-pass", "pass:" + KEY_PASS, "--key-pass", "pass:" + KEY_PASS,
                        "--ks-key-alias", KEY_ALIAS,
                        "--v1-signing-enabled", "true", "--v2-signing-enabled", "true",
                        "--v3-signing-enabled", "true", "--v4-signing-enabled", "false",
                        "--out", str(signed), str(aligned)], check=True)
        subprocess.run([apksigner, "verify", str(signed)], check=True)
        with zipfile.ZipFile(signed) as archive:
            corrupt = archive.testzip()
        if corrupt is not None:
            raise ValueError("corrupt ZIP entry after signing: %s" % corrupt)
        size = signed.stat().st_size
        # Alignment and signing add a few KiB; anything else is a tool fault.
        if not target <= size < target + MIB:
            raise ValueError("signed APK is %d bytes, expected about %d" % (size, target))
        os.replace(signed, out)
    return size, padding


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--base", type=Path, default=APPS / "counter.apk")
    parser.add_argument("--out", type=Path, default=APPS / "counter-large.apk")
    parser.add_argument("--size-mib", type=int, default=100)
    parser.add_argument("--keystore", type=Path, default=APPS / "debug.p12")
    args = parser.parse_args(argv)
    sdk = os.environ.get("ANDROID_HOME", "/home/user/Android/Sdk")
    build_tools = Path(sdk) / "build-tools" / os.environ.get("BUILD_TOOLS_VERSION", "35.0.0")
    try:
        if not args.base.is_file():
            raise ValueError("no base APK at %s (run tools/build/build-apps.sh)" % args.base)
        if args.out.resolve() == args.base.resolve():
            raise ValueError("--out must not be the base APK")
        args.out.parent.mkdir(parents=True, exist_ok=True)
        size, padding = build(args.base, args.out, args.size_mib, args.keystore, build_tools)
    except (OSError, ValueError, zipfile.BadZipFile, subprocess.CalledProcessError) as exc:
        print("make-large-apk: error: %s" % exc, file=sys.stderr)
        return 1
    print("make-large-apk: %s (%d bytes, %d padding bytes)" % (args.out, size, padding))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
