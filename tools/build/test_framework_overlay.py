import os
import stat
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

SCRIPT = Path(__file__).resolve().with_name("build-framework-overlay.sh")
MARKER = b"raydo-framework-overlay/v7"
KINDS = (
    "bitmap viewroot textureview surface canvas rendernode rendereffect view surfaceview insets "
    "animatedvector animatedvector-rt animatedvector-ui edgeeffect"
).split()
OLD_MARKER = b"Landroid/graphics/HardwareBitmapOverlay;"


def write_jar(path, entries):
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
        for name, data in entries.items():
            archive.writestr(name, data)


def read_jar(path):
    with zipfile.ZipFile(path, "r") as archive:
        return {name: archive.read(name) for name in archive.namelist()}


def executable(path, body):
    path.write_text("#!/bin/sh\n" + body)
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


class FrameworkOverlayTest(unittest.TestCase):
    def test_already_patched_input_is_copied_without_repatching(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            src = root / "patched.jar"
            dst = root / "copy.jar"
            original = {"classes.dex": b"dex\n" + MARKER + b"\n", "res/a.txt": b"keep"}
            write_jar(src, original)
            result = subprocess.run(
                [str(SCRIPT), "--in", str(src), "--out", str(dst)],
                cwd=root,
                text=True,
                capture_output=True,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("already-applied", result.stdout)
            self.assertEqual(src.read_bytes(), dst.read_bytes())
            self.assertEqual(read_jar(dst), original)
            self.assertEqual(list(root.glob("*.tmp.*")), [])

            in_place = subprocess.run(
                [str(SCRIPT), "--in", str(src), "--out", str(src)],
                cwd=root,
                text=True,
                capture_output=True,
            )
            self.assertEqual(in_place.returncode, 0, in_place.stderr)
            self.assertIn("already applied", in_place.stdout)
            self.assertEqual(read_jar(src), original)

    def test_older_overlay_is_refused(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            src = root / "old.jar"
            dst = root / "out.jar"
            write_jar(src, {"classes.dex": b"dex\n" + OLD_MARKER + b"\n"})
            result = subprocess.run(
                [str(SCRIPT), "--in", str(src), "--out", str(dst)],
                cwd=root,
                text=True,
                capture_output=True,
            )
            self.assertEqual(result.returncode, 3)
            self.assertIn("older framework overlay", result.stderr)
            self.assertFalse(dst.exists())

    def test_stored_dex_entries_stay_stored(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            src = root / "in.jar"
            dst = root / "framework.jar"
            with zipfile.ZipFile(src, "w", zipfile.ZIP_STORED) as archive:
                archive.writestr("classes.dex", b"orig")
                archive.writestr("classes2.dex", b"orig2")
            env = self._fake_sdk(root)
            result = subprocess.run(
                [str(SCRIPT), "--in", str(src), "--out", str(dst), "--work", str(root / "work")],
                cwd=root,
                env=env,
                text=True,
                capture_output=True,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            with zipfile.ZipFile(dst, "r") as archive:
                for info in archive.infolist():
                    self.assertEqual(info.compress_type, zipfile.ZIP_STORED, info.filename)

    def _fake_sdk(self, root, fail_patch=False):
        sdk = root / "sdk"
        build_tools = sdk / "build-tools" / "34.0.0"
        build_tools.mkdir(parents=True)
        platforms = sdk / "platforms" / "android-34"
        platforms.mkdir(parents=True)
        (platforms / "android.jar").write_bytes(b"jar")
        dexlib = sdk / "cmdline-tools" / "x" / "smali-dexlib2" / "y"
        dexlib.mkdir(parents=True)
        (dexlib / "smali-dexlib2-2.jar").write_bytes(b"dexlib")
        guava = sdk / "cmdline-tools" / "x" / "com" / "google" / "guava" / "guava" / "1"
        guava.mkdir(parents=True)
        (guava / "guava-1.jar").write_bytes(b"guava")
        d8 = build_tools / "d8"
        executable(
            d8,
            'prev=""; for a in "$@"; do if [ "$prev" = "--output" ]; then out="$a"; fi; prev="$a"; done; '
            'printf helper > "$out/classes.dex"\n',
        )
        executable(build_tools / "zipalign", 'cp "$3" "$4"\n')
        fake_bin = root / "bin"
        fake_bin.mkdir()
        executable(fake_bin / "javac", "exit 0\n")
        body = (
            'for last; do :; done; printf patched > "$last"; '
            + "".join(f"echo patched:{kind};" for kind in KINDS) + "\n"
        )
        if fail_patch:
            body = "exit 7\n"
        executable(fake_bin / "java", body)
        env = dict(os.environ)
        env["ANDROID_HOME"] = str(sdk)
        env["PATH"] = str(fake_bin) + os.pathsep + env["PATH"]
        return env

    def test_unpatched_jar_is_staged_next_to_output_and_moved_atomically(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            src = root / "in.jar"
            out_dir = root / "out"
            out_dir.mkdir()
            dst = out_dir / "framework.jar"
            write_jar(src, {"classes.dex": b"orig", "res/a.txt": b"hello"})
            env = self._fake_sdk(root)
            result = subprocess.run(
                [
                    str(SCRIPT),
                    "--in",
                    str(src),
                    "--out",
                    str(dst),
                    "--work",
                    str(root / "work"),
                ],
                cwd=root,
                env=env,
                text=True,
                capture_output=True,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(read_jar(dst), {"classes.dex": b"patched", "res/a.txt": b"hello"})
            leftovers = [p.name for p in out_dir.iterdir() if p.name != dst.name]
            self.assertEqual(leftovers, [])

            dst.write_bytes(b"previous")
            failing = self._fake_sdk(root / "fail", fail_patch=True)
            failed = subprocess.run(
                [
                    str(SCRIPT),
                    "--in",
                    str(src),
                    "--out",
                    str(dst),
                    "--work",
                    str(root / "work2"),
                ],
                cwd=root,
                env=failing,
                text=True,
                capture_output=True,
            )
            self.assertNotEqual(failed.returncode, 0)
            self.assertEqual(dst.read_bytes(), b"previous")
            self.assertEqual(
                [p.name for p in out_dir.iterdir() if p.name != dst.name], []
            )


    def test_real_stock_framework_jar_is_patched_and_verified(self):
        repo = Path(__file__).resolve().parents[2]
        stock = Path(
            os.environ.get(
                "RAYDO_STOCK_FRAMEWORK_JAR",
                str(repo / ".cache/v090/framework.jar.pre-w6-backup"),
            )
        )
        if not stock.is_file():
            reason = (
                f"real stock framework.jar not found at {stock} "
                "(set RAYDO_STOCK_FRAMEWORK_JAR); skipping real-jar overlay test"
            )
            print("SKIPPED: " + reason, file=sys.stderr, flush=True)
            self.skipTest(reason)
        cache = repo / ".cache"
        cache.mkdir(exist_ok=True)
        sdk = Path(os.environ.get("ANDROID_HOME", str(Path.home() / "Android" / "Sdk")))
        build_tools = sdk / "build-tools"
        zipalign = sorted(
            build_tools.glob("*/zipalign"), key=lambda p: p.parent.name
        )[-1]
        dexlib = sorted(
            (sdk / "cmdline-tools").glob(
                "**/smali-dexlib2/*/smali-dexlib2-*.jar"
            )
        )[-1]
        guava = sorted(
            (sdk / "cmdline-tools").glob(
                "**/com/google/guava/guava/*/guava-*.jar"
            )
        )[-1]
        with tempfile.TemporaryDirectory(dir=cache, prefix="framework-overlay-real-") as td:
            root = Path(td)
            dst = root / "framework.jar"
            work = root / "work"
            result = subprocess.run(
                [
                    str(SCRIPT),
                    "--in",
                    str(stock),
                    "--out",
                    str(dst),
                    "--work",
                    str(work),
                ],
                cwd=root,
                text=True,
                capture_output=True,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            for kind in KINDS:
                self.assertIn(f"patched:{kind} ", result.stdout + " ")

            with zipfile.ZipFile(stock, "r") as original:
                stored = [
                    info.filename
                    for info in original.infolist()
                    if info.compress_type == zipfile.ZIP_STORED
                ]
            self.assertTrue(stored, "stock framework.jar has stored dex entries")
            with zipfile.ZipFile(dst, "r") as patched:
                for name in stored:
                    self.assertEqual(
                        patched.getinfo(name).compress_type,
                        zipfile.ZIP_STORED,
                        f"stored entry {name} must stay stored",
                    )
            aligned = subprocess.run(
                [str(zipalign), "-c", "4", str(dst)],
                cwd=root,
                text=True,
                capture_output=True,
            )
            self.assertEqual(aligned.returncode, 0, aligned.stderr)

            again = subprocess.run(
                [
                    str(SCRIPT),
                    "--in",
                    str(dst),
                    "--out",
                    str(dst),
                    "--work",
                    str(work),
                ],
                cwd=root,
                text=True,
                capture_output=True,
            )
            self.assertEqual(again.returncode, 0, again.stderr)
            self.assertIn("already applied", again.stdout)

            patched_dex = root / "patched-dex"
            patched_dex.mkdir()
            dex_paths = []
            with zipfile.ZipFile(dst, "r") as patched:
                for name in sorted(patched.namelist()):
                    if name.startswith("classes") and name.endswith(".dex"):
                        out = patched_dex / name
                        out.write_bytes(patched.read(name))
                        dex_paths.append(str(out))
            verify_src = root / "VerifyOverlay.java"
            verify_src.write_text(
                """
import com.android.tools.smali.dexlib2.*;
import com.android.tools.smali.dexlib2.dexbacked.*;
import com.android.tools.smali.dexlib2.iface.*;
import com.android.tools.smali.dexlib2.iface.instruction.*;
import com.android.tools.smali.dexlib2.iface.reference.*;
import java.nio.file.*;

public class VerifyOverlay {
    public static void main(String[] args) throws Exception {
        boolean helper = false;
        boolean viewRoot = false;
        boolean follows = false;
        boolean surface = false;
        boolean invalidateNoCheckThread = false;
        boolean requestLayoutKeepsCheckThread = false;
        boolean frameCommitFollowsPost = false;
        for (String path : args) {
            DexBackedDexFile dex = new DexBackedDexFile(
                    Opcodes.forApi(34), Files.readAllBytes(Paths.get(path)));
            for (ClassDef c : dex.getClasses()) {
                if (c.getType().equals("Landroid/graphics/HardwareBitmapOverlay;")) {
                    helper = true;
                }
                if (c.getType().equals("Landroid/view/Surface;")) {
                    for (Method m : c.getMethods()) {
                        if (!m.getName().equals("lockHardwareCanvas")) continue;
                        MethodImplementation im = m.getImplementation();
                        if (im == null) continue;
                        boolean lock = false;
                        for (Instruction ins : im.getInstructions()) {
                            if (ins instanceof ReferenceInstruction) {
                                Reference ref = ((ReferenceInstruction) ins).getReference();
                                if (ref instanceof MethodReference) {
                                    MethodReference mr = (MethodReference) ref;
                                    if (mr.getDefiningClass().equals("Landroid/view/Surface;")
                                            && mr.getName().equals("lockCanvas")) {
                                        lock = true;
                                    }
                                }
                            }
                        }
                        if (lock) surface = true;
                    }
                    continue;
                }
                if (!c.getType().equals("Landroid/view/ViewRootImpl;")) {
                    continue;
                }
                viewRoot = true;
                for (Method m : c.getMethods()) {
                    if (m.getName().equals("invalidateChildInParent")) {
                        MethodImplementation im = m.getImplementation();
                        if (im == null) continue;
                        boolean callsCheckThread = false;
                        for (Instruction ins : im.getInstructions()) {
                            if (ins instanceof ReferenceInstruction) {
                                Reference ref = ((ReferenceInstruction) ins).getReference();
                                if (ref instanceof MethodReference) {
                                    MethodReference mr = (MethodReference) ref;
                                    if (mr.getDefiningClass().equals("Landroid/view/ViewRootImpl;")
                                            && mr.getName().equals("checkThread")) {
                                        callsCheckThread = true;
                                    }
                                }
                            }
                        }
                        if (!callsCheckThread) invalidateNoCheckThread = true;
                        continue;
                    }
                    if (m.getName().equals("requestLayout") && m.getParameterTypes().isEmpty()) {
                        MethodImplementation im = m.getImplementation();
                        if (im == null) continue;
                        for (Instruction ins : im.getInstructions()) {
                            if (ins instanceof ReferenceInstruction) {
                                Reference ref = ((ReferenceInstruction) ins).getReference();
                                if (ref instanceof MethodReference) {
                                    MethodReference mr = (MethodReference) ref;
                                    if (mr.getDefiningClass().equals("Landroid/view/ViewRootImpl;")
                                            && mr.getName().equals("checkThread")) {
                                        requestLayoutKeepsCheckThread = true;
                                    }
                                }
                            }
                        }
                        continue;
                    }
                    if (!m.getName().equals("drawSoftware")) {
                        continue;
                    }
                    MethodImplementation im = m.getImplementation();
                    if (im == null) {
                        continue;
                    }
                    boolean prevDensity = false;
                    boolean prevUnlockPost = false;
                    for (Instruction ins : im.getInstructions()) {
                        boolean density = false;
                        boolean unlockPost = false;
                        if (ins instanceof ReferenceInstruction) {
                            Reference ref = ((ReferenceInstruction) ins).getReference();
                            if (ref instanceof MethodReference) {
                                MethodReference mr = (MethodReference) ref;
                                if (mr.getDefiningClass().equals("Landroid/graphics/Canvas;")
                                        && mr.getName().equals("setDensity")) {
                                    density = true;
                                }
                                if (mr.getDefiningClass().equals("Landroid/graphics/Canvas;")
                                        && mr.getName().equals("setHwFeaturesInSwModeEnabled")
                                        && prevDensity) {
                                    follows = true;
                                }
                                if (mr.getDefiningClass().equals("Landroid/view/Surface;")
                                        && mr.getName().equals("unlockCanvasAndPost")) {
                                    unlockPost = true;
                                }
                                if (mr.getDefiningClass().equals("Landroid/view/RenderNodeOverlay;")
                                        && mr.getName().equals("onSoftwareFrameCommitted")
                                        && prevUnlockPost) {
                                    frameCommitFollowsPost = true;
                                }
                            }
                        }
                        prevDensity = density;
                        prevUnlockPost = unlockPost;
                    }
                }
            }
        }
        System.out.println(
                "helper=" + helper + " viewRoot=" + viewRoot + " follows=" + follows
                + " surface=" + surface
                + " invalidateNoCheckThread=" + invalidateNoCheckThread
                + " requestLayoutKeepsCheckThread=" + requestLayoutKeepsCheckThread
                + " frameCommitFollowsPost=" + frameCommitFollowsPost);
        if (!helper || !viewRoot || !follows || !surface
                || !invalidateNoCheckThread || !requestLayoutKeepsCheckThread
                || !frameCommitFollowsPost) {
            System.exit(1);
        }
    }
}
""".lstrip(),
                encoding="utf-8",
            )
            classes = root / "verify-classes"
            classes.mkdir()
            path = f"{dexlib}:{guava}"
            javac = subprocess.run(
                ["javac", "-cp", path, "-d", str(classes), str(verify_src)],
                cwd=root,
                text=True,
                capture_output=True,
            )
            self.assertEqual(javac.returncode, 0, javac.stderr)
            verify = subprocess.run(
                [
                    "java",
                    "-cp",
                    f"{classes}:{path}",
                    "VerifyOverlay",
                    *dex_paths,
                ],
                cwd=root,
                text=True,
                capture_output=True,
            )
            self.assertEqual(verify.returncode, 0, verify.stdout + verify.stderr)
            self.assertIn(
                "helper=true viewRoot=true follows=true surface=true"
                " invalidateNoCheckThread=true requestLayoutKeepsCheckThread=true"
                " frameCommitFollowsPost=true",
                verify.stdout,
            )


if __name__ == "__main__":
    unittest.main()
