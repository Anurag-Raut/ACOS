package dev.acos.art;

import android.app.Activity;
import android.app.Application;
import android.content.pm.ActivityInfo;
import android.content.pm.ApplicationInfo;
import android.os.Bundle;
import java.io.BufferedReader;
import java.io.File;
import java.io.FileReader;
import java.lang.reflect.Array;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.nio.MappedByteBuffer;
import java.nio.channels.FileChannel;
import java.nio.file.StandardOpenOption;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.WeakHashMap;

/**
 * The guest side of `raydo session reload`: put a new build of the running
 * package into this process, as Android Studio's "Apply Changes" does.
 * Nothing here is loaded before the first reload of a session.
 */
final class HotReload {
    private static final int TRACE_BUFFER_BYTES = 1 << 20;

    private static boolean sAgentReady;
    /** Class path entries of the installed APK, or of the last reload. */
    private static Object[] sBaseElements;
    /** Stopped activities that still show the build before the last reload. */
    private static Set<Activity> sStopped;

    /** What one reload did; `activities` counts the recreated activities. */
    static final class Result {
        int redefined;
        int activities;

        String json() {
            return "{\"classes_redefined\":" + redefined + ",\"activities\":" + activities + "}";
        }
    }

    private HotReload() {
    }

    private static native String allowAttach();

    private static native String init();

    private static native String redefine(Class<?>[] classes, MappedByteBuffer[] dex,
            boolean structural);

    /**
     * Apply the reload that the Session Controller staged in `dir`. `plan.txt`
     * there holds `apk <file>` and one `class <name> <dex file> <change>` line
     * per changed class. The change is `body`, `structural` or the reason why a
     * loaded class cannot take it. Runs on the main thread. Throws when the
     * process cannot take the change; it must then be started again.
     */
    static Result apply(Object thread, File dir) throws Throwable {
        String apk = null;
        List<String[]> changed = new ArrayList<>();
        try (BufferedReader plan = new BufferedReader(new FileReader(new File(dir, "plan.txt")))) {
            String line;
            while ((line = plan.readLine()) != null) {
                String[] parts = line.split(" ", 4);
                switch (parts[0]) {
                    case "apk": apk = new File(dir, parts[1]).getPath(); break;
                    case "class": changed.add(parts); break;
                    default: throw new IllegalArgumentException("bad reload plan line: " + line);
                }
            }
        }
        Result result = new Result();
        Application app = (Application) call(thread, "getApplication", new Class<?>[0]);
        ClassLoader loader = app.getClassLoader();
        for (String[] entry : changed) {
            if (entry[3].equals("body") || entry[3].equals("structural")) continue;
            if (loadedClass(loader, entry[1]) == null) continue;
            throw new IllegalStateException("class " + entry[1] + ": " + entry[3]);
        }
        if (!changed.isEmpty()) attachAgent(dir);
        useClassPath(loader, app.getApplicationInfo().sourceDir, apk);
        result.redefined = redefineLoaded(loader, dir, changed);
        useApplicationInfo(thread, app.getPackageName(), apk);
        result.activities = recreateActivities(thread, app);
        return result;
    }

    /**
     * Load the JVMTI agent. ART allows class redefinition only in a debuggable
     * runtime, and only a method trace can bring a running one into that state:
     * it drops all compiled code first. The agent keeps the state.
     */
    private static void attachAgent(File dir) throws Throwable {
        if (sAgentReady) return;
        String agent = new File(dir, "libacos_hot_reload.so").getPath();
        System.load(agent);
        String error = allowAttach();
        if (error != null) throw new IllegalStateException(error);
        Class<?> debug = Class.forName("dalvik.system.VMDebug");
        call(null, debug, "startMethodTracingDdms",
                new Class<?>[] {int.class, int.class, boolean.class, int.class},
                TRACE_BUFFER_BYTES, 0, false, 0);
        try {
            call(null, debug, "attachAgent",
                    new Class<?>[] {String.class, ClassLoader.class}, agent, null);
            error = init();
        } finally {
            call(null, debug, "stopMethodTracing", new Class<?>[0]);
        }
        if (error != null) throw new IllegalStateException(error);
        sAgentReady = true;
    }

    /**
     * Make `apk` the first class path entry in place of the installed APK (or
     * of the last reload), so that a class which is not loaded yet always
     * comes from the new build.
     */
    private static void useClassPath(ClassLoader loader, String installed, String apk)
            throws Throwable {
        Object pathList = field(loader, "pathList");
        Object[] before = (Object[]) field(pathList, "dexElements");
        if (sBaseElements == null) {
            List<Object> base = new ArrayList<>();
            for (Object element : before) {
                File path = (File) field(element, "path");
                if (path != null && path.getPath().equals(installed)) base.add(element);
            }
            sBaseElements = base.toArray();
        }
        call(loader, "addDexPath", new Class<?>[] {String.class}, apk);
        Object[] added = (Object[]) field(pathList, "dexElements");
        List<Object> after = new ArrayList<>();
        List<Object> fresh = new ArrayList<>();
        for (int i = before.length; i < added.length; i++) fresh.add(added[i]);
        after.addAll(fresh);
        for (Object element : before) {
            boolean old = false;
            for (Object base : sBaseElements) old |= base == element;
            if (!old) after.add(element);
        }
        Object[] elements = (Object[]) Array.newInstance(
                before.getClass().getComponentType(), after.size());
        setField(pathList, "dexElements", after.toArray(elements));
        sBaseElements = fresh.toArray();
    }

    private static Class<?> loadedClass(ClassLoader loader, String name) throws Throwable {
        return (Class<?>) call(loader, "findLoadedClass", new Class<?>[] {String.class}, name);
    }

