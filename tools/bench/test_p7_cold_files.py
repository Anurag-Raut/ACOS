#!/usr/bin/env python3
"""Tests for P7 cold_files boot-cache enumeration."""
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
P7_DIR = ROOT / "results" / "art-runtime" / "evidence" / "P7"
sys.path.insert(0, str(P7_DIR))

import p7  # noqa: E402


class ColdFilesBootCacheTest(unittest.TestCase):
    def test_boot_cache_regular_files_are_included_recursively(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "nested" / "deeper").mkdir(parents=True)
            a = root / "boot.oat"
            b = root / "nested" / "boot.art"
            c = root / "nested" / "deeper" / "profile.txt"
            a.write_bytes(b"a")
            b.write_bytes(b"b")
            c.write_bytes(b"c")
            (root / "empty-dir").mkdir()

            paths = p7.cold_files(boot_cache=root)

            for expected in (a, b, c):
                self.assertIn(expected, paths)
            self.assertNotIn(root / "empty-dir", paths)
            self.assertNotIn(root / "missing", p7.cold_files(boot_cache=root / "missing"))


if __name__ == "__main__":
    unittest.main()
