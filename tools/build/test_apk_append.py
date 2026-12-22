import subprocess
import unittest
import tempfile
import zipfile
from pathlib import Path

SCRIPT = Path(__file__).resolve().with_name("apk_append.py")


def read_zip(path):
    with zipfile.ZipFile(path, "r") as archive:
        return {name: archive.read(name) for name in archive.namelist()}


class ApkAppendTest(unittest.TestCase):
    def make_apk(self, root):
        apk = root / "base.apk"
        with zipfile.ZipFile(apk, "w", zipfile.ZIP_DEFLATED) as archive:
            archive.writestr("classes.dex", b"old-dex")
            archive.writestr("assets/keep.txt", b"old-asset")
        return apk

    def run_append(self, apk, *args):
        return subprocess.run(
            [str(SCRIPT), str(apk), *map(str, args)],
            text=True,
            capture_output=True,
        )

    def test_root_directory_alias_replaces_dex_and_named_entry(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            apk = self.make_apk(root)
            dex = root / "dex"
            dex.mkdir()
            (dex / "classes.dex").write_bytes(b"new-dex")
            extra = root / "keep.txt"
            extra.write_bytes(b"new-asset")
            result = self.run_append(apk, f"{dex}:.", f"{extra}:assets/keep.txt")
            self.assertEqual(result.returncode, 0, result.stderr)
            entries = read_zip(apk)
            self.assertEqual(entries["classes.dex"], b"new-dex")
            self.assertEqual(entries["assets/keep.txt"], b"new-asset")
            self.assertNotIn("./classes.dex", entries)

    def test_rejects_parent_absolute_and_empty_aliases_without_changing_apk(self):
        cases = [
            ("..", "class", "parent path component"),
            ("a/../b", "class", "parent path component"),
            ("/abs", "class", "absolute archive path"),
            (".", "file", "empty archive entry name"),
            ("/", "file", "absolute archive path"),
        ]
        for alias, kind, error in cases:
            with self.subTest(alias=alias, kind=kind):
                with tempfile.TemporaryDirectory() as td:
                    root = Path(td)
                    apk = self.make_apk(root)
                    before = apk.read_bytes()
                    if kind == "class":
                        src = root / "x.jar"
                        src.write_bytes(b"x")
                    else:
                        src = root / "x.txt"
                        src.write_bytes(b"x")
                    result = self.run_append(apk, f"{src}:{alias}")
                    self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
                    self.assertIn(error, result.stderr)
                    self.assertEqual(apk.read_bytes(), before)

    def test_rejects_normalized_alias_collisions(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            apk = self.make_apk(root)
            first = root / "a.txt"
            second = root / "b.txt"
            first.write_bytes(b"a")
            second.write_bytes(b"b")
            result = self.run_append(apk, f"{first}:dir/a.txt", f"{second}:dir/./a.txt")
            self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
            self.assertIn("collision", result.stderr)
            self.assertEqual(read_zip(apk)["assets/keep.txt"], b"old-asset")


if __name__ == "__main__":
    unittest.main()