    /** Redefine the changed classes that this process has loaded; returns their count. */
    private static int redefineLoaded(ClassLoader loader, File dir, List<String[]> changed)
            throws Throwable {
        boolean structural = false;
        List<Class<?>> classes = new ArrayList<>();
        List<MappedByteBuffer> dex = new ArrayList<>();
        for (String[] entry : changed) {
            Class<?> loaded = loadedClass(loader, entry[1]);
            if (loaded == null) continue;
            structural |= entry[3].equals("structural");
            classes.add(loaded);
            try (FileChannel file = FileChannel.open(new File(dir, entry[2]).toPath(),
                    StandardOpenOption.READ)) {
                dex.add(file.map(FileChannel.MapMode.READ_ONLY, 0, file.size()));
            }
        }
        if (classes.isEmpty()) return 0;
        String error = redefine(classes.toArray(new Class<?>[0]),
                dex.toArray(new MappedByteBuffer[0]), structural);
        if (error != null) throw new IllegalStateException(error);
        return classes.size();
    }

    /**
     * Give the process the new APK path, the way `ActivityThread` handles
     * `PACKAGE_REPLACED` for a package that keeps its process.
     */
    private static void useApplicationInfo(Object thread, String packageName, String apk)
            throws Throwable {
        Class<?> loadedApk = Class.forName("android.app.LoadedApk");
        Object resourcesManager = field(thread, "mResourcesManager");
        for (String map : new String[] {"mPackages", "mResourcePackages"}) {
            Object reference = ((Map<?, ?>) field(thread, map)).get(packageName);
            Object loaded = reference == null ? null
                    : ((java.lang.ref.Reference<?>) reference).get();
            if (loaded == null) continue;
            ApplicationInfo before = (ApplicationInfo)
                    call(loaded, "getApplicationInfo", new Class<?>[0]);
            ApplicationInfo after = new ApplicationInfo(before);
            after.sourceDir = apk;
            after.publicSourceDir = apk;
            for (Object record : ((Map<?, ?>) field(thread, "mActivities")).values()) {
                Object info = field(record, "activityInfo");
                if (packageName.equals(((ActivityInfo) info).packageName)) {
                    ((ActivityInfo) info).applicationInfo = after;
                }
            }
            String[] oldResources = {(String) call(loaded, "getResDir", new Class<?>[0])};
            List<String> paths = new ArrayList<>();
            call(null, loadedApk, "makePaths",
                    new Class<?>[] {thread.getClass(), ApplicationInfo.class, List.class},
                    thread, after, paths);
            call(loaded, "updateApplicationInfo",
                    new Class<?>[] {ApplicationInfo.class, List.class}, after, paths);
            call(resourcesManager, "appendPendingAppInfoUpdate",
                    new Class<?>[] {String[].class, ApplicationInfo.class}, oldResources, after);
            call(resourcesManager, "applyAllPendingAppInfoUpdates", new Class<?>[0]);
        }
    }

    /**
     * Recreate the visible activities; returns their count. A stopped activity
     * is recreated when it comes back, as Android does after a configuration
     * change.
     */
    private static int recreateActivities(Object thread, Application app) throws Exception {
        if (sStopped == null) {
            sStopped = Collections.newSetFromMap(new WeakHashMap<Activity, Boolean>());
            app.registerActivityLifecycleCallbacks(new RecreateOnResume());
        }
        int count = 0;
        for (Object record : ((Map<?, ?>) field(thread, "mActivities")).values()) {
            Activity activity = (Activity) field(record, "activity");
            if (activity == null || activity.isFinishing()) continue;
            if (Boolean.TRUE.equals(field(activity, "mStopped"))) {
                sStopped.add(activity);
            } else {
                activity.recreate();
                count++;
            }
        }
        return count;
    }

    private static final class RecreateOnResume implements Application.ActivityLifecycleCallbacks {
        @Override
        public void onActivityResumed(Activity activity) {
            if (sStopped.remove(activity)) activity.recreate();
        }

        @Override
        public void onActivityCreated(Activity activity, Bundle state) {
        }

        @Override
        public void onActivityStarted(Activity activity) {
        }

        @Override
        public void onActivityPaused(Activity activity) {
        }

        @Override
        public void onActivityStopped(Activity activity) {
        }

        @Override
        public void onActivitySaveInstanceState(Activity activity, Bundle state) {
        }

        @Override
        public void onActivityDestroyed(Activity activity) {
        }
    }

    private static Field find(Object target, String name) throws NoSuchFieldException {
        for (Class<?> c = target.getClass(); c != null; c = c.getSuperclass()) {
            try {
                Field field = c.getDeclaredField(name);
                field.setAccessible(true);
                return field;
            } catch (NoSuchFieldException next) {
                continue;
            }
        }
        throw new NoSuchFieldException(target.getClass().getName() + "." + name);
    }

    private static Object field(Object target, String name) throws Exception {
        return find(target, name).get(target);
    }

    private static void setField(Object target, String name, Object value) throws Exception {
        find(target, name).set(target, value);
    }

    private static Object call(Object target, String name, Class<?>[] types, Object... args)
            throws Throwable {
        NoSuchMethodException missing = null;
        for (Class<?> c = target.getClass(); c != null; c = c.getSuperclass()) {
            try {
                return call(target, c, name, types, args);
            } catch (NoSuchMethodException next) {
                missing = next;
            }
        }
        throw missing;
    }

    private static Object call(Object target, Class<?> owner, String name, Class<?>[] types,
            Object... args) throws Throwable {
        Method method = owner.getDeclaredMethod(name, types);
        method.setAccessible(true);
        try {
            return method.invoke(target, args);
        } catch (InvocationTargetException thrown) {
            throw thrown.getCause();
        }
    }
}
