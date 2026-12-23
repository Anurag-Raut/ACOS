package dev.acos.fixtures.storageprobe;

import android.content.ContentResolver;
import android.database.Cursor;
import android.os.Environment;
import android.provider.MediaStore;
import android.system.ErrnoException;
import android.system.Os;
import android.system.OsConstants;

import java.io.BufferedReader;
import java.io.File;
import java.io.FileDescriptor;
import java.io.InputStreamReader;
import java.io.RandomAccessFile;
import java.nio.MappedByteBuffer;
import java.nio.channels.FileChannel;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;

/** Direct file paths on shared storage. Every result is a value or an errno name. */
final class PathProbe {
    private interface Step {
        Object run() throws Exception;
    }

    private final ContentResolver resolver;
    private final StringBuilder out = new StringBuilder();

    PathProbe(ContentResolver resolver) {
        this.resolver = resolver;
    }

    private static String error(Throwable t) {
        for (Throwable c = t; c != null; c = c.getCause()) {
            if (c instanceof ErrnoException) {
                return OsConstants.errnoName(((ErrnoException) c).errno);
            }
        }
        return t.getClass().getSimpleName();
    }

    private void step(String name, Step step) {
        String value;
        try {
            value = String.valueOf(step.run());
        } catch (Throwable t) {
            value = error(t);
        }
        out.append(' ').append(name).append('=').append(value);
    }

    private static String write(String path, int extra, String text) throws Exception {
        FileDescriptor fd = Os.open(path, OsConstants.O_WRONLY | extra, 0600);
        byte[] bytes = text.getBytes(StandardCharsets.UTF_8);
        int count = Os.write(fd, bytes, 0, bytes.length);
        Os.close(fd);
        return count == bytes.length ? "ok" : "short";
    }

    private static String create(String path, String text) throws Exception {
        return write(path, OsConstants.O_CREAT | OsConstants.O_TRUNC, text);
    }

    private static String read(String path) throws Exception {
        FileDescriptor fd = Os.open(path, OsConstants.O_RDONLY, 0);
        byte[] bytes = new byte[256];
        int count = Os.read(fd, bytes, 0, bytes.length);
        Os.close(fd);
        return new String(bytes, 0, count, StandardCharsets.UTF_8).trim();
    }

    private static String list(String path) {
        String[] names = new File(path).list();
        if (names == null) {
            return "null";
        }
        Arrays.sort(names);
        return String.join(",", names);
    }

    private static String shell(String... command) throws Exception {
        Process process = new ProcessBuilder(command).redirectError(new File("/dev/null")).start();
        StringBuilder text = new StringBuilder();
        try (BufferedReader reader = new BufferedReader(
                new InputStreamReader(process.getInputStream(), StandardCharsets.UTF_8))) {
            for (String line; (line = reader.readLine()) != null; ) {
                text.append(text.length() == 0 ? "" : ",").append(line);
            }
        }
        return process.waitFor() + ":" + text.toString().replace(' ', '_');
    }

    private String row(String path) {
        try (Cursor cursor = resolver.query(
                MediaStore.Files.getContentUri("external"),
                new String[] {MediaStore.MediaColumns.SIZE, MediaStore.MediaColumns.OWNER_PACKAGE_NAME},
                MediaStore.MediaColumns.DATA + "=?", new String[] {path}, null)) {
            return cursor != null && cursor.moveToFirst()
                    ? cursor.getLong(0) + "/" + cursor.getString(1) : "none";
        }
    }

    /** What an app does with its own files, and what the volume refuses. */
    String own() {
        final String root = Environment.getExternalStorageDirectory().getPath();
        final String dir = root + "/Download/acos";
        step("root", () -> root);
        step("mkdir", () -> {
            Os.mkdir(dir, 0700);
            return "ok";
        });
        step("create", () -> create(dir + "/a.txt", "one\n"));
        step("append", () -> write(dir + "/a.txt", OsConstants.O_APPEND, "two\n"));
        step("read", () -> read("/sdcard/Download/acos/a.txt").replace('\n', '+'));
        step("size", () -> new File(dir, "a.txt").length());
        step("case", () -> read(root + "/download/ACOS/A.TXT").length());
        step("row", () -> row(dir + "/a.txt"));
        step("rename", () -> {
            Os.rename(dir + "/a.txt", dir + "/b.txt");
            return list(dir);
        });
        step("moved_row", () -> row(dir + "/b.txt"));
        step("mmap", () -> {
            try (RandomAccessFile file = new RandomAccessFile(dir + "/m.bin", "rw")) {
                MappedByteBuffer map =
                        file.getChannel().map(FileChannel.MapMode.READ_WRITE, 0, 8192);
                map.put(8191, (byte) 'z');
                map.force();
            }
            try (RandomAccessFile file = new RandomAccessFile(dir + "/m.bin", "r")) {
                file.seek(8191);
                return (char) file.read();
            }
        });
        step("child", () -> shell("/system/bin/ls", dir));
        step("picture", () -> create(root + "/Pictures/own.jpg", "jpg\n"));
        step("wrong_type", () -> create(root + "/Pictures/own.txt", "x"));
        step("in_root", () -> create(root + "/own.txt", "x"));
        step("mkdir_root", () -> {
            Os.mkdir(root + "/Own", 0700);
            return "ok";
        });
        step("bad_name", () -> create(dir + "/a:b.txt", "x"));
        step("android_data", () -> list(root + "/Android/data"));
        step("other_data", () -> new File(root
                + "/Android/data/dev.acos.fixtures.storagesecond").exists());
        step("symlink", () -> {
            Os.symlink("/data", dir + "/link");
            return "ok";
        });
        step("rmdir_full", () -> {
            Os.remove(dir);
            return "ok";
        });
        step("delete", () -> new File(dir, "b.txt").delete() && new File(dir, "m.bin").delete()
                && new File(dir).delete());
        step("gone_row", () -> row(dir + "/b.txt"));
        return "own" + out;
    }

    /** What the app may do with the files that the second app made by path. */
    String other() {
        final String root = Environment.getExternalStorageDirectory().getPath();
        final String text = root + "/Download/second-path.txt";
        final String image = root + "/Pictures/second-path.jpg";
        step("manager", Environment::isExternalStorageManager);
        step("text_exists", () -> new File(text).exists());
        step("text_access", () -> new File(text).canRead());
        step("text_read", () -> read(text));
        step("text_write", () -> write(text, OsConstants.O_APPEND, "+"));
        step("text_child", () -> shell("/system/bin/cat", text));
        step("image_read", () -> read(image));
        step("image_write", () -> write(image, OsConstants.O_APPEND, "+"));
        step("downloads", () -> list(root + "/Download"));
        step("pictures", () -> list(root + "/Pictures"));
        step("in_root", () -> create(root + "/manager.txt", "x"));
        new File(root, "manager.txt").delete();
        step("text_delete", () -> {
            Os.remove(text);
            return "ok";
        });
        return "other" + out;
    }
}
