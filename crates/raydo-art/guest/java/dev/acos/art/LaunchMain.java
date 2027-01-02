package dev.acos.art;

import android.app.Application;
import android.app.Instrumentation;
import android.content.ComponentName;
import android.content.pm.ApplicationInfo;
import android.content.res.Configuration;
import android.graphics.Path;
import android.graphics.RectF;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Looper;
import android.os.Parcel;
import android.text.Layout;
import android.text.Spanned;
import android.text.style.ClickableSpan;
import android.text.style.URLSpan;
import android.view.View;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityNodeProvider;
import android.view.ViewGroup;
import android.view.ViewTreeObserver;
import android.view.accessibility.AccessibilityNodeInfo;
import android.widget.TextView;

import java.io.File;
import java.io.FileOutputStream;
import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.util.ArrayList;

/**
 * `raydo-art launch` guest: the real framework startup path.
 *
 * <ol>
 *   <li>{@code Looper.prepareMainLooper()} and a real
 *       {@code new ActivityThread()} (private constructor, reflection);</li>
 *   <li>marshal an {@code IApplicationThread.bindApplication} request with the
 *       framework's own {@code Parcel.write*} calls and hand the bytes to the
 *       {@code raydo.launch} peer node (P4a: parcel-passed reverse delivery);</li>
 *   <li>{@code ActivityThread.attach(false, startSeq)} — the real
 *       {@code IActivityManager.attachApplication(mAppThread, startSeq)}
 *       transaction to the Rust {@code ServiceHost};</li>
 *   <li>{@code Looper.loop()}: the peer answers attach and delivers
 *       {@code bindApplication} to the real {@code ApplicationThread} binder;
 *       {@code ActivityThread.handleBindApplication} builds
 *       {@code LoadedApk}, the {@code Application} from the APK, and (because
 *       {@code instrumentationName == null}) the framework itself constructs
 *       {@code new Instrumentation()} and calls
 *       {@code callApplicationOnCreate(app)} — <b>no class from the guest</b>;
 *   <li>for {@code --until activity-resumed} the watcher then marshals one
 *       {@code ClientTransaction} ({@code LaunchActivityItem} +
 *       {@code ResumeActivityItem}) with the framework's own
 *       {@code writeToParcel}, pushes it to the peer, and the peer delivers it
 *       as {@code IApplicationThread.scheduleTransaction} — the real AMS step.
 *       {@code ActivityThread} then runs {@code Activity.onCreate/onResume};
 *       the watcher publishes {@code activity-resumed} only after the resume
 *       message and the first window traversal have both completed.</li>
 * </ol>
 *
 * argv: apk guestPackage outDir [until] [launcherActivity]
 */
public final class LaunchMain {
    static String sApk;
    static String sPkg;
    static String sProcessName;
    static String sOut;
    static String sUntil = "application-created";
    static boolean sSystemPropertiesRegistered;
    static boolean sZygoteChild;

    /** `package/class` of the runner of an `am instrument` run, else null. */
    static String sInstrumentation;
    /** Positions of the watcher and `UiAutomation` binders in the bind request. */
    static int sWatcherOffset = -1;
    static int sUiAutomationOffset = -1;

    static boolean instrumented() {
        return sInstrumentation != null;
    }

    static String sActivity;
    /** `<application android:name>`, fully qualified; empty = platform default. */
    static String sAppClass = "";
    /** `<application android:theme>` resource id; 0 = platform default. */
    static int sAppTheme;
    static volatile boolean sApplicationCreated;
    /** `<application android:label>` resource id (0 = none). */
    static int sAppLabelRes;
    /** `<application android:label>` literal string (empty = none). */
    static String sAppLabelText = "";
    /** The launched `<activity android:label>` resource id (0 = none). */
    static int sActivityLabelRes;
    /** The launched `<activity android:label>` literal string (empty = none). */
    static String sActivityLabelText = "";
    /** Static-RRO overlay idmaps (`/data/overlay/<name>.idmap`, `,`-separated). */
    static String sOverlayIdmaps = "";
    /**
     * W27: the alias target (`ActivityInfo.targetActivity`). Empty for a plain
     * activity; when set, `ActivityThread.performLaunchActivity` replaces the
     * intent's alias component with this class before instantiating it.
     */
    static String sTargetActivity = "";
    /** W27: effective `Activity.mResumed` wait (`RAYDOLAUNCH_RESUME_MS`). */
    static long sResumeMs = 12000L;
    /**
     * O3: hard upper bound on the post-resume readiness wait
     * (`RAYDOLAUNCH_RESUME_READY_MS`): `Activity.mResumed` observed → the first
     * `ViewRootImpl.performTraversals` draw completed. Exceeding it is a hard
     * failure (structured marker + {@code POST_RESUME_NOT_READY}), never a
     * silent "ready".
     */
    static long sResumeReadyMs = 2000L;
    /**
     * W31: `ApplicationInfo.flags` as `PackageParser` derived them from the
     * APK's manifest, plus the package manager's post-install
     * `FLAG_INSTALLED`. `-1` = the host supplied none (older callers): keep the
     * historical `FLAG_HAS_CODE | FLAG_INSTALLED` value so such a caller is not
     * silently changed. The host clears `FLAG_HARDWARE_ACCELERATED` before
     * passing it (P4b: the surface-less Raydo window only draws through the
     * software `ViewRootImpl` path).
     */
    static int sAppFlags = -1;
    /** W31: where `sAppFlags` came from (`manifest`, `env`, or `default`). */
    static String sAppFlagsSource = "default";
    static int sTargetSdk = 34;
    static int sNetworkSecurityConfigRes = 0;
    /** P12: the agent's animation choice for this session (`RAYDO_ANIMATIONS`). */
    static boolean sAnimationsRequested = true;
    static String sAnimationsRequestSource = "default";
    /**
     * Frame-probe progress: `-1` = probe disabled, otherwise the number of
     * completed `doFrame` callbacks. The watcher waits for this before sending
     * the activity transaction so the probe evidence is not cut short by the
     * window-path exception (it is a timing guard for a diagnostic run only).
     */
    static volatile int sProbeFrames = -1;
    static final int PROBE_TARGET_FRAMES = 8;
    static final long[] sProbeDeltas = new long[PROBE_TARGET_FRAMES];
    static volatile long sProbeFirst;
    static volatile long sProbeLast;
    /**
     * The harness protocol streams (stdout/stderr of this session). {@link #main}
     * replaces them with private duplicates of fd 1 / fd 2, so app code that
     * {@code dup2()}s those descriptors cannot take the protocol with it. The
     * duplicates must not be made in this initializer: a Host Zygote keeper runs
     * it before the fork, when fd 1 / fd 2 are still the keeper's own log.
     */
    static java.io.PrintStream sOrigOut = System.out;
    static java.io.PrintStream sOrigErr = System.err;
    /**
     * The one lock that serialises every byte reaching {@link #sOrigOut} /
     * {@link #sOrigErr}: the redirected {@code System.out}/{@code System.err}
     * streams write whole lines under it, and every direct protocol write goes
     * through {@link #origLine}. Lock order is fixed: the redirected stream's
     * monitors (its {@code PrintStream}, then the
     * {@link LogRedirectOutputStream}), then this lock, then the original
     * stream's own monitor. Direct writers start here and never take a
     * redirected monitor; nothing but the raw write + flush runs while this
     * lock is held.
     */
    static final Object sOutLock = new Object();
    /**
     * Whether the last byte written to {@link #sOrigOut} / {@link #sOrigErr}
     * under {@link #sOutLock} was {@code '\n'} (or nothing has been written
     * yet). Guarded by {@link #sOutLock}.
     */
    private static boolean sOrigOutAtLineStart = true;
    private static boolean sOrigErrAtLineStart = true;

    private static boolean isAtLineStartLocked(java.io.PrintStream ps) {
        if (ps == sOrigOut) {
            return sOrigOutAtLineStart;
        }
        if (ps == sOrigErr) {
            return sOrigErrAtLineStart;
        }
        return true;
    }

    private static void setAtLineStartLocked(java.io.PrintStream ps, boolean atLineStart) {
        if (ps == sOrigOut) {
            sOrigOutAtLineStart = atLineStart;
        } else if (ps == sOrigErr) {
            sOrigErrAtLineStart = atLineStart;
        }
    }

    /**
     * Write {@code bytes} to {@code ps} while {@link #sOutLock} is held. When
     * {@code ensureLineStart} is true and the previous write on {@code ps} left
     * a partial line open, emit a leading {@code '\n'} first so protocol
     * records always start at column 0.
     */
    static void writeRawOrigLocked(
            java.io.PrintStream ps, byte[] bytes, boolean ensureLineStart) {
        if (bytes.length == 0) {
            return;
        }
        if (ensureLineStart && !isAtLineStartLocked(ps)) {
            ps.write('\n');
        }
        ps.write(bytes, 0, bytes.length);
        setAtLineStartLocked(ps, bytes[bytes.length - 1] == '\n');
    }

    /** Write {@code text} to {@code ps} and flush it as one atomic chunk. */
    static void origWrite(java.io.PrintStream ps, String text) {
        byte[] bytes = text.getBytes(java.nio.charset.StandardCharsets.UTF_8);
        synchronized (sOutLock) {
            writeRawOrigLocked(ps, bytes, true);
            ps.flush();
        }
    }

    /** One complete protocol line on {@code ps}, never interleaved. */
    static void origLine(java.io.PrintStream ps, Object line) {
        origWrite(ps, String.valueOf(line) + "\n");
    }

    /** The same line on stdout and stderr, both under one hold of the lock. */
    static void origLineBoth(Object line) {
        byte[] bytes = (String.valueOf(line) + "\n")
                .getBytes(java.nio.charset.StandardCharsets.UTF_8);
        synchronized (sOutLock) {
            writeRawOrigLocked(sOrigOut, bytes, true);
            writeRawOrigLocked(sOrigErr, bytes, true);
            sOrigOut.flush();
            sOrigErr.flush();
        }
    }

    /**
     * A stream on a private close-on-exec duplicate of {@code fd}. Returns
     * {@code fallback}, and says so on it, if the descriptor cannot be
     * duplicated; a half-made duplicate is closed.
     */
    private static java.io.PrintStream dupProtocolStream(
            java.io.FileDescriptor fd, java.io.PrintStream fallback) {
        java.io.FileDescriptor dup = null;
        try {
            dup = android.system.Os.dup(fd);
            android.system.Os.fcntlInt(dup, android.system.OsConstants.F_SETFD,
                    android.system.OsConstants.FD_CLOEXEC);
            return new java.io.PrintStream(new FileOutputStream(dup), false, "UTF-8");
        } catch (Throwable t) {
            if (dup != null) {
                try {
                    android.system.Os.close(dup);
                } catch (Throwable ignored) {
                }
            }
            fallback.println("RAYDOLAUNCH WARN protocol stream not duplicated: " + t);
            fallback.flush();
            return fallback;
        }
    }

    static void invokeZygoteHook(String name, Class<?>[] types, Object... args) throws Exception {
        Class<?> hooks = Class.forName("dalvik.system.ZygoteHooks");
        hooks.getMethod(name, types).invoke(null, args);
    }

    static void startArtDaemons() {
        try {
            Class<?> d = Class.forName("java.lang.Daemons");
            java.lang.reflect.Method m = d.getDeclaredMethod("start");
            m.setAccessible(true);
            m.invoke(null);
        } catch (Throwable t) {
            System.out.println("RAYDOLAUNCH WARN startArtDaemons: " + t);
            System.out.flush();
        }
    }

    static void maybeForkForTranslated() throws Exception {
        if (sZygoteChild || !"1".equals(System.getenv("RAYDOLAUNCH_TRANSLATED"))) return;
        RenderNat.load();
        invokeZygoteHook("preFork", new Class<?>[0]);
        int pid = RenderNat.forkProcess();
        if (pid < 0) {
            throw new IllegalStateException("forkProcess -> " + pid);
        }
        if (pid > 0) {
            try {
                invokeZygoteHook("postForkCommon", new Class<?>[0]);
            } catch (Throwable t) {
                System.out.println("RAYDOLAUNCH WARN parent postForkCommon: " + t);
                System.out.flush();
            }
            int status = RenderNat.waitForChild(pid);
            Runtime.getRuntime().halt(status);
        }
        int sysProps = RenderNat.register("register_android_os_SystemProperties");
        if (sysProps != 1) {
            throw new IllegalStateException("register_android_os_SystemProperties -> " + sysProps);
        }
        sSystemPropertiesRegistered = true;
        int pre = RenderNat.armPreInitializeBridge("/data/app-data/" + sPkg);
        if (pre != 1) {
            throw new IllegalStateException("PreInitializeNativeBridge -> " + pre);
        }
        String isa = System.getenv("RAYDOLAUNCH_INSTRUCTION_SET");
        if (isa == null || isa.isEmpty()) isa = "arm64";
        invokeZygoteHook("postForkChild",
                new Class<?>[] {int.class, boolean.class, boolean.class, String.class},
                0, Boolean.FALSE, Boolean.FALSE, isa);
        invokeZygoteHook("postForkCommon", new Class<?>[0]);
        startArtDaemons();
        System.out.println("RAYDOLAUNCH MARK arm-zygote-child isa=" + isa);
        System.out.flush();
    }

    /** Install Android's MIME map supplier, as zygote's `RuntimeInit.preForkInit` does. */
    static void installAndroidMimeMap() {
        try {
            final Method create = Class.forName("android.content.type.DefaultMimeMapFactory")
                    .getMethod("create");
            Method setDefaultSupplier = Class.forName("libcore.content.type.MimeMap")
                    .getMethod("setDefaultSupplier", java.util.function.Supplier.class);
            setDefaultSupplier.invoke(null, new java.util.function.Supplier<Object>() {
                @Override
                public Object get() {
                    try {
                        return create.invoke(null);
                    } catch (Exception e) {
                        throw new RuntimeException(e);
                    }
                }
            });
        } catch (Throwable ignored) {
        }
    }

    public static void main(String[] args) {
        long t0 = System.currentTimeMillis();
        // Before any app code or app library, and after a Host Zygote fork: the
        // child's fd 1 / fd 2 are its own session's by now.
        sOrigOut = dupProtocolStream(java.io.FileDescriptor.out, sOrigOut);
        sOrigErr = dupProtocolStream(java.io.FileDescriptor.err, sOrigErr);
        if (args.length < 3) {
            System.out.println("RAYDOLAUNCH {\"outcome\":\"crash\",\"code\":\"BAD_ARGS\"}");
            System.exit(2);
        }
        sApk = args[0];
        sPkg = args[1];
        sProcessName = System.getenv("RAYDOLAUNCH_PROCESS_NAME");
        if (sProcessName == null || sProcessName.length() == 0) sProcessName = sPkg;
        sOut = args[2];
        if (args.length > 3 && args[3] != null && args[3].length() > 0) sUntil = args[3];
        if ("instrumentation".equals(sUntil)) {
            sInstrumentation = System.getenv("RAYDOLAUNCH_INSTRUMENTATION");
        }
        if (args.length > 4 && args[4] != null && args[4].length() > 0) sActivity = args[4];
        if (args.length > 5 && args[5] != null) sAppClass = args[5];
        if (args.length > 6 && args[6] != null && args[6].length() > 0) {
            try {
                sAppTheme = Integer.parseInt(args[6].trim());
            } catch (NumberFormatException ignored) {
                sAppTheme = 0;
            }
        }
        // W24: static-RRO idmaps plus the manifest label fields
        // `PackageParser` writes into ApplicationInfo/ActivityInfo.
        if (args.length > 7 && args[7] != null) sOverlayIdmaps = args[7];
        if (args.length > 8 && args[8] != null && args[8].length() > 0) {
            sAppLabelRes = parseIntOrZero(args[8]);
        }
        if (args.length > 9 && args[9] != null) sAppLabelText = args[9];
        if (args.length > 10 && args[10] != null && args[10].length() > 0) {
            sActivityLabelRes = parseIntOrZero(args[10]);
        }
        if (args.length > 11 && args[11] != null) sActivityLabelText = args[11];
        if (args.length > 12 && args[12] != null) sTargetActivity = args[12];
        // W31: manifest-derived `ApplicationInfo.flags` (decimal; `-1`/absent =
        // none supplied).
        if (args.length > 13 && args[13] != null && args[13].trim().length() > 0) {
            try {
                sAppFlags = (int) Long.parseLong(args[13].trim());
            } catch (NumberFormatException ignored) {
                sAppFlags = -1;
            }
        }
        if (args.length > 14 && args[14] != null && args[14].trim().length() > 0) {
            sAppFlagsSource = args[14].trim();
        }
        // Host Zygote children inherit the keeper's environment, but the
        // session's control identity belongs to its own launcher. The session
        // contract appends it after the production arguments.
        if (args.length > 15 && args[15] != null && args[15].length() > 0) {
            sControlSession = args[15];
        }
        if (args.length > 16 && args[16] != null && args[16].trim().length() > 0) {
            sControlProcessTag = envLongValue(args[16], sControlProcessTag);
        }
        if (args.length > 17 && args[17] != null && args[17].trim().length() > 0) {
            sControlGeneration = envLongValue(args[17], sControlGeneration);
        }
        // W27: the resume budget is configurable. The host picks a documented
        // default from the APK shape and forwards it; an explicit value from
        // the environment is clammped to a sane deadline.
        try {
            String targetSdk = System.getenv("RAYDOLAUNCH_TARGET_SDK");
            if (targetSdk != null && targetSdk.trim().length() > 0) {
                try {
                    sTargetSdk = Integer.parseInt(targetSdk.trim());
                } catch (NumberFormatException ignored) {
                }
            }
            String nsConfig = System.getenv("RAYDOLAUNCH_NETWORK_SECURITY_CONFIG_RES");
            if (nsConfig != null && nsConfig.trim().length() > 0) {
                try {
                    sNetworkSecurityConfigRes = Integer.parseInt(nsConfig.trim());
                } catch (NumberFormatException ignored) {
                    sNetworkSecurityConfigRes = 0;
                }
            }
            String resume = System.getenv("RAYDOLAUNCH_RESUME_MS");
            if (resume != null && resume.trim().length() > 0) {
                long ms = Long.parseLong(resume.trim());
                if (ms >= 1000L && ms <= 600000L) sResumeMs = ms;
            }
            String ready = System.getenv("RAYDOLAUNCH_RESUME_READY_MS");
            if (ready != null && ready.trim().length() > 0) {
                long ms = Long.parseLong(ready.trim());
                // A readiness bound of zero or "infinite" is not a bound.
                if (ms >= 100L && ms <= 60000L) sResumeReadyMs = ms;
            }
        } catch (Throwable ignored) {
        }
        // P12: per-session animation scales. The host forwards `RAYDO_ANIMATIONS`
        // (default `on`: real framework animation behaviour).
        try {
            String anim = System.getenv("RAYDO_ANIMATIONS");
            if (anim != null && anim.trim().length() > 0) {
                String v = anim.trim();
                if ("off".equalsIgnoreCase(v)) {
                    sAnimationsRequested = false;
                    sAnimationsRequestSource = "env:off";
                } else if ("on".equalsIgnoreCase(v)) {
                    sAnimationsRequested = true;
                    sAnimationsRequestSource = "env:on";
                } else {
                    System.out.println("RAYDOLAUNCH WARN RAYDO_ANIMATIONS=" + v
                            + " is not on|off; keeping animations on");
                    sAnimationsRequestSource = "env:invalid";
                }
            }
        } catch (Throwable ignored) {
        }
        try {
            maybeForkForTranslated();
            if ("1".equals(System.getenv("RAYDOLAUNCH_TRANSLATED"))) {
                int installed = RenderNat.installGuestFreeFunction();
                if (installed != 1) {
                    throw new IllegalStateException("installGuestFreeFunction -> " + installed);
                }
                System.out.println("RAYDOLAUNCH MARK guest-free-function installed");
                System.out.flush();
            }
        } catch (Throwable t) {
            Throwable u = unwrap(t);
            System.out.println("RAYDOLAUNCH WARN arm-zygote failed: " + u);
            u.printStackTrace(System.out);
            System.out.flush();
            Runtime.getRuntime().halt(1);
        }
        installAndroidMimeMap();
        System.out.println("RAYDOLAUNCH MARK resume-budget ms=" + sResumeMs
                + " ready_ms=" + sResumeReadyMs);
        System.out.flush();
        // A device's zygote installs the AndroidKeyStore provider once, before
        // any app process exists (ZygoteInit.warmUpJcaProviders). Raydo starts
        // dalvikvm64 directly, so the software provider is installed here —
        // before app code, which is where the platform has it.
        //
        // Three modes (K4):
        //  - explicit real / legacy enabling (`on|1|software`): eager real
        //    provider backed by the Session-private vault (RAYDO_ART_KEYSTORE=on).
        //  - explicit off (RAYDO_ART_KEYSTORE=off): diagnostic-off provider only,
        //    `AndroidKeyStore not found` plus the loud logcat breadcrumb.
        //  - omitted default (unset/empty/auto): lightweight first-use provider
        //    hook with zero vault/Binder/crypto work until the app really uses
        //    AndroidKeyStore; then it attaches the real provider once.
        try {
            String ks = System.getenv("RAYDO_ART_KEYSTORE");
            String mode = ks == null ? "" : ks.trim();
            if ("on".equalsIgnoreCase(mode) || "1".equals(mode) || "software".equalsIgnoreCase(mode)) {
                SoftwareKeyStore.install("/data/app-data/" + sPkg);
            } else if (mode.length() == 0 || "auto".equalsIgnoreCase(mode)) {
                SoftwareKeyStore.installFirstUse("/data/app-data/" + sPkg);
            } else {
                SoftwareKeyStore.installDiagnosticOff();
            }
        } catch (Throwable t) {
            System.out.println("RAYDOLAUNCH WARN keystore install: " + t);
        }
        try {
            run(t0);
        } catch (Throwable t) {
            Throwable u = unwrap(t);
            u.printStackTrace(System.out);
            System.out.println("RAYDOLAUNCH {\"outcome\":\"crash\",\"code\":\"GUEST_ERROR\",\"message\":\""
                    + esc(String.valueOf(u)) + "\"" + crashDetail(u) + "}");
            System.out.flush();
            System.exit(1);
        }
    }

    static int parseIntOrZero(String s) {
        try {
            return Integer.parseInt(s.trim());
        } catch (NumberFormatException ignored) {
            return 0;
        }
    }

    /**
     * W24: apply the image's **immutable** framework RROs the way
     * `AssetManager.createSystemAssetsInZygoteLocked` does on a device.
     *
     * <p>The zygote path loads `framework-res.apk` plus one
     * `ApkAssets.loadOverlayFromPath(idmap, PROPERTY_SYSTEM)` per immutable
     * overlay idmap reported by `OverlayConfig` (framework static overlays are
     * always on; nothing here is a switch). The Raydo sysroot has no
     * `/product/overlay`, so `OverlayConfig` finds nothing and the system
     * AssetManager would hold the un-overlaid `framework-res.apk` — whose
     * `config_buttonTextAllCaps` is `true`, against the product RRO's `false`
     * (W18 #2). {@code raydo-art} generates the idmaps with the image's own
     * `/system/bin/idmap2` and binds them at `/data/overlay`; this method adds
     * them to the *system* asset list, which {@code AssetManager.Builder} then
     * copies into every app {@code Resources} (it always starts with
     * `getSystem().getApkAssets()`).
     *
     * <p>Everything used here is stock framework code — `ApkAssets`,
     * `AssetManager.getApkAssets`, `setApkAssets` — no Raydo resource code and no
     * hardcoded attribute. An unusable idmap is reported and skipped, never
     * faked.
     */
    static void applySystemOverlays() {
        if (sOverlayIdmaps.isEmpty()) {
            System.out.println("RAYDOLAUNCH MARK overlays none (no static RRO idmap supplied)");
            return;
        }
        try {
            Class<?> amc = android.content.res.AssetManager.class;
            Class<?> aac = Class.forName("android.content.res.ApkAssets");
            int systemFlag = 0x1;
            try {
                java.lang.reflect.Field f = aac.getDeclaredField("PROPERTY_SYSTEM");
                f.setAccessible(true);
                systemFlag = f.getInt(null);
            } catch (Throwable ignored) {
            }
            Object system = amc.getMethod("getSystem").invoke(null);
            Object[] base = (Object[]) amc.getMethod("getApkAssets").invoke(system);
            java.lang.reflect.Method loadOverlay = null;
            for (java.lang.reflect.Method m : aac.getDeclaredMethods()) {
                if (!m.getName().equals("loadOverlayFromPath")) continue;
                Class<?>[] p = m.getParameterTypes();
                if (p.length == 2 && p[0] == String.class && p[1] == int.class) {
                    loadOverlay = m;
                    break;
                }
            }
            if (loadOverlay == null) throw new NoSuchMethodException("ApkAssets.loadOverlayFromPath(String,int)");
            loadOverlay.setAccessible(true);
            java.util.List<Object> all = new java.util.ArrayList<>();
            for (Object a : base) all.add(a);
            int loaded = 0;
            for (String idmap : sOverlayIdmaps.split(",")) {
                if (idmap.isEmpty()) continue;
                try {
                    all.add(loadOverlay.invoke(null, idmap, systemFlag));
                    loaded++;
                } catch (Throwable t) {
                    System.out.println("RAYDOLAUNCH MARK overlay-skipped " + idmap + " " + unwrap(t));
                }
            }
            Object[] array = all.toArray(new Object[0]);
            Object typed = java.lang.reflect.Array.newInstance(aac, array.length);
            for (int i = 0; i < array.length; i++) java.lang.reflect.Array.set(typed, i, array[i]);
            amc.getMethod("setApkAssets", typed.getClass(), boolean.class)
                    .invoke(system, typed, Boolean.TRUE);
            System.out.println("RAYDOLAUNCH MARK overlays applied=" + loaded + " base=" + base.length
                    + " total=" + array.length + " idmaps=" + sOverlayIdmaps);
        } catch (Throwable t) {
            System.out.println("RAYDOLAUNCH MARK overlays failed " + unwrap(t));
        }
    }

    /**
     * The guest paints every window on a software {@code Canvas} ({@code
     * ViewRootImpl.drawSoftware}). A window that needs {@code RenderNode}s is
     * recorded and replayed on the UI thread ({@code android.view.RenderNodeOverlay}),
     * so no window has a RenderThread: it costs 70 to 100 MB for each app, and its
     * animations are invisible to the settle check. {@code
     * ThreadedRenderer.sRendererEnabled} is the framework's own switch for "this
     * process must not do accelerated rendering"; without it a window that asks for
     * {@code FLAG_HARDWARE_ACCELERATED} would make a {@code ThreadedRenderer}. The GL
     * provider stays available for bitmap readbacks (hwui's {@code RenderProxy}).
     */
    static void disableWindowRenderer() {
        try {
            Class<?> tr = Class.forName("android.view.ThreadedRenderer");
            tr.getField("sRendererEnabled").setBoolean(null, false);
            System.out.println("RAYDOLAUNCH MARK window-renderer software (ThreadedRenderer.sRendererEnabled=false)");
        } catch (Throwable t) {
            System.out.println("RAYDOLAUNCH MARK window-renderer-disable failed " + unwrap(t));
        }
    }

    /** Guard against recursive crash reporting in the default uncaught exception handler. */
    static final java.util.concurrent.atomic.AtomicBoolean sUncaughtCrashing =
            new java.util.concurrent.atomic.AtomicBoolean(false);

    static boolean isRaydoProtocolLine(String line) {
        return line.startsWith("RAYDOLAUNCH")
                || line.startsWith("RAYDOPROBE")
                || line.startsWith("RAYDOTRACE")
                || line.startsWith("RAYDOSTUCK")
                || line.startsWith("RAYDOUNSUPPORTED")
                || line.startsWith("RAYDOCOMMITTEXT");
    }

    static boolean isRaydoProtocolBytes(byte[] bytes, int length) {
        if (length < 9) {
            return false;
        }
        int prefixLen = Math.min(length, 16);
        String prefix = new String(bytes, 0, prefixLen, java.nio.charset.StandardCharsets.UTF_8);
        return isRaydoProtocolLine(prefix);
    }

    /**
     * Line-buffered stream wrapper that mirrors every byte untouched to the
     * original process stream (`sOrigOut` / `sOrigErr`) -- whole lines at a
     * time under {@link #sOutLock}, so a record larger than the
     * `PrintStream` encoder's 8 KiB chunk is never split by a direct protocol
     * write from another thread -- while forwarding
     * non-protocol app lines to Android's logcat (`System.out` / `System.err`).
     * Raydo harness protocol lines (`RAYDOLAUNCH`, `RAYDOPROBE`, `RAYDOTRACE`,
     * `RAYDOSTUCK`, `RAYDOUNSUPPORTED`) are never buffered or sent to logcat so
     * host-guest IPC is completely unaffected.
     */
    static final class LogRedirectOutputStream extends java.io.OutputStream {
        /** A byte buffer that can say whether it starts a protocol record. */
        private static final class PendingLine extends java.io.ByteArrayOutputStream {
            PendingLine() {
                super(256);
            }

            synchronized boolean isProtocol() {
                return isRaydoProtocolBytes(buf, count);
            }
        }

        private static final int MAX_LOG_LINE = 4096;
        private static final ThreadLocal<Boolean> IN_LOG = new ThreadLocal<Boolean>();

        private final java.io.PrintStream orig;
        private final int priority;
        private final String tag;
        private final java.io.ByteArrayOutputStream lineBuf =
                new java.io.ByteArrayOutputStream(256);
        private boolean skipCurrentLine = false;
        /** Bytes of the current, not yet newline-terminated line for `orig`. */
        private final PendingLine origBuf = new PendingLine();
        /** A line with no newline past this size is passed through anyway. */
        private static final int MAX_PENDING_ORIG = 1 << 20;

        LogRedirectOutputStream(java.io.PrintStream orig, int priority, String tag) {
            this.orig = orig;
            this.priority = priority;
            this.tag = tag;
        }

        private void flushLineLocked() {
            if (!skipCurrentLine && lineBuf.size() > 0 && !Boolean.TRUE.equals(IN_LOG.get())) {
                byte[] bytes = lineBuf.toByteArray();
                int len = bytes.length;
                while (len > 0 && bytes[len - 1] == '\r') {
                    len--;
                }
                if (len > 0) {
                    String text = new String(bytes, 0, len, java.nio.charset.StandardCharsets.UTF_8);
                    if (!isRaydoProtocolLine(text)) {
                        IN_LOG.set(Boolean.TRUE);
                        try {
                            android.util.Log.println(priority, tag, text);
                        } catch (Throwable ignored) {
                        } finally {
                            IN_LOG.remove();
                        }
                    }
                }
            }
            lineBuf.reset();
            skipCurrentLine = false;
        }

        private void feedLocked(byte b) {
            if (b == '\n') {
                flushLineLocked();
                return;
            }
            if (skipCurrentLine) {
                return;
            }
            if (lineBuf.size() < MAX_LOG_LINE) {
                lineBuf.write(b);
                // Fast-path skip for large Raydo protocol lines (e.g. RAYDOPROBE JSON)
                // once we have enough prefix bytes to identify them.
                if (lineBuf.size() == 16) {
                    String prefix = new String(
                            lineBuf.toByteArray(), java.nio.charset.StandardCharsets.UTF_8);
                    if (isRaydoProtocolLine(prefix)) {
                        skipCurrentLine = true;
                        lineBuf.reset();
                    }
                }
            }
        }

        /** Pass every buffered byte to `orig` in one write under {@link #sOutLock}. */
        private void drainOrigLocked() {
            if (origBuf.size() == 0) {
                return;
            }
            boolean ensureLineStart = origBuf.isProtocol();
            byte[] bytes = origBuf.toByteArray();
            origBuf.reset();
            synchronized (sOutLock) {
                writeRawOrigLocked(orig, bytes, ensureLineStart);
                orig.flush();
            }
        }

        @Override
        public synchronized void write(int b) throws java.io.IOException {
            origBuf.write(b);
            if (b == '\n' || origBuf.size() >= MAX_PENDING_ORIG) {
                drainOrigLocked();
            }
            feedLocked((byte) b);
        }

        @Override
        public synchronized void write(byte[] b, int off, int len) throws java.io.IOException {
            int end = off + len;
            int lastNl = -1;
            for (int i = end - 1; i >= off; i--) {
                if (b[i] == '\n') {
                    lastNl = i;
                    break;
                }
            }
            if (lastNl >= 0) {
                // Complete line(s): emit buffered prefix + them atomically.
                origBuf.write(b, off, lastNl + 1 - off);
                drainOrigLocked();
                origBuf.write(b, lastNl + 1, end - lastNl - 1);
            } else {
                origBuf.write(b, off, len);
            }
            if (origBuf.size() >= MAX_PENDING_ORIG) {
                drainOrigLocked();
            }
            for (int i = off; i < end; i++) {
                feedLocked(b[i]);
            }
        }

        /**
         * An autoflushing {@code PrintStream} calls this after every encoder
         * chunk (8 KiB), so an unterminated protocol record stays pending until
         * its newline: draining it here would let a direct write split it.
         */
        @Override
        public synchronized void flush() throws java.io.IOException {
            if (!origBuf.isProtocol()) {
                drainOrigLocked();
            }
            synchronized (sOutLock) {
                orig.flush();
            }
        }
    }

    /**
     * The full stack trace of {@code t}, never empty. Android's {@code Log}
     * formatter returns "" when any link of the cause chain is an
     * {@code UnknownHostException}, which would hide an app's crash.
     */
    static String stackTraceText(Throwable t) {
        try {
            java.io.StringWriter text = new java.io.StringWriter(1024);
            java.io.PrintWriter writer = new java.io.PrintWriter(text);
            t.printStackTrace(writer);
            writer.flush();
            if (text.getBuffer().length() > 0) {
                return text.toString();
            }
        } catch (Throwable ignored) {
            // A null or hostile throwable: fall through to the one-line form.
        }
        try {
            return String.valueOf(t) + "\n";
        } catch (Throwable ignored) {
            return t.getClass().getName() + "\n";
        }
    }

    /**
     * Install the stock Android runtime diagnostics before any app code runs:
     * (1) redirect guest `System.err` -> logcat (`System.err`, priority W) and
     * `System.out` -> logcat (`System.out`, priority I) while preserving raw
     * `sOrigOut` / `sOrigErr` for Raydo host-guest IPC, and
     * (2) install a default `Thread.UncaughtExceptionHandler` that logs
     * `FATAL EXCEPTION` with stack trace to `AndroidRuntime` (priority E) and
     * emits a structured `RAYDOLAUNCH` crash line before exit.
     */
    static void installRuntimeDiagnostics() {
        try {
            System.setErr(new java.io.PrintStream(
                    new LogRedirectOutputStream(sOrigErr, android.util.Log.WARN, "System.err"),
                    true,
                    "UTF-8"));
            System.setOut(new java.io.PrintStream(
                    new LogRedirectOutputStream(sOrigOut, android.util.Log.INFO, "System.out"),
                    true,
                    "UTF-8"));
        } catch (Throwable ignored) {
        }
        Thread.setDefaultUncaughtExceptionHandler(new Thread.UncaughtExceptionHandler() {
            @Override
            public void uncaughtException(Thread t, Throwable e) {
                if (!sUncaughtCrashing.compareAndSet(false, true)) {
                    return;
                }
                Throwable cause = unwrap(e);
                String threadName = t != null ? t.getName() : "unknown";
                try {
                    StringBuilder msg = new StringBuilder();
                    msg.append("FATAL EXCEPTION: ").append(threadName).append('\n');
                    msg.append("Process: ").append(sPkg)
                            .append(", PID: ").append(android.os.Process.myPid()).append('\n');
                    msg.append(stackTraceText(cause));
                    android.util.Log.e("AndroidRuntime", msg.toString());
                } catch (Throwable ignored) {
                }
                try {
                    origWrite(sOrigErr, stackTraceText(cause));
                } catch (Throwable ignored) {
                }
                try {
                    origLine(sOrigOut, "RAYDOLAUNCH {\"outcome\":\"crash\",\"code\":\"GUEST_ERROR\","
                            + "\"thread\":\"" + esc(threadName) + "\","
                            + "\"message\":\"" + esc(String.valueOf(cause)) + "\""
                            + crashDetail(cause) + "}");
                } catch (Throwable ignored) {
                }
                System.exit(1);
            }
        });
    }

    private static void initSystemFontMapSharedMemory() {
        try {
            Class<?> tf = android.graphics.Typeface.class;
            java.lang.reflect.Field shmField = tf.getDeclaredField("sSystemFontMapSharedMemory");
            shmField.setAccessible(true);
            if (shmField.get(null) != null) {
                return;
            }
            Method loadPreinstalled = tf.getDeclaredMethod("loadPreinstalledSystemFontMap");
            loadPreinstalled.setAccessible(true);
            loadPreinstalled.invoke(null);
            Method getMap = tf.getDeclaredMethod("getSystemFontMap");
            getMap.setAccessible(true);
            Object map = getMap.invoke(null);
            if (!(map instanceof java.util.Map) || ((java.util.Map<?, ?>) map).isEmpty()) {
                return;
            }
            Method serialize = tf.getDeclaredMethod("serializeFontMap", java.util.Map.class);
            serialize.setAccessible(true);
            Object shm = serialize.invoke(null, map);
            if (shm == null) {
                return;
            }
            Method setMap = tf.getDeclaredMethod("setSystemFontMap", android.os.SharedMemory.class);
            setMap.setAccessible(true);
            setMap.invoke(null, shm);
        } catch (Throwable t) {
            System.out.println("RAYDOLAUNCH WARN initSystemFontMapSharedMemory: " + unwrap(t));
        }
    }

    static void run(long t0) throws Throwable {
        registerNatives();
        initSystemFontMapSharedMemory();
        initInitialRotation();
        installRuntimeDiagnostics();
        disableWindowRenderer();
        new File(sOut).mkdirs();
        Looper.prepareMainLooper();
        // A real Android process answers `IApplicationThread` transactions on a
        // binder looper thread (RuntimeInit starts the pool); the framework's
        // ApplicationThread then posts BIND_APPLICATION to the main looper.
        // A bare dalvikvm has no pool: the driver exports the same
        // IPCThreadState::joinThreadPool entry the P2f rung uses.
        Nat.load();
        // app_main normally constructs AndroidRuntime before the framework
        // runs; without it Process.setArgV0 (handleBindApplication) faults.
        int runtime = initAndroidRuntime(sPkg);
        if (runtime < 0) throw new IllegalStateException("initAndroidRuntime -> " + runtime);
        System.out.println("RAYDOLAUNCH MARK android-runtime ready rc=" + runtime);
        // The zygote keeps only the process of a debuggable app dumpable.
        if ((sAppFlags & ApplicationInfo.FLAG_DEBUGGABLE) == 0) {
            android.system.Os.prctl(
                    android.system.OsConstants.PR_SET_DUMPABLE, 0, 0, 0, 0);
        }
        if ("1".equals(System.getenv("RAYDOLAUNCH_WAIT_FOR_DEBUGGER"))) {
            System.out.println("RAYDOLAUNCH MARK wait-for-debugger");
            System.out.flush();
            try {
                android.os.Debug.waitForDebugger();
            } catch (Throwable t) {
                System.out.println("RAYDOLAUNCH WARN wait-for-debugger failed " + unwrap(t));
            }
            System.out.println("RAYDOLAUNCH MARK debugger-connected");
            System.out.flush();
        }
        // AOSP's process bootstrap: `ActivityThread.main` runs
        // `initializeMainlineModules()` once per app process, before
        // `Looper.prepareMainLooper()`/`attach()` and therefore long before
        // BIND_APPLICATION. It installs the mainline `ServiceManager` holders
        // the framework's service managers read in their constructors
        // (`TelephonyServiceManager`, `StatsServiceManager`, the media platform +
        // media `MediaServiceManager`, `BluetoothServiceManager`,
        // `NfcServiceManager`, `DeviceConfigServiceManager`).
        //
        // On a device every app process gets it from that one entry point. Raydo
        // builds the `ActivityThread` itself and never runs `main()`, so without
        // this call the holders stay null for *every* guest process and the
        // framework's own managers die in their constructors
        // (MODA11Y7: `MediaSessionManager.<init>` -> `MediaServiceManager` null,
        // RefApp's accessibility service `onCreate`). The list is the framework's
        // own, not a per-module guess: a module declares a
        // `process_initializer` only for a manager this call does not install
        // (see `ModuleManifest::process_initializers`), so nothing registers
        // twice.
        initializeMainlineModules();
        // ADR-0029 item 1: the extra framework initializers a module needs this
        // *process* to run and that AOSP's own `initializeMainlineModules()`
        // above does not install. The launcher forwards the attached modules'
        // `ModuleManifest::process_initializers` as `class#method#manager`
        // entries joined by ';'; the guest runs them here, exactly once, before
        // the app boots. Telephony and Bluetooth are *not* here: AOSP's call
        // already installs both, and their setters throw on a second call, so
        // declaring them would be a double registration. A session whose modules
        // declare none forwards nothing. Adding a module never touches this
        // code: it is one reflective loop over the manifest's data.
        String initializers = System.getenv("RAYDOLAUNCH_INITIALIZERS");
        if (initializers != null && !initializers.isEmpty()) {
            for (String entry : initializers.split(";")) {
                if (entry.isEmpty()) continue;
                String[] fields = entry.split("#");
                if (fields.length != 3) {
                    System.out.println("RAYDOLAUNCH WARN process-initializer malformed " + entry);
                    continue;
                }
                try {
                    // Both classes are hidden framework API (not in the SDK jar
                    // this guest source compiles against), so they are reached
                    // by reflection, the same way AppMain reaches `ActivityThread`
                    // and the platform font internals.
                    Class<?> initializerClass = Class.forName(fields[0]);
                    Class<?> managerClass = Class.forName(fields[2]);
                    Object manager = managerClass.getConstructor().newInstance();
                    java.lang.reflect.Method set =
                            initializerClass.getDeclaredMethod(fields[1], managerClass);
                    set.setAccessible(true);
                    set.invoke(null, manager);
                    System.out.println("RAYDOLAUNCH MARK process-initializer installed "
                            + fields[0] + "#" + fields[1]);
                } catch (Throwable t) {
                    System.out.println("RAYDOLAUNCH WARN process-initializer " + entry + ": "
                            + unwrap(t));
                }
            }
        }
        // R3: the runtime is up, so libsigchain exists with ART's own fault
        // handlers already in the chain. Installing ours now appends it *after*
        // them: it runs only on a fault ART declined, prints the fault address,
        // signal code, thread and ART's own `Backtrace`, and never claims the
        // signal (the guest still dies of it). `RAYDOART_CRASH_DUMP=0` disables.
        try {
            int crash = Nat.installCrashHandler();
            System.out.println("RAYDOLAUNCH MARK crash-handler rc=" + crash);
        } catch (Throwable t) {
            System.out.println("RAYDOLAUNCH WARN crash-handler unavailable " + t);
        }
        // P12: install the session animation scale before any framework animator
        // can start (before Activity attach and the app's first traversal).
        applyAnimations(sAnimationsRequested, sAnimationsRequestSource);
        // W24: the device's static RROs, before any framework `Resources` exists.
        applySystemOverlays();
        int looper = Nat.startBinderLooper();
        if (looper != 1) throw new IllegalStateException("startBinderLooper -> " + looper);
        System.out.println("RAYDOLAUNCH MARK binder-looper started");
        registerCameraFrameSink();

        Class<?> at = Class.forName("android.app.ActivityThread");
        Constructor<?> ctor = at.getDeclaredConstructor();
        ctor.setAccessible(true);
        Object thread = ctor.newInstance();
        Field fAppThread = at.getDeclaredField("mAppThread");
        fAppThread.setAccessible(true);
        IBinder appThread = (IBinder) fAppThread.get(thread);
        if (appThread == null) throw new IllegalStateException("ActivityThread.mAppThread == null");
        // W38: keep the real `IApplicationThread` interface object and the
        // ActivityThread so the AMS stand-in can deliver stock
        // `ClientTransaction`s in-process (with real `Binder` activity tokens,
        // which `Parcel.marshall()` refuses to carry over the peer byte pipe).
        sThread = thread;
        sClient = iatClient(appThread);
        byte[] bind = buildBindApplicationRequest();
        pushToPeer(1, bind, sWatcherOffset, sUiAutomationOffset);
        System.out.println("RAYDOLAUNCH MARK bind-request-pushed bytes=" + bind.length);
        byte[] display = buildDisplayInfoReply();
        pushReplyTemplate("android.hardware.display.IDisplayManager", 1, display);
        System.out.println("RAYDOLAUNCH MARK displayinfo-reply-pushed bytes=" + display.length);
        // MPROC1: `IPackageManager.getApplicationInfo` (code 9) is **not**
        // answered from a guest-built template any more. The template ignored
        // the request's package argument, so with a second package installed
        // `getApplicationInfo("other.package")` (and therefore
        // `createPackageContext`, `LoadedApk` for that package, and every
        // per-package resolver) returned the launched app's own
        // `ApplicationInfo`. The host package manager answers code 9 for the
        // package the caller asked for, and its codec is the API-34
        // `ApplicationInfo.writeToParcel` layout (proved by the multi-package
        // probe + `scenarios/mproc1-*.yaml`).
        Method attach = at.getDeclaredMethod("attach", boolean.class, long.class);
        attach.setAccessible(true);
        long seq = System.currentTimeMillis();
        try {
            attach.invoke(thread, false, seq);
        } catch (InvocationTargetException e) {
            throw e.getCause() != null ? e.getCause() : e;
        }
        System.out.println("RAYDOLAUNCH MARK attach-returned startSeq=" + seq);
        // ActivityThread.main sets sMainThreadHandler once after attach() so
        // background callers (e.g. SharedPreferencesImpl.EditorImpl.notifyListeners)
        // can post to the main Looper (AOSP ActivityThread.java:8581-8583).
        // Preserve any handler already initialized by attach().
        Field fMainThreadHandler = at.getDeclaredField("sMainThreadHandler");
        fMainThreadHandler.setAccessible(true);
        if (fMainThreadHandler.get(null) == null) {
            Method getHandler = at.getDeclaredMethod("getHandler");
            getHandler.setAccessible(true);
            Object mainHandler = getHandler.invoke(thread);
            if (mainHandler == null) {
                throw new IllegalStateException("ActivityThread.getHandler() == null");
            }
            fMainThreadHandler.set(null, mainHandler);
            System.out.println("RAYDOLAUNCH MARK main-thread-handler initialized");
        } else {
            System.out.println("RAYDOLAUNCH MARK main-thread-handler preserved");
        }
        if (System.getenv("RAYDOLAUNCH_PROBE") != null) probeDisplayInfoParcel();

        // The framework's own main-thread message tracing (`Looper.setMessageLogging`,
        // the facility AMS and `Looper`-based tools use): every dispatched message
        // is printed with its handler and `what`, so "110 = BIND_APPLICATION" and
        // "159 = EXECUTE_TRANSACTION" start/finish lines are the logcat-equivalent
        // proof that the real `handleBindApplication` / `TransactionExecutor` ran
        // to completion on the main thread.
        if (!instrumented()) installLooperTrace();
        // W27 item 3: a second-Activity start currently reaches
        // IActivityTaskManager.startActivity, whose Intent parcelable codec is
        // owned by another component and rejects the request. Rather than let
        // the binder exception kill the guest (W22's "guest ended after the
        // gesture"), install a guest-side guard that returns START_SUCCESS and
        // publishes a structured UNSUPPORTED_ANDROID_API marker naming the call.
        // The app keeps running; no state is fabricated.
        installStartActivityGuard();
        sHostLaunchAwaitingObservation =
                System.getenv("RAYDOLAUNCH_HOST_SCHEDULES") != null
                        && "activity-resumed".equals(sUntil)
                        && sActivity != null;
        installTopFinishHook();
        // U3: read control lines before the watcher runs, so a ROTATE sent
        // during startup/attach is consumed even before the first traversal.
        startControlReader(null);

        // The bindApplication H message is already posted; run the real main
        // looper. The watcher acts as the AMS side of the protocol: it waits for
        // the real `Application` to exist, then (for activity-resumed) sends the
        // one ClientTransaction AMS would send.
        startWatcher(thread, at, appThread);
        // MPROC1: the scripted activity-result watcher. The agent scripts the
        // answer a share sheet / picker would give (session control op
        // `raydo_service_ctl {module:"intents", op:"result"}`); the launcher
        // writes it to this run's own `/data/out/launch/activity-result.json`
        // and this thread delivers it as the framework's own
        // `ActivityResultItem` transaction, acking in `activity-result.ack`.
        startResultWatcher();
        // Frame-clock probe (L1): post a real `Choreographer` frame callback on
        // the main thread *before* the looper runs. `Choreographer.getInstance()`
        // builds the `DisplayEventReceiver` (ISurfaceComposer →
        // createDisplayEventConnection → stealReceiveChannel → BitTube) and
        // registers the BitTube's receive fd with the main `Looper`; the callback
        // can only fire if a 216-byte vsync event actually arrives on that fd from
        // the Rust clock, and `Choreographer$FrameData.update` also calls
        // `getLatestVsyncEventData` (the parcelable reply), so a frame proves both
        // halves. This is the same receiver instance `ViewRootImpl`'s constructor
        // gets (Choreographer is a ThreadLocal). Off by default.
        // `launch.rs`'s sandbox clears the environment and re-seeds a fixed
        // allowlist (`RAYDOLAUNCH_PROBE`, not `RAYDOLAUNCH_FRAME_PROBE`), so both
        // spellings enable the diagnostic probe. The frame probe's own name is
        // preferred; `RAYDOLAUNCH_PROBE` is the one the launcher actually forwards.
        if (System.getenv("RAYDOLAUNCH_FRAME_PROBE") != null
                || System.getenv("RAYDOLAUNCH_PROBE") != null) {
            postFrameProbe();
        }
        try {
            Looper.loop();
        } catch (Throwable fatal) {
            // The real main looper stops at the first uncaught exception, exactly
            // as `AndroidRuntime` does. The lifecycle state the framework had
            // already reached is still readable, so record it before exiting:
            // `handleResumeActivity` runs `performResumeActivity` (Activity.onResume)
            // *before* `WindowManagerGlobal.addView`, so a window-path throw does
            // not undo the resume.
            if (instrumented()) {
                // The runner's own handler reports the crashing test first; it
                // then calls the default handler, which ends the process.
                Thread main = Thread.currentThread();
                main.getUncaughtExceptionHandler().uncaughtException(main, fatal);
            }
            boolean resumed = recordResumeAfterLooperFailure(thread, at, fatal);
            Throwable cause = unwrap(fatal);
            try {
                StringBuilder msg = new StringBuilder();
                msg.append("FATAL EXCEPTION: main\n");
                msg.append("Process: ").append(sPkg)
                        .append(", PID: ").append(android.os.Process.myPid()).append('\n');
                msg.append(stackTraceText(cause));
                android.util.Log.e("AndroidRuntime", msg.toString());
            } catch (Throwable ignored) {
            }
            // The stack is the diagnosis of the *next* wall: print it before the
            // one-line outcome so a `--until activity-resumed` run that got past
            // the resume still names what stopped it.
            origWrite(sOrigOut, stackTraceText(cause)
                    + "RAYDOLAUNCH {\"outcome\":\"crash\",\"code\":\"LOOPER_THREW\","
                    + "\"activity_resumed\":" + resumed + ",\"message\":\""
                    + esc(String.valueOf(cause)) + "\""
                    + crashDetail(cause) + "}\n");
            System.exit(1);
            return;
        }

        long wall = System.currentTimeMillis() - t0;
        if (!sApplicationCreated) {
            System.out.println("RAYDOLAUNCH {\"outcome\":\"crash\",\"code\":\"NO_APPLICATION\"}");
            System.exit(1);
        }
        String result = "{\"outcome\":\"ok\",\"package\":\"" + esc(sPkg) + "\",\"apk\":\""
                + esc(sApk) + "\",\"application_created\":true,\"until\":\"" + esc(sUntil)
                + "\",\"activity_launched\":" + (sActivityResumed ? "true" : "false")
                + ",\"finish_during_create\":" + (sFinishDuringCreate ? "true" : "false")
                + ",\"wall_ms\":" + wall + "}";
        write(new File(sOut, "launch.json"), result);
        System.out.println("RAYDOLAUNCH " + result);
        System.out.flush();
        // Dalvik's main thread has quit its looper; exit explicitly so the
        // process does not wait for non-daemon binder threads.
        System.exit(0);
    }

    /**
     * W5 diagnostic: why the first traversal did not draw. Prints the real
     * `ViewRootImpl` state after the hold (surface validity, visibility, first
     * traversal, display state, BLAST queue, dirty rect). Nothing is modified.
     */
    static void probeViewRoot(Object activity) {
        try {
            Object window = activity.getClass().getMethod("getWindow").invoke(activity);
            Object decor = window.getClass().getMethod("getDecorView").invoke(window);
            java.lang.reflect.Method m = Class.forName("android.view.View")
                    .getMethod("getViewRootImpl");
            Object vr = m.invoke(decor);
            if (vr == null) {
                System.out.println("RAYDOLAUNCH MARK viewroot-probe: no ViewRootImpl");
                return;
            }
            // Field reads only. W6: `Surface.isValid()` takes the Java
            // `Surface` monitor that `Surface.lockCanvas` holds across
            // `nativeLockCanvas`, so probing it here deadlocked the watcher
            // against a draw that is in flight (ART dump in
            // results/art-runtime/W6.md §3). `mSurface != null` and
            // `isValid` are equivalent for this diagnostic.
            Object surface = get(vr, "mSurface");
            Object attach = get(vr, "mAttachInfo");
            Object view = get(vr, "mView");
            Object dirty = get(vr, "mDirty");
            // `getHostVisibility()` is the value `performTraversals` gates
            // `performDraw` on (`mAppVisible ? mView.getVisibility() : GONE`).
            // `mViewVisibility` is only the value stored at the *end* of a
            // traversal, so it stays at its constructor default (GONE) while a
            // draw is in flight even though the window is visible.
            Object hostVisibility = "<n/a>";
            try {
                java.lang.reflect.Method hv = vr.getClass().getDeclaredMethod("getHostVisibility");
                hv.setAccessible(true);
                hostVisibility = hv.invoke(vr);
            } catch (Throwable t) {
                hostVisibility = "<" + t + ">";
            }
            System.out.println("RAYDOLAUNCH MARK viewroot-probe surface_valid="
                    + (surface != null)
                    + " view_visibility=" + get(vr, "mViewVisibility")
                    + " host_visibility=" + hostVisibility
                    + " app_visible=" + get(vr, "mAppVisible")
                    + " decor_visibility=" + (view == null ? "null" : get(view, "mViewFlags"))
                    + " first=" + get(vr, "mFirst")
                    + " display_state=" + (attach == null ? "null" : get(attach, "mDisplayState"))
                    + " renderer=" + (attach == null ? "null" : get(attach, "mThreadedRenderer"))
                    + " dirty=" + dirty
                    + " layout_requested=" + get(vr, "mLayoutRequested")
                    + " last_touch=" + get(vr, "mLastTouchPoint")
                    + " touch_source=" + get(vr, "mLastTouchSource")
                    + " touch_device=" + get(vr, "mLastTouchDeviceId")
                    + " pending_input=" + get(vr, "mPendingInputEventCount")
                    + " in_touch_mode=" + (attach == null ? "null" : get(attach, "mInTouchMode"))
                    + " has_focus=" + (attach == null ? "null" : get(attach, "mHasWindowFocus")));
        } catch (Throwable x) {
            System.out.println("RAYDOLAUNCH MARK viewroot-probe failed " + x);
        }
    }

    /**
     * I2 read-only input probe: walks the live decor view and prints the
     * counter's text plus the Increment button's window-local bounds (the
     * coordinate space an `InputChannel` MotionEvent uses). Nothing is
     * touched or invoked; this only reads layout state.
     */
    static void probeInputTree(Object activity) {
        try {
            Object window = activity.getClass().getMethod("getWindow").invoke(activity);
            Object decor = window.getClass().getMethod("getDecorView").invoke(window);
            if (!(decor instanceof View)) {
                System.out.println("RAYDOLAUNCH MARK input-probe: no decor view");
                return;
            }
            StringBuilder tree = new StringBuilder();
            walkViews((View) decor, 0, tree);
            System.out.println("RAYDOLAUNCH MARK input-probe count_text=" + sCountText
                    + " inc_bounds=" + sIncBounds + " tree={" + tree + "}");
        } catch (Throwable x) {
            System.out.println("RAYDOLAUNCH MARK input-probe failed " + x);
        }
    }

    static String sCountText = "<none>";
    static String sIncBounds = "<none>";

    /**
     * W23: only ask the resource table for names of ids that can carry a
     * package id.
     *
     * <p>Android resource ids are {@code 0xPPTTEEEE} (package/type/entry); a
     * package byte of 0 is not a resource id at all. Runtime ids produced by
     * {@link View#generateViewId()} start at 1 and stay below 0x01000000, and
     * React Native tags every view it creates with one. Resolving those through
     * {@code Resources} makes libandroidfw log one ERROR per lookup
     * (`AssetManager2::FindEntry`: "Invalid resource ID 0x%08x."), so the probe
     * itself produced ~14 spurious error lines per 50 ms sample of an RN app
     * (W23 measured 7 generated ids x 2 lookups x 327 samples = 4578 lines) and
     * they looked like an app failure in every log review. On a device the same
     * call throws {@code NotFoundException}, which is why the probe already
     * treated it as "no name"; skipping the lookup keeps the tree identical and
     * stops the probe from writing ERROR-level lines it did not earn.
     */
    static boolean isResourceId(int id) {
        return id != View.NO_ID && (id >>> 24) != 0;
    }

    static void walkViews(View v, int depth, StringBuilder tree) {
        try {
            String idName = "";
            try {
                int id = v.getId();
                if (isResourceId(id)) {
                    idName = v.getResources().getResourceEntryName(id);
                }
            } catch (Throwable ignored) {
            }
            String text = "";
            if (v instanceof TextView) {
                CharSequence cs = ((TextView) v).getText();
                text = cs == null ? "" : cs.toString();
            }
            int[] loc = new int[2];
            v.getLocationInWindow(loc);
            String row = depth + ":" + v.getClass().getSimpleName()
                    + (idName.isEmpty() ? "" : "#" + idName)
                    + (text.isEmpty() ? "" : "='" + text + "'")
                    + "@" + v.getWidth() + "x" + v.getHeight()
                    + "+" + loc[0] + "+" + loc[1]
                    + (v.getVisibility() == View.VISIBLE ? "" : "(vis=" + v.getVisibility() + ")");
            if (tree.length() < 3000) {
                if (tree.length() > 0) tree.append(' ');
                tree.append(row);
            }
            if ("count".equals(idName)) sCountText = text;
            if ("inc".equals(idName)) {
                sIncBounds = "[" + loc[0] + "," + loc[1] + " - "
                        + (loc[0] + v.getWidth()) + "," + (loc[1] + v.getHeight()) + "]"
                        + " center=" + (loc[0] + v.getWidth() / 2) + ","
                        + (loc[1] + v.getHeight() / 2);
            }
            if (v instanceof ViewGroup) {
                ViewGroup g = (ViewGroup) v;
                for (int i = 0; i < g.getChildCount(); i++) {
                    View child = ViewChildren.childAt(g, i);
                    if (child != null) walkViews(child, depth + 1, tree);
                }
            }
        } catch (Throwable ignored) {
        }
    }

    // ------------------------------------------------------- live UI probe (W10)

    /** P3b: wakeup for the probe thread, so a host request is not a 50 ms wait. */
    static final Object sProbeWake = new Object();
    static boolean sProbeRequested = false;
    static boolean sProbeTextLayouts = false;
    /**
     * CR1FIX #20: count of host WINDOW commands the guest has finished
     * processing, and how many of those failed. Bumped only AFTER the new bounds
     * were applied and the relayout choreography ran (or the command failed), then
     * a probe is requested; every sample reports the pair as it was when its tree
     * walk started, so a host can tell a post-apply tree from an older one.
     */
    static final java.util.concurrent.atomic.AtomicLong sWindowCmdDone =
            new java.util.concurrent.atomic.AtomicLong();
    static final java.util.concurrent.atomic.AtomicLong sWindowCmdFailed =
            new java.util.concurrent.atomic.AtomicLong();

    static void windowCmdFinished(boolean failed) {
        if (failed) sWindowCmdFailed.incrementAndGet();
        sWindowCmdDone.incrementAndGet();
        sDirtyAtMs = 0;
        sTreeDirty.set(true);
        synchronized (sProbeWake) {
            sProbeRequested = true;
            sProbeWake.notifyAll();
        }
    }

    /**
     * Complete a window update. App-initiated PiP updates (``PIPWINDOW``) still
     * wake the probe and mark the tree dirty, but do not consume the host's
     * multi-window WINDOW command acknowledgement counter.
     */
    static void windowCommandFinished(boolean failed, boolean countCommand) {
        if (countCommand) {
            windowCmdFinished(failed);
            return;
        }
        sDirtyAtMs = 0;
        sTreeDirty.set(true);
        synchronized (sProbeWake) {
            sProbeRequested = true;
            sProbeWake.notifyAll();
        }
    }

    static final java.util.concurrent.atomic.AtomicLong sTimeCmdDone =
            new java.util.concurrent.atomic.AtomicLong();
    static final java.util.concurrent.atomic.AtomicLong sTimeCmdFailed =
            new java.util.concurrent.atomic.AtomicLong();
    static volatile String sTimeCmdError = "";
    static volatile long sTimeOffsetMs = 0;

    // U3: rotation command counters. A probe sample reports the guest's own
    // count of finished/failed ROTATE commands at the start of its walk, the
    // same ack rule WINDOW/TIME already use. The count is bumped only after the
    // configuration dispatch (or the same-rotation no-op) completed, and the
    // current rotation travels with every sample.
    static final java.util.concurrent.atomic.AtomicLong sRotationCmdDone =
            new java.util.concurrent.atomic.AtomicLong();
    static final java.util.concurrent.atomic.AtomicLong sRotationCmdFailed =
            new java.util.concurrent.atomic.AtomicLong();
    static volatile String sRotationCmdError = "";
    static volatile int sPendingRotationTarget = -1;
    static volatile boolean sRotationRetryArmed = false;
    static volatile boolean sControlReaderStarted = false;

    static void rotationCmdFinished(boolean failed, String error) {
        if (failed) {
            sRotationCmdError = error == null ? "" : error;
            sRotationCmdFailed.incrementAndGet();
        } else {
            sRotationCmdError = "";
        }
        sRotationCmdDone.incrementAndGet();
        sDirtyAtMs = 0;
        sTreeDirty.set(true);
        synchronized (sProbeWake) {
            sProbeRequested = true;
            sProbeWake.notifyAll();
        }
    }

    /** Finished/failed counters for one kind of live configuration command. */
    static final class ConfigCmd {
        long done;
        long failed;
        String error = "";
        int layoutDirection = -1;

        void finish(String name, String detail, String failure) {
            finish(name, detail, failure, -1);
        }

        /**
         * Count one finished LOCALE, DENSITY or THEME command (`error` null on success),
         * print its `<name>-done`/`<name>-failed` mark and wake the probe, whose
         * next sample carries the counters to the host as the acknowledgement.
         */
        void finish(String name, String detail, String failure, int layoutDirection) {
            synchronized (this) {
                done++;
                if (failure != null) failed++;
                error = failure == null ? "" : failure;
                this.layoutDirection = layoutDirection;
            }
            System.out.println("RAYDOLAUNCH MARK " + name + (failure == null ? "-done " : "-failed ")
                    + detail + (failure == null ? "" : " " + failure));
            System.out.flush();
            sDirtyAtMs = 0;
            sTreeDirty.set(true);
            synchronized (sProbeWake) {
                sProbeRequested = true;
                sProbeWake.notifyAll();
            }
        }

        synchronized String json() {
            return "{\"done\":" + done + ",\"failed\":" + failed
                    + ",\"error\":\"" + jesc(error) + "\""
                    + (layoutDirection >= 0 ? ",\"layout_direction\":" + layoutDirection : "")
                    + "}";
        }
    }

    static final ConfigCmd sLocaleCmd = new ConfigCmd();
    static final ConfigCmd sDensityCmd = new ConfigCmd();
    /** Null until the first `RELOAD`, so that other sessions report nothing about it. */
    static volatile ConfigCmd sReloadCmd;
    static volatile String sReloadResult = "null";
    static final ConfigCmd sThemeCmd = new ConfigCmd();

    static void timeCmdFinished(boolean failed, String error) {
        if (failed) {
            sTimeCmdError = error == null ? "" : error;
            sTimeCmdFailed.incrementAndGet();
        } else {
            sTimeCmdError = "";
        }
        sTimeCmdDone.incrementAndGet();
        sDirtyAtMs = 0;
        sTreeDirty.set(true);
        synchronized (sProbeWake) {
            sProbeRequested = true;
            sProbeWake.notifyAll();
        }
    }

    static String systemPropertyGet(java.lang.reflect.Method get, String key) {
        try {
            Object value = get.invoke(null, key, "");
            return value == null ? "" : String.valueOf(value);
        } catch (Throwable t) {
            return "";
        }
    }

    static void installTimeZoneSupplier(java.lang.reflect.Method get) {
        try {
            Class<?> hooks = Class.forName("dalvik.system.RuntimeHooks");
            java.util.function.Supplier<String> supplier = new java.util.function.Supplier<String>() {
                @Override
                public String get() {
                    return systemPropertyGet(get, "persist.sys.timezone");
                }
            };
            hooks.getMethod("setTimeZoneIdSupplier", java.util.function.Supplier.class)
                    .invoke(null, supplier);
        } catch (Throwable ignored) {
        }
    }

    static void markTimeFailed(String message) {
        String safe = message == null ? "" : message.replace('\n', ' ').replace('\r', ' ');
        System.out.println("RAYDOLAUNCH MARK time-failed " + safe);
        System.out.flush();
        timeCmdFinished(true, safe);
    }

    static void applyTimeZoneCommand(String tz) {
        String oldTz = "";
        String oldConfidence = "";
        String oldDefaultId = "";
        boolean propsChanged = false;
        try {
            if (tz == null || tz.isEmpty()) {
                throw new IllegalArgumentException("timezone id is empty");
            }
            boolean known = false;
            for (String id : java.util.TimeZone.getAvailableIDs()) {
                if (id.equals(tz)) {
                    known = true;
                    break;
                }
            }
            if (!known) {
                throw new IllegalArgumentException("unknown IANA timezone id: " + tz);
            }
            Class<?> sp = Class.forName("android.os.SystemProperties");
            java.lang.reflect.Method get = sp.getMethod("get", String.class, String.class);
            java.lang.reflect.Method set = sp.getMethod("set", String.class, String.class);
            oldTz = systemPropertyGet(get, "persist.sys.timezone");
            oldConfidence = systemPropertyGet(get, "persist.sys.timezone_confidence");
            oldDefaultId = java.util.TimeZone.getDefault().getID();
            installTimeZoneSupplier(get);
            set.invoke(null, "persist.sys.timezone", tz);
            propsChanged = true;
            set.invoke(null, "persist.sys.timezone_confidence", "100");
            String readBack = systemPropertyGet(get, "persist.sys.timezone");
            if (!tz.equals(readBack)) {
                throw new IllegalStateException("persist.sys.timezone readback was '" + readBack
                        + "', expected '" + tz + "'");
            }
            String confidenceBack = systemPropertyGet(get, "persist.sys.timezone_confidence");
            if (!"100".equals(confidenceBack)) {
                throw new IllegalStateException("persist.sys.timezone_confidence readback was '"
                        + confidenceBack + "', expected '100'");
            }
            java.util.TimeZone.setDefault(null);
            String applied = java.util.TimeZone.getDefault().getID();
            if (!tz.equals(applied)) {
                java.util.TimeZone.setDefault(java.util.TimeZone.getTimeZone(tz));
                applied = java.util.TimeZone.getDefault().getID();
            }
            if (!tz.equals(applied)) {
                throw new IllegalStateException("TimeZone.getDefault().getID() is '" + applied
                        + "' after setting '" + tz + "'");
            }
            timeCmdFinished(false, "");
        } catch (Throwable t) {
            if (propsChanged) {
                try {
                    Class<?> sp = Class.forName("android.os.SystemProperties");
                    java.lang.reflect.Method set = sp.getMethod("set", String.class, String.class);
                    set.invoke(null, "persist.sys.timezone", oldTz);
                    set.invoke(null, "persist.sys.timezone_confidence", oldConfidence);
                } catch (Throwable ignored) {
                }
            }
            try {
                if (!oldDefaultId.isEmpty()) {
                    java.util.TimeZone.setDefault(java.util.TimeZone.getTimeZone(oldDefaultId));
                }
            } catch (Throwable ignored) {
            }
            markTimeFailed(String.valueOf(unwrap(t)));
        }
    }

    static void applyTimeCommand(String argument) {
        try {
            long offsetMs;
            try {
                offsetMs = Long.parseLong(argument);
            } catch (Throwable bad) {
                throw new IllegalArgumentException("TIME needs an integer offset_ms, got '" + argument + "'");
            }
            long oldOffset = sTimeOffsetMs;
            long before = System.currentTimeMillis();
            int rc = RenderNat.setTimeOffset(offsetMs);
            if (rc != 1) {
                throw new IllegalStateException("RenderNat.setTimeOffset returned " + rc
                        + " (libartshim clock offset hook unavailable)");
            }
            long after = System.currentTimeMillis();
            double expectedDelta = (double) offsetMs - (double) oldOffset;
            double actualDelta = (double) after - (double) before;
            if (Math.abs(actualDelta - expectedDelta) > 2000.0) {
                RenderNat.setTimeOffset(oldOffset);
                throw new IllegalStateException("clock offset verify failed: expected delta "
                        + expectedDelta + " ms, observed " + actualDelta + " ms");
            }
            sTimeOffsetMs = offsetMs;
            timeCmdFinished(false, "");
        } catch (Throwable t) {
            markTimeFailed(String.valueOf(unwrap(t)));
        }
    }
    /**
     * SETTLE5: the probe channel's own liveness facts, so a host that waits for
     * a sample can never be left guessing whether its wake reached the guest.
     * `sProbePostedMs` is when the probe thread handed a sample to the main
     * looper, `sProbePending` is whether that runnable is still queued (the main
     * thread is busy or blocked), and `sLastWakeMarkMs` rate-limits the MARK.
     */
    static volatile long sProbePostedMs = 0;
    static volatile boolean sProbePending = false;
    static volatile long sLastWakeMarkMs = 0;
    /**
     * SETTLE5: the host's demand channel is this control thread. Once it has
     * ended (stdin EOF/close, a dead reader), no `PROBE` wake can ever arrive
     * again, so the 5 s idle fallback would be the only sample source and every
     * strict settle (1.5 s deadline) would time out on a *healthy, idle*
     * screen. A dead control channel switches the fallback to a fast poll: the
     * sample is still a real probe sample with the same settle rule, so this can
     * never turn a stale observation into a pass — it only keeps the screen
     * observable without the demand wake.
     */
    static volatile boolean sProbeControlDead = false;

    // ------------------------------------------------- P10: view-dirty probe
    //
    // P3 measured ~19.4 full tree walks/s on an idle screen because the probe
    // thread polled every 50 ms. P10 makes the walk event-driven: a listener on
    // every attached root marks the tree dirty (and bumps a generation) on
    // layout, draw, window attach/detach and focus change. Listeners never walk
    // and never serialise; they only set a flag and wake the probe thread. The
    // thread emits at most one sample per debounce window (one frame), and a
    // slow poll remains the fallback so a missed event can only delay a sample,
    // never stop it (canvases / draws we do not observe).
    static final java.util.concurrent.atomic.AtomicBoolean sTreeDirty =
            new java.util.concurrent.atomic.AtomicBoolean(false);
    static volatile long sDirtyAtMs = 0;
    static volatile long sViewGeneration = 0;
    /** Roots whose ViewTreeObserver already has our listeners (identity map). */
    static java.lang.reflect.Method sNextFrameNumber;
    /** UI thread only. */
    static final java.util.WeakHashMap<View, LastDraw> sLastDraws =
            new java.util.WeakHashMap<View, LastDraw>();
    static final java.util.IdentityHashMap<View, Boolean> sWatchedRoots =
            new java.util.IdentityHashMap<View, Boolean>();

    // --------------------------------------------- P12: agent animations flag
    //
    // Real Android's `animator_duration_scale` reaches the framework as
    // `ValueAnimator.setDurationScale` (WMS `getCurrentAnimatorScale` at
    // `WindowManagerGlobal` init, then `IWindowSessionCallback` on changes).
    // Raydo has no SettingsProvider, so the launcher (the WMS host) reports the
    // same scale and the guest installs it at the same framework point. This
    // is the scale every ValueAnimator/ObjectAnimator/StateListAnimator and the
    // native RenderNodeAnimator read; transition/window chrome on a device is
    // WMS-side and Raydo's WMS runs no transition animations.
    static volatile boolean sAnimationsOn = true;
    static volatile float sAnimationsScale = 1.0f;
    static volatile boolean sAnimationsApplied = false;
    static volatile String sAnimationsSource = "default";

    static void applyAnimations(boolean on, String source) {
        float scale = on ? 1.0f : 0.0f;
        boolean applied = false;
        try {
            Class<?> va = Class.forName("android.animation.ValueAnimator");
            Method set = va.getMethod("setDurationScale", float.class);
            set.invoke(null, scale);
            try {
                Object read = va.getMethod("getDurationScale").invoke(null);
                if (read instanceof Number) scale = ((Number) read).floatValue();
            } catch (Throwable ignored) {
            }
            applied = true;
        } catch (Throwable t) {
            System.out.println("RAYDOLAUNCH WARN animations apply failed: "
                    + unwrap(t));
        }
        sAnimationsOn = on;
        sAnimationsScale = scale;
        sAnimationsApplied = applied;
        sAnimationsSource = source;
        System.out.println("RAYDOLAUNCH MARK animations on=" + on + " scale=" + scale
                + " applied=" + applied + " source=" + source);
        System.out.flush();
    }

    // ------------------------------------------------ P11: event-strict settle
    //
    // Strict settle is event-only (P12, owner decision 2026-11-12). The guest
    // reports whether the framework's own UI work is finished, so the host can
    // bind a settled observation without a fixed delay.
    // The checks are read-only field reads / getters on the UI thread.
    static volatile Object sLastLiveActivity;
    static volatile long sLastDrawMs = 0;
    static volatile long sDrawSeq = 0;
    static volatile String sWindowSignature = "";
    static volatile long sWindowSignatureAtMs = 0;
    static long sSettleHorizonMs = -1;

    static long settleHorizonMs() {
        if (sSettleHorizonMs < 0) {
            sSettleHorizonMs = envLong("RAYDO_STRICT_SETTLE_HORIZON_MS", 256);
        }
        return sSettleHorizonMs;
    }

    /** P11: what the framework says about pending UI work at this sample. */
    static final class SettleSignals {
        boolean settled;
        final ArrayList<String> pending = new ArrayList<String>();
        int frameCallbacks;
        /** H15: ANIMATION-queue callback class names (P10_PROBE_ANIM_TRACE only). */
        final ArrayList<String> animCallbacks = new ArrayList<String>();
        final ArrayList<String> infiniteAnimators = new ArrayList<String>();
        final ArrayList<String> activeViewAnimations = new ArrayList<String>();
        final ArrayList<String> changingRegions = new ArrayList<String>();
        long queueDueMs = -1;
        long horizonMs;
        long windowStableMs;
        /** H15: the window's touch-mode answer when this sample was built. */
        boolean inTouchMode;
        /** ROT8: the app's last window is gone and every Activity is destroyed. */
        boolean windowGone;

        void add(String reason) {
            for (int i = 0; i < pending.size(); i++) {
                if (pending.get(i).equals(reason)) return;
            }
            if (pending.size() < 12) pending.add(reason);
        }
    }

    /**
     * H15 diagnostic (P10_PROBE_ANIM_TRACE=1 only): name the running framework
     * animators. `AnimationHandler$1` is the animator *pump*; the animator that
     * keeps drawing a relaunched Activity is one of the `AnimationHandler`
     * callbacks, so read that list and describe each entry (`ValueAnimator`
     * duration/target/property). Read-only reflection, never throws.
     */
    static String animationHandlerDump() {
        try {
            Class<?> ah = Class.forName("android.animation.AnimationHandler");
            Object inst = ah.getMethod("getInstance").invoke(null);
            Object local = staticField(ah, "mAnimationCallbacks");
            Object callbacks = local instanceof ThreadLocal
                    ? ((ThreadLocal<?>) local).get() : get(inst, "mAnimationCallbacks");
            if (!(callbacks instanceof java.util.List)) return null;
            java.util.List<?> list = (java.util.List<?>) callbacks;
            StringBuilder b = new StringBuilder();
            for (int i = 0; i < list.size() && i < 4; i++) {
                Object cb = list.get(i);
                if (cb == null) continue;
                if (b.length() > 0) b.append(';');
                b.append(cb.getClass().getSimpleName());
                Object dur = get(cb, "mDuration");
                if (dur instanceof Number) b.append(" dur=").append(dur);
                Object prop = get(cb, "mPropertyName");
                if (prop != null) b.append(" prop=").append(prop);
                Object target = get(cb, "mTarget");
                if (target instanceof java.lang.ref.Reference) {
                    Object view = ((java.lang.ref.Reference<?>) target).get();
                    b.append(" target=").append(view == null ? "null" : view.getClass().getName());
                }
                Object props = get(cb, "mValues");
                if (props instanceof Object[]) b.append(" values=").append(((Object[]) props).length);
                Object startDelay = get(cb, "mStartDelay");
                if (startDelay instanceof Number) b.append(" delay=").append(startDelay);
                for (String listName : new String[]{"mUpdateListeners", "mListeners"}) {
                    Object list2 = get(cb, listName);
                    if (!(list2 instanceof java.util.List)) continue;
                    java.util.List<?> ls = (java.util.List<?>) list2;
                    b.append(' ').append(listName).append("=[");
                    for (int k = 0; k < ls.size() && k < 3; k++) {
                        Object l = ls.get(k);
                        if (k > 0) b.append(',');
                        b.append(l == null ? "null" : l.getClass().getName());
                    }
                    b.append(']');
                }
            }
            return b.length() == 0 ? null : b.toString();
        } catch (Throwable ignored) {
            return null;
        }
    }

    /** H15: the ANIMATION-queue callback names, JSON (empty unless tracing). */
    static String animCallbacksJson(SettleSignals s) {
        StringBuilder b = new StringBuilder();
        for (int i = 0; i < s.animCallbacks.size(); i++) {
            if (i > 0) b.append(',');
            b.append('"').append(jesc(s.animCallbacks.get(i))).append('"');
        }
        return b.toString();
    }

    static String diagListJson(ArrayList<String> list) {
        StringBuilder b = new StringBuilder();
        for (int i = 0; i < list.size(); i++) {
            if (i > 0) b.append(',');
            b.append('"').append(jesc(list.get(i))).append('"');
        }
        return b.toString();
    }

    static void addDiag(ArrayList<String> list, String value, int cap) {
        if (value == null || value.isEmpty() || list.contains(value)) return;
        if (list.size() < cap) list.add(value);
    }

    static String viewDiagLabel(View v) {
        String cls = v.getClass().getSimpleName();
        try {
            int id = v.getId();
            if (isResourceId(id)) {
                cls = cls + "#" + v.getResources().getResourceEntryName(id);
            }
        } catch (Throwable ignored) {
        }
        return cls;
    }

    static void addViewRegion(SettleSignals s, View v) {
        try {
            int[] loc = new int[2];
            v.getLocationOnScreen(loc);
            int w = v.getWidth();
            int h = v.getHeight();
            if (w <= 0 || h <= 0) return;
            addDiag(
                    s.changingRegions,
                    "[" + loc[0] + "," + loc[1] + "][" + (loc[0] + w) + "," + (loc[1] + h)
                            + "]=" + viewDiagLabel(v),
                    8);
        } catch (Throwable ignored) {
        }
    }

    static void collectAnimatorDiagnostics(SettleSignals s) {
        try {
            Class<?> ah = Class.forName("android.animation.AnimationHandler");
            Object inst = ah.getMethod("getInstance").invoke(null);
            Object local = staticField(ah, "mAnimationCallbacks");
            Object callbacks = local instanceof ThreadLocal
                    ? ((ThreadLocal<?>) local).get() : get(inst, "mAnimationCallbacks");
            if (!(callbacks instanceof java.util.List)) return;
            java.util.List<?> list = (java.util.List<?>) callbacks;
            for (int i = 0; i < list.size() && i < 8; i++) {
                Object cb = list.get(i);
                if (cb == null) continue;
                StringBuilder d = new StringBuilder();
                d.append(cb.getClass().getSimpleName());
                Object prop = get(cb, "mPropertyName");
                if (prop != null && String.valueOf(prop).length() > 0) {
                    d.append(" prop=").append(prop);
                } else {
                    Object values = get(cb, "mValues");
                    if (values instanceof Object[]) {
                        Object[] holders = (Object[]) values;
                        for (int k = 0; k < holders.length && k < 2; k++) {
                            if (holders[k] == null) continue;
                            Object p = get(holders[k], "mPropertyName");
                            if (p != null && String.valueOf(p).length() > 0) {
                                d.append(k == 0 ? " prop=" : ",").append(p);
                            }
                        }
                    }
                }
                Object dur = get(cb, "mDuration");
                if (dur instanceof Number) d.append(" dur=").append(((Number) dur).longValue());
                Object repeat = get(cb, "mRepeatCount");
                boolean infinite = false;
                if (repeat instanceof Number) {
                    int count = ((Number) repeat).intValue();
                    if (count < 0) {
                        d.append(" repeat=INFINITE");
                        infinite = true;
                    } else if (count > 0) {
                        d.append(" repeat=").append(count);
                    }
                } else if (cb instanceof android.animation.Animator
                        && ((android.animation.Animator) cb).getTotalDuration()
                                == android.animation.Animator.DURATION_INFINITE) {
                    d.append(" repeat=INFINITE");
                    infinite = true;
                }
                Object target = get(cb, "mTarget");
                if (target instanceof java.lang.ref.Reference) {
                    Object view = ((java.lang.ref.Reference<?>) target).get();
                    if (view instanceof View) {
                        d.append(" target=").append(viewDiagLabel((View) view));
                        addViewRegion(s, (View) view);
                    } else if (view != null) {
                        d.append(" target=").append(view.getClass().getSimpleName());
                    }
                }
                if (infinite) addDiag(s.infiniteAnimators, d.toString(), 8);
            }
        } catch (Throwable ignored) {
        }
    }

    static void addPending(SettleSignals s, String reason) {
        s.add(reason);
    }

    static Object staticField(Class<?> cls, String name) {
        try {
            java.lang.reflect.Field f = findField(cls, name);
            f.setAccessible(true);
            return f.get(null);
        } catch (Throwable ignored) {
            return null;
        }
    }

    static int collectionSize(Object o) {
        if (o instanceof java.util.Collection) return ((java.util.Collection<?>) o).size();
        if (o instanceof java.util.Map) return ((java.util.Map<?, ?>) o).size();
        return 0;
    }

    /** ViewRootImpl for a window root (its parent), read-only. */
    static Object viewRootOf(View root) {
        try {
            Object parent = root.getParent();
            if (parent != null && "android.view.ViewRootImpl".equals(parent.getClass().getName())) {
                return parent;
            }
        } catch (Throwable ignored) {
        }
        Object attach = get(root, "mAttachInfo");
        return get(attach, "mViewRootImpl");
    }

    /** A read-only digest of window/focus/IME state; a change restarts stability. */
    static String windowSignature(java.util.List<View> roots, View decor) {
        StringBuilder b = new StringBuilder(128);
        b.append(roots == null ? 0 : roots.size());
        if (roots != null) {
            for (int i = 0; i < roots.size(); i++) {
                View root = roots.get(i);
                b.append('|').append(i).append(':');
                if (root == null) {
                    b.append("null");
                    continue;
                }
                try {
                    b.append(root == decor ? "main" : windowLabel(root, i));
                } catch (Throwable ignored) {
                    b.append('?');
                }
                Object vr = viewRootOf(root);
                Object ai = get(vr, "mAttachInfo");
                b.append(",f=").append(get(ai, "mHasWindowFocus"));
                Object ime = get(vr, "mImeFocusController");
                b.append(",i=").append(get(ime, "mHasImeFocus"));
                Object insets = get(ai, "mVisibleInsets");
                b.append(",v=").append(String.valueOf(insets));
            }
        }
        return b.toString();
    }

    /**
     * Android 14 sets `RippleDrawable.FORCE_PATTERNED_STYLE = true`, which logs
     * `E RippleDrawable: The RippleDrawable.STYLE_PATTERNED animation is not
     * supported for a non-hardware accelerated Canvas. Skipping animation.` on
     * every frame of a tap animation when rendered on Raydo's software Canvas.
     * Switching `mState.mRippleStyle` to `STYLE_SOLID` (0) preserves the
     * `RippleDrawable` instance (never breaking callers that cast
     * `getBackground()`) and renders via pure software `drawSolid(Canvas)`.
     *
     * The solid path starts a `RenderNodeAnimator` on the canvas's own
     * `RenderNode` whenever the canvas is a `RecordingCanvas`, and a `RenderNode`
     * that is not a view's (Jetpack Compose draws an `AndroidView` subtree into
     * its own recording canvas under a software window, so the subtree's views
     * never draw into their own nodes) is never attached, so the animator throws
     * `Cannot start this animator on a detached view!`. `mForceSoftware` is the
     * framework's own switch for "RenderThread ripple animations disabled"
     * (`RippleForeground.draw` then takes `drawSoftware` on any canvas). The
     * style is only forced when that switch is available: without it the solid
     * path would re-create the crash, so the stock style is left alone.
     */
    static boolean sRippleFieldsResolved = false;
    static java.lang.reflect.Field sRippleStateField = null;
    static java.lang.reflect.Field sRippleStyleField = null;
    static java.lang.reflect.Method sRippleForceSoftwareMethod = null;
    static java.lang.reflect.Field sRippleForceSoftwareField = null;

    static void ensureRippleFields() {
        if (sRippleFieldsResolved) return;
        sRippleFieldsResolved = true;
        try {
            java.lang.reflect.Field stateField =
                    android.graphics.drawable.RippleDrawable.class.getDeclaredField("mState");
            stateField.setAccessible(true);
            java.lang.reflect.Field styleField =
                    stateField.getType().getDeclaredField("mRippleStyle");
            styleField.setAccessible(true);
            sRippleStateField = stateField;
            sRippleStyleField = styleField;
        } catch (Throwable t) {
            System.out.println("RAYDOLAUNCH MARK ripple-style-fields unavailable " + unwrap(t));
        }
        try {
            java.lang.reflect.Method setter =
                    android.graphics.drawable.RippleDrawable.class.getDeclaredMethod(
                            "setForceSoftware", boolean.class);
            setter.setAccessible(true);
            sRippleForceSoftwareMethod = setter;
        } catch (Throwable ignored) {
        }
        if (sRippleForceSoftwareMethod == null) {
            try {
                java.lang.reflect.Field forceSoftware =
                        android.graphics.drawable.RippleDrawable.class.getDeclaredField(
                                "mForceSoftware");
                forceSoftware.setAccessible(true);
                sRippleForceSoftwareField = forceSoftware;
            } catch (Throwable t) {
                System.out.println("RAYDOLAUNCH MARK ripple-force-software unavailable "
                        + "(ripple style left as the framework set it) " + unwrap(t));
            }
        }
    }

    static boolean forceRippleSoftware(android.graphics.drawable.RippleDrawable d) {
        try {
            if (sRippleForceSoftwareMethod != null) {
                sRippleForceSoftwareMethod.invoke(d, Boolean.TRUE);
                return true;
            }
            if (sRippleForceSoftwareField != null) {
                sRippleForceSoftwareField.setBoolean(d, true);
                return true;
            }
        } catch (Throwable ignored) {
        }
        return false;
    }

    /**
     * End the patterned animations of a ripple before its style changes. The
     * solid style never ends them, and their 7 s noise loop redraws the window
     * on every frame. A Compose ripple is created by the first tap, so it can
     * run before this class sees it.
     */
    static void endPatternedRipples(android.graphics.drawable.Drawable ripple) {
        Object sessions = get(ripple, "mRunningAnimations");
        if (!(sessions instanceof java.util.List)) return;
        for (Object session : new java.util.ArrayList<Object>((java.util.List<?>) sessions)) {
            for (String field : new String[] {"mLoopAnimation", "mCurrentAnimation"}) {
                Object animator = get(session, field);
                if (animator instanceof android.animation.Animator) {
                    ((android.animation.Animator) animator).end();
                }
            }
        }
        ((java.util.List<?>) sessions).clear();
    }

    static void quietDrawableRipples(android.graphics.drawable.Drawable d, int depth) {
        if (d == null || depth > 6) return;
        try {
            if (d instanceof android.graphics.drawable.RippleDrawable) {
                ensureRippleFields();
                if (forceRippleSoftware((android.graphics.drawable.RippleDrawable) d)
                        && sRippleStateField != null && sRippleStyleField != null) {
                    Object state = sRippleStateField.get(d);
                    if (state != null && sRippleStyleField.getInt(state) != 0) {
                        endPatternedRipples(d);
                        sRippleStyleField.setInt(state, 0);
                    }
                }
            } else if (d instanceof android.graphics.drawable.DrawableWrapper) {
                quietDrawableRipples(
                        ((android.graphics.drawable.DrawableWrapper) d).getDrawable(), depth + 1);
            } else if (d instanceof android.graphics.drawable.LayerDrawable) {
                android.graphics.drawable.LayerDrawable ld =
                        (android.graphics.drawable.LayerDrawable) d;
                int count = ld.getNumberOfLayers();
                for (int i = 0; i < count; i++) {
                    quietDrawableRipples(ld.getDrawable(i), depth + 1);
                }
            } else if (d instanceof android.graphics.drawable.DrawableContainer) {
                android.graphics.drawable.Drawable current = d.getCurrent();
                if (current != null && current != d) {
                    quietDrawableRipples(current, depth + 1);
                }
            }
        } catch (Throwable ignored) {
        }
    }

    static void quietViewRipples(View v) {
        if (v == null) return;
        try {
            quietDrawableRipples(v.getBackground(), 0);
            quietDrawableRipples(v.getForeground(), 0);
        } catch (Throwable ignored) {
        }
    }

    /** Check every View for layout/animation work the tree itself must finish. */
    static void checkViewAnimations(View v, SettleSignals s) {
        if (v == null) return;
        quietViewRipples(v);
        try {
            android.view.animation.Animation a = v.getAnimation();
            if (a != null && !a.hasEnded()) {
                addPending(s, "anim");
                addDiag(s.activeViewAnimations,
                        viewDiagLabel(v) + " animation=" + a.getClass().getSimpleName()
                                + " dur=" + a.getDuration(), 8);
                addViewRegion(s, v);
            }
        } catch (Throwable ignored) {
        }
        try {
            Object vpa = get(v, "mAnimator");
            Object map = get(vpa, "mAnimatorMap");
            if (map instanceof java.util.Map && !((java.util.Map<?, ?>) map).isEmpty()) {
                addPending(s, "anim");
                addDiag(s.activeViewAnimations, viewDiagLabel(v) + " animator=ViewPropertyAnimator", 8);
                addViewRegion(s, v);
            }
        } catch (Throwable ignored) {
        }
        if (v instanceof ViewGroup) {
            try {
                android.animation.LayoutTransition lt =
                        ((ViewGroup) v).getLayoutTransition();
                if (lt != null && lt.isRunning()) {
                    addPending(s, "anim");
                    addDiag(s.activeViewAnimations, viewDiagLabel(v) + " layoutTransition=running", 8);
                    addViewRegion(s, v);
                }
            } catch (Throwable ignored) {
            }
            ViewGroup g = (ViewGroup) v;
            try {
                int n = g.getChildCount();
                for (int i = 0; i < n; i++) {
                    View child = ViewChildren.childAt(g, i);
                    if (child != null) checkViewAnimations(child, s);
                }
            } catch (Throwable ignored) {
            }
        }
    }

    /** P11: all framework signals that make a sample settled (read-only, UI thread). */
    static SettleSignals checkSettle(java.util.List<View> roots, View decor) {
        SettleSignals s = new SettleSignals();
        s.horizonMs = settleHorizonMs();
        if (roots == null || roots.isEmpty()) addPending(s, "no-window");
        boolean anyFocus = false;
        boolean anyLive = false;
        boolean anyFocusable = false;
        if (roots != null) {
            for (int i = 0; i < roots.size(); i++) {
                View root = roots.get(i);
                if (root == null) {
                    addPending(s, "no-window");
                    continue;
                }
                Object vr = viewRootOf(root);
                if (vr == null) {
                    addPending(s, "detached");
                    continue;
                }
                // A stopped/removed window is not part of the current visible
                // state (an Activity transition leaves the old root in
                // WindowManagerGlobal briefly). Ignore it; the live root is
                // still checked below, and `no-focus` covers "no live window".
                if (Boolean.FALSE.equals(get(vr, "mAdded"))) continue;
                if (Boolean.TRUE.equals(get(vr, "mStopped"))) continue;
                anyLive = true;
                Object attrs = get(vr, "mWindowAttributes");
                Object attrsFlags = attrs == null ? null : get(attrs, "flags");
                if (!(attrsFlags instanceof Integer)
                        || (((Integer) attrsFlags).intValue() & 0x8) == 0) {
                    anyFocusable = true;
                }
                if (Boolean.TRUE.equals(get(vr, "mPausedForTransition"))) {
                    addPending(s, "window-paused");
                }
                if (Boolean.TRUE.equals(get(vr, "mIsInTraversal"))) addPending(s, "traversal");
                if (Boolean.TRUE.equals(get(vr, "mTraversalScheduled"))) {
                    addPending(s, "traversal");
                }
                if (Boolean.TRUE.equals(get(vr, "mLayoutRequested"))) {
                    addPending(s, "layout-vr");
                }
                if (root.isLayoutRequested()) addPending(s, "layout-root");
                Object dirty = get(vr, "mDirty");
                if (dirty instanceof android.graphics.Rect
                        && !((android.graphics.Rect) dirty).isEmpty()) {
                    addPending(s, "dirty");
                    android.graphics.Rect dr = (android.graphics.Rect) dirty;
                    int[] origin = rootOrigin(root);
                    addDiag(s.changingRegions,
                            "[" + (origin[0] + dr.left) + "," + (origin[1] + dr.top) + "]["
                                    + (origin[0] + dr.right) + "," + (origin[1] + dr.bottom) + "]",
                            8);
                    addDiag(sRecentDirtyRegions,
                            "[" + (origin[0] + dr.left) + "," + (origin[1] + dr.top) + "]["
                                    + (origin[0] + dr.right) + "," + (origin[1] + dr.bottom) + "]",
                            8);
                }
                Object transitions = get(vr, "mPendingTransitions");
                if (collectionSize(transitions) > 0) addPending(s, "transition");
                Object ai = get(vr, "mAttachInfo");
                if (Boolean.TRUE.equals(get(ai, "mHasWindowFocus"))) anyFocus = true;
                checkViewAnimations(root, s);
            }
        }
        if (!anyFocus && (!anyLive || anyFocusable)) addPending(s, "no-focus");

        // Choreographer: pending INPUT/ANIMATION/TRAVERSAL/INSETS callbacks.
        try {
            Object chore = android.view.Choreographer.getInstance();
            Object queues = get(chore, "mCallbackQueues");
            if (queues instanceof Object[]) {
                Object[] qs = (Object[]) queues;
                for (int i = 0; i < qs.length; i++) {
                    if (get(qs[i], "mHead") == null) continue;
                    s.frameCallbacks++;
                    // CALLBACK_ANIMATION (1) is the framework's global animator
                    // pump. The host's draw_seq confirmation is the rendered
                    // state signal: an app animation that draws changes the
                    // draw sequence every frame, so it is still waited for. A
                    // Button press/elevation ValueAnimator here would otherwise
                    // pin every tap to ~1 s on this image. INPUT/TRAVERSAL/insets
                    // callbacks are still hard gates.
                    if (i != 1) addPending(s, "frame");
                    // H15 diagnostic (only with P10_PROBE_ANIM_TRACE=1): name the
                    // ANIMATION-queue callbacks that keep drawing, so a post-launch
                    // animation can be attributed to a class instead of guessed.
                    if (i == 1 && sAnimTrace) {
                        Object head = get(qs[i], "mHead");
                        Object cb = get(head, "action");
                        if (cb == null) cb = get(head, "mCallback");
                        String name = cb == null ? "null" : cb.getClass().getName();
                        if (s.animCallbacks.size() < 3) s.animCallbacks.add(name);
                        String detail = animationHandlerDump();
                        if (detail != null && s.animCallbacks.size() < 3) {
                            s.animCallbacks.add(detail);
                        }
                    }
                }
            }
            // `frame` is added per non-animation queue above (see the note).
        } catch (Throwable ignored) {
        }

        // Main Looper: no message due inside the horizon (postDelayed updates).
        try {
            Object mq = Looper.getMainLooper().getQueue();
            Object msg = get(mq, "mMessages");
            long now = android.os.SystemClock.uptimeMillis();
            if (msg != null) {
                Object when = get(msg, "when");
                if (when instanceof Number) {
                    s.queueDueMs = ((Number) when).longValue() - now;
                    Object callback = get(msg, "callback");
                    String callbackClass = callback == null ? "null" : callback.getClass().getName();
                    // The scrollbar fade is framework chrome (View.ScrollabilityCache),
                    // not app state: its 1.2 s timer would otherwise pin every
                    // scrollable screen to ~1.2 s. Quiet strict also returns before
                    // it runs, so ignoring it keeps the two rules comparable.
                    boolean cosmetic = "android.view.View$ScrollabilityCache"
                            .equals(callbackClass);
                    if (!cosmetic && s.queueDueMs <= s.horizonMs) addPending(s, "queue");
                }
            }
        } catch (Throwable ignored) {
        }

        // Window/focus/IME state must have been stable for one frame.
        long now = System.currentTimeMillis();
        String sig = windowSignature(roots, decor);
        if (!sig.equals(sWindowSignature)) {
            sWindowSignature = sig;
            sWindowSignatureAtMs = now;
        }
        s.windowStableMs = now - sWindowSignatureAtMs;
        try {
            s.inTouchMode = decor.isInTouchMode();
        } catch (Throwable ignored) {
        }
        if (s.windowStableMs < 16) addPending(s, "window-unstable");

        collectAnimatorDiagnostics(s);
        for (int i = 0; i < sRecentDirtyRegions.size(); i++) {
            addDiag(s.changingRegions, sRecentDirtyRegions.get(i), 8);
        }
        s.settled = s.pending.isEmpty();
        return s;
    }

    /** Mark the view tree dirty. Called from view callbacks; must never throw. */
    static void markTreeDirty() {
        sViewGeneration++;
        sDirtyAtMs = System.currentTimeMillis();
        sTreeDirty.set(true);
        synchronized (sProbeWake) {
            sProbeWake.notifyAll();
        }
    }

    /**
     * Buffers the window's `Surface` has queued so far, 0 when it has none. The
     * launch watcher calls this off the UI thread, which can release the native
     * `Surface` at any time: `Surface.mLock` keeps it alive during the read.
     */
    static long queuedFrames(Object vr) throws Exception {
        if (sNextFrameNumber == null) {
            java.lang.reflect.Method method = Class.forName("android.view.Surface")
                    .getDeclaredMethod("nativeGetNextFrameNumber", long.class);
            method.setAccessible(true);
            sNextFrameNumber = method;
        }
        synchronized (get(get(vr, "mSurface"), "mLock")) {
            long ptr = surfacePointer(vr);
            return ptr == 0 ? 0 : Math.max(0, (Long) sNextFrameNumber.invoke(null, ptr) - 1);
        }
    }

    /** The newest draw of one window root, recorded before it posts its buffer. */
    static final class LastDraw {
        /** `Surface` generation the draw went to. */
        final int surface;
        /** Frame number of the draw's buffer. */
        final long frame;
        /** Monotonic time of the first recorded draw to that `Surface`. */
        final long sinceNs;

        LastDraw(int surface, long frame, long sinceNs) {
            this.surface = surface;
            this.frame = frame;
            this.sinceNs = sinceNs;
        }
    }

    /**
     * Remember which buffer the draw that starts now will post. `ViewRootImpl`
     * posts one only for a dirty area, an animation or a moved accessibility
     * focus. The record outlives the
     * `Surface`: a relayout can replace it after the draw and redraw nothing.
     */
    static void recordDraw(View root) throws Exception {
        Object vr = viewRootOf(root);
        if (((android.graphics.Rect) get(vr, "mDirty")).isEmpty()
                && !Boolean.TRUE.equals(get(vr, "mIsAnimating"))) {
            java.lang.reflect.Method focusDirty =
                    vr.getClass().getDeclaredMethod("isAccessibilityFocusDirty");
            focusDirty.setAccessible(true);
            if (!(Boolean) focusDirty.invoke(vr)) return;
        }
        int surface = (Integer) get(get(vr, "mSurface"), "mGenerationId");
        LastDraw last = sLastDraws.get(root);
        long since = last != null && last.surface == surface ? last.sinceNs : System.nanoTime();
        sLastDraws.put(root,
                new LastDraw(surface, queuedFrames(vr) + 1, since));
    }

    /** The native pointer of the window's `Surface`, or 0 when it has none. */
    static long surfacePointer(Object vr) {
        Object ptr = get(get(vr, "mSurface"), "mNativeObject");
        return ptr instanceof Long ? (Long) ptr : 0;
    }

    /**
     * One `window_draws` entry: which layer the window draws to, how many
     * buffers it queued, and whether the tree is ahead of the last one. The
     * Session Controller compares it with the buffers C1 stores
     * (`raydo_services::window_bind`). A traversal with nothing to lay out or
     * redraw is not a pending draw: it posts no buffer. A scroll moves the tree at
     * once and redraws on the next frame, so it is pending until then. `mAppVisible`
     * is not used: it is false between the first traversal and the first draw of
     * every new window, and the Session Controller never hides an app. When the current `Surface` is empty
     * and no draw is due, the screen still shows the last draw to an earlier
     * `Surface`: the entry then names that frame and counts the replacements. If
     * this root has no recorded draw (the listeners missed the draw, or the
     * current `Surface` never queued one), the entry leaves `surface_ns` at 0 and
     * the controller binds the newest drawn UI layer of the window. A
     * window that this method cannot read
     * throws, so the sample carries no entries and never binds.
     */
    static String windowDrawJson(View root) throws Exception {
        Object vr = viewRootOf(root);
        if (vr == null) {
            return "{\"layer\":-1,\"content\":\"visible\",\"queued\":0"
                    + ",\"pending\":true,\"replaced\":0,\"surface_ns\":0}";
        }
        boolean first = Boolean.TRUE.equals(get(vr, "mFirst"));
        boolean scheduled = Boolean.TRUE.equals(get(vr, "mTraversalScheduled"));
        boolean shown = root.getVisibility() == View.VISIBLE;
        boolean hiding = !shown && scheduled && !first
                && Integer.valueOf(View.VISIBLE).equals(get(vr, "mViewVisibility"));
        boolean detached = !Boolean.TRUE.equals(get(vr, "mAdded"))
                || Boolean.TRUE.equals(get(vr, "mRemoved"))
                || Boolean.TRUE.equals(get(vr, "mStopped"));
        String content = "visible";
        if (detached || (!shown && !hiding)) {
            content = "hidden";
        } else if (!first && !scheduled
                && ((Integer) get(vr, "mWidth") <= 0 || (Integer) get(vr, "mHeight") <= 0)) {
            content = "empty";
        }
        Object control = get(vr, "mSurfaceControl");
        int layer = (Integer) control.getClass().getMethod("getLayerId").invoke(control);
        long ptr = surfacePointer(vr);
        long queued = queuedFrames(vr);
        boolean redraw = !((android.graphics.Rect) get(vr, "mDirty")).isEmpty()
                || Boolean.TRUE.equals(get(vr, "mFullRedrawNeeded"))
                || Boolean.TRUE.equals(get(vr, "mLayoutRequested"));
        boolean scrolled = Boolean.TRUE.equals(get(get(vr, "mAttachInfo"), "mViewScrollChanged"))
                && Boolean.TRUE.equals(get(get(vr, "mInvalidateOnAnimationRunnable"), "mPosted"));
        boolean pending = first || hiding || ptr == 0 || (scheduled && redraw) || scrolled;
        int surface = (Integer) get(get(vr, "mSurface"), "mGenerationId");
        LastDraw last = sLastDraws.get(root);
        int replaced = 0;
        long since = 0;
        if (last != null && last.surface == surface) {
            since = last.sinceNs;
        } else if (queued == 0 && !pending && last != null) {
            replaced = surface - last.surface;
            queued = last.frame;
            since = last.sinceNs;
        }
        return "{\"layer\":" + layer + ",\"content\":\"" + content + "\",\"queued\":" + queued
                + ",\"pending\":" + pending + ",\"replaced\":" + replaced + ",\"surface_ns\":" + since + "}";
    }

    /** Register the dirty listeners on one window root, once. */
    static void watchRoot(final View root) {
        if (root == null) return;
        try {
            synchronized (sWatchedRoots) {
                if (sWatchedRoots.containsKey(root)) return;
            }
            final android.view.ViewTreeObserver vto = root.getViewTreeObserver();
            if (vto == null || !vto.isAlive()) return;
            vto.addOnGlobalLayoutListener(
                    new android.view.ViewTreeObserver.OnGlobalLayoutListener() {
                        @Override
                        public void onGlobalLayout() {
                            markTreeDirty();
                        }
                    });
            vto.addOnDrawListener(new android.view.ViewTreeObserver.OnDrawListener() {
                @Override
                public void onDraw() {
                    // P11: the host binds the settled sample to a draw, so the
                    // draw's own wall clock travels with every event-mode sample.
                    sLastDrawMs = System.currentTimeMillis();
                    sDrawSeq++;
                    try {
                        recordDraw(root);
                    } catch (Throwable t) {
                        probeError("record-draw", sDrawSeq, "", t);
                    }
                    markTreeDirty();
                }
            });
            vto.addOnWindowAttachListener(
                    new android.view.ViewTreeObserver.OnWindowAttachListener() {
                        @Override
                        public void onWindowAttached() {
                            markTreeDirty();
                        }

                        @Override
                        public void onWindowDetached() {
                            synchronized (sWatchedRoots) {
                                sWatchedRoots.remove(root);
                            }
                            sLastDraws.remove(root);
                            markTreeDirty();
                        }
                    });
            vto.addOnWindowFocusChangeListener(
                    new android.view.ViewTreeObserver.OnWindowFocusChangeListener() {
                        @Override
                        public void onWindowFocusChanged(boolean hasFocus) {
                            markTreeDirty();
                        }
                    });
            synchronized (sWatchedRoots) {
                sWatchedRoots.put(root, Boolean.TRUE);
            }
            try {
                Object vr = viewRootOf(root);
                if (vr != null && queuedFrames(vr) > 0) {
                    sLastDrawMs = System.currentTimeMillis();
                    sDrawSeq++;
                    recordDraw(root);
                    markTreeDirty();
                }
            } catch (Throwable error) {
                probeError("watch-drawn", sDrawSeq, "", error);
            }
        } catch (Throwable ignored) {
            // A listener we cannot register is covered by the fallback poll.
        }
    }

    /** Watch every current window root (main + dialogs/menus/popups). */
    static void watchProbeRoots(View decor) {
        try {
            if (decor != null) watchRoot(decor);
            java.util.List<View> roots = windowViews();
            if (roots != null) {
                for (View root : roots) watchRoot(root);
            }
        } catch (Throwable ignored) {
            // Fallback poll still covers an unobserved root.
        }
    }

    /**
     * W10: a periodic read-only view-tree sample for the interactive session.
     *
     * <p>The walk runs on the main thread (a Handler post between messages), so
     * it observes the same state the app draws and never races a traversal.
     * Every sample is one stdout line: {@code RAYDOPROBE } followed by JSON
     * {@code {"seq":N,"time":ms,"tree":{"nodes":[...],"node_budget":N,
     * "truncated":bool}}}. W31: a sample that stopped at the {@link
     * #PROBE_NODE_BUDGET} cap says so; the engine copies the flag into the
     * saved {@code UiTree}, so a saved tree never claims completeness it does
     * not have.
     *
     * <p>Bounds are reported twice: {@code bounds} is
     * {@code View.getLocationInWindow} (the coordinate space the host's
     * InputChannel MotionEvents use, I2) and {@code bounds_on_screen} is
     * {@code View.getLocationOnScreen} (the display space the reference
     * scenarios and the Rust VM tree use). The engine chooses; both come from
     * stock View getters and are never inferred.
     *
     * <p>{@code text} is {@code TextView.getText()}, falling back to
     * {@code getHint()} when the field is empty (uiautomator-compatible, and
     * the W15 fix for the four fixtures that assert an EditText's hint).
     * {@code hint} always carries the hint itself, so a consumer that wants
     * the literal text is not forced through the fallback. Nothing is
     * invoked; the only calls are getters.
     *
     * <p>P10: the walk is event-driven. A view callback marks the tree dirty;
     * the probe thread emits one sample per debounce window (one frame) and
     * coalesces bursts, so a burst of draws never becomes a burst of walks.
     * The slow poll (`P10_PROBE_FALLBACK_MS`, default 5000 ms; H4) is the
     * liveness fallback: a missed event can delay a sample but can never stop
     * it. A host `PROBE` line on stdin schedules one sample immediately (cause
     * {@code wake}), so every host settle/tree request still gets a fresh
     * sample without waiting for this timer. H4 raised the default from 250 ms:
     * an idle screen was doing four full tree walks/s for no observer.
     * Every sample names its {@code cause}: {@code dirty|wake|poll}.
     */
    /**
     * R2 W6: geometry trace. Every place the app can read a display or window
     * size is sampled from a watcher thread and printed whenever it changes:
     * `DisplayMetrics`, `Configuration.screenWidthDp/HeightDp`, the
     * `WindowManager` window metrics (bounds + insets), the decor view's laid
     * out size and screen position, and `ViewRootImpl.mWinFrame` / `mWidth` /
     * `mHeight` (what the last `relayout` reply told it).
     *
     * <p>Off unless `RAYDOLAUNCH_GEOM_TRACE` is forwarded. Read-only: reflection
     * field reads of scalars and the framework's own getters, no mutation, no
     * `Surface` monitor (see the W6 deadlock note in {@link #probeViewRoot}).
     */
    static void startGeometryTrace(final Object activity) {
        final long t0 = System.currentTimeMillis();
        final java.io.File out = new java.io.File(sOut, "geometry-trace.txt");
        Thread t = new Thread(new Runnable() {
            @Override
            public void run() {
                String last = "";
                for (int i = 0; i < 60; i++) {
                    String line = geometryLine(activity, System.currentTimeMillis() - t0);
                    if (!line.equals(last)) {
                        System.out.println(line);
                        System.out.flush();
                        try {
                            appendLine(out, line);
                        } catch (Throwable ignored) {
                        }
                        last = line;
                    }
                    try {
                        Thread.sleep(100);
                    } catch (Throwable ignored) {
                        return;
                    }
                }
                try {
                    appendLine(out, "RAYDOGEO trace-end elapsed_ms="
                            + (System.currentTimeMillis() - t0));
                } catch (Throwable ignored) {
                }
            }
        }, "raydo-geometry-trace");
        t.setDaemon(true);
        t.start();
    }

    static void appendLine(java.io.File f, String line) throws Exception {
        java.io.FileOutputStream fos = new java.io.FileOutputStream(f, true);
        try {
            fos.write((line + "\n").getBytes("UTF-8"));
        } finally {
            fos.close();
        }
    }

    /** One `RAYDOGEO` sample: every size the app can observe, or `<err>` per field. */
    static String geometryLine(final Object activity, long elapsedMs) {
        StringBuilder b = new StringBuilder("RAYDOGEO t=").append(elapsedMs);
        try {
            android.content.res.Resources res = (android.content.res.Resources)
                    activity.getClass().getMethod("getResources").invoke(activity);
            android.util.DisplayMetrics dm = res.getDisplayMetrics();
            android.content.res.Configuration cfg = res.getConfiguration();
            b.append(" app_dm=").append(dm.widthPixels).append('x').append(dm.heightPixels)
                    .append('@').append(dm.densityDpi);
            b.append(" app_cfg=").append(cfg.screenWidthDp).append('x').append(cfg.screenHeightDp)
                    .append("@").append(cfg.densityDpi)
                    .append(" smallest=").append(cfg.smallestScreenWidthDp)
                    .append(" orient=").append(cfg.orientation);
            android.util.DisplayMetrics sdm = android.content.res.Resources.getSystem()
                    .getDisplayMetrics();
            android.content.res.Configuration scfg = android.content.res.Resources.getSystem()
                    .getConfiguration();
            b.append(" sys_dm=").append(sdm.widthPixels).append('x').append(sdm.heightPixels)
                    .append('@').append(sdm.densityDpi);
            b.append(" sys_cfg=").append(scfg.screenWidthDp).append('x').append(scfg.screenHeightDp)
                    .append(" smallest=").append(scfg.smallestScreenWidthDp);
        } catch (Throwable x) {
            b.append(" res=<err ").append(unwrap(x)).append('>');
        }
        try {
            Object wm = activity.getClass().getMethod("getSystemService", String.class)
                    .invoke(activity, android.content.Context.WINDOW_SERVICE);
            Object metrics = wm.getClass().getMethod("getCurrentWindowMetrics").invoke(wm);
            android.graphics.Rect bounds = (android.graphics.Rect) metrics.getClass()
                    .getMethod("getBounds").invoke(metrics);
            Object insets = metrics.getClass().getMethod("getWindowInsets").invoke(metrics);
            b.append(" win_metrics=").append(rect(bounds));
            try {
                android.graphics.Insets sb = ((android.view.WindowInsets) insets)
                        .getInsets(android.view.WindowInsets.Type.statusBars());
                android.graphics.Insets nb = ((android.view.WindowInsets) insets)
                        .getInsets(android.view.WindowInsets.Type.navigationBars());
                b.append(" win_insets=status:").append(sb.top)
                        .append(" nav:").append(nb.bottom);
            } catch (Throwable x) {
                b.append(" win_insets=<err ").append(unwrap(x)).append('>');
            }
        } catch (Throwable x) {
            b.append(" win_metrics=<err ").append(unwrap(x)).append('>');
        }
        try {
            Object window = activity.getClass().getMethod("getWindow").invoke(activity);
            View decor = (View) window.getClass().getMethod("getDecorView").invoke(window);
            int[] loc = new int[2];
            decor.getLocationOnScreen(loc);
            b.append(" decor=")
                    .append(decor.getWidth()).append('x').append(decor.getHeight())
                    .append(" measured=").append(decor.getMeasuredWidth()).append('x')
                    .append(decor.getMeasuredHeight())
                    .append(" at=").append(loc[0]).append(',').append(loc[1]);
            Object vr = Class.forName("android.view.View").getMethod("getViewRootImpl")
                    .invoke(decor);
            if (vr == null) {
                b.append(" vr=null");
            } else {
                Object frame = get(vr, "mWinFrame");
                b.append(" win_frame=").append(frame instanceof android.graphics.Rect
                        ? rect((android.graphics.Rect) frame) : String.valueOf(frame));
                b.append(" vr_wh=").append(get(vr, "mWidth")).append('x')
                        .append(get(vr, "mHeight"));
                b.append(" vr_layout_requested=").append(get(vr, "mLayoutRequested"));
            }
        } catch (Throwable x) {
            b.append(" decor=<err ").append(unwrap(x)).append('>');
        }
        return b.toString();
    }

    static String rect(android.graphics.Rect r) {
        return "[" + r.left + ',' + r.top + "][" + r.right + ',' + r.bottom + ']';
    }

    /**
     * ROT3: the guest display geometry for a target rotation (0..3).
     *
     * <p>One quarter turn swaps the panel dimensions; the app window
     * (`APP_W`/`APP_H`) follows, and the `Configuration` is rebuilt with the
     * framework's own fields: `orientation`, `screenWidthDp`/`screenHeightDp`,
     * `smallestScreenWidthDp` (unchanged: the smallest width of a display does
     * not rotate), and the `WindowConfiguration` bounds/appBounds, exactly as
     * `DisplayContent.updateBaseConfiguration` recomputes them.
     */
    static int sRotation = 0;
    static int sBasePanelW = -1;
    static int sBasePanelH = -1;

    static void applyPanelGeometryForRotation(int rotation) {
        if (sBasePanelW < 0) {
            sBasePanelW = PANEL_W;
            sBasePanelH = PANEL_H;
        }
        boolean odd = ((rotation % 4) + 4) % 4 % 2 != 0;
        PANEL_W = odd ? sBasePanelH : sBasePanelW;
        PANEL_H = odd ? sBasePanelW : sBasePanelH;
        APP_W = PANEL_W;
        APP_H = PANEL_H - STATUS_INSET - NAV_INSET;
    }

    /** U3: boot at the host's current display rotation (late-spawned process). */
    static void initInitialRotation() {
        if (sBasePanelW < 0) {
            sBasePanelW = PANEL_W;
            sBasePanelH = PANEL_H;
        }
        int want = envInt("RAYDOLAUNCH_INITIAL_ROTATION", 0);
        sRotation = ((want % 4) + 4) % 4;
        applyPanelGeometryForRotation(sRotation);
    }

    static Configuration rotatedConfiguration(int rotation) {
        applyPanelGeometryForRotation(rotation);
        Configuration cfg = displayConfiguration();
        cfg.orientation = PANEL_W > PANEL_H
                ? Configuration.ORIENTATION_LANDSCAPE
                : Configuration.ORIENTATION_PORTRAIT;
        // `displayConfiguration()` populates `windowConfiguration` bounds,
        // appBounds, and maxBounds from the rotated PANEL_W/PANEL_H.
        return cfg;
    }

    /**
     * ROT3: rotate the display to `want` (a target rotation, 0..3) and let the
     * *framework* decide what happens to the Activity.
     *
     * <p>This is the AOSP sequence with the WMS half already done by the host
     * (`IWindowSession.relayout` now answers the rotated frame + rotated
     * `MergedConfiguration`):
     *
     * <ol>
     *   <li>`ActivityThread.handleConfigurationChanged(newConfig, 0)` — the
     *       process-wide configuration (the same entry point the real
     *       `ActivityThread` receives from AMS).</li>
     *   <li>the activity-level decision is `ActivityInfo.getRealConfigChanged()`
     *       against the two configuration bits a rotation changes
     *       (`orientation|screenSize`; `smallestScreenWidthDp` and `screenLayout`
     *       stay the same), i.e. `ActivityRecord.getRealConfigChanged()`. When
     *       the manifest declares both, `handleActivityConfigurationChanged`
     *       reports the change to the live instance; otherwise the record is
     *       relaunched through
     *       `scheduleRelaunchActivity` + `handleRelaunchActivity`, whose
     *       `handleRelaunchActivityInner` performs the AOSP order (pause →
     *       stop(saveState) → destroy → launch(state restored)).</li>
     *   <li>`ViewRootImpl.mForceNextWindowRelayout` + `requestLayout()` so the
     *       next traversal actually calls `relayoutWindow` and picks up the new
     *       frame (the WMS sends no unsolicited `resized` in Raydo).</li>
     * </ol>
     */
    /**
     * `ActivityRelaunchItem.obtain(...)` for this image's parameter list: the
     * token, the merged configuration, the pending-config-changes int, the
     * window-info instance (when the image has one), and nulls for the pending
     * results/intents lists.
     */
    static Object obtainRelaunchItem(Class<?> cls, IBinder token, Object mergedConfig,
            Object windowInfo) throws Throwable {
        java.lang.reflect.Method best = null;
        for (java.lang.reflect.Method m : cls.getDeclaredMethods()) {
            if (!m.getName().equals("obtain")) continue;
            for (Class<?> p : m.getParameterTypes()) {
                if (p.getName().equals("android.util.MergedConfiguration")) {
                    best = m;
                    break;
                }
            }
            if (best != null) break;
        }
        if (best == null) {
            throw new NoSuchMethodException(cls.getName() + ".obtain(MergedConfiguration)");
        }
        best.setAccessible(true);
        StringBuilder shape = new StringBuilder();
        for (Class<?> p : best.getParameterTypes()) {
            shape.append(' ').append(p.getSimpleName());
        }
        System.out.println("RAYDOLAUNCH MARK obtain-shape " + cls.getSimpleName() + shape);
        try {
            return best.invoke(null, relaunchArgs(best, token, mergedConfig, windowInfo));
        } catch (java.lang.reflect.InvocationTargetException e) {
            throw e.getCause() != null ? e.getCause() : e;
        }
    }

    /**
     * ROT4: after the relaunch/config-change transaction has run, force one
     * relayout on the (possibly new) resumed Activity's decor and publish one
     * probe sample at the new size. This is the rotation's bound frame.
     */
    /**
     * U3: report each live window's requested visible types to WMS after a
     * display rotation. An existing window keeps its old InsetsState until the
     * guest reports again; refreshing before the forced relayout makes
     * in-place configuration changes receive the rotated system bars.
     */
    static void refreshWindowInsetsAfterRotation(Object thread) {
        if (thread == null) return;
        try {
            Object activities = get(thread, "mActivities");
            if (!(activities instanceof java.util.Map)) return;
            for (Object rec : ((java.util.Map<?, ?>) activities).values()) {
                Object act = get(rec, "activity");
                if (act == null || Boolean.TRUE.equals(get(act, "mFinished"))) continue;
                try {
                    Object window = act.getClass().getMethod("getWindow").invoke(act);
                    Object decor = window.getClass().getMethod("getDecorView").invoke(window);
                    if (!(decor instanceof View)) continue;
                    Object vr = windowRoot(decor);
                    if (vr == null) continue;
                    Object controller = get(vr, "mInsetsController");
                    Object host = get(controller, "mHost");
                    Object requested = get(controller, "mReportedRequestedVisibleTypes");
                    if (host == null || !(requested instanceof Integer)) continue;
                    java.lang.reflect.Method update = host.getClass()
                            .getMethod("updateRequestedVisibleTypes", int.class);
                    update.setAccessible(true);
                    update.invoke(host, ((Integer) requested).intValue());
                } catch (Throwable t) {
                    System.out.println("RAYDOLAUNCH MARK rotate-insets-refresh-failed "
                            + unwrap(t));
                }
            }
        } catch (Throwable t) {
            System.out.println("RAYDOLAUNCH MARK rotate-insets-refresh-failed " + unwrap(t));
        }
    }

    static void finishRotation(int target, boolean relaunch, String rung, int handled) {
        Object activity = null;
        try {
            Object thread = sThread;
            refreshWindowInsetsAfterRotation(thread);
            activity = thread == null ? null : resumedActivity(thread);
            if (activity != null) {
                Object window = activity.getClass().getMethod("getWindow").invoke(activity);
                Object decor = window.getClass().getMethod("getDecorView").invoke(window);
                if (decor instanceof View) {
                    Object vr = null;
                    try {
                        // `View.getViewRootImpl()` is `@hide`.
                        vr = decor.getClass().getMethod("getViewRootImpl").invoke(decor);
                    } catch (Throwable ignored) {
                    }
                    if (vr != null) {
                        setFieldForce(vr.getClass(), vr, "mForceNextWindowRelayout", Boolean.TRUE);
                    }
                    ((View) decor).requestLayout();
                }
            }
        } catch (Throwable t) {
            System.out.println("RAYDOLAUNCH MARK rotate-relayout-failed " + unwrap(t));
        }
        // One sample at the new size backs the host's reply. The command
        // counter is bumped before the sample is emitted so a sample that
        // claims done>=N really walked the rotated tree.
        rotationCmdFinished(false, "");
        System.out.println("RAYDOLAUNCH MARK rotate rotation=" + target
                + " relaunch=" + relaunch + " via=" + rung
                + " handled=0x" + Integer.toHexString(handled)
                + " activity=" + (activity == null ? "<none>" : activity.getClass().getName())
                + " panel=" + PANEL_W + "x" + PANEL_H);
        System.out.flush();
    }

    static void finishTheme(String theme, int uiMode, boolean relaunch, String rung, int handled) {
        Object activity = null;
        try {
            Object thread = sThread;
            activity = thread == null ? null : resumedActivity(thread);
            if (activity != null) {
                Object window = activity.getClass().getMethod("getWindow").invoke(activity);
                Object decor = window.getClass().getMethod("getDecorView").invoke(window);
                if (decor instanceof View) {
                    Object vr = null;
                    try {
                        vr = decor.getClass().getMethod("getViewRootImpl").invoke(decor);
                    } catch (Throwable ignored) {
                    }
                    if (vr != null) {
                        setFieldForce(vr.getClass(), vr, "mForceNextWindowRelayout", Boolean.TRUE);
                    }
                    ((View) decor).requestLayout();
                }
            }
        } catch (Throwable t) {
            System.out.println("RAYDOLAUNCH MARK theme-relayout-failed " + unwrap(t));
        }
        sDirtyAtMs = 0;
        sTreeDirty.set(true);
        synchronized (sProbeWake) {
            sProbeRequested = true;
            sProbeWake.notifyAll();
        }
        System.out.println("RAYDOLAUNCH MARK theme theme=" + theme
                + " ui_mode=" + uiMode
                + " relaunch=" + relaunch + " via=" + rung
                + " handled=0x" + Integer.toHexString(handled)
                + " activity=" + (activity == null ? "<none>" : activity.getClass().getName()));
        sThemeCmd.finish("theme", "theme=" + theme, null);
    }

    static void applyTheme(String want) {
        if (!"dark".equalsIgnoreCase(want) && !"light".equalsIgnoreCase(want)) {
            sThemeCmd.finish("theme", "theme=" + want, "THEME needs dark or light");
            return;
        }
        final int target = "dark".equalsIgnoreCase(want)
                ? (Configuration.UI_MODE_TYPE_NORMAL | Configuration.UI_MODE_NIGHT_YES)
                : (Configuration.UI_MODE_TYPE_NORMAL | Configuration.UI_MODE_NIGHT_NO);
        final int nightMask = Configuration.UI_MODE_NIGHT_MASK;
        final int themeBits = android.content.pm.ActivityInfo.CONFIG_UI_MODE;
        final int previousUiMode = sUiMode;
        Configuration previous = null;
        try {
            Object thread = sThread;
            if (thread == null) throw new IllegalStateException("no ActivityThread");
            Configuration cfg = null;
            try {
                Object cc = get(thread, "mConfigurationController");
                if (cc != null) {
                    cfg = (Configuration) cc.getClass().getMethod("getConfiguration").invoke(cc);
                }
            } catch (Throwable ignored) {
            }
            int currentNight = cfg != null
                    ? (cfg.uiMode & nightMask)
                    : (sUiMode & nightMask);
            if (currentNight == (target & nightMask) && sThemeCmd.error.isEmpty()) {
                sUiMode = target;
                final String fTheme = "dark".equalsIgnoreCase(want) ? "dark" : "light";
                new android.os.Handler(Looper.getMainLooper()).post(new Runnable() {
                    @Override
                    public void run() {
                        finishTheme(fTheme, target, false, "noop", 0);
                    }
                });
                return;
            }
            previous = new Configuration(cfg != null ? cfg : displayConfiguration());
            sUiMode = target;
            if (cfg == null) {
                cfg = displayConfiguration();
            } else {
                cfg = new Configuration(cfg);
                cfg.uiMode = target;
                setFieldForce(Configuration.class, cfg, "seq", 0);
            }
            Class<?> at = Class.forName("android.app.ActivityThread");
            java.lang.reflect.Method hcc =
                    at.getMethod("handleConfigurationChanged", Configuration.class, int.class);
            hcc.invoke(thread, cfg, 0);
            Object activities = get(thread, "mActivities");
            if (!(activities instanceof java.util.Map)) {
                throw new IllegalStateException("no ActivityThread.mActivities map");
            }
            java.util.Map<?, ?> map = (java.util.Map<?, ?>) activities;
            final IBinder currentToken = currentToken();
            java.util.ArrayList<Object[]> pairs = new java.util.ArrayList<Object[]>();
            for (java.util.Map.Entry<?, ?> entry : map.entrySet()) {
                Object rec = entry.getValue();
                Object act = get(rec, "activity");
                if (act == null) continue;
                if (Boolean.TRUE.equals(get(act, "mFinished"))) continue;
                pairs.add(new Object[]{entry.getKey(), rec});
            }
            java.util.Collections.sort(pairs, new java.util.Comparator<Object[]>() {
                @Override
                public int compare(Object[] a, Object[] b) {
                    return Integer.compare(activityLaunchRank(a[0]), activityLaunchRank(b[0]));
                }
            });
            java.util.ArrayList<Object> tokens = new java.util.ArrayList<Object>();
            java.util.ArrayList<Object> records = new java.util.ArrayList<Object>();
            for (Object[] pair : pairs) {
                tokens.add(pair[0]);
                records.add(pair[1]);
            }
            Object windowInfo = newWindowInfo();
            java.lang.reflect.Method hac = findHandleActivityConfigChanged(at);
            boolean currentRelaunch = false;
            String currentRung = "";
            int currentHandled = 0;
            for (int index = 0; index < records.size(); index++) {
                Object token = tokens.get(index);
                Object r = records.get(index);
                Object ai = get(r, "activityInfo");
                int handled = 0;
                if (ai != null) {
                    try {
                        java.lang.reflect.Method g = ai.getClass().getMethod("getRealConfigChanged");
                        handled = (Integer) g.invoke(ai);
                    } catch (Throwable t) {
                        System.out.println("RAYDOLAUNCH MARK theme-getRealConfigChanged-failed "
                                + unwrap(t));
                    }
                }
                Object existingOverride = get(r, "overrideConfig");
                Configuration override;
                if (existingOverride instanceof Configuration) {
                    override = new Configuration((Configuration) existingOverride);
                } else {
                    override = new Configuration();
                    override.setTo(new Configuration());
                }
                override.uiMode = target;
                setFieldForce(Configuration.class, override, "seq", 0);
                boolean relaunch = (handled & themeBits) != themeBits;
                String rung;
                if (relaunch) {
                    Class<?> merged = Class.forName("android.util.MergedConfiguration");
                    java.lang.reflect.Constructor<?> mergedCtor =
                            merged.getConstructor(Configuration.class, Configuration.class);
                    mergedCtor.setAccessible(true);
                    Object mergedConfig = mergedCtor.newInstance(cfg, override);
                    Class<?> ctxCls =
                            Class.forName("android.app.servertransaction.ClientTransaction");
                    Class<?> iatCls = Class.forName("android.app.IApplicationThread");
                    Class<?> relaunchCls =
                            Class.forName("android.app.servertransaction.ActivityRelaunchItem");
                    Object tx = ctxCls.getMethod("obtain", iatCls, IBinder.class)
                            .invoke(null, sClient, token);
                    int prevBits = rotationBitsStatic;
                    rotationBitsStatic = themeBits;
                    Object item;
                    try {
                        item = obtainRelaunchItem(relaunchCls, (IBinder) token, mergedConfig,
                                windowInfo);
                    } finally {
                        rotationBitsStatic = prevBits;
                    }
                    Object lifecycleItem =
                            token == currentToken ? lifecycleRequestForRecord(r) : null;
                    java.util.ArrayList<Object> callbacks = new java.util.ArrayList<Object>();
                    callbacks.add(item);
                    setPrivateField(ctxCls, tx, "mActivityCallbacks", callbacks);
                    setPrivateField(ctxCls, tx, "mLifecycleStateRequest", lifecycleItem);
                    setPrivateFieldIfPresent(ctxCls, tx, "mTransactionItems", callbacks);
                    scheduleLocal(tx);
                    rung = "ActivityRelaunchItem(ClientTransaction)";
                } else {
                    if (hac == null) {
                        throw new IllegalStateException(
                                "ActivityThread.handleActivityConfigurationChanged is absent from "
                                        + "this image");
                    }
                    hac.setAccessible(true);
                    Object[] args = relaunchArgs(hac, r, override, windowInfo, token);
                    Class<?>[] params = hac.getParameterTypes();
                    for (int i = 0; i < params.length; i++) {
                        if (params[i] == boolean.class) {
                            args[i] = Boolean.TRUE;
                        }
                    }
                    hac.invoke(thread, args);
                    rung = "handleActivityConfigurationChanged";
                }
                if (token == currentToken || currentRung.isEmpty()) {
                    currentRelaunch = relaunch;
                    currentRung = rung;
                    currentHandled = handled;
                }
            }
            final boolean fRelaunch = currentRelaunch;
            final String fRung = currentRung;
            final int fHandled = currentHandled;
            final String fTheme = "dark".equalsIgnoreCase(want) ? "dark" : "light";
            new android.os.Handler(Looper.getMainLooper()).post(new Runnable() {
                @Override
                public void run() {
                    finishTheme(fTheme, target, fRelaunch, fRung, fHandled);
                }
            });
        } catch (Throwable t) {
            t.printStackTrace(System.out);
            sUiMode = previousUiMode;
            try {
                if (previous != null) {
                    setFieldForce(Configuration.class, previous, "seq", 0);
                    Class.forName("android.app.ActivityThread")
                            .getMethod("handleConfigurationChanged", Configuration.class, int.class)
                            .invoke(sThread, previous, 0);
                }
            } catch (Throwable restore) {
                System.out.println("RAYDOLAUNCH MARK theme-restore-failed " + unwrap(restore));
            }
            sThemeCmd.finish("theme", "theme=" + want, String.valueOf(unwrap(t)));
        }
    }

    /** Invoke a framework method by name, including package-private declarations. */
    static Object invokeHidden(Object target, String name, Class<?>[] types, Object... args)
            throws Throwable {
        for (Class<?> c = target.getClass(); c != null; c = c.getSuperclass()) {
            try {
                java.lang.reflect.Method m = c.getDeclaredMethod(name, types);
                m.setAccessible(true);
                try {
                    return m.invoke(target, args);
                } catch (java.lang.reflect.InvocationTargetException e) {
                    throw e.getCause() != null ? e.getCause() : e;
                }
            } catch (NoSuchMethodException ignored) {
            }
        }
        throw new NoSuchMethodException(target.getClass().getName() + "." + name);
    }

    static Configuration currentGlobalConfiguration(Object thread) throws Throwable {
        Object cc = get(thread, "mConfigurationController");
        if (cc != null) {
            Object cfg = invokeHidden(cc, "getConfiguration", new Class<?>[0]);
            if (cfg instanceof Configuration) return (Configuration) cfg;
        }
        return displayConfiguration();
    }

    static final int LOCALE_CHANGE_BITS =
            android.content.pm.ActivityInfo.CONFIG_LOCALE
                    | android.content.pm.ActivityInfo.CONFIG_LAYOUT_DIRECTION;
    static final int DENSITY_CHANGE_BITS =
            android.content.pm.ActivityInfo.CONFIG_DENSITY
                    | android.content.pm.ActivityInfo.CONFIG_SCREEN_SIZE
                    | android.content.pm.ActivityInfo.CONFIG_SMALLEST_SCREEN_SIZE
                    | android.content.pm.ActivityInfo.CONFIG_SCREEN_LAYOUT;

    /**
     * Apply a live `Settings.System.FONT_SCALE` change to the process
     * configuration, then deliver it to every activity exactly as
     * `ActivityThread.handleConfigurationChanged` does for AMS.
     */
    static void applyFontScale(float scale) {
        if (!Float.isFinite(scale) || scale <= 0.0f) {
            System.out.println("RAYDOLAUNCH MARK font-scale-bad-value " + scale);
            return;
        }
        final float previous = sFontScale;
        try {
            Object thread = sThread;
            if (thread == null) throw new IllegalStateException("no ActivityThread");
            Configuration current = currentGlobalConfiguration(thread);
            if (Math.abs(current.fontScale - scale) < 0.0001f
                    && Math.abs(sFontScale - scale) < 0.0001f) {
                return;
            }
            sFontScale = scale;
            Configuration cfg = new Configuration(current);
            cfg.fontScale = scale;
            setFieldForce(Configuration.class, cfg, "seq", 0);
            Configuration delta = new Configuration();
            delta.fontScale = scale;
            LiveConfigResult result = dispatchLiveConfiguration(thread, cfg, delta,
                    android.content.pm.ActivityInfo.CONFIG_FONT_SCALE);
            System.out.println("RAYDOLAUNCH MARK font_scale font_scale=" + scale
                    + " relaunch=" + result.relaunch
                    + " via=" + result.rung);
            System.out.flush();
        } catch (Throwable t) {
            sFontScale = previous;
            t.printStackTrace(System.out);
        }
    }

    /** Result for the activity whose token is the session's resumed activity. */
    static final class LiveConfigResult {
        boolean relaunch;
        String rung = "";
        int handled;
    }

    /**
     * Deliver a live Configuration change the way `ActivityThread` receives one
     * from AMS: update the process configuration, then for each live activity
     * either relaunch (`ActivityRelaunchItem` in a `ClientTransaction`) or
     * report `handleActivityConfigurationChanged`, based on the manifest's real
     * `configChanges` bits.
     */
    static LiveConfigResult dispatchLiveConfiguration(Object thread, Configuration cfg,
            Configuration overrideDelta, int changeBits) throws Throwable {
        Class<?> at = Class.forName("android.app.ActivityThread");
        java.lang.reflect.Method hcc =
                at.getMethod("handleConfigurationChanged", Configuration.class, int.class);
        hcc.invoke(thread, cfg, 0);
        Object activities = get(thread, "mActivities");
        if (!(activities instanceof java.util.Map)) {
            throw new IllegalStateException("no ActivityThread.mActivities map");
        }
        java.util.Map<?, ?> map = (java.util.Map<?, ?>) activities;
        java.util.ArrayList<Object[]> pairs = new java.util.ArrayList<Object[]>();
        for (java.util.Map.Entry<?, ?> entry : map.entrySet()) {
            Object rec = entry.getValue();
            Object act = get(rec, "activity");
            if (act == null) continue;
            if (Boolean.TRUE.equals(get(act, "mFinished"))) continue;
            pairs.add(new Object[]{entry.getKey(), rec});
        }
        java.util.Collections.sort(pairs, new java.util.Comparator<Object[]>() {
            @Override
            public int compare(Object[] a, Object[] b) {
                return Integer.compare(activityLaunchRank(a[0]), activityLaunchRank(b[0]));
            }
        });
        Object windowInfo = newWindowInfo();
        java.lang.reflect.Method hac = findHandleActivityConfigChanged(at);
        LiveConfigResult result = new LiveConfigResult();
        for (int index = 0; index < pairs.size(); index++) {
            Object token = pairs.get(index)[0];
            Object r = pairs.get(index)[1];
            Object ai = get(r, "activityInfo");
            int handled = 0;
            if (ai != null) {
                try {
                    java.lang.reflect.Method g = ai.getClass().getMethod("getRealConfigChanged");
                    handled = (Integer) g.invoke(ai);
                } catch (Throwable t) {
                    System.out.println("RAYDOLAUNCH MARK config-getRealConfigChanged-failed "
                            + unwrap(t));
                }
            }
            Object existingOverride = get(r, "overrideConfig");
            Configuration override;
            if ((changeBits & rotationBitsStatic) == rotationBitsStatic) {
                // A display rotation replaces the full global configuration.
                // The host's window relayout can leave a full old-display
                // configuration in `r.overrideConfig`; applying that stale
                // override on top of the rotated global config would relaunch
                // the Activity into the old orientation. Start a fresh empty
                // override for the rotated configuration.
                override = new Configuration();
                override.setTo(new Configuration());
            } else if (existingOverride instanceof Configuration) {
                override = new Configuration((Configuration) existingOverride);
            } else {
                override = new Configuration();
                override.setTo(new Configuration());
            }
            override.updateFrom(overrideDelta);
            setFieldForce(Configuration.class, override, "seq", 0);
            boolean relaunch = (handled & changeBits) != changeBits;
            String rung;
            if (relaunch) {
                Class<?> merged = Class.forName("android.util.MergedConfiguration");
                java.lang.reflect.Constructor<?> mergedCtor =
                        merged.getConstructor(Configuration.class, Configuration.class);
                mergedCtor.setAccessible(true);
                Object mergedConfig = mergedCtor.newInstance(cfg, override);
                Class<?> ctxCls =
                        Class.forName("android.app.servertransaction.ClientTransaction");
                Class<?> iatCls = Class.forName("android.app.IApplicationThread");
                Class<?> relaunchCls =
                        Class.forName("android.app.servertransaction.ActivityRelaunchItem");
                Object tx = ctxCls.getMethod("obtain", iatCls, IBinder.class)
                        .invoke(null, sClient, token);
                int prevBits = rotationBitsStatic;
                rotationBitsStatic = changeBits;
                Object item;
                try {
                    item = obtainRelaunchItem(relaunchCls, (IBinder) token, mergedConfig,
                            windowInfo);
                } finally {
                    rotationBitsStatic = prevBits;
                }
                Object lifecycleItem =
                        token == currentToken() ? lifecycleRequestForRecord(r) : null;
                java.util.ArrayList<Object> callbacks = new java.util.ArrayList<Object>();
                callbacks.add(item);
                setPrivateField(ctxCls, tx, "mActivityCallbacks", callbacks);
                setPrivateField(ctxCls, tx, "mLifecycleStateRequest", lifecycleItem);
                setPrivateFieldIfPresent(ctxCls, tx, "mTransactionItems", callbacks);
                scheduleLocal(tx);
                rung = "ActivityRelaunchItem(ClientTransaction)";
            } else {
                if (hac == null) {
                    throw new IllegalStateException(
                            "ActivityThread.handleActivityConfigurationChanged is absent from "
                                    + "this image");
                }
                hac.setAccessible(true);
                Object[] args = relaunchArgs(hac, r, override, windowInfo);
                Class<?>[] params = hac.getParameterTypes();
                for (int i = 0; i < params.length; i++) {
                    if (params[i] == boolean.class) {
                        args[i] = Boolean.TRUE;
                    }
                }
                hac.invoke(thread, args);
                rung = "handleActivityConfigurationChanged";
            }
            if (token == currentToken() || result.rung.isEmpty()) {
                result.relaunch = relaunch;
                result.rung = rung;
                result.handled = handled;
            }
        }
        return result;
    }

    static Object forceRelayoutAndProbe(String tag) {
        Object activity = null;
        try {
            Object thread = sThread;
            activity = thread == null ? null : resumedActivity(thread);
            if (activity != null) {
                Object window = activity.getClass().getMethod("getWindow").invoke(activity);
                Object decor = window.getClass().getMethod("getDecorView").invoke(window);
                if (decor instanceof View) {
                    Object vr = null;
                    try {
                        vr = decor.getClass().getMethod("getViewRootImpl").invoke(decor);
                    } catch (Throwable ignored) {
                    }
                    if (vr != null) {
                        setFieldForce(vr.getClass(), vr, "mForceNextWindowRelayout", Boolean.TRUE);
                    }
                    ((View) decor).requestLayout();
                }
            }
        } catch (Throwable t) {
            System.out.println("RAYDOLAUNCH MARK " + tag + "-relayout-failed " + unwrap(t));
        }
        sDirtyAtMs = 0;
        sTreeDirty.set(true);
        synchronized (sProbeWake) {
            sProbeRequested = true;
            sProbeWake.notifyAll();
        }
        return activity;
    }

    static void finishLocale(String locale, boolean rtl, boolean relaunch, String rung, int handled) {
        Object activity = forceRelayoutAndProbe("locale");
        System.out.println("RAYDOLAUNCH MARK locale locale=" + locale
                + " layout_direction=" + (rtl ? 1 : 0)
                + " relaunch=" + relaunch + " via=" + rung
                + " handled=0x" + Integer.toHexString(handled)
                + " activity=" + (activity == null ? "<none>" : activity.getClass().getName()));
        sLocaleCmd.finish("locale", "locale=" + locale, null, rtl ? 1 : 0);
    }

    static void finishDensity(int dpi, boolean relaunch, String rung, int handled) {
        Object activity = forceRelayoutAndProbe("density");
        System.out.println("RAYDOLAUNCH MARK density density_dpi=" + dpi
                + " relaunch=" + relaunch + " via=" + rung
                + " handled=0x" + Integer.toHexString(handled)
                + " activity=" + (activity == null ? "<none>" : activity.getClass().getName()));
        sDensityCmd.finish("density", "density_dpi=" + dpi, null);
    }

    /** `RELOAD`: swap a new build in, then acknowledge after the activities were recreated. */
    static void applyReload(final java.io.File dir) {
        if (sReloadCmd == null) sReloadCmd = new ConfigCmd();
        try {
            final HotReload.Result result = HotReload.apply(sThread, dir);
            new android.os.Handler(Looper.getMainLooper()).post(new Runnable() {
                @Override
                public void run() {
                    sReloadResult = result.json();
                    sReloadCmd.finish("reload", sReloadResult, null);
                }
            });
        } catch (Throwable t) {
            t.printStackTrace(System.out);
            sReloadCmd.finish("reload", "dir=" + dir, String.valueOf(unwrap(t)));
        }
    }

    static void applyLocale(String want) {
        final String tag = want == null ? "" : want.trim();
        if (tag.isEmpty()) {
            sLocaleCmd.finish("locale", "locale=", "LOCALE needs a language tag");
            return;
        }
        final String previous = sLocale;
        try {
            Object thread = sThread;
            if (thread == null) throw new IllegalStateException("no ActivityThread");
            final String resolved = resolveLocaleTags(tag, thread);
            final boolean rtl = localeIsRtl(resolved);
            Configuration current = currentGlobalConfiguration(thread);
            android.os.LocaleList targetList = android.os.LocaleList.forLanguageTags(resolved);
            String currentTags = current.getLocales().toLanguageTags();
            String targetTags = targetList.toLanguageTags();
            if (currentTags.equals(targetTags)) {
                sLocale = resolved;
                final String fTag = tag;
                final boolean fRtl = rtl;
                new android.os.Handler(Looper.getMainLooper()).post(new Runnable() {
                    @Override
                    public void run() {
                        finishLocale(fTag, fRtl, false, "noop", 0);
                    }
                });
                return;
            }
            sLocale = resolved;
            Configuration cfg = new Configuration(current);
            cfg.setLocales(targetList);
            setFieldForce(Configuration.class, cfg, "userSetLocale", Boolean.TRUE);
            setFieldForce(Configuration.class, cfg, "seq", 0);
            Configuration delta = new Configuration();
            delta.setLocales(targetList);
            setFieldForce(Configuration.class, delta, "userSetLocale", Boolean.TRUE);
            LiveConfigResult result = dispatchLiveConfiguration(thread, cfg, delta,
                    LOCALE_CHANGE_BITS);
            final String fTag = tag;
            final boolean fRtl = rtl;
            final boolean fRelaunch = result.relaunch;
            final String fRung = result.rung;
            final int fHandled = result.handled;
            new android.os.Handler(Looper.getMainLooper()).post(new Runnable() {
                @Override
                public void run() {
                    finishLocale(fTag, fRtl, fRelaunch, fRung, fHandled);
                }
            });
        } catch (Throwable t) {
            sLocale = previous;
            t.printStackTrace(System.out);
            sLocaleCmd.finish("locale", "locale=" + tag, String.valueOf(unwrap(t)));
        }
    }

    static void setDefaultDensityFallback(int dpi) {
        try {
            java.lang.reflect.Field f =
                    android.util.DisplayMetrics.class.getDeclaredField("DENSITY_DEVICE");
            f.setAccessible(true);
            f.setInt(null, dpi);
        } catch (Throwable t) {
            System.out.println("RAYDOLAUNCH MARK density-device-dpi-failed " + unwrap(t));
        }
        try {
            Class<?> bmp = Class.forName("android.graphics.Bitmap");
            java.lang.reflect.Method m = bmp.getMethod("setDefaultDensity", int.class);
            m.setAccessible(true);
            m.invoke(null, dpi);
        } catch (Throwable t) {
            System.out.println("RAYDOLAUNCH MARK density-bitmap-dpi-failed " + unwrap(t));
        }
    }

    static void refreshDisplayInfoForDensity() throws Throwable {
        byte[] display = buildDisplayInfoReply();
        pushReplyTemplate("android.hardware.display.IDisplayManager", 1, display);
        Class<?> dmg = Class.forName("android.hardware.display.DisplayManagerGlobal");
        Object global = dmg.getMethod("getInstance").invoke(null);
        if (global != null) {
            try {
                invokeHidden(global, "disableLocalDisplayInfoCaches", new Class<?>[0]);
            } catch (Throwable t) {
                System.out.println("RAYDOLAUNCH MARK density-cache-failed " + unwrap(t));
            }
            try {
                Object cache = get(global, "mDisplayInfoCache");
                if (cache instanceof android.util.SparseArray) {
                    ((android.util.SparseArray<?>) cache).clear();
                }
            } catch (Throwable ignored) {
            }
        }
        try {
            java.lang.reflect.Method m =
                    dmg.getDeclaredMethod("invalidateLocalDisplayInfoCaches");
            m.setAccessible(true);
            m.invoke(null);
        } catch (Throwable ignored) {
        }
    }

    /** Set the process default density and the display info the framework reads. */
    static void applyDisplayDensity(Object thread, int dpi) throws Throwable {
        DENSITY_DPI = dpi;
        try {
            Object cc = get(thread, "mConfigurationController");
            if (cc == null) throw new IllegalStateException("no mConfigurationController");
            invokeHidden(cc, "updateDefaultDensity", new Class<?>[]{int.class}, dpi);
        } catch (Throwable t) {
            setDefaultDensityFallback(dpi);
        }
        refreshDisplayInfoForDensity();
    }

    static void applyDensity(int dpi) {
        if (dpi < 72 || dpi > 1000) {
            sDensityCmd.finish("density", "density_dpi=" + dpi, "DENSITY needs 72..=1000 dpi");
            return;
        }
        final int previous = DENSITY_DPI;
        try {
            Object thread = sThread;
            if (thread == null) throw new IllegalStateException("no ActivityThread");
            Configuration current = currentGlobalConfiguration(thread);
            if (current.densityDpi == dpi && DENSITY_DPI == dpi) {
                final int fDpi = dpi;
                new android.os.Handler(Looper.getMainLooper()).post(new Runnable() {
                    @Override
                    public void run() {
                        finishDensity(fDpi, false, "noop", 0);
                    }
                });
                return;
            }
            applyDisplayDensity(thread, dpi);
            int wDp = dp(PANEL_W);
            int hDp = dp(PANEL_H);
            int smallest = Math.min(wDp, hDp);
            int longDp = Math.max(wDp, hDp);
            int shortDp = Math.min(wDp, hDp);
            int layout = screenLayoutForDp(longDp, shortDp, localeIsRtl(sLocale));
            Configuration cfg = new Configuration(current);
            cfg.densityDpi = dpi;
            cfg.screenWidthDp = wDp;
            cfg.screenHeightDp = hDp;
            cfg.smallestScreenWidthDp = smallest;
            setFieldForce(Configuration.class, cfg, "compatScreenWidthDp", wDp);
            setFieldForce(Configuration.class, cfg, "compatScreenHeightDp", hDp);
            setFieldForce(Configuration.class, cfg, "compatSmallestScreenWidthDp", smallest);
            cfg.screenLayout = layout;
            setFieldForce(Configuration.class, cfg, "seq", 0);
            Configuration delta = new Configuration();
            delta.densityDpi = dpi;
            delta.screenWidthDp = wDp;
            delta.screenHeightDp = hDp;
            delta.smallestScreenWidthDp = smallest;
            setFieldForce(Configuration.class, delta, "compatScreenWidthDp", wDp);
            setFieldForce(Configuration.class, delta, "compatScreenHeightDp", hDp);
            setFieldForce(Configuration.class, delta, "compatSmallestScreenWidthDp", smallest);
            delta.screenLayout = layout;
            LiveConfigResult result = dispatchLiveConfiguration(thread, cfg, delta,
                    DENSITY_CHANGE_BITS);
            final int fDpi = dpi;
            final boolean fRelaunch = result.relaunch;
            final String fRung = result.rung;
            final int fHandled = result.handled;
            new android.os.Handler(Looper.getMainLooper()).post(new Runnable() {
                @Override
                public void run() {
                    finishDensity(fDpi, fRelaunch, fRung, fHandled);
                }
            });
        } catch (Throwable t) {
            t.printStackTrace(System.out);
            // The host rolls its display back; the guest must report the same one.
            try {
                if (DENSITY_DPI != previous) applyDisplayDensity(sThread, previous);
            } catch (Throwable restore) {
                System.out.println("RAYDOLAUNCH MARK density-restore-failed " + unwrap(restore));
            }
            DENSITY_DPI = previous;
            sDensityCmd.finish("density", "density_dpi=" + dpi, String.valueOf(unwrap(t)));
        }
    }

    static Object lifecycleRequestForRecord(Object r) throws Throwable {
        try {
            Class<?> helper =
                    Class.forName("android.app.servertransaction.TransactionExecutorHelper");
            for (java.lang.reflect.Method m : helper.getDeclaredMethods()) {
                if (!m.getName().equals("getLifecycleRequestForCurrentState")) continue;
                if (m.getParameterTypes().length != 1) continue;
                m.setAccessible(true);
                Object item = m.invoke(null, r);
                if (item != null) return item;
            }
        } catch (Throwable ignored) {
        }
        Class<?> resumeCls = Class.forName("android.app.servertransaction.ResumeActivityItem");
        return obtainResume(resumeCls);
    }

    /** The image's window-info argument instance, or null when it has none. */
    static Object newWindowInfo() {
        for (String name : new String[]{"android.window.ActivityWindowInfo",
                "android.app.ActivityWindowInfo"}) {
            try {
                Class<?> cls = Class.forName(name);
                java.lang.reflect.Constructor<?> ctor = cls.getDeclaredConstructor();
                ctor.setAccessible(true);
                return ctor.newInstance();
            } catch (Throwable ignored) {
            }
        }
        return null;
    }

    /** The first method `name` whose parameters include `pinnedParamType`. */
    static java.lang.reflect.Method findMethod(Class<?> cls, String name, String pinnedParamType) {
        for (java.lang.reflect.Method m : cls.getDeclaredMethods()) {
            if (!m.getName().equals(name)) continue;
            for (Class<?> p : m.getParameterTypes()) {
                if (p.getName().equals(pinnedParamType)) return m;
            }
        }
        return null;
    }

    /**
     * Fill one discovered framework method's arguments by *type*: `Object` is
     * matched by identity against `objects`, `int` takes the pending config
     * changes, `boolean` false (not resumed / no preserveWindow), and any other
     * class is the window-info slot (the given instance, or null).
     */
    static Object[] relaunchArgs(java.lang.reflect.Method m, Object... objects) {
        Class<?>[] params = m.getParameterTypes();
        Object[] args = new Object[params.length];
        for (int i = 0; i < params.length; i++) {
            Class<?> p = params[i];
            if (p == int.class) {
                args[i] = 0;
            } else if (p == boolean.class) {
                args[i] = Boolean.FALSE;
            } else if (p == IBinder.class) {
                args[i] = null;
            } else {
                // Object-typed slots: an exact class match wins, then the
                // window-info instance when the slot is not one we know.
                Object chosen = null;
                for (Object o : objects) {
                    if (o != null && p.isInstance(o)) {
                        chosen = o;
                        break;
                    }
                }
                args[i] = chosen;
            }
        }
        // A `MergedConfiguration` slot always takes the merged configuration
        // even when a broader type (Object) matched a different object first.
        for (int i = 0; i < params.length; i++) {
            if (params[i].getName().equals("android.util.MergedConfiguration")) {
                for (Object o : objects) {
                    if (o != null && params[i].isInstance(o)) args[i] = o;
                }
            }
            if (params[i].getName().endsWith("ActivityWindowInfo")) {
                for (Object o : objects) {
                    if (o != null && params[i].isInstance(o)) args[i] = o;
                }
            }
            if (params[i] == Configuration.class) {
                for (Object o : objects) {
                    if (o instanceof Configuration) args[i] = o;
                }
            }
        }
        IBinder tokenArg = currentToken();
        for (Object o : objects) {
            if (o instanceof IBinder) {
                tokenArg = (IBinder) o;
                break;
            }
        }
        for (int i = 0; i < params.length; i++) {
            if (params[i] == IBinder.class) args[i] = tokenArg;
        }
        // The one int slot: pending config changes for a relaunch, the display
        // id for a configuration-change report (display 0).
        final int intArg = m.getName().equals("handleActivityConfigurationChanged")
                ? 0 : rotationBitsStatic;
        for (int i = 0; i < params.length; i++) {
            if (params[i] == int.class) {
                args[i] = intArg;
            }
        }
        return args;
    }

    /** The two rotation bits, cached for {@link #relaunchArgs}. */
    static int rotationBitsStatic =
            android.content.pm.ActivityInfo.CONFIG_ORIENTATION
                    | android.content.pm.ActivityInfo.CONFIG_SCREEN_SIZE;

    static boolean hasLiveActivityRecords(Object thread) {
        if (thread == null) return false;
        Object activities = get(thread, "mActivities");
        if (!(activities instanceof java.util.Map)) return false;
        for (Object rec : ((java.util.Map<?, ?>) activities).values()) {
            Object act = get(rec, "activity");
            if (act != null && !Boolean.TRUE.equals(get(act, "mFinished"))) return true;
        }
        return false;
    }

    static void requestProbeSample() {
        sDirtyAtMs = 0;
        sTreeDirty.set(true);
        synchronized (sProbeWake) {
            sProbeRequested = true;
            sProbeWake.notifyAll();
        }
    }

    /** U3: hold a rotation requested before the ActivityThread/record exists. */
    static void queuePendingRotation(final int target) {
        sPendingRotationTarget = target;
        System.out.println("RAYDOLAUNCH MARK rotate-queued rotation=" + target);
        System.out.flush();
        if (sRotationRetryArmed) return;
        sRotationRetryArmed = true;
        final android.os.Handler main = new android.os.Handler(Looper.getMainLooper());
        final long deadline = System.currentTimeMillis() + 10000L;
        main.postDelayed(new Runnable() {
            @Override
            public void run() {
                int pending = sPendingRotationTarget;
                if (pending < 0) {
                    sRotationRetryArmed = false;
                    return;
                }
                if (System.currentTimeMillis() >= deadline) {
                    sPendingRotationTarget = -1;
                    sRotationRetryArmed = false;
                    String msg = "no live Activity record before rotate deadline";
                    System.out.println("RAYDOLAUNCH MARK rotate-failed rotation=" + pending
                            + " error=" + msg);
                    System.out.flush();
                    rotationCmdFinished(true, msg);
                    return;
                }
                if (hasLiveActivityRecords(sThread)) {
                    sPendingRotationTarget = -1;
                    sRotationRetryArmed = false;
                    applyRotation(pending);
                    return;
                }
                main.postDelayed(this, 16L);
            }
        }, 16L);
    }

    /** U3: apply one resolved rotation to every live Activity in this process. */
    static void applyRotation(int want) {
        final int target = ((want % 4) + 4) % 4;
        final int rotationBits =
                android.content.pm.ActivityInfo.CONFIG_ORIENTATION
                        | android.content.pm.ActivityInfo.CONFIG_SCREEN_SIZE;
        Object thread = sThread;
        if (thread == null || !hasLiveActivityRecords(thread)) {
            queuePendingRotation(target);
            return;
        }
        if (target == sRotation) {
            // Same-rotation request: no lifecycle callback, no relaunch. The
            // command still completes and produces a fresh sample at target.
            requestProbeSample();
            rotationCmdFinished(false, "");
            System.out.println("RAYDOLAUNCH MARK rotate rotation=" + target
                    + " relaunch=false via=noop handled=0x0 panel="
                    + PANEL_W + "x" + PANEL_H);
            System.out.flush();
            return;
        }
        final int prevRotation = sRotation;
        final int prevPanelW = PANEL_W;
        final int prevPanelH = PANEL_H;
        final int prevAppW = APP_W;
        final int prevAppH = APP_H;
        try {
            sRotation = target;
            Configuration cfg = rotatedConfiguration(target);
            // Publish the new DisplayInfo (rotation + panel dimensions) before
            // the framework builds the configuration for callbacks/relaunch.
            refreshDisplayInfoForDensity();
            refreshWindowInsetsAfterRotation(thread);
            Configuration override = new Configuration();
            override.setTo(new Configuration());
            LiveConfigResult result = dispatchLiveConfiguration(
                    thread, cfg, override, rotationBits);
            final boolean fRelaunch = result.relaunch;
            final String fRung = result.rung.isEmpty() ? "config-change" : result.rung;
            final int fHandled = result.handled;
            // The transaction is posted to the same main looper; publish the
            // bound sample from a follow-up message so it walks the new window.
            new android.os.Handler(Looper.getMainLooper()).post(new Runnable() {
                @Override
                public void run() {
                    finishRotation(target, fRelaunch, fRung, fHandled);
                }
            });
        } catch (Throwable t) {
            sRotation = prevRotation;
            PANEL_W = prevPanelW;
            PANEL_H = prevPanelH;
            APP_W = prevAppW;
            APP_H = prevAppH;
            try {
                refreshDisplayInfoForDensity();
            } catch (Throwable ignored) {
            }
            String msg = String.valueOf(unwrap(t));
            System.out.println("RAYDOLAUNCH MARK rotate-failed rotation=" + target
                    + " error=" + msg);
            t.printStackTrace(System.out);
            System.out.flush();
            rotationCmdFinished(true, msg);
        }
    }

    /**
     * Find {@code ActivityThread.handleActivityConfigurationChanged} taking an
     * {@code ActivityClientRecord}, preferring the public overload without the
     * trailing {@code boolean alwaysReportChange} (which delegates with
     * {@code alwaysReportChange = true}).
     */
    static java.lang.reflect.Method findHandleActivityConfigChanged(Class<?> at) {
        java.lang.reflect.Method fallback = null;
        for (java.lang.reflect.Method m : at.getDeclaredMethods()) {
            if (!m.getName().equals("handleActivityConfigurationChanged")) continue;
            Class<?>[] params = m.getParameterTypes();
            boolean hasRecord = false;
            boolean hasBool = false;
            for (Class<?> p : params) {
                if (p.getName().equals("android.app.ActivityThread$ActivityClientRecord")) {
                    hasRecord = true;
                } else if (p == boolean.class) {
                    hasBool = true;
                }
            }
            if (!hasRecord) continue;
            if (!hasBool) return m;
            fallback = m;
        }
        return fallback;
    }

    /**
     * The decor's attached {@code ViewRootImpl}, or null when it has none.
     * `RAYDOLAUNCH_TEST_WINDOW_NO_ROOT` (diagnostic test seam, forwarded by the
     * launcher, nothing else reads it) makes every lookup report "no root".
     */
    static Object windowRoot(Object decor) {
        if (System.getenv("RAYDOLAUNCH_TEST_WINDOW_NO_ROOT") != null) return null;
        try {
            return decor.getClass().getMethod("getViewRootImpl").invoke(decor);
        } catch (Throwable ignored) {
            return null;
        }
    }

    /**
     * MULTIWIN3: force one relayout on the resumed Activity's decor so
     * {@code ViewRootImpl.performTraversals} fetches the new task frame from the
     * host WMS, then wake the probe *after* the frame traversal finishes so the
     * first sample returned to the control caller carries the settled bounds.
     */
    static void finishWindow(final int windowingMode, final boolean relaunch,
            final String rung, final int handled,
            final int l, final int t, final int r, final int b,
            final IBinder targetToken, final long deadlineMs, final boolean countCommand) {
        // CR1FIX2 #1: the command is acknowledged as done only after the target
        // window's own traversal ran (its decor is attached to a ViewRootImpl and
        // no longer has a pending layout request). An absent root is waited for
        // within a bounded deadline; a relayout that throws, or a root that never
        // traverses, marks the command FAILED so the host reports the failure.
        final long deadlineNs = System.nanoTime() + deadlineMs * 1000000L;
        final android.os.Handler main = new android.os.Handler(Looper.getMainLooper());
        final boolean[] requested = new boolean[] {false};
        final Runnable[] step = new Runnable[1];
        step[0] = new Runnable() {
            @Override
            public void run() {
                Object activity = null;
                String failure = null;
                boolean traversed = false;
                try {
                    Object thread = sThread;
                    activity = targetToken == null ? null : activityForToken(targetToken);
                    if (activity == null && targetToken == null && thread != null) {
                        activity = resumedActivity(thread);
                    }
                    if (activity == null) {
                        failure = "no resumed activity";
                    } else {
                        Object window = activity.getClass().getMethod("getWindow")
                                .invoke(activity);
                        Object decor = window.getClass().getMethod("getDecorView")
                                .invoke(window);
                        if (!(decor instanceof View)) {
                            failure = "no decor view";
                        } else {
                            Object vr = windowRoot(decor);
                            if (vr == null) {
                                failure = "no attached ViewRootImpl";
                            } else if (!requested[0]) {
                                setFieldForce(vr.getClass(), vr,
                                        "mForceNextWindowRelayout", Boolean.TRUE);
                                ((View) decor).requestLayout();
                                requested[0] = true;
                                failure = "traversal pending";
                            } else if (((View) decor).isLayoutRequested()) {
                                failure = "traversal pending";
                            } else {
                                traversed = true;
                            }
                        }
                    }
                } catch (Throwable err) {
                    System.out.println("RAYDOLAUNCH MARK window-relayout-failed " + unwrap(err));
                    System.out.flush();
                    windowCommandFinished(true, countCommand);
                    return;
                }
                if (traversed) {
                    windowCommandFinished(false, countCommand);
                    System.out.println("RAYDOLAUNCH MARK window mode=" + windowingMode
                            + " bounds=[" + l + "," + t + "," + r + "," + b + "]"
                            + " relaunch=" + relaunch + " via=" + rung
                            + " handled=0x" + Integer.toHexString(handled)
                            + " activity=" + activity.getClass().getName());
                    System.out.flush();
                    return;
                }
                if (System.nanoTime() >= deadlineNs) {
                    System.out.println("RAYDOLAUNCH MARK window-relayout-failed " + failure
                            + " before the deadline");
                    System.out.flush();
                    windowCommandFinished(true, countCommand);
                    return;
                }
                // Check again after the next frame's traversal.
                try {
                    android.view.Choreographer.getInstance().postFrameCallback(
                            new android.view.Choreographer.FrameCallback() {
                                @Override
                                public void doFrame(long frameTimeNanos) {
                                    main.post(step[0]);
                                }
                            });
                } catch (Throwable ignored) {
                    main.postDelayed(step[0], 16L);
                }
            }
        };
        step[0].run();
    }

    /**
     * MULTIWIN3 (slice 1): deliver a host-owned task-bounds / windowing-mode
     * transition ({@code WINDOW mode l t r b al at ar ab}) through the activity's
     * override {@link Configuration} (never the process configuration and never
     * recomputing split geometry guest-side).
     */
    static void applyWindow(final int windowingMode,
            final int l, final int t, final int r, final int b,
            final int al, final int atPx, final int ar, final int ab, final String target,
            final boolean countCommand) {
        int mwBits = android.content.pm.ActivityInfo.CONFIG_SCREEN_SIZE;
        try {
            Object thread = sThread;
            if (thread == null) throw new IllegalStateException("no ActivityThread");
            Object activities = get(thread, "mActivities");
            IBinder token = currentToken();
            Object record = null;
            if (target != null) {
                Object[] found = findActivityRecord(target);
                if (found == null) throw new IllegalStateException("no live activity " + target);
                token = (IBinder) found[0];
                record = found[1];
            }
            if (record == null && activities instanceof java.util.Map && token != null) {
                record = ((java.util.Map<?, ?>) activities).get(token);
            }
            if (record == null && activities instanceof java.util.Map) {
                Object resumed = resumedActivity(thread);
                if (resumed != null) {
                    Object mToken = get(resumed, "mToken");
                    if (mToken instanceof IBinder) {
                        token = (IBinder) mToken;
                        record = ((java.util.Map<?, ?>) activities).get(token);
                    }
                }
            }
            if (record == null) {
                throw new IllegalStateException("no ActivityClientRecord for token");
            }

            // Use the activity's real display density to convert the host's
            // appBounds px to dp (AOSP TaskFragment.java:2360); never recompute
            // the task rectangle guest-side.
            float density = 2.625f;
            Configuration currentCfg = null;
            try {
                Object act = get(record, "activity");
                if (act != null) {
                    android.content.res.Resources res =
                            (android.content.res.Resources) act.getClass()
                                    .getMethod("getResources").invoke(act);
                    if (res != null && res.getDisplayMetrics() != null
                            && res.getDisplayMetrics().density > 0f) {
                        density = res.getDisplayMetrics().density;
                    }
                    if (res != null) {
                        currentCfg = res.getConfiguration();
                    }
                }
            } catch (Throwable ignored) {
            }
            int widthDp = Math.max(1, (int) ((ar - al) / density + 0.5f));
            int heightDp = Math.max(1, (int) ((ab - atPx) / density + 0.5f));
            Configuration displayCfg = null;
            try {
                Object cc = get(thread, "mConfigurationController");
                if (cc != null) {
                    displayCfg = (Configuration) cc.getClass()
                            .getMethod("getConfiguration").invoke(cc);
                }
            } catch (Throwable ignored) {
            }
            if (displayCfg == null) displayCfg = displayConfiguration();
            int nextSmallest = (windowingMode == 5 || windowingMode == 2)
                    ? Math.min(widthDp, heightDp) : displayCfg.smallestScreenWidthDp;
            int nextOrientation = (windowingMode == 5 || windowingMode == 2)
                    ? (widthDp <= heightDp ? Configuration.ORIENTATION_PORTRAIT
                            : Configuration.ORIENTATION_LANDSCAPE)
                    : displayCfg.orientation;
            if (currentCfg != null && currentCfg.smallestScreenWidthDp != nextSmallest) {
                mwBits |= android.content.pm.ActivityInfo.CONFIG_SMALLEST_SCREEN_SIZE;
            }
            if (currentCfg != null && currentCfg.orientation != nextOrientation) {
                mwBits |= android.content.pm.ActivityInfo.CONFIG_ORIENTATION;
            }

            // Activity override Configuration ONLY: leave smallestScreenWidthDp,
            // screenLayout, orientation, and densityDpi undefined so they inherit
            // display-level values from the global process Configuration, and keep
            // seq = 0 so Configuration.isOtherSeqNewer accepts consecutive updates.
            Configuration overrideConfig = new Configuration();
            try {
                setFieldForce(Configuration.class, overrideConfig, "seq", 0);
            } catch (Throwable ignored) {
            }
            overrideConfig.screenWidthDp = widthDp;
            overrideConfig.screenHeightDp = heightDp;
            if (windowingMode == 5 || windowingMode == 2) {
                overrideConfig.smallestScreenWidthDp = nextSmallest;
                overrideConfig.orientation = nextOrientation;
            }
            Object wc = get(overrideConfig, "windowConfiguration");
            if (wc != null) {
                android.graphics.Rect bounds = new android.graphics.Rect(l, t, r, b);
                android.graphics.Rect appBounds = new android.graphics.Rect(al, atPx, ar, ab);
                android.graphics.Rect maxBounds = new android.graphics.Rect(0, 0, PANEL_W, PANEL_H);
                wc.getClass().getMethod("setBounds", android.graphics.Rect.class)
                        .invoke(wc, bounds);
                wc.getClass().getMethod("setAppBounds", android.graphics.Rect.class)
                        .invoke(wc, appBounds);
                wc.getClass().getMethod("setMaxBounds", android.graphics.Rect.class)
                        .invoke(wc, maxBounds);
                wc.getClass().getMethod("setWindowingMode", int.class)
                        .invoke(wc, windowingMode);
            }

            Object ai = get(record, "activityInfo");
            int handled = 0;
            if (ai != null) {
                try {
                    java.lang.reflect.Method g = ai.getClass().getMethod("getRealConfigChanged");
                    handled = (Integer) g.invoke(ai);
                } catch (Throwable err) {
                    System.out.println("RAYDOLAUNCH MARK window-getRealConfigChanged-failed "
                            + unwrap(err));
                }
            }
            final int changeBits = mwBits;
            boolean relaunch = (handled & changeBits) != changeBits;
            String rung;
            Class<?> atCls = Class.forName("android.app.ActivityThread");
            Object windowInfo = newWindowInfo();
            if (relaunch) {
                Configuration globalCfg = null;
                try {
                    Object cc = get(thread, "mConfigurationController");
                    if (cc != null) {
                        globalCfg = (Configuration) cc.getClass()
                                .getMethod("getConfiguration").invoke(cc);
                    }
                } catch (Throwable ignored) {
                }
                if (globalCfg == null) globalCfg = displayConfiguration();
                Class<?> merged = Class.forName("android.util.MergedConfiguration");
                java.lang.reflect.Constructor<?> mergedCtor =
                        merged.getConstructor(Configuration.class, Configuration.class);
                mergedCtor.setAccessible(true);
                Object mergedConfig = mergedCtor.newInstance(globalCfg, overrideConfig);
                Class<?> ctxCls =
                        Class.forName("android.app.servertransaction.ClientTransaction");
                Class<?> iatCls = Class.forName("android.app.IApplicationThread");
                Class<?> relaunchCls =
                        Class.forName("android.app.servertransaction.ActivityRelaunchItem");
                Class<?> resumeCls =
                        Class.forName("android.app.servertransaction.ResumeActivityItem");
                Object tx = ctxCls.getMethod("obtain", iatCls, IBinder.class)
                        .invoke(null, sClient, token);
                int prevBits = rotationBitsStatic;
                rotationBitsStatic = changeBits;
                Object item;
                try {
                    item = obtainRelaunchItem(relaunchCls, token, mergedConfig, windowInfo);
                } finally {
                    rotationBitsStatic = prevBits;
                }
                Object resumeItem = obtainResume(resumeCls);
                java.util.ArrayList<Object> callbacks = new java.util.ArrayList<Object>();
                callbacks.add(item);
                setPrivateField(ctxCls, tx, "mActivityCallbacks", callbacks);
                setPrivateField(ctxCls, tx, "mLifecycleStateRequest", resumeItem);
                setPrivateFieldIfPresent(ctxCls, tx, "mTransactionItems", callbacks);
                scheduleLocal(tx);
                rung = "ActivityRelaunchItem(ClientTransaction)";
            } else {
                java.lang.reflect.Method hac = findHandleActivityConfigChanged(atCls);
                if (hac == null) {
                    throw new IllegalStateException(
                            "ActivityThread.handleActivityConfigurationChanged is absent from "
                                    + "this image");
                }
                hac.setAccessible(true);
                Object[] args = relaunchArgs(hac, record, overrideConfig, windowInfo);
                // If only the 5-arg overload exists, pass alwaysReportChange = true.
                Class<?>[] params = hac.getParameterTypes();
                for (int i = 0; i < params.length; i++) {
                    if (params[i] == boolean.class) {
                        args[i] = Boolean.TRUE;
                    }
                }
                hac.invoke(thread, args);
                rung = "handleActivityConfigurationChanged";
            }

            final boolean fRelaunch = relaunch;
            final String fRung = rung;
            final int fHandled = handled;
            final IBinder fToken = token;
            new android.os.Handler(Looper.getMainLooper()).post(new Runnable() {
                @Override
                public void run() {
                    finishWindow(windowingMode, fRelaunch, fRung, fHandled, l, t, r, b,
                            fToken, 3000L, countCommand);
                }
            });
        } catch (Throwable err) {
            System.out.println("RAYDOLAUNCH MARK window-failed mode=" + windowingMode
                    + " " + unwrap(err));
            err.printStackTrace(System.out);
            System.out.flush();
            windowCommandFinished(true, countCommand);
        }
    }

    static final long[] DISABLED_COMPAT_CHANGES = new long[]{237531167L};

    static volatile IBinder sSplitBottomToken;
    static volatile String sSplitBottomClass;

    static boolean liveActivityRecord(Object rec) {
        Object a = get(rec, "activity");
        if (a == null) return true;
        if (Boolean.TRUE.equals(get(a, "mFinished"))) return false;
        try {
            if (Boolean.TRUE.equals(a.getClass().getMethod("isDestroyed").invoke(a))) {
                return false;
            }
        } catch (Throwable ignored) {
        }
        return true;
    }

    static Object[] findActivityRecord(String cls) {
        Object activities = sThread == null ? null : get(sThread, "mActivities");
        if (!(activities instanceof java.util.Map)) return null;
        java.util.Map<?, ?> map = (java.util.Map<?, ?>) activities;
        IBinder splitToken = sSplitBottomToken;
        if (splitToken != null && cls.equals(sSplitBottomClass)) {
            Object rec = map.get(splitToken);
            if (rec == null || !liveActivityRecord(rec)) return null;
            return new Object[]{splitToken, rec};
        }
        for (java.util.Map.Entry<?, ?> e : map.entrySet()) {
            Object rec = e.getValue();
            Object a = get(rec, "activity");
            Object ai = get(rec, "activityInfo");
            String name = a == null ? null : a.getClass().getName();
            Object aiName = ai == null ? null : get(ai, "name");
            if (!cls.equals(name) && !cls.equals(aiName)) continue;
            if (!liveActivityRecord(rec)) continue;
            return new Object[]{e.getKey(), rec};
        }
        return null;
    }

    static Configuration taskOverrideConfiguration(int windowingMode,
            int l, int t, int r, int b, int al, int atPx, int ar, int ab) throws Throwable {
        float density = displayConfiguration().densityDpi / 160f;
        if (density <= 0f) density = 2.625f;
        Configuration overrideConfig = new Configuration();
        try {
            setFieldForce(Configuration.class, overrideConfig, "seq", 0);
        } catch (Throwable ignored) {
        }
        overrideConfig.screenWidthDp = Math.max(1, (int) ((ar - al) / density + 0.5f));
        overrideConfig.screenHeightDp = Math.max(1, (int) ((ab - atPx) / density + 0.5f));
        if (windowingMode == 5 || windowingMode == 2) {
            overrideConfig.smallestScreenWidthDp =
                    Math.min(overrideConfig.screenWidthDp, overrideConfig.screenHeightDp);
            overrideConfig.orientation =
                    overrideConfig.screenWidthDp <= overrideConfig.screenHeightDp
                            ? Configuration.ORIENTATION_PORTRAIT
                            : Configuration.ORIENTATION_LANDSCAPE;
        }
        Object wc = get(overrideConfig, "windowConfiguration");
        if (wc != null) {
            wc.getClass().getMethod("setBounds", android.graphics.Rect.class)
                    .invoke(wc, new android.graphics.Rect(l, t, r, b));
            wc.getClass().getMethod("setAppBounds", android.graphics.Rect.class)
                    .invoke(wc, new android.graphics.Rect(al, atPx, ar, ab));
            wc.getClass().getMethod("setMaxBounds", android.graphics.Rect.class)
                    .invoke(wc, new android.graphics.Rect(0, 0, PANEL_W, PANEL_H));
            wc.getClass().getMethod("setWindowingMode", int.class).invoke(wc, windowingMode);
        }
        return overrideConfig;
    }

    static void launchAdjacent(final String cls, final int windowingMode,
            final int l, final int t, final int r, final int b,
            final int al, final int atPx, final int ar, final int ab) {
        try {
            if (sThread == null) throw new IllegalStateException("no ActivityThread");
            final IBinder token = new android.os.Binder();
            recordActivityToken(token);
            ApplicationInfo appInfo = buildAppInfo();
            Object activityInfo = buildActivityInfoNamed(appInfo, cls);
            Configuration[] cfg = currentAndOverrideConfig(null);
            cfg[1] = taskOverrideConfiguration(windowingMode, l, t, r, b, al, atPx, ar, ab);
            android.content.Intent intent = new android.content.Intent();
            intent.setComponent(new ComponentName(sPkg, cls));
            intent.setFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK
                    | android.content.Intent.FLAG_ACTIVITY_LAUNCH_ADJACENT);
            Object tx = buildLaunchTransactionForIntent(sClient, token, null, intent, activityInfo, cfg);
            sSplitBottomClass = cls;
            sSplitBottomToken = token;
            scheduleLocal(tx);
            System.out.println("RAYDOLAUNCH MARK split-launch component=" + sPkg + "/" + cls
                    + " token=binder:" + Integer.toHexString(System.identityHashCode(token))
                    + " bounds=[" + l + "," + t + "," + r + "," + b + "]");
            System.out.flush();
            new android.os.Handler(Looper.getMainLooper()).post(new Runnable() {
                @Override
                public void run() {
                    finishWindow(windowingMode, false, "LaunchActivityItem(adjacent)", 0,
                            l, t, r, b, token, 10000L, true);
                }
            });
        } catch (Throwable err) {
            sSplitBottomToken = null;
            sSplitBottomClass = null;
            System.out.println("RAYDOLAUNCH MARK window-failed split-launch " + cls + " " + unwrap(err));
            err.printStackTrace(System.out);
            System.out.flush();
            windowCmdFinished(true);
        }
    }

    static void finishSplitActivity(final String cls) {
        try {
            Object[] found = findActivityRecord(cls);
            if (found == null) {
                if (cls.equals(sSplitBottomClass)) {
                    sSplitBottomToken = null;
                    sSplitBottomClass = null;
                }
                System.out.println("RAYDOLAUNCH MARK split-finish activity=" + cls
                        + " already-absent");
                System.out.flush();
                windowCmdFinished(false);
                return;
            }
            final IBinder token = (IBinder) found[0];
            Class<?> pauseCls = Class.forName("android.app.servertransaction.PauseActivityItem");
            Class<?> stopCls = Class.forName("android.app.servertransaction.StopActivityItem");
            Class<?> destroyCls = Class.forName("android.app.servertransaction.DestroyActivityItem");
            scheduleLocal(lifecycleTransaction(token,
                    obtainPrimitiveItem(pauseCls, new boolean[]{true, false, false})));
            scheduleLocal(lifecycleTransaction(token,
                    obtainPrimitiveItem(stopCls, new boolean[]{false})));
            scheduleLocal(lifecycleTransaction(token,
                    obtainPrimitiveItem(destroyCls, new boolean[]{true, false, false})));
            final long deadline = System.currentTimeMillis() + 5000L;
            final android.os.Handler main = new android.os.Handler(Looper.getMainLooper());
            final Runnable[] step = new Runnable[1];
            step[0] = new Runnable() {
                @Override
                public void run() {
                    Object activities = sThread == null ? null : get(sThread, "mActivities");
                    boolean gone = !(activities instanceof java.util.Map)
                            || !((java.util.Map<?, ?>) activities).containsKey(token);
                    if (gone) {
                        if (token == sSplitBottomToken) {
                            sSplitBottomToken = null;
                            sSplitBottomClass = null;
                        }
                        System.out.println("RAYDOLAUNCH MARK split-finish activity=" + cls
                                + " order=Pause(finished)->Stop->Destroy");
                        System.out.flush();
                        windowCmdFinished(false);
                    } else if (System.currentTimeMillis() >= deadline) {
                        System.out.println("RAYDOLAUNCH MARK window-failed split-finish " + cls
                                + " still in mActivities");
                        System.out.flush();
                        windowCmdFinished(true);
                    } else {
                        main.postDelayed(step[0], 16L);
                    }
                }
            };
            main.post(step[0]);
        } catch (Throwable err) {
            System.out.println("RAYDOLAUNCH MARK window-failed split-finish " + cls + " " + unwrap(err));
            err.printStackTrace(System.out);
            System.out.flush();
            windowCmdFinished(true);
        }
    }

    static void applyTopResumed(final String cls, final boolean onTop) {
        try {
            Object[] found = findActivityRecord(cls);
            if (found == null) throw new IllegalStateException("no live activity " + cls);
            IBinder token = (IBinder) found[0];
            Class<?> itemCls =
                    Class.forName("android.app.servertransaction.TopResumedActivityChangeItem");
            Object item = null;
            for (java.lang.reflect.Method m : itemCls.getDeclaredMethods()) {
                if (!m.getName().equals("obtain")) continue;
                Class<?>[] types = m.getParameterTypes();
                Object[] args = new Object[types.length];
                boolean usable = true;
                for (int i = 0; i < types.length; i++) {
                    if (types[i] == boolean.class) {
                        args[i] = onTop;
                    } else if (types[i].isAssignableFrom(IBinder.class)
                            || IBinder.class.isAssignableFrom(types[i])) {
                        args[i] = token;
                    } else {
                        usable = false;
                    }
                }
                if (!usable) continue;
                m.setAccessible(true);
                item = m.invoke(null, args);
                break;
            }
            if (item == null) {
                throw new NoSuchMethodException(itemCls.getName() + ".obtain(boolean)");
            }
            Class<?> ctxCls = Class.forName("android.app.servertransaction.ClientTransaction");
            Class<?> iatCls = Class.forName("android.app.IApplicationThread");
            Object tx = ctxCls.getMethod("obtain", iatCls, IBinder.class).invoke(null, sClient, token);
            java.util.ArrayList<Object> callbacks = new java.util.ArrayList<Object>();
            callbacks.add(item);
            setPrivateField(ctxCls, tx, "mActivityCallbacks", callbacks);
            setPrivateFieldIfPresent(ctxCls, tx, "mLifecycleStateRequest", null);
            setPrivateFieldIfPresent(ctxCls, tx, "mTransactionItems", callbacks);
            scheduleLocal(tx);
            new android.os.Handler(Looper.getMainLooper()).post(new Runnable() {
                @Override
                public void run() {
                    System.out.println("RAYDOLAUNCH MARK top-resumed activity=" + cls
                            + " onTop=" + onTop);
                    System.out.flush();
                    windowCmdFinished(false);
                }
            });
        } catch (Throwable err) {
            System.out.println("RAYDOLAUNCH MARK window-failed top-resumed " + cls + " " + unwrap(err));
            err.printStackTrace(System.out);
            System.out.flush();
            windowCmdFinished(true);
        }
    }

    static final java.util.Set<Long> sAbandonedCommitTextSeqs =
            java.util.Collections.synchronizedSet(new java.util.HashSet<Long>());
    static final java.util.Set<Long> sAbandonedClearTextSeqs =
            java.util.Collections.synchronizedSet(new java.util.HashSet<Long>());

    static View focusedEditor(Object fallbackActivity) {
        View focused = null;
        java.util.List<View> views = windowViews();
        if (views != null) {
            for (int i = views.size() - 1; i >= 0; i--) {
                View root = views.get(i);
                if (root != null && root.hasWindowFocus()) {
                    View f = root.findFocus();
                    if (f != null) {
                        focused = f;
                        break;
                    }
                }
            }
        }
        Object act = resumedActivity(sThread);
        if (act == null) act = liveRecordActivity();
        if (act == null) act = sLastLiveActivity != null ? sLastLiveActivity : fallbackActivity;
        if (focused == null && act instanceof android.app.Activity) {
            android.view.Window win = ((android.app.Activity) act).getWindow();
            if (win != null) {
                focused = win.getCurrentFocus();
                if (focused == null && win.getDecorView() != null) {
                    focused = win.getDecorView().findFocus();
                }
            }
        }
        if (focused == null && views != null) {
            for (int i = views.size() - 1; i >= 0; i--) {
                View root = views.get(i);
                if (root != null) {
                    View f = root.findFocus();
                    if (f != null) {
                        focused = f;
                        break;
                    }
                }
            }
        }
        return focused;
    }

    static void clearTextOnMainThread(long reqSeq, Object fallbackActivity) {
        String focusClass = null;
        boolean attempted = false;
        try {
            if (sAbandonedClearTextSeqs.remove(reqSeq)) {
                System.out.println("RAYDOCLEARTEXT {\"seq\":" + reqSeq
                        + ",\"ok\":false,\"handled\":false,\"cancelled\":true"
                        + ",\"error\":\"clearText abandoned after host timeout\"}");
                System.out.flush();
                return;
            }
            View focused = focusedEditor(fallbackActivity);
            if (focused == null) {
                System.out.println("RAYDOCLEARTEXT {\"seq\":" + reqSeq
                        + ",\"ok\":false,\"handled\":false,\"no_focused_editor\":true"
                        + ",\"error\":\"no focused view in active window\"}");
                System.out.flush();
                return;
            }
            focusClass = focused.getClass().getName();
            android.view.inputmethod.EditorInfo editorInfo =
                    new android.view.inputmethod.EditorInfo();
            android.view.inputmethod.InputConnection ic =
                    focused.onCreateInputConnection(editorInfo);
            if (ic == null) {
                System.out.println("RAYDOCLEARTEXT {\"seq\":" + reqSeq
                        + ",\"ok\":false,\"handled\":false,\"no_focused_editor\":true"
                        + ",\"focus_class\":\"" + jesc(focusClass) + "\""
                        + ",\"error\":\"focused view returned null InputConnection\"}");
                System.out.flush();
                return;
            }
            if (sAbandonedClearTextSeqs.remove(reqSeq)) {
                System.out.println("RAYDOCLEARTEXT {\"seq\":" + reqSeq
                        + ",\"ok\":false,\"handled\":false,\"cancelled\":true"
                        + ",\"focus_class\":\"" + jesc(focusClass) + "\""
                        + ",\"error\":\"clearText abandoned after host timeout\"}");
                System.out.flush();
                return;
            }
            attempted = true;
            boolean selected = ic.performContextMenuAction(android.R.id.selectAll);
            boolean cleared = ic.commitText("", 1);
            CharSequence before = ic.getTextBeforeCursor(1, 0);
            CharSequence after = ic.getTextAfterCursor(1, 0);
            boolean empty = (before == null || before.length() == 0)
                    && (after == null || after.length() == 0);
            if (cleared && empty) {
                sDirtyAtMs = System.currentTimeMillis();
                sTreeDirty.set(true);
                synchronized (sProbeWake) {
                    sProbeWake.notifyAll();
                }
                System.out.println("RAYDOCLEARTEXT {\"seq\":" + reqSeq
                        + ",\"ok\":true,\"handled\":true,\"method\":\"input_connection\""
                        + ",\"selected\":" + selected + ",\"empty\":true"
                        + ",\"focus_class\":\"" + jesc(focusClass) + "\"}");
            } else {
                System.out.println("RAYDOCLEARTEXT {\"seq\":" + reqSeq
                        + ",\"ok\":false,\"handled\":false,\"no_focused_editor\":false"
                        + ",\"selected\":" + selected
                        + ",\"empty\":" + empty
                        + ",\"cleared\":" + cleared
                        + ",\"focus_class\":\"" + jesc(focusClass) + "\""
                        + ",\"error\":\"clear did not empty the field\"}");
            }
            System.out.flush();
        } catch (Throwable t) {
            StringBuilder sb = new StringBuilder("RAYDOCLEARTEXT {\"seq\":").append(reqSeq)
                    .append(",\"ok\":false,\"handled\":false,\"no_focused_editor\":false")
                    .append(",\"clear_attempted\":").append(attempted ? "true" : "false");
            if (focusClass != null) {
                sb.append(",\"focus_class\":\"").append(jesc(focusClass)).append('"');
            }
            sb.append(",\"error\":\"").append(jesc(String.valueOf(unwrap(t)))).append("\"}");
            System.out.println(sb);
            System.out.flush();
        }
    }

    static void commitTextOnMainThread(long reqSeq, String text, Object fallbackActivity) {
        String focusClass = null;
        boolean commitAttempted = false;
        try {
            if (sAbandonedCommitTextSeqs.remove(reqSeq)) {
                System.out.println("RAYDOCOMMITTEXT {\"seq\":" + reqSeq
                        + ",\"ok\":false,\"handled\":false,\"cancelled\":true"
                        + ",\"error\":\"commitText abandoned after host timeout\"}");
                System.out.flush();
                return;
            }
            View focused = null;
            java.util.List<View> views = windowViews();
            if (views != null) {
                for (int i = views.size() - 1; i >= 0; i--) {
                    View root = views.get(i);
                    if (root != null && root.hasWindowFocus()) {
                        View f = root.findFocus();
                        if (f != null) {
                            focused = f;
                            break;
                        }
                    }
                }
            }
            Object act = resumedActivity(sThread);
            if (act == null) act = liveRecordActivity();
            if (act == null) act = sLastLiveActivity != null ? sLastLiveActivity : fallbackActivity;
            if (focused == null && act instanceof android.app.Activity) {
                android.view.Window win = ((android.app.Activity) act).getWindow();
                if (win != null) {
                    focused = win.getCurrentFocus();
                    if (focused == null && win.getDecorView() != null) {
                        focused = win.getDecorView().findFocus();
                    }
                }
            }
            if (focused == null && views != null) {
                for (int i = views.size() - 1; i >= 0; i--) {
                    View root = views.get(i);
                    if (root != null) {
                        View f = root.findFocus();
                        if (f != null) {
                            focused = f;
                            break;
                        }
                    }
                }
            }
            if (focused == null) {
                System.out.println("RAYDOCOMMITTEXT {\"seq\":" + reqSeq
                        + ",\"ok\":false,\"handled\":false,\"no_focused_editor\":true"
                        + ",\"error\":\"no focused view in active window\"}");
                System.out.flush();
                return;
            }
            focusClass = focused.getClass().getName();
            android.view.inputmethod.EditorInfo editorInfo =
                    new android.view.inputmethod.EditorInfo();
            android.view.inputmethod.InputConnection ic =
                    focused.onCreateInputConnection(editorInfo);
            if (ic == null) {
                System.out.println("RAYDOCOMMITTEXT {\"seq\":" + reqSeq
                        + ",\"ok\":false,\"handled\":false,\"no_focused_editor\":true"
                        + ",\"focus_class\":\"" + jesc(focusClass) + "\""
                        + ",\"error\":\"focused view returned null InputConnection\"}");
                System.out.flush();
                return;
            }
            if (sAbandonedCommitTextSeqs.remove(reqSeq)) {
                System.out.println("RAYDOCOMMITTEXT {\"seq\":" + reqSeq
                        + ",\"ok\":false,\"handled\":false,\"cancelled\":true"
                        + ",\"focus_class\":\"" + jesc(focusClass) + "\""
                        + ",\"error\":\"commitText abandoned after host timeout\"}");
                System.out.flush();
                return;
            }
            commitAttempted = true;
            boolean committed = ic.commitText(text, 1);
            if (committed) {
                sDirtyAtMs = System.currentTimeMillis();
                sTreeDirty.set(true);
                synchronized (sProbeWake) {
                    sProbeWake.notifyAll();
                }
                System.out.println("RAYDOCOMMITTEXT {\"seq\":" + reqSeq
                        + ",\"ok\":true,\"handled\":true,\"method\":\"input_connection\""
                        + ",\"focus_class\":\"" + jesc(focusClass) + "\"}");
            } else {
                System.out.println("RAYDOCOMMITTEXT {\"seq\":" + reqSeq
                        + ",\"ok\":false,\"handled\":false,\"no_focused_editor\":false"
                        + ",\"focus_class\":\"" + jesc(focusClass) + "\""
                        + ",\"error\":\"InputConnection.commitText returned false\"}");
            }
            System.out.flush();
        } catch (Throwable t) {
            StringBuilder sb = new StringBuilder("RAYDOCOMMITTEXT {\"seq\":").append(reqSeq)
                    .append(",\"ok\":false,\"handled\":false,\"no_focused_editor\":false")
                    .append(",\"commit_attempted\":").append(commitAttempted ? "true" : "false");
            if (focusClass != null) {
                sb.append(",\"focus_class\":\"").append(jesc(focusClass)).append('"');
            }
            sb.append(",\"error\":\"").append(jesc(String.valueOf(unwrap(t)))).append("\"}");
            System.out.println(sb);
            System.out.flush();
        }
    }

    static volatile Object sProbeControlActivity;

    /** U3: the guest's stdin control reader, started before the watcher. */
    static void startControlReader(final Object activity) {
        if (activity != null) sProbeControlActivity = activity;
        synchronized (sProbeWake) {
            if (sControlReaderStarted) return;
            sControlReaderStarted = true;
        }
        final android.os.Handler main = new android.os.Handler(Looper.getMainLooper());
        // P3b: the host writes one `PROBE` line to the guest's stdin when a
        // fast tree needs a sample now. The control thread only wakes the
        // probe thread; it never walks or mutates the view tree itself.
        Thread control = new Thread(new Runnable() {
            @Override
            public void run() {
                try {
                    java.io.BufferedReader reader = new java.io.BufferedReader(
                            new java.io.InputStreamReader(
                                    System.in, java.nio.charset.StandardCharsets.UTF_8));
                    String line;
                    while ((line = reader.readLine()) != null) {
                        String word = line.trim();
                        if (word.equalsIgnoreCase("PROBE")
                                || word.equalsIgnoreCase("PROBE RESET")
                                || word.equalsIgnoreCase("PROBE LAYOUTS")
                                || word.equalsIgnoreCase("PROBE RESET LAYOUTS")) {
                            synchronized (sProbeWake) {
                                if (word.toUpperCase().startsWith("PROBE RESET")) {
                                    sDirtyWindowReset = true;
                                }
                                if (word.toUpperCase().endsWith("LAYOUTS")) {
                                    sProbeTextLayouts = true;
                                }
                                sProbeRequested = true;
                                sProbeWake.notifyAll();
                            }
                            // SETTLE5: a wake that arrives while the previous
                            // sample has not run yet (or long after the last
                            // one) names a starved/blocked main looper instead
                            // of leaving a host-side `probe-floor` timeout
                            // unexplained. Bounded: at most one mark per 500 ms.
                            long nowMs = System.currentTimeMillis();
                            long gap = sProbePostedMs == 0
                                    ? -1 : nowMs - sProbePostedMs;
                            if (sProbePending && gap >= 500
                                    && nowMs - sLastWakeMarkMs >= 500) {
                                sLastWakeMarkMs = nowMs;
                                System.out.println("RAYDOLAUNCH MARK probe-stalled"
                                        + " pending_ms=" + gap + " wake=received");
                                System.out.flush();
                            }
                        } else if (word.equalsIgnoreCase("TIMEZONE")
                                || word.toUpperCase().startsWith("TIMEZONE ")) {
                            String tz = word.length() > 9 ? word.substring(9).trim() : "";
                            applyTimeZoneCommand(tz);
                        } else if (word.equalsIgnoreCase("TIME")
                                || word.toUpperCase().startsWith("TIME ")) {
                            String arg = word.length() > 5 ? word.substring(5).trim() : "";
                            applyTimeCommand(arg);
                        } else if (word.toUpperCase().startsWith("ROTATE")) {
                            // ROT3: a display rotation. It must run on the main
                            // looper (configuration changes are a main-thread
                            // framework operation), so the control thread only
                            // posts it.
                            final int want;
                            try {
                                want = Integer.parseInt(word.substring(6).trim());
                            } catch (Throwable bad) {
                                System.out.println("RAYDOLAUNCH MARK rotate-bad-arg line=" + word);
                                System.out.flush();
                                continue;
                            }
                            main.post(new Runnable() {
                                @Override
                                public void run() {
                                    applyRotation(want);
                                }
                            });
                        } else if (word.toUpperCase().startsWith("THEME")) {
                            final String want = word.length() > 5 ? word.substring(5).trim() : "";
                            main.post(new Runnable() {
                                @Override
                                public void run() {
                                    applyTheme(want);
                                }
                            });
                        } else if (word.startsWith("RELOAD ")) {
                            final java.io.File dir = new java.io.File(word.substring(7));
                            main.post(new Runnable() {
                                @Override
                                public void run() {
                                    applyReload(dir);
                                }
                            });
                        } else if (word.toUpperCase().startsWith("LOCALE")) {
                            final String want = word.length() > 6 ? word.substring(6).trim() : "";
                            main.post(new Runnable() {
                                @Override
                                public void run() {
                                    applyLocale(want);
                                }
                            });
                        } else if (word.toUpperCase().startsWith("DENSITY")) {
                            final String raw = word.length() > 7 ? word.substring(7).trim() : "";
                            final int dpi;
                            try {
                                dpi = Integer.parseInt(raw);
                            } catch (Throwable bad) {
                                sDensityCmd.finish("density", "line=" + word,
                                        "DENSITY needs an integer dpi");
                                continue;
                            }
                            main.post(new Runnable() {
                                @Override
                                public void run() {
                                    applyDensity(dpi);
                                }
                            });
                        } else if (word.toUpperCase().startsWith("FONTSCALE ")) {
                            final float scale;
                            try {
                                scale = Float.parseFloat(word.substring(10).trim());
                            } catch (Throwable bad) {
                                System.out.println("RAYDOLAUNCH MARK font-scale-bad-arg line="
                                        + word);
                                continue;
                            }
                            main.post(new Runnable() {
                                @Override
                                public void run() {
                                    applyFontScale(scale);
                                }
                            });
                        } else if (word.toUpperCase().startsWith("WINDOW ")
                                || word.toUpperCase().startsWith("PIPWINDOW ")) {
                            // MULTIWIN3: host-owned task bounds + windowing mode
                            // (`WINDOW mode l t r b al at ar ab`). PIPWINDOW is the
                            // same update pinned to mode 2 without the WINDOW ack
                            // counter. Must run on the main looper.
                            final boolean pipWindow =
                                    word.toUpperCase().startsWith("PIPWINDOW ");
                            String[] parts;
                            if (pipWindow) {
                                String rest = word.length() > 10 ? word.substring(10).trim() : "";
                                parts = ("PIPWINDOW 2 " + rest).split("\\s+");
                            } else {
                                parts = word.split("\\s+");
                            }
                            if (parts.length != 10 && parts.length != 11) {
                                System.out.println("RAYDOLAUNCH MARK window-bad-arg line=" + word);
                                System.out.flush();
                                windowCommandFinished(true, !pipWindow);
                                continue;
                            }
                            final int mode, l, t, r, b, al, atPx, ar, ab;
                            try {
                                mode = Integer.parseInt(parts[1]);
                                l = Integer.parseInt(parts[2]);
                                t = Integer.parseInt(parts[3]);
                                r = Integer.parseInt(parts[4]);
                                b = Integer.parseInt(parts[5]);
                                al = Integer.parseInt(parts[6]);
                                atPx = Integer.parseInt(parts[7]);
                                ar = Integer.parseInt(parts[8]);
                                ab = Integer.parseInt(parts[9]);
                            } catch (Throwable bad) {
                                System.out.println("RAYDOLAUNCH MARK window-bad-arg line=" + word);
                                System.out.flush();
                                windowCommandFinished(true, !pipWindow);
                                continue;
                            }
                            final String target = parts.length == 11 ? parts[10] : null;
                            main.post(new Runnable() {
                                @Override
                                public void run() {
                                    applyWindow(mode, l, t, r, b, al, atPx, ar, ab, target,
                                            !pipWindow);
                                }
                            });
                        } else if (word.toUpperCase().startsWith("SPLITLAUNCH ")) {
                            String[] parts = word.split("\\s+");
                            if (parts.length != 11) {
                                System.out.println("RAYDOLAUNCH MARK window-bad-arg line=" + word);
                                System.out.flush();
                                windowCmdFinished(true);
                                continue;
                            }
                            final String cls = parts[1];
                            final int[] v = new int[9];
                            try {
                                for (int i = 0; i < 9; i++) v[i] = Integer.parseInt(parts[i + 2]);
                            } catch (Throwable bad) {
                                System.out.println("RAYDOLAUNCH MARK window-bad-arg line=" + word);
                                System.out.flush();
                                windowCmdFinished(true);
                                continue;
                            }
                            main.post(new Runnable() {
                                @Override
                                public void run() {
                                    launchAdjacent(cls, v[0], v[1], v[2], v[3], v[4],
                                            v[5], v[6], v[7], v[8]);
                                }
                            });
                        } else if (word.toUpperCase().startsWith("SPLITFINISH ")) {
                            String[] parts = word.split("\\s+");
                            if (parts.length != 2) {
                                System.out.println("RAYDOLAUNCH MARK window-bad-arg line=" + word);
                                System.out.flush();
                                windowCmdFinished(true);
                                continue;
                            }
                            final String cls = parts[1];
                            main.post(new Runnable() {
                                @Override
                                public void run() {
                                    finishSplitActivity(cls);
                                }
                            });
                        } else if (word.toUpperCase().startsWith("TOPRESUMED ")) {
                            String[] parts = word.split("\\s+");
                            if (parts.length != 3 || !(parts[2].equals("0") || parts[2].equals("1"))) {
                                System.out.println("RAYDOLAUNCH MARK window-bad-arg line=" + word);
                                System.out.flush();
                                windowCmdFinished(true);
                                continue;
                            }
                            final String cls = parts[1];
                            final boolean onTop = parts[2].equals("1");
                            main.post(new Runnable() {
                                @Override
                                public void run() {
                                    applyTopResumed(cls, onTop);
                                }
                            });
                        } else if (word.toUpperCase().startsWith("CLEAR_TEXT")) {
                            String[] parts = word.split(" ", -1);
                            String safeSeq = (parts.length > 1 && parts[1].matches("\\d+"))
                                    ? parts[1]
                                    : "<invalid>";
                            if (parts.length != 3 || !"CLEAR_TEXT".equalsIgnoreCase(parts[0])
                                    || !"END".equals(parts[2])) {
                                System.out.println("RAYDOLAUNCH MARK clear-text-bad-frame seq="
                                        + safeSeq + " tokens=" + parts.length);
                                System.out.flush();
                                continue;
                            }
                            final long reqSeq;
                            try {
                                reqSeq = Long.parseLong(parts[1]);
                            } catch (Throwable bad) {
                                System.out.println("RAYDOLAUNCH MARK clear-text-bad-arg seq="
                                        + safeSeq + " err=" + unwrap(bad));
                                System.out.flush();
                                continue;
                            }
                            main.post(new Runnable() {
                                @Override
                                public void run() {
                                    clearTextOnMainThread(reqSeq, sProbeControlActivity);
                                }
                            });
                        } else if (word.toUpperCase().startsWith("COMMIT_TEXT")) {
                            String[] parts = word.split(" ", -1);
                            String safeSeq = (parts.length > 1 && parts[1].matches("\\d+"))
                                    ? parts[1]
                                    : "<invalid>";
                            if (parts.length != 5 || !"COMMIT_TEXT".equalsIgnoreCase(parts[0])
                                    || !"END".equals(parts[4])) {
                                System.out.println("RAYDOLAUNCH MARK commit-text-bad-frame seq="
                                        + safeSeq + " tokens=" + parts.length);
                                System.out.flush();
                                continue;
                            }
                            final long reqSeq;
                            final String text;
                            try {
                                reqSeq = Long.parseLong(parts[1]);
                                int expectedLen = Integer.parseInt(parts[2]);
                                String b64 = parts[3];
                                if (expectedLen < 0 || b64.length() != expectedLen) {
                                    System.out.println("RAYDOLAUNCH MARK commit-text-bad-len seq="
                                            + reqSeq + " expected=" + expectedLen
                                            + " actual=" + b64.length());
                                    System.out.flush();
                                    continue;
                                }
                                text = b64.isEmpty()
                                        ? ""
                                        : new String(
                                                java.util.Base64.getDecoder().decode(b64),
                                                java.nio.charset.StandardCharsets.UTF_8);
                            } catch (Throwable bad) {
                                System.out.println("RAYDOLAUNCH MARK commit-text-bad-arg seq="
                                        + safeSeq + " err=" + unwrap(bad));
                                System.out.flush();
                                continue;
                            }
                            main.post(new Runnable() {
                                @Override
                                public void run() {
                                    commitTextOnMainThread(reqSeq, text, sProbeControlActivity);
                                }
                            });
                        } else if (word.toUpperCase().startsWith("CANCEL_COMMIT_TEXT")) {
                            String[] parts = word.split(" ", 2);
                            if (parts.length >= 2) {
                                try {
                                    long cancelSeq = Long.parseLong(parts[1].trim());
                                    sAbandonedCommitTextSeqs.add(cancelSeq);
                                } catch (Throwable ignored) {
                                }
                            }
                        } else if (word.toUpperCase().startsWith("CANCEL_CLEAR_TEXT")) {
                            String[] parts = word.split(" ", 2);
                            if (parts.length >= 2) {
                                try {
                                    long cancelSeq = Long.parseLong(parts[1].trim());
                                    sAbandonedClearTextSeqs.add(cancelSeq);
                                } catch (Throwable ignored) {
                                }
                            }
                        }
                    }
                    sProbeControlDead = true;
                    System.out.println("RAYDOLAUNCH MARK probe-control-exit reason=eof");
                    System.out.flush();
                } catch (Throwable t) {
                    // No stdin (one-shot launches) is normal; in an interactive
                    // session an ended control thread ends the demand probe, so
                    // it must be named, never swallowed (SETTLE5).
                    sProbeControlDead = true;
                    if (System.getenv("RAYDOLAUNCH_INTERACTIVE") != null) {
                        System.out.println("RAYDOLAUNCH MARK probe-control-exit reason="
                                + unwrap(t));
                        System.out.flush();
                    }
                }
            }
        }, "raydo-probe-control");
        control.setDaemon(true);
        control.start();
    }

    static void startLiveProbe(final Object activity) {
        final android.os.Handler main = new android.os.Handler(Looper.getMainLooper());
        final java.util.concurrent.atomic.AtomicBoolean pending =
                new java.util.concurrent.atomic.AtomicBoolean(false);
        // P10: register the dirty listeners before the first sample and force
        // one immediately (the launch `ready` line waits for a probe sample).
        try {
            Object window = activity.getClass().getMethod("getWindow").invoke(activity);
            Object decor = window.getClass().getMethod("getDecorView").invoke(window);
            if (decor instanceof View) watchProbeRoots((View) decor);
        } catch (Throwable ignored) {
        }
        sDirtyAtMs = 0;
        sTreeDirty.set(true);
        startControlReader(activity);
        Thread t = new Thread(new Runnable() {
            @Override
            public void run() {
                // One frame is 16.7 ms; a dirty probe waits for a single
                // debounce window after the last dirty mark and is at least
                // P10_PROBE_MIN_GAP_MS after the previous one, so a burst of
                // draw callbacks coalesces into one walk.
                final long debounceMs =
                        envLong("P10_PROBE_DEBOUNCE_MS", 8);
                final long minGapMs = envLong("P10_PROBE_MIN_GAP_MS", 25);
                final long fallbackMs =
                        envLong("P10_PROBE_FALLBACK_MS", 5000);
                // SETTLE5: with no demand channel left, poll at a strict-settle
                // useful cadence instead of the 5 s idle fallback.
                final long deadChannelMs = envLong("P10_PROBE_DEAD_CHANNEL_MS", 300);
                long seq = 0;
                long pendingSince = 0;
                long lastEmitMs = 0;
                while (true) {
                    // Diagnostic: if the main thread has not run a probe for
                    // >2 s it is blocked somewhere; a Java stack from this
                    // thread names the wall (e.g. Surface.nativeLockCanvas).
                    long now = System.currentTimeMillis();
                    if (pending.get()) {
                        if (pendingSince == 0) {
                            pendingSince = now;
                        } else if (now - pendingSince > 2000) {
                            origLine(sOrigErr, "RAYDOPROBE-STALL-DETECT pending_ms=" + (now - pendingSince));
                            dumpMainStack();
                            pendingSince = now;
                        }
                    } else {
                        pendingSince = 0;
                    }
                    if (!pending.get()) {
                        boolean wake;
                        synchronized (sProbeWake) {
                            wake = sProbeRequested;
                            sProbeRequested = false;
                        }
                        final long n;
                        String cause = null;
                        if (wake) {
                            cause = "wake";
                        } else if (sTreeDirty.get()
                                && now - sDirtyAtMs >= debounceMs
                                && now - lastEmitMs >= minGapMs) {
                            cause = "dirty";
                        } else if (now - lastEmitMs >= (sProbeControlDead
                                ? Math.min(fallbackMs, deadChannelMs) : fallbackMs)) {
                            cause = "poll";
                        }
                        if (cause != null) {
                            n = ++seq;
                            sTreeDirty.set(false);
                            lastEmitMs = now;
                            final String why = cause;
                            pending.set(true);
                            sProbePostedMs = now;
                            sProbePending = true;
                            main.post(new Runnable() {
                                @Override
                                public void run() {
                                    try {
                                        // ROT3: after a relaunch the Activity
                                        // instance is a new one; a sample must
                                        // describe the *resumed* Activity, not
                                        // the instance captured at launch.
                                        Object live = resumedActivity(sThread);
                                        // ROT8: remember the newest resumed
                                        // Activity; once it is finished and
                                        // destroyed the framework drops its
                                        // record, and `taskFinished` needs it.
                                        if (live != null) sLastLiveActivity = live;
                                        // ROT8b: prefer any live (non-destroyed)
                                        // record of the process over the stale
                                        // remembered one; the remembered
                                        // Activity is only the fallback once
                                        // nothing is alive (and a new resume
                                        // above already replaced it).
                                        Object sample = live;
                                        if (sample == null) sample = liveRecordActivity();
                                        if (sample == null) {
                                            sample = sLastLiveActivity != null
                                                    ? sLastLiveActivity : activity;
                                        }
                                        emitProbe(sample, n, why);
                                        // H2: the first emitted sample is the
                                        // host's `ready` (first frame). Request
                                        // ART's own background collection now
                                        // instead of waiting for the post-fork
                                        // footprint schedule. On by default;
                                        // RAYDO_ART_EARLY_GC=0 turns it off.
                                        if (n == 1) maybeEarlyRelease();
                                    } catch (Throwable t) {
                                        // A probe must never disturb the app, but it
                                        // must not hide its own failure either
                                        // (W36): publish one structured error line
                                        // so a missing window is never a silent
                                        // "probe froze" mystery.
                                        probeError("sample", n, null, t);
                                    } finally {
                                        pending.set(false);
                                        sProbePending = false;
                                    }
                                }
                            });
                        }
                    }
                    // Wait for a view event, a host request, or the fallback
                    // tick, whichever is first. No probe runs per draw: the
                    // listeners only mark dirty (P10).
                    try {
                        long waitMs = (sProbeControlDead
                                ? Math.min(fallbackMs, deadChannelMs) : fallbackMs)
                                - (System.currentTimeMillis() - lastEmitMs);
                        long nowMs = System.currentTimeMillis();
                        long gapWait = minGapMs - (nowMs - lastEmitMs);
                        if (gapWait > waitMs) waitMs = gapWait;
                        if (sTreeDirty.get()) {
                            long dirtyWait = debounceMs - (nowMs - sDirtyAtMs);
                            if (dirtyWait < waitMs) waitMs = dirtyWait;
                        }
                        if (pending.get()) waitMs = 10;
                        if (waitMs < 1) waitMs = 1;
                        synchronized (sProbeWake) {
                            if (!sProbeRequested) {
                                sProbeWake.wait(waitMs);
                            }
                        }
                    } catch (InterruptedException e) {
                        return;
                    }
                }
            }
        }, "raydo-live-probe");
        t.setDaemon(true);
        t.start();
    }

    static void dumpMainStack() {
        try {
            StackTraceElement[] frames =
                    Looper.getMainLooper().getThread().getStackTrace();
            StringBuilder b = new StringBuilder("RAYDOPROBE-STALL main-thread");
            int n = 0;
            for (StackTraceElement f : frames) {
                if (n++ >= 40) break;
                b.append(" | ").append(f);
            }
            origLineBoth(b);
        } catch (Throwable ignored) {
        }
    }

    /**
     * W36: one structured line for a probe failure, on stdout **and** stderr.
     *
     * <p>W32 proved the dialog window attaches host-side and that the probe
     * throws on the second root; the throw was swallowed by
     * {@code catch (Throwable ignored)}, so the only visible symptom was a
     * frozen {@code seq}. Never swallow silently again: every probe failure is
     * named here (phase, window, first cause, bounded stack) and the launcher
     * host can carry it into a step result.
     */
    static void probeError(String phase, long seq, String window, Throwable t) {
        StringBuilder b = new StringBuilder(512);
        b.append("RAYDOPROBE-ERROR {\"seq\":").append(seq)
                .append(",\"phase\":\"").append(jesc(phase)).append('"');
        if (window != null) b.append(",\"window\":\"").append(jesc(window)).append('"');
        b.append(",\"error\":\"").append(jesc(String.valueOf(t))).append('"')
                .append(",\"stack\":[");
        try {
            StackTraceElement[] frames = t.getStackTrace();
            int n = 0;
            for (StackTraceElement f : frames) {
                if (n++ >= 24) break;
                if (n > 1) b.append(',');
                b.append('"').append(jesc(f.toString())).append('"');
            }
        } catch (Throwable ignored) {
        }
        b.append("]}");
        origLineBoth(b.toString());
    }

    /**
     * H2 (product default): after the first live frame, request one real ART
     * background collection on a daemon thread.
     *
     * <p>{@code RAYDO_ART_EARLY_GC=0} turns it off (the A/B off arm and the
     * escape hatch). Otherwise the thread calls the hidden
     * {@code dalvik.system.VMRuntime.getRuntime().requestConcurrentGC()}
     * reflectively: the scheduled CC collection is not app-perceptible, so
     * {@code GarbageCollector::ShouldEagerlyReleaseMemoryToOS()} is true and
     * {@code ClearFromSpace}/{@code ReleaseFreeRegions} returns the region
     * space to the OS within ~1 s (Z7). {@code System.gc()} is not called:
     * Z7 measured it inert on this image (gc-count 3 -> 3, 0 ms).
     * {@code RAYDO_ART_GC_DELAY_MS} optionally delays the request (research
     * knob, 0 = at the first frame).
     */
    static void maybeEarlyRelease() {
        final String knob = System.getenv("RAYDO_ART_EARLY_GC");
        if (knob != null && knob.trim().equals("0")) return;
        final long delayMs = envLong("RAYDO_ART_GC_DELAY_MS", 0L);
        Thread t = new Thread(new Runnable() {
            @Override
            public void run() {
                long t0 = System.nanoTime();
                if (delayMs > 0) {
                    try {
                        Thread.sleep(delayMs);
                    } catch (InterruptedException ignored) {
                    }
                }
                long c0 = runtimeStat("art.gc.gc-count");
                origLine(sOrigOut, "RAYDOLAUNCH EARLY_RELEASE start delay_ms=" + delayMs
                        + " gc_count_before=" + c0);
                try {
                    Class<?> vm = Class.forName("dalvik.system.VMRuntime");
                    Object rt = vm.getMethod("getRuntime").invoke(null);
                    vm.getMethod("requestConcurrentGC").invoke(rt);
                } catch (Throwable x) {
                    origLine(sOrigErr, "RAYDOLAUNCH EARLY_RELEASE concurrent_error " + x);
                }
                long c1 = runtimeStat("art.gc.gc-count");
                System.out.println("RAYDOLAUNCH EARLY_RELEASE done ms="
                        + (System.nanoTime() - t0) / 1000000L
                        + " gc_count_after=" + c1);
                System.out.flush();
            }
        }, "raydo-early-release");
        t.setDaemon(true);
        t.start();
    }

    /** One ART runtime statistic (`art.gc.gc-count`), or -1 when unavailable. */
    static long runtimeStat(String name) {
        try {
            String v = android.os.Debug.getRuntimeStat(name);
            return v == null ? -1L : Long.parseLong(v.trim());
        } catch (Throwable x) {
            return -1L;
        }
    }

    static long envLong(String name, long fallback) {
        try {
            String value = System.getenv(name);
            if (value != null && value.length() > 0) return Long.parseLong(value);
        } catch (Throwable ignored) {
        }
        return fallback;
    }

    static long envLongValue(String value, long fallback) {
        try {
            if (value != null && value.length() > 0) return Long.parseLong(value.trim());
        } catch (Throwable ignored) {
        }
        return fallback;
    }

    static void emitProbe(Object activity, long seq, String cause) throws Throwable {
        long probeStart = System.nanoTime();
        final boolean includeTextLayouts;
        synchronized (sProbeWake) {
            includeTextLayouts = sProbeTextLayouts;
            sProbeTextLayouts = false;
        }
        if (sDirtyWindowReset) {
            sDirtyWindowReset = false;
            sRecentDirtyRegions.clear();
        }
        // CR1FIX #20: snapshot before the tree walk, so a sample that reports
        // `done >= N` was walked after WINDOW command N had been applied.
        final long windowCmdDone = sWindowCmdDone.get();
        final long windowCmdFailed = sWindowCmdFailed.get();
        final long timeCmdDone = sTimeCmdDone.get();
        final long timeCmdFailed = sTimeCmdFailed.get();
        final String timeCmdError = sTimeCmdError;
        final long rotationCmdDone = sRotationCmdDone.get();
        final long rotationCmdFailed = sRotationCmdFailed.get();
        final String rotationCmdError = sRotationCmdError;
        final int rotationAtSample = sRotation;
        final String localeCmd = sLocaleCmd.json();
        final String densityCmd = sDensityCmd.json();
        final String reloadCmd = sReloadCmd == null ? ""
                : ",\"reload_cmd\":" + sReloadCmd.json() + ",\"reload\":" + sReloadResult;
        final String themeCmd = sThemeCmd.json();
        Object window = activity == null ? null
                : activity.getClass().getMethod("getWindow").invoke(activity);
        Object decor = window == null ? null
                : window.getClass().getMethod("getDecorView").invoke(window);
        View decorView = decor instanceof View ? (View) decor : null;
        // W27 item 4: the live tree is a *window* forest, not just the Activity
        // decor. AlertDialog/PopupWindow/Menu roots are separate windows in
        // WindowManagerGlobal; on a device uiautomator sees them. Walk
        // `getWindowViews()` in AOSP list order (oldest/bottom first, newest/top
        // last) and put the Activity decor first so existing selectors see the
        // same main-window nodes before any dialog duplicate. Every node carries
        // a `window` label and screen bounds (`bounds_on_screen`).
        java.util.List<View> roots = windowViews();
        if (roots == null) roots = java.util.Collections.emptyList();
        // ROT8: the task is finished when the framework itself says so: this
        // Activity finished and was destroyed, no Activity record of the
        // process is alive, and WindowManagerGlobal holds no live root. A
        // phone would show the launcher; Raydo has none, so the honest state is
        // an empty window forest, reported as settled (never a timeout, never a
        // synthetic frame).
        boolean gone = taskFinished(activity, roots);
        if (!gone && roots.isEmpty() && decorView != null) {
            roots = java.util.Collections.singletonList(decorView);
        }
        if (gone) roots = java.util.Collections.emptyList();
        StringBuilder nodes = new StringBuilder(2048);
        StringBuilder windows = new StringBuilder(256);
        StringBuilder draws = new StringBuilder(128);
        boolean drawsKnown = true;
        // W31: the per-window node budget is a hard cap, so the sample must say
        // so. Before W31 a tree that stopped at the cap was reported as if it
        // were the whole hierarchy (`truncated` absent => false), which made a
        // saved tree claim completeness it did not have. One flag for the whole
        // sample: true if any window stopped at the cap.
        boolean[] truncated = new boolean[]{false};
        // LAYER1: window facts (identity, real type/flags, focus, parent) travel
        // with every root. The host applies the AOSP layer policy and tags the
        // nodes; the guest never re-derives z (D3).
        String[] labels = new String[roots.size()];
        for (int i = 0; i < roots.size(); i++) {
            View r = roots.get(i);
            labels[i] = (decorView != null && r == decorView)
                    ? "main" : (r == null ? "" : windowLabel(r, i));
        }
        java.util.List<View> activeRoots = new java.util.ArrayList<View>();
        java.util.List<String> activeLabels = new java.util.ArrayList<String>();
        StringBuilder[] windowRows = new StringBuilder[roots.size()];
        int windowCount = 0;
        boolean sawMain = false;
        for (int i = 0; i < roots.size(); i++) {
            View root = roots.get(i);
            if (root == null) continue;
            String label;
            if (decorView != null && root == decorView) {
                label = "main";
                sawMain = true;
            } else {
                label = labels[i];
            }
            activeRoots.add(root);
            activeLabels.add(label);
            StringBuilder row = new StringBuilder(256);
            row.append("{\"z\":").append(windowCount)
                    .append(",\"window\":\"").append(jesc(label)).append("\"")
                    .append(windowMeta(root, roots, labels));
            windowRows[windowCount] = row;
            windowCount++;
            try {
                if (draws.length() > 0) draws.append(',');
                draws.append(windowDrawJson(root));
            } catch (Throwable t) {
                drawsKnown = false;
                probeError("window-draw", seq, label, t);
            }
        }
        StringBuilder[] windowNodes = new StringBuilder[activeRoots.size()];
        OcclusionWalk windowWalk = probeOcclusionWalk();
        java.util.List<int[]> noCovers = java.util.Collections.emptyList();
        for (int idx = activeRoots.size() - 1; idx >= 0; idx--) {
            View root = activeRoots.get(idx);
            String label = activeLabels.get(idx);
            int[] budget = new int[]{PROBE_NODE_BUDGET};
            // Each root is built in its own buffer: a throw can never leave a
            // half-written object in the shared `nodes` array (W36: the missing
            // comma/partial root made every two-window sample invalid JSON, so
            // the host silently kept the last single-window sample).
            StringBuilder one = new StringBuilder(4096);
            java.util.List<int[]> ownCovers = noCovers;
            try {
                int[] origin = rootOrigin(root);
                windowWalk.reset();
                collectLayoutSizes(root, windowWalk.layout);
                windowWalk.prepareOccluded(windowWalk.layout.size());
                ownCovers = markOcclusionTree(root, 0, origin, noCovers, true, windowWalk);
                appendViewJson(root, one, budget, truncated, label, origin, windowWalk,
                        includeTextLayouts);
            } catch (Throwable t) {
                // A probe must never disturb the app; skip one bad window, but
                // say which window failed and why (W36).
                probeError("window", seq, label, t);
            }
            StringBuilder row = windowRows[idx];
            row.append(",\"covers\":[");
            for (int i = 0; i < ownCovers.size(); i++) {
                int[] rect = ownCovers.get(i);
                if (i > 0) row.append(',');
                row.append("\"[").append(rect[0]).append(',').append(rect[1])
                        .append("][").append(rect[2]).append(',').append(rect[3])
                        .append("]\"");
            }
            row.append("]}");
            windowNodes[idx] = one;
        }
        for (int i = 0; i < windowCount; i++) {
            if (windows.length() > 0) windows.append(',');
            windows.append(windowRows[i]);
        }
        int z = windowCount;
        for (StringBuilder one : windowNodes) {
            if (one == null) continue;
            if (one.length() > 0) {
                if (nodes.length() > 0) nodes.append(',');
                nodes.append(one);
            }
        }
        if (!sawMain && !gone && decorView != null) {
            // The Activity decor was not in mViews (window not attached yet):
            // keep the old single-window sample rather than an empty tree.
            int[] budget = new int[]{PROBE_NODE_BUDGET};
            StringBuilder one = new StringBuilder(4096);
            try {
                int[] origin = rootOrigin(decorView);
                OcclusionWalk walk = probeOcclusionWalk();
                walk.reset();
                collectLayoutSizes(decorView, walk.layout);
                walk.prepareOccluded(walk.layout.size());
                markOcclusionTree(decorView, 0, origin, java.util.Collections.<int[]>emptyList(),
                        true, walk);
                appendViewJson(decorView, one, budget, truncated, "main", origin, walk,
                        includeTextLayouts);
            } catch (Throwable t) {
                probeError("decor-fallback", seq, "main", t);
                return;
            }
            if (one.length() > 0) {
                if (nodes.length() > 0) nodes.append(',');
                nodes.append(one);
            }
            if (draws.length() > 0) draws.append(',');
            draws.append("{\"layer\":-1,\"content\":\"visible\",\"queued\":0")
                    .append(",\"pending\":true,\"replaced\":0,\"surface_ns\":0}");
        }
        // P10: a new window root (dialog/menu/popup) is registered for dirty
        // events here, on the main thread and outside any draw dispatch.
        if (!gone) watchProbeRoots(decorView);
        // P11/P12: strict settle is always the event rule.
        SettleSignals settle;
        if (gone) {
            settle = new SettleSignals();
            settle.horizonMs = settleHorizonMs();
            settle.windowGone = true;
            settle.settled = true;
        } else {
            settle = checkSettle(roots, decorView);
        }
        StringBuilder j = new StringBuilder(nodes.length() + 512);
        j.append("RAYDOPROBE {\"seq\":").append(seq)
                .append(",\"time\":").append(System.currentTimeMillis())
                .append(",\"cause\":\"").append(cause).append('"');
        String activityName = "";
        try {
            Object resumedNow = resumedActivity(sThread);
            if (resumedNow != null) activityName = resumedNow.getClass().getName();
        } catch (Throwable ignored) {
        }
        j.append(",\"activity\":\"").append(jesc(activityName)).append('"');
        if (includeTextLayouts) {
            j.append(",\"text_layouts\":true");
        }
        if (sControlSession != null && !sControlSession.isEmpty()) {
            j.append(",\"session\":\"").append(jesc(sControlSession)).append('"');
        }
        j.append(",\"process_tag\":").append(sControlProcessTag)
                .append(",\"generation\":").append(sControlGeneration)
                .append(",\"view_generation\":").append(sViewGeneration)
                .append(",\"window_cmd\":{\"done\":").append(windowCmdDone)
                .append(",\"failed\":").append(windowCmdFailed).append('}')
                .append(",\"time_cmd\":{\"done\":").append(timeCmdDone)
                .append(",\"failed\":").append(timeCmdFailed)
                .append(",\"error\":\"").append(jesc(timeCmdError)).append("\"}")
                .append(",\"locale_cmd\":").append(localeCmd)
                .append(",\"density_cmd\":").append(densityCmd)
                .append(reloadCmd)
                .append(",\"theme_cmd\":").append(themeCmd)
                .append(",\"rotation\":").append(rotationAtSample)
                .append(",\"rotation_cmd\":{\"done\":").append(rotationCmdDone)
                .append(",\"failed\":").append(rotationCmdFailed)
                .append(",\"error\":\"").append(jesc(rotationCmdError)).append("\"}")
                .append(",\"windows\":[").append(windows).append("]")
                .append(",\"walk_ns\":").append(probeStart);
        if (drawsKnown) j.append(",\"window_draws\":[").append(draws).append(']');
        j.append(",\"tree\":{\"nodes\":[").append(nodes).append(']')
                .append(",\"window_count\":").append(z)
                .append(",\"node_budget\":").append(PROBE_NODE_BUDGET)
                .append(",\"truncated\":").append(truncated[0])
                .append(",\"emit_us\":").append((System.nanoTime() - probeStart) / 1000)
                .append('}');
        if (settle != null) {
            j.append(",\"settle\":{\"settled\":").append(settle.settled)
                    .append(",\"pending\":[");
            for (int i = 0; i < settle.pending.size(); i++) {
                if (i > 0) j.append(',');
                j.append('"').append(jesc(settle.pending.get(i))).append('"');
            }
            j.append("],\"frame_callbacks\":").append(settle.frameCallbacks)
                    .append(",\"queue_due_ms\":").append(settle.queueDueMs)
                    .append(",\"horizon_ms\":").append(settle.horizonMs)
                    .append(",\"anim_callbacks\":[")
                    .append(animCallbacksJson(settle))
                    .append(']')
                    .append(",\"infinite_animators\":[")
                    .append(diagListJson(settle.infiniteAnimators))
                    .append(']')
                    .append(",\"active_view_animations\":[")
                    .append(diagListJson(settle.activeViewAnimations))
                    .append(']')
                    .append(",\"changing_regions\":[")
                    .append(diagListJson(settle.changingRegions))
                    .append(']')
                    .append(",\"draw_ms\":").append(sLastDrawMs)
                    .append(",\"draw_seq\":").append(sDrawSeq)
                    .append(",\"window_stable_ms\":").append(settle.windowStableMs)
                    .append(",\"in_touch_mode\":").append(settle.inTouchMode)
                    .append(",\"window_gone\":").append(settle.windowGone)
                    .append(",\"task_finished\":").append(settle.windowGone)
                    .append(",\"view_generation\":").append(sViewGeneration)
                    .append('}');
        }
        // P12: the effective animation state travels with every sample, so a
        // reply never claims `animations:off` without the guest confirming it.
        j.append(",\"animations\":{\"on\":").append(sAnimationsOn)
                .append(",\"scale\":").append(sAnimationsScale)
                .append(",\"applied\":").append(sAnimationsApplied)
                .append(",\"source\":\"").append(jesc(sAnimationsSource)).append("\"}");
        j.append('}');
        // One atomic protocol write: an RAYDOPROBE record is often > 8 KiB.
        origLine(sOrigOut, j);
    }

    static java.lang.reflect.Method sRenderNodeState;

    /** {@code RenderNodeOverlay.state}: "replay", "lost", or null for a plain window. */
    static String renderNodeState(View root) {
        try {
            if (sRenderNodeState == null) {
                sRenderNodeState = Class.forName("android.view.RenderNodeOverlay")
                        .getMethod("state", View.class);
            }
            return (String) sRenderNodeState.invoke(null, root);
        } catch (ClassNotFoundException e) {
            return null;
        } catch (ReflectiveOperationException e) {
            throw new IllegalStateException("RenderNodeOverlay.state", e);
        }
    }

    /** LAYER1 window facts: identity, real type/flags, focus and parent link. */
    static String windowMeta(View root, java.util.List<View> roots, String[] labels) {
        StringBuilder sb = new StringBuilder(128);
        Object vr = null;
        try {
            vr = Class.forName("android.view.View").getMethod("getViewRootImpl").invoke(root);
        } catch (Throwable ignored) {
        }
        Object own = get(vr, "mWindow");
        if (own != null) {
            sb.append(",\"id\":\"").append(Integer.toHexString(System.identityHashCode(own)))
              .append('"');
        }
        Object attrs = get(vr, "mWindowAttributes");
        int type = -1;
        int flags = 0;
        Object token = null;
        if (attrs != null) {
            Object t = get(attrs, "type");
            Object f = get(attrs, "flags");
            if (t instanceof Integer) type = (Integer) t;
            if (f instanceof Integer) flags = (Integer) f;
            token = get(attrs, "token");
        }
        if (type >= 0) sb.append(",\"type\":").append(type);
        if (token != null) {
            sb.append(",\"token\":\"").append(Integer.toHexString(System.identityHashCode(token)))
              .append('"');
        }
        Object windowConfig = get(root.getResources().getConfiguration(), "windowConfiguration");
        if (Integer.valueOf(2).equals(get(windowConfig, "mWindowingMode"))) {
            sb.append(",\"pinned\":true");
        }
        // FLAG_NOT_TOUCHABLE (0x10): the same bit the WMS reads.
        sb.append(",\"touch\":").append((flags & 0x10) == 0);
        String nodes = renderNodeState(root);
        if (nodes != null) sb.append(",\"render_nodes\":\"").append(nodes).append('"');
        // HWFALLBACK: the window asked for FLAG_HARDWARE_ACCELERATED (0x01000000)
        // but paints in software without RenderNodes, so isHardwareAccelerated() is
        // false. The host turns this into a verdict note.
        if ((flags & 0x01000000) != 0 && !"replay".equals(nodes)) {
            sb.append(",\"hw_fallback\":true");
        }
        boolean focus = false;
        try {
            focus = root.hasWindowFocus();
        } catch (Throwable ignored) {
        }
        sb.append(",\"focus\":").append(focus);
        int[] loc = new int[2];
        try {
            root.getLocationOnScreen(loc);
        } catch (Throwable ignored) {
        }
        sb.append(",\"bounds\":\"[").append(loc[0]).append(',').append(loc[1])
          .append("][").append(loc[0] + root.getWidth()).append(',')
          .append(loc[1] + root.getHeight()).append("]\"");
        if (token != null) {
            for (int i = 0; i < roots.size(); i++) {
                View other = roots.get(i);
                if (other == null || other == root) continue;
                Object otherVr = null;
                try {
                    otherVr = Class.forName("android.view.View").getMethod("getViewRootImpl")
                            .invoke(other);
                } catch (Throwable ignored) {
                }
                if (get(otherVr, "mWindow") == token) {
                    sb.append(",\"parent\":\"").append(jesc(labels[i])).append('"');
                    break;
                }
            }
        }
        return sb.toString();
    }

    /**
     * ROT8: is the app's task finished? True only when (a) `activity` was
     * finished and destroyed by the framework (`mFinished` + `isDestroyed()`),
     * (b) no Activity record in this process holds a live (non-destroyed)
     * Activity, and (c) no window root in WindowManagerGlobal is still attached.
     * All three are the framework's own state, read on the UI thread.
     */
    /** ROT8b: a non-destroyed Activity from `mActivities`, or null. */
    static Object liveRecordActivity() {
        try {
            Object activities = get(sThread, "mActivities");
            if (activities instanceof java.util.Map) {
                for (Object rec : ((java.util.Map<?, ?>) activities).values()) {
                    Object a = get(rec, "activity");
                    if (a == null) continue;
                    if (!Boolean.TRUE.equals(a.getClass().getMethod("isDestroyed").invoke(a))) {
                        return a;
                    }
                }
            }
        } catch (Throwable t) {
            // fall through
        }
        return null;
    }

    static boolean taskFinished(Object activity, java.util.List<View> roots) {
        try {
            if (activity != null) {
                if (!Boolean.TRUE.equals(get(activity, "mFinished"))) return false;
                if (!Boolean.TRUE.equals(activity.getClass().getMethod("isDestroyed").invoke(activity))) {
                    return false;
                }
            }
            Object activities = get(sThread, "mActivities");
            if (activities instanceof java.util.Map) {
                for (Object rec : ((java.util.Map<?, ?>) activities).values()) {
                    Object a = get(rec, "activity");
                    // ROT8b: a record whose Activity is not (yet) set may be a
                    // launch in flight; it cannot prove the task is finished.
                    if (a == null) return false;
                    if (!Boolean.TRUE.equals(a.getClass().getMethod("isDestroyed").invoke(a))) {
                        return false;
                    }
                }
            }
            if (roots != null) {
                for (View root : roots) {
                    if (root == null) continue;
                    Object vr = viewRootOf(root);
                    if (vr != null && !Boolean.FALSE.equals(get(vr, "mAdded"))) return false;
                }
            }
            return true;
        } catch (Throwable t) {
            return false;
        }
    }

    /** All attached root views, via the stock WindowManagerGlobal API. */
    static java.util.List<View> windowViews() {
        try {
            Class<?> wmg = Class.forName("android.view.WindowManagerGlobal");
            Object instance = wmg.getMethod("getInstance").invoke(null);
            Object views = null;
            Throwable first = null;
            try {
                views = wmg.getMethod("getWindowViews").invoke(instance);
            } catch (Throwable t) {
                first = t;
            }
            if (!(views instanceof java.util.List)) {
                // The image's WindowManagerGlobal keeps the z-ordered roots in
                // the private `mViews` list (mViews/mRoots/mParams are parallel).
                // Reading it is the same read-only reflection used for every
                // other private framework field on this path.
                try {
                    views = get(instance, "mViews");
                } catch (Throwable t) {
                    if (!sProbeWindowsLogged) {
                        sProbeWindowsLogged = true;
                        System.out.println("RAYDOLAUNCH MARK window-views-unavailable first="
                                + first + " second=" + t);
                    }
                }
            }
            if (views instanceof java.util.List) {
                @SuppressWarnings("unchecked")
                java.util.List<Object> raw = (java.util.List<Object>) views;
                java.util.List<View> out = new java.util.ArrayList<>();
                for (Object v : raw) if (v instanceof View) out.add((View) v);
                if (!sProbeWindowsLogged) {
                    sProbeWindowsLogged = true;
                    System.out.println("RAYDOLAUNCH MARK window-views count=" + out.size());
                }
                if (out.size() != sProbeRootCount) {
                    // W36 diagnostic: the root list is the one thing a missing
                    // dialog depends on; print every change with the stock
                    // class names, never infer the count.
                    sProbeRootCount = out.size();
                    StringBuilder r = new StringBuilder("RAYDOPROBE-ROOTS {\"count\":")
                            .append(out.size()).append(",\"views\":[");
                    for (int i = 0; i < out.size(); i++) {
                        if (i > 0) r.append(',');
                        View v = out.get(i);
                        r.append("{\"z\":").append(i)
                                .append(",\"class\":\"").append(jesc(v.getClass().getName()))
                                .append("\",\"window\":\"").append(jesc(windowLabel(v, i)))
                                .append("\"}");
                    }
                    r.append("]}");
                    System.out.println(r);
                    System.out.flush();
                }
                return out;
            }
        } catch (Throwable ignored) {
        }
        return null;
    }

    static volatile boolean sProbeWindowsLogged;
    /** W36 diagnostic: last root count printed by {@link #windowViews()}. */
    static int sProbeRootCount = -1;

    /** A stable window label from ViewRootImpl's own LayoutParams (read-only). */
    static String windowLabel(View root, int z) {
        String title = "";
        Object type = null;
        try {
            java.lang.reflect.Method m = Class.forName("android.view.View")
                    .getMethod("getViewRootImpl");
            Object vr = m.invoke(root);
            if (vr != null) {
                Object attrs = get(vr, "mWindowAttributes");
                if (attrs != null) {
                    Object t = get(attrs, "title");
                    if (t != null) title = t.toString();
                    type = get(attrs, "type");
                }
            }
        } catch (Throwable ignored) {
        }
        if (title == null || title.length() == 0) {
            title = "window-" + (type == null ? "?" : type);
        }
        return title + "#" + z;
    }

    /**
     * How many nodes one window's probe sample may carry (hard cap).
     *
     * <p>W31 measured the old 160-node cap truncating the RefApp release home
     * screen (160/160/160, `truncated:true`). W36 raised it to a measured
     * budget that carries the full RefApp tree and any realistic dialog; the
     * flag stays honest at the new cap. Probe cost is measured per sample in
     * `emit_us` on the probe line.
     */
    static final int PROBE_NODE_BUDGET = 2000;

    /** U2: process control identity stamped on every probe sample. */
    static String sControlSession = System.getenv("RAYDO_CONTROL_SESSION");
    static long sControlProcessTag = envLong("RAYDO_PROCESS_TAG", 0);
    static long sControlGeneration = envLong("RAYDO_CONTROL_GENERATION", 0);

    /** H15: probe-diagnostic flag, set only by P10_PROBE_ANIM_TRACE=1. */
    static final boolean sAnimTrace = envLong("P10_PROBE_ANIM_TRACE", 0) != 0;
    static final ArrayList<String> sRecentDirtyRegions = new ArrayList<String>();
    static volatile boolean sDirtyWindowReset = false;

    /** The window root's screen origin (`getGlobalVisibleRect` is root-local). */
    static int[] rootOrigin(View root) {
        int[] origin = new int[2];
        try {
            root.getLocationOnScreen(origin);
        } catch (Throwable ignored) {
        }
        return origin;
    }

    /**
     * The display rect a window/visible rect is clipped against:
     * `[0,0,w,h]` in display pixels of the session display **as it is at this
     * capture**, or all zeros when the display size is unknown (then no display
     * clipping is applied).
     *
     * <p>PARITYFIX F2: this used to be probed once from
     * `v.getResources().getDisplayMetrics()` and cached for the process, so after
     * a rotation every `visible_bounds` was still clipped to the pre-rotation
     * width (landscape 2400x1080 clipped to 1080 wide). The session display is
     * `PANEL_W` x `PANEL_H`, which `rotatedConfiguration()` swaps on every
     * rotation (the same values `DisplayInfo.logicalWidth/Height` and the
     * frame's display rect are built from); it is read here on every call, never
     * cached. `DisplayMetrics` is only the fallback for a panel that was never
     * sized.
     */
    static int[] displayBounds(View v) {
        int w = PANEL_W;
        int h = PANEL_H;
        if (w <= 0 || h <= 0) {
            w = 0;
            h = 0;
            try {
                android.util.DisplayMetrics m = v.getResources().getDisplayMetrics();
                if (m != null && m.widthPixels > 0 && m.heightPixels > 0) {
                    w = m.widthPixels;
                    h = m.heightPixels;
                }
            } catch (Throwable ignored) {
            }
        }
        return new int[]{0, 0, w, h};
    }

    /**
     * The visible rect of `v` in **display** pixels, or null when nothing of it
     * can be seen.
     *
     * <p>This is the framework's own `View.getGlobalVisibleRect(Rect)`: it starts
     * from the view's own rect and asks every parent to clip it
     * (`ViewGroup.getChildVisibleRect` — scroll offsets and pager/scroll-clip),
     * so a warm-mounted page parked at `x=+displayWidth` comes back empty. The
     * rect it returns is in the *root view's* coordinate space, so the root's
     * screen origin is added and the result is clipped to the display: a view
     * outside the window/display is not visible to the user either.
     */
    static boolean visibleRectOnScreen(View v, int[] rootOrigin, OcclusionWalk walk, int[] out) {
        try {
            android.graphics.Rect r = walk.rectScratch;
            if (!v.getGlobalVisibleRect(r) || r.isEmpty()) return false;
            int left = rootOrigin[0] + r.left;
            int top = rootOrigin[1] + r.top;
            int right = rootOrigin[0] + r.right;
            int bottom = rootOrigin[1] + r.bottom;
            int w = PANEL_W;
            int h = PANEL_H;
            if (w <= 0 || h <= 0) {
                w = 0;
                h = 0;
                try {
                    android.util.DisplayMetrics m = v.getResources().getDisplayMetrics();
                    if (m != null && m.widthPixels > 0 && m.heightPixels > 0) {
                        w = m.widthPixels;
                        h = m.heightPixels;
                    }
                } catch (Throwable ignored) {
                }
            }
            if (w > 0 && h > 0) {
                if (left < 0) left = 0;
                if (top < 0) top = 0;
                if (right > w) right = w;
                if (bottom > h) bottom = h;
            }
            if (right <= left || bottom <= top) return false;
            out[0] = left;
            out[1] = top;
            out[2] = right;
            out[3] = bottom;
            return true;
        } catch (Throwable ignored) {
            return false;
        }
    }

    /** Cached framework `View#isVisibleToUser()` (`public @hide`, API 16+). */
    static java.lang.reflect.Method sVisibleToUser;
    static boolean sVisibleToUserProbed;

    /**
     * The framework's own "can the user see this view?" — `View.isVisibleToUser()`
     * is exactly the check `AccessibilityNodeInfo.setVisibleToUser` /
     * UiAutomator publish: attached (and window visible), the view and every
     * ancestor VISIBLE with alpha &gt; 0, and
     * `getGlobalVisibleRect()` non-empty (not clipped away by an ancestor).
     *
     * <p>The method is `public @hide`; reflection is the same read-only access
     * every other private framework read on this path uses. When it is
     * unavailable the fallback reproduces the same checks through public API
     * (`isShown`, `getAlpha`, `getGlobalVisibleRect`), so the answer never
     * silently degrades to "visible".
     */
    static boolean visibleToUser(View v, OcclusionWalk walk) {
        if (!sVisibleToUserProbed) {
            sVisibleToUserProbed = true;
            try {
                sVisibleToUser = View.class.getMethod("isVisibleToUser");
                sVisibleToUser.setAccessible(true);
            } catch (Throwable ignored) {
                sVisibleToUser = null;
            }
        }
        if (sVisibleToUser != null) {
            try {
                Object r = sVisibleToUser.invoke(v, sEmptyCallArgs);
                if (r instanceof Boolean) return ((Boolean) r).booleanValue();
            } catch (Throwable ignored) {
                sVisibleToUser = null;
            }
        }
        try {
            if (!v.isShown() || v.getAlpha() <= 0f) return false;
            android.graphics.Rect r = walk.rectScratch3;
            return v.getGlobalVisibleRect(r) && !r.isEmpty();
        } catch (Throwable ignored) {
            return false;
        }
    }

    static final class LayoutIndex {
        private int[] sizes = new int[64];
        private int size;

        void reset() {
            size = 0;
        }

        int addSlot() {
            if (size == sizes.length) {
                sizes = java.util.Arrays.copyOf(sizes, Math.max(64, size * 2));
            }
            int slot = size++;
            sizes[slot] = 0;
            return slot;
        }

        void set(int slot, int value) {
            sizes[slot] = value;
        }

        int get(int slot) {
            return sizes[slot];
        }

        int size() {
            return size;
        }
    }

    static final class CoverLists {
        final java.util.ArrayList<int[]> subtree = new java.util.ArrayList<int[]>();
        final java.util.ArrayList<int[]> later = new java.util.ArrayList<int[]>();
        final java.util.ArrayList<int[]> merged = new java.util.ArrayList<int[]>();
    }

    static final class OcclusionWalk {
        final LayoutIndex layout = new LayoutIndex();
        boolean[] occluded = new boolean[0];
        int appendIndex;
        private int occludedSize;
        private int[] scratch = new int[64];
        private CoverLists[] coverPool = new CoverLists[8];
        private int[][] rectPool = new int[64][];
        private int rectCount;
        final android.graphics.Rect rectScratch = new android.graphics.Rect();
        final android.graphics.Rect rectScratch2 = new android.graphics.Rect();
        final android.graphics.Rect rectScratch3 = new android.graphics.Rect();
        final android.graphics.Outline outlineScratch = new android.graphics.Outline();
        final int[] tmpRect = new int[4];
        final int[] tmpLoc = new int[2];
        final int[] tmpScreen = new int[2];
        final int[] tmpClip = new int[4];

        void reset() {
            layout.reset();
            appendIndex = 0;
            rectCount = 0;
            occludedSize = 0;
        }

        void prepareOccluded(int n) {
            occludedSize = n;
            if (occluded.length < n) {
                occluded = new boolean[Math.max(n, occluded.length * 2)];
            }
            java.util.Arrays.fill(occluded, 0, n, false);
        }

        boolean consume() {
            return occluded != null && appendIndex < occludedSize && occluded[appendIndex++];
        }

        void ensureScratch(int n) {
            if (n > scratch.length) {
                scratch = java.util.Arrays.copyOf(scratch, Math.max(n, scratch.length * 2));
            }
        }

        CoverLists covers(int depth) {
            if (depth >= coverPool.length) {
                coverPool = java.util.Arrays.copyOf(coverPool, depth * 2);
            }
            CoverLists c = coverPool[depth];
            if (c == null) {
                c = new CoverLists();
                coverPool[depth] = c;
            }
            return c;
        }

        int[] newRect() {
            if (rectCount == rectPool.length) {
                rectPool = java.util.Arrays.copyOf(rectPool, rectPool.length * 2);
            }
            int[] r = rectPool[rectCount];
            if (r == null) {
                r = new int[4];
                rectPool[rectCount] = r;
            }
            rectCount++;
            return r;
        }
    }

    static OcclusionWalk sOcclusionWalk;

    static OcclusionWalk probeOcclusionWalk() {
        if (sOcclusionWalk == null) {
            sOcclusionWalk = new OcclusionWalk();
        }
        return sOcclusionWalk;
    }
    static final Object[] sEmptyCallArgs = new Object[0];
    static final Object[] sOneCallArg = new Object[1];

    static int collectLayoutSizes(View v, LayoutIndex layout) {
        int slot = layout.addSlot();
        int total = 1;
        if (v instanceof ViewGroup) {
            ViewGroup g = (ViewGroup) v;
            int n = g.getChildCount();
            for (int i = 0; i < n; i++) {
                View child = ViewChildren.childAt(g, i);
                if (child == null) continue;
                total += collectLayoutSizes(child, layout);
            }
        }
        layout.set(slot, total);
        return total;
    }

    static java.lang.reflect.Method declaredMethod(Class<?> cls, String name, Class<?>... params) {
        for (Class<?> k = cls; k != null; k = k.getSuperclass()) {
            try {
                java.lang.reflect.Method m = k.getDeclaredMethod(name, params);
                m.setAccessible(true);
                return m;
            } catch (NoSuchMethodException ignored) {
            } catch (Throwable t) {
                return null;
            }
        }
        return null;
    }

    static java.lang.reflect.Method sGroupDrawingOrderEnabled;
    static boolean sGroupDrawingOrderEnabledProbed;
    static java.lang.reflect.Method sGroupChildDrawingOrder;
    static boolean sGroupChildDrawingOrderProbed;

    static java.lang.reflect.Method groupDrawingOrderEnabledMethod() {
        if (!sGroupDrawingOrderEnabledProbed) {
            sGroupDrawingOrderEnabledProbed = true;
            try {
                java.lang.reflect.Method m = declaredMethod(ViewGroup.class,
                        "isChildrenDrawingOrderEnabled");
                if (m != null) m.setAccessible(true);
                sGroupDrawingOrderEnabled = m;
            } catch (Throwable ignored) {
            }
        }
        return sGroupDrawingOrderEnabled;
    }

    static java.lang.reflect.Method groupChildDrawingOrderMethod() {
        if (!sGroupChildDrawingOrderProbed) {
            sGroupChildDrawingOrderProbed = true;
            try {
                java.lang.reflect.Method m = declaredMethod(ViewGroup.class,
                        "getChildDrawingOrder", int.class);
                if (m != null) m.setAccessible(true);
                sGroupChildDrawingOrder = m;
            } catch (Throwable ignored) {
            }
        }
        return sGroupChildDrawingOrder;
    }

    static boolean viewAlphaIsOne(View v) {
        try {
            return v.getAlpha() == 1f && v.getTransitionAlpha() == 1f
                    && v.getAnimation() == null;
        } catch (Throwable t) {
            return false;
        }
    }

    static boolean ownAlphaIsOne(View v) {
        View current = v;
        int guard = 0;
        while (current != null && guard++ < 256) {
            if (!viewAlphaIsOne(current)) return false;
            try {
                android.view.ViewParent parent = current.getParent();
                current = parent instanceof View ? (View) parent : null;
            } catch (Throwable t) {
                return false;
            }
        }
        return true;
    }

    static boolean hasOpaqueBackground(View v, OcclusionWalk walk) {
        if (v instanceof android.view.SurfaceView) return false;
        try {
            int width = v.getWidth();
            int height = v.getHeight();
            if (width <= 0 || height <= 0) return false;
            android.graphics.drawable.Drawable bg = v.getBackground();
            if (bg == null) return false;
            if (!ownAlphaIsOne(v)) return false;
            android.graphics.Rect bounds = walk.rectScratch;
            bounds.set(0, 0, width, height);
            if (!bounds.equals(bg.getBounds())) return false;
            return isOpaqueDrawable(bg, bounds, walk);
        } catch (Throwable t) {
            return false;
        }
    }

    static final String RN_COMPOSITE_BACKGROUND =
            "com.facebook.react.uimanager.drawable.CompositeBackgroundDrawable";
    static final String RN_BACKGROUND =
            "com.facebook.react.uimanager.drawable.BackgroundDrawable";
    static final Object RN_MISSING = new Object();
    static final Object RN_FIELD_ERROR = new Object();
    static final java.util.HashMap<String, Object> RN_FIELDS =
            new java.util.HashMap<>();
    static final java.util.HashMap<String, java.lang.reflect.Method> RN_METHODS =
            new java.util.HashMap<>();

    static Object rnFieldLookup(Class<?> cls, String name) {
        String key = cls.getName() + "#" + name;
        if (RN_FIELDS.containsKey(key)) return RN_FIELDS.get(key);
        Object found = null;
        for (Class<?> k = cls; k != null; k = k.getSuperclass()) {
            try {
                java.lang.reflect.Field f = k.getDeclaredField(name);
                f.setAccessible(true);
                found = f;
                break;
            } catch (NoSuchFieldException ignored) {
            } catch (Throwable t) {
                found = RN_FIELD_ERROR;
                break;
            }
        }
        RN_FIELDS.put(key, found);
        return found;
    }

    static java.lang.reflect.Field rnField(Class<?> cls, String name) {
        Object found = rnFieldLookup(cls, name);
        return found instanceof java.lang.reflect.Field ? (java.lang.reflect.Field) found : null;
    }

    static boolean rnHasField(Class<?> cls, String name) {
        return rnFieldLookup(cls, name) != null;
    }

    static java.lang.reflect.Method rnMethod(Class<?> cls, String name) {
        String key = cls.getName() + "#" + name;
        if (RN_METHODS.containsKey(key)) return RN_METHODS.get(key);
        java.lang.reflect.Method found = null;
        try {
            found = declaredMethod(cls, name);
        } catch (Throwable ignored) {
        }
        RN_METHODS.put(key, found);
        return found;
    }

    static Object rnGet(Object target, String name) {
        if (target == null) return RN_MISSING;
        java.lang.reflect.Field f = rnField(target.getClass(), name);
        if (f == null) return RN_MISSING;
        try {
            return f.get(target);
        } catch (Throwable t) {
            return RN_MISSING;
        }
    }

    static boolean rnHasRoundedBorders(Object style) {
        if (style == null) return false;
        java.lang.reflect.Method m = rnMethod(style.getClass(), "hasRoundedBorders");
        if (m == null) return true;
        try {
            Object value = m.invoke(style, sEmptyCallArgs);
            if (!(value instanceof Boolean)) return true;
            return ((Boolean) value).booleanValue();
        } catch (Throwable t) {
            return true;
        }
    }

    static boolean rnBorderRadiusUnrounded(Object style) {
        if (style == RN_MISSING) return false;
        return !rnHasRoundedBorders(style);
    }

    static boolean rnEmptyList(Object value) {
        if (value == RN_MISSING) return false;
        if (value == null) return true;
        if (!(value instanceof java.util.List)) return false;
        return ((java.util.List<?>) value).isEmpty();
    }

    static boolean isOpaqueRnBackground(android.graphics.drawable.Drawable bg,
            android.graphics.Rect bounds) {
        if (!bounds.equals(bg.getBounds())) return false;
        Object backgroundColor = rnGet(bg, "backgroundColor");
        if (backgroundColor == RN_MISSING || !(backgroundColor instanceof Integer)) return false;
        if ((((Integer) backgroundColor).intValue() >>> 24) != 0xFF) return false;
        Object paint = rnGet(bg, "backgroundPaint");
        if (paint == RN_MISSING || !(paint instanceof android.graphics.Paint)) return false;
        android.graphics.Paint backgroundPaint = (android.graphics.Paint) paint;
        if (backgroundPaint.getAlpha() != 255) return false;
        if (backgroundPaint.getShader() != null) return false;
        if (rnHasField(bg.getClass(), "backgroundImageLayers")) {
            if (!rnEmptyList(rnGet(bg, "backgroundImageLayers"))) return false;
        }
        if (!rnBorderRadiusUnrounded(rnGet(bg, "borderRadius"))) return false;
        Object computed = rnGet(bg, "computedBorderRadius");
        if (computed == RN_MISSING) return false;
        if (computed != null && rnHasRoundedBorders(computed)) return false;
        return true;
    }

    static boolean isNonTranslucentCssBackground(android.graphics.drawable.Drawable bg,
            android.graphics.Rect bounds) {
        if (!bounds.equals(bg.getBounds())) return false;
        Object color = rnGet(bg, "mColor");
        if (color == RN_MISSING || !(color instanceof Integer)) return false;
        Object alphaValue = rnGet(bg, "mAlpha");
        if (alphaValue == RN_MISSING || !(alphaValue instanceof Integer)) return false;
        if (!rnEmptyList(rnGet(bg, "mBackgroundImageLayers"))) return false;
        if (!rnBorderRadiusUnrounded(rnGet(bg, "mBorderRadius"))) return false;
        int colorAlpha = ((Integer) color).intValue() >>> 24;
        if (colorAlpha == 0) return true;
        return colorAlpha == 0xFF && ((Integer) alphaValue).intValue() == 255;
    }

    static boolean isOpaqueRnBackgroundImage(android.graphics.drawable.Drawable bgImage,
            android.graphics.Rect bounds) {
        if (!(bgImage instanceof android.graphics.drawable.Drawable)) return false;
        if (!rnHasField(bgImage.getClass(), "backgroundImageLayers")) return false;
        if (!rnEmptyList(rnGet(bgImage, "backgroundImageLayers"))) return false;
        if (!rnBorderRadiusUnrounded(rnGet(bgImage, "borderRadius"))) return false;
        return true;
    }

    static boolean isOpaqueRnCompositeBackground(android.graphics.drawable.Drawable bg,
            android.graphics.Rect bounds, OcclusionWalk walk) {
        Object background = rnGet(bg, "background");
        if (background == RN_MISSING) return false;
        if (!rnBorderRadiusUnrounded(rnGet(bg, "borderRadius"))) return false;
        Object originalBackground = rnGet(bg, "originalBackground");
        if (originalBackground == RN_MISSING) return false;
        boolean hasCssBackground = rnHasField(bg.getClass(), "cssBackground");
        boolean hasBackgroundImage = rnHasField(bg.getClass(), "backgroundImage");
        if (!hasCssBackground && !hasBackgroundImage) return false;
        if (hasCssBackground) {
            Object cssBackground = rnGet(bg, "cssBackground");
            if (cssBackground == RN_MISSING) return false;
            if (cssBackground != null) {
                if (!(cssBackground instanceof android.graphics.drawable.Drawable)) return false;
                if (!isNonTranslucentCssBackground(
                        (android.graphics.drawable.Drawable) cssBackground, bounds)) {
                    return false;
                }
            }
        }
        if (hasBackgroundImage) {
            Object backgroundImage = rnGet(bg, "backgroundImage");
            if (backgroundImage == RN_MISSING) return false;
            if (backgroundImage != null) {
                if (!(backgroundImage instanceof android.graphics.drawable.Drawable)) return false;
                if (!isOpaqueRnBackgroundImage(
                        (android.graphics.drawable.Drawable) backgroundImage, bounds)) {
                    return false;
                }
            }
        }
        if (background != null) {
            if (!(background instanceof android.graphics.drawable.Drawable)) return false;
            if (!background.getClass().getName().equals(RN_BACKGROUND)) return false;
            return isOpaqueRnBackground((android.graphics.drawable.Drawable) background, bounds);
        }
        if (originalBackground != null
                && originalBackground instanceof android.graphics.drawable.Drawable) {
            android.graphics.drawable.Drawable original =
                    (android.graphics.drawable.Drawable) originalBackground;
            if (!bounds.equals(original.getBounds())) return false;
            return isOpaqueDrawable(original, bounds, walk);
        }
        return false;
    }

    static boolean isOpaqueDrawable(android.graphics.drawable.Drawable bg,
            android.graphics.Rect bounds, OcclusionWalk walk) {
        if (bg == null) return false;
        try {
            if (bg.getAlpha() != 255) return false;
            if (bg.getColorFilter() != null) return false;
            if (bg.getClass() == android.graphics.drawable.ColorDrawable.class) {
                if (!bounds.equals(bg.getBounds())) return false;
                int color = ((android.graphics.drawable.ColorDrawable) bg).getColor();
                return (color >>> 24) == 255;
            }
            if (bg instanceof android.graphics.drawable.GradientDrawable) {
                if (bg.getOpacity() != android.graphics.PixelFormat.OPAQUE) return false;
                android.graphics.Outline outline = walk.outlineScratch;
                outline.setEmpty();
                bg.getOutline(outline);
                android.graphics.Rect r = walk.rectScratch2;
                return outline.getRadius() <= 0f && outline.getRect(r) && r.equals(bounds);
            }
            if (bg.getClass().getName().equals(RN_BACKGROUND)) {
                return isOpaqueRnBackground(bg, bounds);
            }
            if (bg.getClass().getName().equals(RN_COMPOSITE_BACKGROUND)) {
                android.graphics.Outline outline = walk.outlineScratch;
                outline.setEmpty();
                bg.getOutline(outline);
                android.graphics.Rect r = walk.rectScratch2;
                if (outline.isEmpty() || outline.getRadius() > 0f || !outline.getRect(r)
                        || !r.equals(bounds)) return false;
                return isOpaqueRnCompositeBackground(bg, bounds, walk);
            }
            if (bg instanceof android.graphics.drawable.LayerDrawable) {
                android.graphics.Outline outline = walk.outlineScratch;
                outline.setEmpty();
                bg.getOutline(outline);
                android.graphics.Rect r = walk.rectScratch2;
                if (outline.isEmpty() || outline.getRadius() > 0f || !outline.getRect(r)
                        || !r.equals(bounds)) return false;
                android.graphics.drawable.LayerDrawable layers =
                        (android.graphics.drawable.LayerDrawable) bg;
                int n = layers.getNumberOfLayers();
                for (int i = 0; i < n; i++) {
                    android.graphics.drawable.Drawable layer = layers.getDrawable(i);
                    if (layer == null) continue;
                    if (!bounds.equals(layer.getBounds())) continue;
                    if (isOpaqueDrawable(layer, bounds, walk)) return true;
                }
                return false;
            }
            return false;
        } catch (Throwable t) {
            return false;
        }
    }

    static final int[] EMPTY_ORDER = new int[0];
    static final int[][] IDENTITY_ORDERS = new int[17][];

    static int[] identityOrder(int count) {
        if (count == 0) return EMPTY_ORDER;
        if (count < IDENTITY_ORDERS.length) {
            int[] existing = IDENTITY_ORDERS[count];
            if (existing != null) return existing;
            int[] order = new int[count];
            for (int i = 0; i < count; i++) order[i] = i;
            IDENTITY_ORDERS[count] = order;
            return order;
        }
        int[] order = new int[count];
        for (int i = 0; i < count; i++) order[i] = i;
        return order;
    }

    static int[] childDrawingOrder(ViewGroup g, int count) {
        if (count <= 0) return EMPTY_ORDER;
        boolean custom = false;
        try {
            java.lang.reflect.Method m = groupDrawingOrderEnabledMethod();
            if (m != null) {
                Object value = m.invoke(g, sEmptyCallArgs);
                custom = Boolean.TRUE.equals(value);
            } else {
                Object flags = get(g, "mGroupFlags");
                if (flags instanceof Integer) custom = (((Integer) flags).intValue() & 0x400) != 0;
            }
        } catch (Throwable t) {
            return null;
        }
        boolean hasZ = false;
        for (int i = 0; i < count; i++) {
            try {
                View child = g.getChildAt(i);
                if (child != null && child.getZ() != 0f) {
                    hasZ = true;
                    break;
                }
            } catch (Throwable ignored) {
            }
        }
        if (!custom && !hasZ) return identityOrder(count);
        int[] order;
        if (custom) {
            try {
                java.lang.reflect.Method m = groupChildDrawingOrderMethod();
                if (m == null) return null;
                order = new int[count];
                boolean[] seen = new boolean[count];
                for (int i = 0; i < count; i++) {
                    sOneCallArg[0] = Integer.valueOf(i);
                    Object value = m.invoke(g, sOneCallArg);
                    if (!(value instanceof Integer)) return null;
                    int idx = ((Integer) value).intValue();
                    if (idx < 0 || idx >= count || seen[idx]) return null;
                    seen[idx] = true;
                    order[i] = idx;
                }
            } catch (Throwable t) {
                return null;
            }
        } else {
            order = new int[count];
            for (int i = 0; i < count; i++) order[i] = i;
        }
        if (hasZ) {
            float[] z = new float[count];
            for (int i = 0; i < count; i++) {
                try {
                    View child = g.getChildAt(i);
                    z[i] = child == null ? 0f : child.getZ();
                } catch (Throwable ignored) {
                }
            }
            for (int i = 1; i < count; i++) {
                int idx = order[i];
                float value = z[idx];
                int j = i;
                while (j > 0 && z[order[j - 1]] > value) {
                    order[j] = order[j - 1];
                    j--;
                }
                order[j] = idx;
            }
        }
        return order;
    }

    static boolean intersectRect(int[] rect, int[] clip) {
        if (clip[0] > rect[0]) rect[0] = clip[0];
        if (clip[1] > rect[1]) rect[1] = clip[1];
        if (clip[2] < rect[2]) rect[2] = clip[2];
        if (clip[3] < rect[3]) rect[3] = clip[3];
        return rect[2] > rect[0] && rect[3] > rect[1];
    }

    static boolean rectContains(int[] outer, int[] inner) {
        return outer[0] <= inner[0] && outer[1] <= inner[1]
                && outer[2] >= inner[2] && outer[3] >= inner[3];
    }

    static void addCover(java.util.List<int[]> covers, int[] rect) {
        for (int i = 0; i < covers.size();) {
            int[] existing = covers.get(i);
            if (rectContains(existing, rect)) return;
            if (rectContains(rect, existing)) {
                covers.remove(i);
                continue;
            }
            i++;
        }
        covers.add(rect);
    }

    static void mergeCovers(java.util.List<int[]> target, java.util.List<int[]> source) {
        for (int i = 0; i < source.size(); i++) addCover(target, source.get(i));
    }

    static boolean hasNonRectangularOutlineClip(View v, OcclusionWalk walk) {
        try {
            if (!v.getClipToOutline()) return false;
            android.graphics.drawable.Drawable bg = v.getBackground();
            if (bg == null) return true;
            android.graphics.Outline outline = walk.outlineScratch;
            outline.setEmpty();
            bg.getOutline(outline);
            android.graphics.Rect r = walk.rectScratch2;
            if (outline.isEmpty() || outline.getRadius() > 0f || !outline.getRect(r)) {
                return true;
            }
            return r.left != 0 || r.top != 0 || r.right != v.getWidth()
                    || r.bottom != v.getHeight();
        } catch (Throwable t) {
            return true;
        }
    }

    static int[] coverRectOnScreen(View v, int[] rootOrigin, OcclusionWalk walk) {
        try {
            if (v.getAnimation() != null) return null;
            if (!v.getMatrix().isIdentity()) return null;
            if (hasNonRectangularOutlineClip(v, walk)) return null;
            android.view.ViewParent p = v.getParent();
            int guard = 0;
            while (p instanceof View && guard++ < 256) {
                View ancestor = (View) p;
                if (ancestor.getAnimation() != null) return null;
                if (!ancestor.getMatrix().isIdentity()) return null;
                if (hasNonRectangularOutlineClip(ancestor, walk)) return null;
                if (ancestor instanceof android.view.SurfaceView) return null;
                p = ancestor.getParent();
            }
        } catch (Throwable t) {
            return null;
        }
        int[] rect = walk.newRect();
        if (!visibleRectOnScreen(v, rootOrigin, walk, rect)) return null;
        try {
            if (v.getClipBounds(walk.rectScratch2)) {
                android.graphics.Rect clip = walk.rectScratch2;
                if (clip.isEmpty()) return null;
                int[] loc = walk.tmpLoc;
                v.getLocationOnScreen(loc);
                walk.tmpClip[0] = loc[0] + clip.left;
                walk.tmpClip[1] = loc[1] + clip.top;
                walk.tmpClip[2] = loc[0] + clip.right;
                walk.tmpClip[3] = loc[1] + clip.bottom;
                if (!intersectRect(rect, walk.tmpClip)) return null;
            }
        } catch (Throwable ignored) {
        }
        try {
            android.view.ViewParent p = v.getParent();
            int guard = 0;
            while (p instanceof ViewGroup && guard++ < 256) {
                ViewGroup g = (ViewGroup) p;
                boolean clipChildren = true;
                try {
                    clipChildren = g.getClipChildren();
                } catch (Throwable ignored) {
                }
                if (clipChildren) {
                    int[] loc = walk.tmpLoc;
                    g.getLocationOnScreen(loc);
                    int left = loc[0];
                    int top = loc[1];
                    int right = loc[0] + g.getWidth();
                    int bottom = loc[1] + g.getHeight();
                    try {
                        if (g.getClipToPadding()) {
                            left += g.getPaddingLeft();
                            top += g.getPaddingTop();
                            right -= g.getPaddingRight();
                            bottom -= g.getPaddingBottom();
                        }
                    } catch (Throwable ignored) {
                    }
                    walk.tmpClip[0] = left;
                    walk.tmpClip[1] = top;
                    walk.tmpClip[2] = right;
                    walk.tmpClip[3] = bottom;
                    if (!intersectRect(rect, walk.tmpClip)) return null;
                }
                p = g.getParent();
            }
        } catch (Throwable ignored) {
        }
        if (rect[2] <= rect[0] || rect[3] <= rect[1]) return null;
        return rect;
    }

    static java.util.List<int[]> markOcclusionTree(View v, int layoutStart, int[] rootOrigin,
            java.util.List<int[]> inherited, boolean ancestorsAlphaOne, OcclusionWalk walk) {
        return markOcclusionTree(v, layoutStart, rootOrigin, inherited, ancestorsAlphaOne, walk, 0, 0);
    }

    static java.util.List<int[]> markOcclusionTree(View v, int layoutStart, int[] rootOrigin,
            java.util.List<int[]> inherited, boolean ancestorsAlphaOne, OcclusionWalk walk,
            int depth, int scratchBase) {
        boolean shown;
        try {
            shown = v.isShown() && v.getVisibility() == View.VISIBLE;
        } catch (Throwable t) {
            return java.util.Collections.emptyList();
        }
        if (!shown) return java.util.Collections.emptyList();
        CoverLists covers = walk.covers(depth);
        covers.subtree.clear();
        covers.later.clear();
        covers.merged.clear();
        if (!inherited.isEmpty() && visibleToUser(v, walk)
                && visibleRectOnScreen(v, rootOrigin, walk, walk.tmpRect)) {
            for (int i = 0; i < inherited.size(); i++) {
                if (rectContains(inherited.get(i), walk.tmpRect)) {
                    walk.occluded[layoutStart] = true;
                    break;
                }
            }
        }
        boolean selfAlphaOne = ancestorsAlphaOne && viewAlphaIsOne(v);
        if (selfAlphaOne && hasOpaqueBackground(v, walk) && visibleToUser(v, walk)) {
            int[] rect = coverRectOnScreen(v, rootOrigin, walk);
            if (rect != null) {
                addCover(covers.subtree, rect);
            }
        }
        if (!(v instanceof ViewGroup)) {
            return covers.subtree.isEmpty()
                    ? java.util.Collections.<int[]>emptyList() : covers.subtree;
        }
        ViewGroup g = (ViewGroup) v;
        int rawCount = g.getChildCount();
        walk.ensureScratch(scratchBase + rawCount);
        int cursor = layoutStart + 1;
        for (int i = 0; i < rawCount; i++) {
            walk.scratch[scratchBase + i] = -1;
            View child = ViewChildren.childAt(g, i);
            if (child == null) continue;
            walk.scratch[scratchBase + i] = cursor;
            cursor += walk.layout.get(cursor);
        }
        int[] order = childDrawingOrder(g, rawCount);
        if (order == null) {
            for (int i = 0; i < rawCount; i++) {
                View child = ViewChildren.childAt(g, i);
                if (child == null || walk.scratch[scratchBase + i] < 0) continue;
                java.util.List<int[]> childCovers = markOcclusionTree(child,
                        walk.scratch[scratchBase + i], rootOrigin, inherited, selfAlphaOne, walk,
                        depth + 1, scratchBase + rawCount);
                if (!childCovers.isEmpty()) {
                    mergeCovers(covers.subtree, childCovers);
                }
            }
            return covers.subtree.isEmpty()
                    ? java.util.Collections.<int[]>emptyList() : covers.subtree;
        }
        for (int pos = order.length - 1; pos >= 0; pos--) {
            int idx = order[pos];
            if (idx < 0 || idx >= rawCount) continue;
            View child = ViewChildren.childAt(g, idx);
            if (child == null) continue;
            if (child.getParent() != g) continue;
            int start = walk.scratch[scratchBase + idx];
            if (start < 0) continue;
            java.util.List<int[]> coversForChild = inherited;
            if (!covers.later.isEmpty()) {
                if (inherited.isEmpty()) {
                    coversForChild = covers.later;
                } else {
                    covers.merged.clear();
                    covers.merged.addAll(inherited);
                    covers.merged.addAll(covers.later);
                    coversForChild = covers.merged;
                }
            }
            java.util.List<int[]> childCovers = markOcclusionTree(child, start, rootOrigin,
                    coversForChild, selfAlphaOne, walk, depth + 1, scratchBase + rawCount);
            if (!childCovers.isEmpty()) {
                mergeCovers(covers.subtree, childCovers);
                if (pos > 0) {
                    mergeCovers(covers.later, childCovers);
                }
            }
        }
        for (int i = 0; i < rawCount; i++) {
            View child = ViewChildren.childAt(g, i);
            if (child == null || child.getParent() == g) continue;
            int start = walk.scratch[scratchBase + i];
            if (start < 0) continue;
            java.util.List<int[]> childCovers = markOcclusionTree(child, start, rootOrigin,
                    inherited, selfAlphaOne, walk, depth + 1, scratchBase + rawCount);
            if (!childCovers.isEmpty()) {
                mergeCovers(covers.subtree, childCovers);
            }
        }
        return covers.subtree.isEmpty()
                ? java.util.Collections.<int[]>emptyList() : covers.subtree;
    }

    static boolean appendTextLayoutBox(StringBuilder boxes, boolean[] first, String kind,
            float l, float t, float r, float b, float baseX, float baseY,
            int clipL, int clipT, int clipR, int clipB, String text, String url) {
        int left = (int) Math.floor(baseX + l);
        int top = (int) Math.floor(baseY + t);
        int right = (int) Math.ceil(baseX + r);
        int bottom = (int) Math.ceil(baseY + b);
        if (left < clipL) left = clipL;
        if (top < clipT) top = clipT;
        if (right > clipR) right = clipR;
        if (bottom > clipB) bottom = clipB;
        if (right <= left || bottom <= top) return false;
        if (!first[0]) boxes.append(',');
        first[0] = false;
        boxes.append("{\"kind\":\"").append(kind).append('"')
                .append(",\"bounds\":\"[").append(left).append(',').append(top).append("][")
                .append(right).append(',').append(bottom).append("]\"")
                .append(",\"text\":\"").append(jesc(text == null ? "" : text)).append('"');
        if (url != null && !url.isEmpty()) {
            boxes.append(",\"url\":\"").append(jesc(url)).append('"');
        }
        boxes.append('}');
        return true;
    }

    static void appendTextLayoutBoxes(TextView tv, StringBuilder out, int[] screen,
            int[] visibleRect) {
        Layout layout = tv.getLayout();
        if (layout == null) return;
        CharSequence raw = layout.getText();
        if (raw == null) raw = tv.getText();
        if (raw == null) return;
        int len = raw.length();
        if (len == 0) return;
        int cpLeft = tv.getCompoundPaddingLeft();
        int cpTop = tv.getCompoundPaddingTop();
        int cpRight = tv.getCompoundPaddingRight();
        int cpBottom = tv.getCompoundPaddingBottom();
        int extTop = tv.getExtendedPaddingTop();
        int extBottom = tv.getExtendedPaddingBottom();
        int scrollX = tv.getScrollX();
        int scrollY = tv.getScrollY();
        int width = tv.getWidth();
        int height = tv.getHeight();
        int vspace = height - cpBottom - cpTop;
        int maxScrollY = layout.getHeight() - vspace;
        int drawL = screen[0] + cpLeft;
        int drawR = screen[0] + width - cpRight;
        int drawT = screen[1] + (scrollY == 0 ? 0 : extTop);
        int drawB = screen[1] + height - (scrollY == maxScrollY ? 0 : extBottom);
        int clipL = Math.max(drawL, visibleRect[0]);
        int clipT = Math.max(drawT, visibleRect[1]);
        int clipR = Math.min(drawR, visibleRect[2]);
        int clipB = Math.min(drawB, visibleRect[3]);
        if (clipR <= clipL || clipB <= clipT) return;
        float baseX = screen[0] + cpLeft - scrollX;
        float baseY = screen[1] + tv.getTotalPaddingTop() - scrollY;
        int[] starts = new int[64];
        int[] ends = new int[64];
        int stored = 0;
        int total = 0;
        int pStart = 0;
        for (int i = 0; i <= len; i++) {
            if (i == len || raw.charAt(i) == '\n') {
                int end = i;
                while (end > pStart && raw.charAt(end - 1) == '\r') end--;
                if (end > pStart) {
                    total++;
                    if (stored < 64) {
                        starts[stored] = pStart;
                        ends[stored] = end;
                        stored++;
                    }
                }
                pStart = i + 1;
            }
        }
        StringBuilder boxes = new StringBuilder();
        boolean[] first = new boolean[]{true};
        int lineCount = layout.getLineCount();
        if (total >= 2) {
            for (int i = 0; i < stored; i++) {
                int start = starts[i];
                int end = ends[i];
                int firstLine = layout.getLineForOffset(start);
                int lastLine = layout.getLineForOffset(end - 1);
                if (firstLine < 0) firstLine = 0;
                if (lastLine >= lineCount) lastLine = lineCount - 1;
                float l = Float.MAX_VALUE;
                float t = Float.MAX_VALUE;
                float r = -Float.MAX_VALUE;
                float b = -Float.MAX_VALUE;
                boolean any = false;
                for (int line = firstLine; line <= lastLine; line++) {
                    float ll = layout.getLineLeft(line);
                    float lr = layout.getLineRight(line);
                    if (lr < ll) {
                        float swap = ll;
                        ll = lr;
                        lr = swap;
                    }
                    float lt = layout.getLineTop(line);
                    float lb = layout.getLineBottom(line);
                    if (lr > ll && lb > lt) {
                        if (ll < l) l = ll;
                        if (lr > r) r = lr;
                        if (lt < t) t = lt;
                        if (lb > b) b = lb;
                        any = true;
                    }
                }
                if (any) {
                    String text = raw.subSequence(start, end).toString();
                    appendTextLayoutBox(boxes, first, "paragraph", l, t, r, b,
                            baseX, baseY, clipL, clipT, clipR, clipB, text, "");
                }
            }
        }
        if (raw instanceof Spanned) {
            Spanned spanned = (Spanned) raw;
            ClickableSpan[] spans = null;
            try {
                spans = spanned.getSpans(0, len, ClickableSpan.class);
            } catch (Throwable ignored) {
            }
            int links = 0;
            if (spans != null) {
                for (int si = 0; si < spans.length && links < 64; si++) {
                    ClickableSpan span = spans[si];
                    if (span == null) continue;
                    int s = spanned.getSpanStart(span);
                    int e = spanned.getSpanEnd(span);
                    if (s < 0) s = 0;
                    if (e > len) e = len;
                    if (s >= len || e <= s) continue;
                    String linkText = raw.subSequence(s, e).toString();
                    String url = "";
                    if (span instanceof URLSpan) {
                        try {
                            String u = ((URLSpan) span).getURL();
                            if (u != null) url = u;
                        } catch (Throwable ignored) {
                        }
                    }
                    int firstLine = layout.getLineForOffset(s);
                    int lastLine = layout.getLineForOffset(e - 1);
                    if (firstLine < 0) firstLine = 0;
                    if (lastLine >= lineCount) lastLine = lineCount - 1;
                    for (int line = firstLine; line <= lastLine && links < 64; line++) {
                        int lineStart = layout.getLineStart(line);
                        int lineEnd = layout.getLineEnd(line);
                        int visibleEnd = layout.getLineVisibleEnd(line);
                        int segStart = Math.max(s, lineStart);
                        int segEnd = Math.min(e, lineEnd);
                        if (visibleEnd < segEnd) segEnd = visibleEnd;
                        if (segEnd <= segStart) continue;
                        float lineL = layout.getLineLeft(line);
                        float lineR = layout.getLineRight(line);
                        if (lineR < lineL) {
                            float swap = lineL;
                            lineL = lineR;
                            lineR = swap;
                        }
                        float lineT = layout.getLineTop(line);
                        float lineB = layout.getLineBottom(line);
                        float l = 0f;
                        float t = 0f;
                        float r = 0f;
                        float b = 0f;
                        boolean hasPath = false;
                        try {
                            Path path = new Path();
                            layout.getSelectionPath(segStart, segEnd, path);
                            RectF rf = new RectF();
                            path.computeBounds(rf, true);
                            if (rf.right > rf.left && rf.bottom > rf.top) {
                                l = rf.left;
                                t = rf.top;
                                r = rf.right;
                                b = rf.bottom;
                                hasPath = true;
                            }
                        } catch (Throwable ignored) {
                        }
                        if (!hasPath) {
                            float x1 = layout.getPrimaryHorizontal(segStart);
                            float x2 = layout.getPrimaryHorizontal(segEnd);
                            l = Math.min(x1, x2);
                            r = Math.max(x1, x2);
                            t = lineT;
                            b = lineB;
                            if (r <= l) {
                                l = lineL;
                                r = lineR;
                            }
                        }
                        if (l < lineL) l = lineL;
                        if (r > lineR) r = lineR;
                        if (t < lineT) t = lineT;
                        if (b > lineB) b = lineB;
                        if (r <= l || b <= t) continue;
                        if (appendTextLayoutBox(boxes, first, "link", l, t, r, b,
                                baseX, baseY, clipL, clipT, clipR, clipB, linkText, url)) {
                            links++;
                        }
                    }
                }
            }
        }
        if (boxes.length() > 0) {
            out.append(",\"text_boxes\":[").append(boxes).append(']');
        }
    }

    static void appendViewJson(View v, StringBuilder out, int[] budget, boolean[] truncated,
            String window, int[] rootOrigin, OcclusionWalk occluded, boolean textLayouts) {
        if (budget[0]-- <= 0) {
            truncated[0] = true;
            return;
        }
        if (occluded == null) occluded = new OcclusionWalk();
        boolean isOccluded = occluded.consume();
        quietViewRipples(v);
        int[] loc = occluded.tmpLoc;
        loc[0] = 0;
        loc[1] = 0;
        try {
            v.getLocationInWindow(loc);
        } catch (Throwable ignored) {
        }
        int id = View.NO_ID;
        try {
            id = v.getId();
        } catch (Throwable ignored) {
        }
        String idName = "";
        if (isResourceId(id)) {
            try {
                idName = v.getResources().getResourceName(id);
            } catch (Throwable t) {
                try {
                    idName = v.getResources().getResourceEntryName(id);
                } catch (Throwable ignored) {
                }
            }
        }
        // TREE1: the node's semantic fields match the framework's own
        // AccessibilityNodeInfo for this View -- the object UiAutomator and every
        // accessibility service read. A View with a TouchDelegate and no
        // accessibility delegate uses its own getters: View fills the node from
        // TouchDelegate.getTouchDelegateInfo(), and the probe must not call the
        // app's TouchDelegate:
        //   text  = getText() ?: getHint()   (TextView.getTextForAccessibility)
        //   hint  = getHint()                (TextView sets setHintText(mHint))
        //   desc  = getContentDescription()  (the app's accessibilityLabel)
        // A password field's characters never leave the process.
        String text = "";
        String hint = "";
        String contentDescription = "";
        boolean password = false;
        boolean fromNode = false;
        boolean passwordUnknown = false;
        AccessibilityNodeInfo accessibilityNode = null;
        if (get(v, "mAccessibilityDelegate") != null || v.getTouchDelegate() == null) {
            try {
                AccessibilityNodeInfo info = v.createAccessibilityNodeInfo();
                accessibilityNode = info;
                if (info != null) {
                    CharSequence cs = info.getText();
                    text = cs == null ? "" : cs.toString();
                    CharSequence h = info.getHintText();
                    hint = h == null ? "" : h.toString();
                    CharSequence cd = info.getContentDescription();
                    contentDescription = cd == null ? "" : cd.toString();
                    // AOSP API 34 TextView.onInitializeAccessibilityNodeInfoInternal sets
                    // the text unconditionally -- getTextForAccessibility() -- and only
                    // *flags* the node with setPassword(true). So a device (and
                    // `uiautomator dump`) exposes a password field's characters and the
                    // flag. Raydo mirrors that and publishes the flag; redacting the text
                    // here would invent a tree the platform never exposes (and did: it
                    // broke refapp-lesson's typed-token assertion).
                    password = info.isPassword();
                    fromNode = true;
                }
            } catch (Throwable ignored) {
            }
        }
        if (!fromNode) {
            // No node info was read: use the
            // View's own fields, keeping TextView's accessibility text rule
            // explicit rather than inventing a value the platform would not expose.
            try {
                if (v instanceof TextView) {
                    CharSequence cs = ((TextView) v).getText();
                    text = cs == null ? "" : cs.toString();
                    CharSequence h = ((TextView) v).getHint();
                    hint = h == null ? "" : h.toString();
                    if (text.isEmpty()) text = hint;
                }
            } catch (Throwable ignored) {
            }
            // AOSP TextView.onInitializeAccessibilityNodeInfoInternal flags
            // isAnyPasswordInputType() (TYPE_TEXT_VARIATION_PASSWORD, _WEB_PASSWORD,
            // _VISIBLE_PASSWORD, TYPE_NUMBER_VARIATION_PASSWORD) and
            // hasPasswordTransformationMethod(). Mirror both; if a TextView's
            // state cannot be read, the node is marked password_unknown so a
            // focused one never proves a non-password focus (input stays masked).
            if (v instanceof TextView) {
                try {
                    TextView tv = (TextView) v;
                    int it = tv.getInputType();
                    int variation = it & (android.text.InputType.TYPE_MASK_CLASS
                            | android.text.InputType.TYPE_MASK_VARIATION);
                    password = variation == (android.text.InputType.TYPE_CLASS_TEXT
                                    | android.text.InputType.TYPE_TEXT_VARIATION_PASSWORD)
                            || variation == (android.text.InputType.TYPE_CLASS_TEXT
                                    | android.text.InputType.TYPE_TEXT_VARIATION_WEB_PASSWORD)
                            || variation == (android.text.InputType.TYPE_CLASS_TEXT
                                    | android.text.InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD)
                            || variation == (android.text.InputType.TYPE_CLASS_NUMBER
                                    | android.text.InputType.TYPE_NUMBER_VARIATION_PASSWORD)
                            || tv.getTransformationMethod()
                                    instanceof android.text.method.PasswordTransformationMethod;
                } catch (Throwable t) {
                    passwordUnknown = true;
                    password = true;
                }
            }
            try {
                CharSequence cd = v.getContentDescription();
                contentDescription = cd == null ? "" : cd.toString();
            } catch (Throwable ignored) {
            }
        }
        int[] screen = occluded.tmpScreen;
        screen[0] = 0;
        screen[1] = 0;
        try {
            v.getLocationOnScreen(screen);
        } catch (Throwable ignored) {
        }
        String cls;
        try {
            cls = v.getClass().getName();
        } catch (Throwable t) {
            cls = "android.view.View";
        }
        int vis;
        boolean clickable;
        boolean enabled;
        boolean focused;
        boolean checked;
        boolean selected;
        try {
            vis = v.getVisibility();
        } catch (Throwable t) {
            vis = 0;
        }
        try {
            clickable = v.isClickable();
        } catch (Throwable t) {
            clickable = false;
        }
        try {
            enabled = v.isEnabled();
        } catch (Throwable t) {
            enabled = true;
        }
        try {
            focused = v.isFocused();
        } catch (Throwable t) {
            focused = false;
        }
        try {
            checked = v instanceof android.widget.Checkable
                    && ((android.widget.Checkable) v).isChecked();
        } catch (Throwable t) {
            checked = false;
        }
        try {
            selected = v.isSelected();
        } catch (Throwable t) {
            selected = false;
        }
        // User-visible means "on screen", not "VISIBLE flag set": a warm-mounted
        // pager page at x=+displayWidth reports VISIBLE but the user cannot see
        // it. The rect is the framework's clipped global rect in display space.
        int[] visibleRect = occluded.tmpRect;
        boolean hasVisibleRect = visibleRectOnScreen(v, rootOrigin, occluded, visibleRect);
        boolean visible = hasVisibleRect && visibleToUser(v, occluded);
        out.append("{\"class\":\"").append(jesc(cls)).append('"')
                .append(",\"id\":\"").append(jesc(idName)).append('"')
                .append(",\"text\":\"").append(jesc(text)).append('"')
                .append(",\"hint\":\"").append(jesc(hint)).append('"')
                .append(",\"password\":").append(password)
                .append(passwordUnknown ? ",\"password_unknown\":true" : "")
                .append(",\"content_description\":\"").append(jesc(contentDescription)).append('"')
                .append(",\"window\":\"").append(jesc(window)).append('"')
                .append(",\"bounds\":\"[").append(loc[0]).append(',').append(loc[1])
                .append("][").append(loc[0] + v.getWidth()).append(',')
                .append(loc[1] + v.getHeight()).append("]\"")
                .append(",\"bounds_on_screen\":\"[").append(screen[0]).append(',')
                .append(screen[1]).append("][").append(screen[0] + v.getWidth())
                .append(',').append(screen[1] + v.getHeight()).append("]\"")
                .append(",\"visible_bounds\":\"")
                .append(hasVisibleRect ? "[" + visibleRect[0] + "," + visibleRect[1] + "]["
                                + visibleRect[2] + "," + visibleRect[3] + "]" : "")
                .append('"')
                .append(",\"visible\":").append(visible)
                .append(isOccluded ? ",\"occluded\":true" : "")
                .append(",\"visibility\":").append(vis)
                .append(",\"clickable\":").append(clickable)
                .append(",\"enabled\":").append(enabled)
                .append(",\"focused\":").append(focused)
                .append(",\"checked\":").append(checked)
                .append(",\"selected\":").append(selected);
        if (textLayouts) {
            String testId = reactTestId(v, accessibilityNode);
            if (!testId.isEmpty()) {
                out.append(",\"test_id\":\"").append(jesc(testId)).append('"');
            }
        }
        if (v instanceof android.webkit.WebView) {
            out.append(",\"webview\":true");
        }
        if (textLayouts && v instanceof TextView && !password && hasVisibleRect && visible) {
            try {
                appendTextLayoutBoxes((TextView) v, out, screen, visibleRect);
            } catch (Throwable ignored) {
            }
        }
        StringBuilder kids = new StringBuilder();
        boolean first = true;
        if (v instanceof ViewGroup) {
            ViewGroup g = (ViewGroup) v;
            int n = g.getChildCount();
            int[] order = childDrawingOrder(g, n);
            if (order == null) order = identityOrder(n);
            for (int pos = 0; pos < order.length; pos++) {
                int i = order[pos];
                if (i < 0 || i >= n) continue;
                View child = ViewChildren.childAt(g, i);
                if (child == null) continue;
                if (budget[0] <= 0) {
                    // There are children this sample cannot carry: say so.
                    truncated[0] = true;
                    break;
                }
                StringBuilder one = new StringBuilder();
                appendViewJson(child, one, budget, truncated, window, rootOrigin, occluded,
                        textLayouts);
                if (one.length() == 0) continue;
                if (!first) kids.append(',');
                kids.append(one);
                first = false;
            }
        }
        // WV6: a WebView's page lives behind `ViewDelegate.
        // getAccessibilityNodeProvider()` (the WIRE v1.1 `ax` tree, exposed as
        // virtual descendants). The framework's View walker cannot see those
        // children, so the provider's own standard enumeration is merged here:
        // `findAccessibilityNodeInfosByText("", HOST_VIEW_ID)` returns the page
        // nodes with the engine's display-space bounds. This is the same
        // AccessibilityNodeProvider path an accessibility service uses -- no
        // side channel and no provider-specific type check.
        AccessibilityNodeProvider provider = null;
        try {
            provider = v.getAccessibilityNodeProvider();
        } catch (Throwable ignored) {
        }
        if (provider != null) {
            java.util.List<AccessibilityNodeInfo> virtual = null;
            try {
                virtual = provider.findAccessibilityNodeInfosByText(
                        "", AccessibilityNodeProvider.HOST_VIEW_ID);
            } catch (Throwable t) {
                // Never a silent empty page: the WebView node says so in logcat
                // and the tree simply carries no virtual children this sample.
                android.util.Log.w("RAYDOVIEW", "WebView virtual nodes failed: " + t);
            }
            if (virtual == null || virtual.isEmpty()) {
                // REFAPPWORD: a provider that does not implement the text search
                // (Jetpack Compose's `AndroidComposeView` provider only serves
                // `createAccessibilityNodeInfo` + child ids) is enumerated the way
                // the framework's own accessibility traversal does: the host node's
                // child ids, depth first.
                virtual = enumerateProviderTree(provider);
            }
            if (virtual != null) {
                for (AccessibilityNodeInfo info : virtual) {
                    if (budget[0] <= 0) {
                        truncated[0] = true;
                        break;
                    }
                    StringBuilder one = new StringBuilder();
                    appendVirtualNodeJson(v, info, one, budget, truncated, window, isOccluded);
                    info.recycle();
                    if (one.length() == 0) continue;
                    if (!first) kids.append(',');
                    kids.append(one);
                    first = false;
                }
            }
        }
        if (kids.length() > 0) {
            out.append(",\"children\":[").append(kids).append(']');
        }
        out.append('}');
    }

    /**
     * REFAPPWORD: every virtual descendant of a View's `AccessibilityNodeProvider`
     * by the standard traversal (host `createAccessibilityNodeInfo(HOST_VIEW_ID)`,
     * then each child id's node), depth first, bounded. This is what the framework's
     * `AccessibilityInteractionController` and UiAutomator walk; Compose exposes its
     * whole semantics tree this way and nothing else.
     */
    static java.util.List<AccessibilityNodeInfo> enumerateProviderTree(
            AccessibilityNodeProvider provider) {
        java.util.ArrayList<AccessibilityNodeInfo> out = new java.util.ArrayList<>();
        try {
            java.lang.reflect.Method childId =
                    AccessibilityNodeInfo.class.getMethod("getChildId", int.class);
            java.lang.reflect.Method childCount =
                    AccessibilityNodeInfo.class.getMethod("getChildCount");
            AccessibilityNodeInfo host =
                    provider.createAccessibilityNodeInfo(AccessibilityNodeProvider.HOST_VIEW_ID);
            if (host == null) return out;
            java.util.ArrayDeque<AccessibilityNodeInfo> stack = new java.util.ArrayDeque<>();
            stack.push(host);
            java.util.HashSet<Integer> seen = new java.util.HashSet<>();
            while (!stack.isEmpty() && out.size() < 4000) {
                AccessibilityNodeInfo cur = stack.pop();
                int n = (Integer) childCount.invoke(cur);
                // push in reverse so the first child pops first (document order)
                java.util.ArrayList<AccessibilityNodeInfo> kids = new java.util.ArrayList<>();
                for (int i = 0; i < n; i++) {
                    long id = (Long) childId.invoke(cur, i);
                    int vid = (int) ((id & 0xffffffff00000000L) >> 32);
                    if (vid == AccessibilityNodeProvider.HOST_VIEW_ID || !seen.add(vid)) continue;
                    AccessibilityNodeInfo k = provider.createAccessibilityNodeInfo(vid);
                    if (k != null) kids.add(k);
                }
                for (int i = kids.size() - 1; i >= 0; i--) stack.push(kids.get(i));
                if (cur != host) out.add(cur);
                // keep emitting in pre-order: children are popped next
            }
        } catch (Throwable t) {
            android.util.Log.w("RAYDOVIEW", "provider tree walk failed: " + t);
        }
        return out;
    }

    /**
     * WV6: one page node from a WebView's `AccessibilityNodeProvider`, in the
     * same JSON shape as a View node. Bounds are the provider's screen-space
     * `getBoundsInScreen`; `visible` means the node intersects the WebView's
     * own visible rect, so a selector cannot tap text clipped out of the view.
     */
    static void appendVirtualNodeJson(View host, AccessibilityNodeInfo info,
            StringBuilder out, int[] budget, boolean[] truncated, String window, boolean occluded) {
        if (info == null || budget[0]-- <= 0) {
            truncated[0] = true;
            return;
        }
        android.graphics.Rect rect = new android.graphics.Rect();
        try {
            info.getBoundsInScreen(rect);
        } catch (Throwable ignored) {
        }
        int[] origin = new int[2];
        try {
            host.getLocationOnScreen(origin);
        } catch (Throwable ignored) {
        }
        android.graphics.Rect hostRect = new android.graphics.Rect(
                origin[0], origin[1], origin[0] + host.getWidth(), origin[1] + host.getHeight());
        android.graphics.Rect visibleRect = new android.graphics.Rect(rect);
        boolean intersects = visibleRect.intersect(hostRect);
        boolean visible = intersects && !visibleRect.isEmpty()
                && info.isVisibleToUser() && host.isShown();
        String text = "";
        String contentDescription = "";
        try {
            CharSequence cs = info.getText();
            text = cs == null ? "" : cs.toString();
            CharSequence cd = info.getContentDescription();
            contentDescription = cd == null ? "" : cd.toString();
        } catch (Throwable ignored) {
        }
        String cls = "android.view.View";
        try {
            CharSequence cn = info.getClassName();
            if (cn != null && cn.length() > 0) cls = cn.toString();
        } catch (Throwable ignored) {
        }
        boolean clickable = false;
        boolean enabled = true;
        boolean focused = false;
        boolean checked = false;
        boolean selected = false;
        try {
            clickable = info.isClickable();
            enabled = info.isEnabled();
            focused = info.isFocused();
            checked = info.isCheckable() && info.isChecked();
            selected = info.isSelected();
        } catch (Throwable ignored) {
        }
        out.append("{\"class\":\"").append(jesc(cls)).append('"')
                .append(",\"id\":\"\"")
                .append(",\"text\":\"").append(jesc(text)).append('"')
                .append(",\"hint\":\"\"")
                .append(",\"password\":false")
                .append(",\"content_description\":\"").append(jesc(contentDescription)).append('"')
                .append(",\"window\":\"").append(jesc(window)).append('"')
                .append(",\"bounds\":\"[").append(rect.left).append(',').append(rect.top)
                .append("][").append(rect.right).append(',').append(rect.bottom).append("]\"")
                .append(",\"bounds_on_screen\":\"[").append(rect.left).append(',').append(rect.top)
                .append("][").append(rect.right).append(',').append(rect.bottom).append("]\"")
                .append(",\"visible_bounds\":\"")
                .append(visibleRect.isEmpty() ? ""
                        : "[" + visibleRect.left + "," + visibleRect.top + "]["
                                + visibleRect.right + "," + visibleRect.bottom + "]")
                .append('"')
                .append(",\"visible\":").append(visible)
                .append(occluded && visible ? ",\"occluded\":true" : "")
                .append(",\"visibility\":0")
                .append(",\"clickable\":").append(clickable)
                .append(",\"enabled\":").append(enabled)
                .append(",\"focused\":").append(focused)
                .append(",\"checked\":").append(checked)
                .append(",\"selected\":").append(selected);
        if (host instanceof android.webkit.WebView) {
            out.append(",\"virtual\":true");
        }
        out.append('}');
    }

    static String reactTestId(View v, AccessibilityNodeInfo info) {
        if (v == null) return "";
        int reactId = 0;
        try {
            android.content.res.Resources res = v.getResources();
            android.content.Context ctx = v.getContext();
            if (res != null && ctx != null) {
                reactId = res.getIdentifier("react_test_id", "id", ctx.getPackageName());
            }
        } catch (Throwable ignored) {
        }
        if (reactId != 0) {
            try {
                Object tag = v.getTag(reactId);
                if (tag instanceof String) {
                    String text = (String) tag;
                    if (text != null && !text.isEmpty()) return text;
                }
            } catch (Throwable ignored) {
            }
        }
        try {
            if (info != null) {
                String name = info.getViewIdResourceName();
                if (name != null && !name.isEmpty() && !name.contains(":id/")) return name;
            }
        } catch (Throwable ignored) {
        }
        return "";
    }

    static String jesc(String s) {
        StringBuilder b = new StringBuilder(s.length() + 8);
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            switch (c) {
                case '\\': b.append("\\\\"); break;
                case '"': b.append("\\\""); break;
                case '\n': b.append("\\n"); break;
                case '\r': b.append("\\r"); break;
                case '\t': b.append("\\t"); break;
                default:
                    if (c < 0x20) b.append(' ');
                    else b.append(c);
            }
        }
        return b.toString();
    }

    static volatile boolean sActivityResumed;
    /** SYSUI2: the launch resolved to an Activity that finished inside onCreate. */
    static volatile boolean sFinishDuringCreate;
    /**
     * S3a: why the last completed first traversal did not draw (null = it drew).
     * Recorded in the `POST_RESUME_NOT_READY` failure so a no-frame relaunch
     * names the skipped draw instead of only "timeout".
     */
    static volatile String sTraversalSkipReason;
    /**
     * S3a/S3PERF: what the readiness check actually saw, e.g.
     * {@code traversed=true app_visible=false skip=traversal:view_not_visible}
     * or {@code traversed=true source=onDraw skip=none}. Published in the
     * `activity-resumed.marker` and the `RAYDOLAUNCH MARK activity-resumed`
     * line as evidence; it never gates readiness (main parity).
     */
    static volatile String sFirstTraversalEvidence;
    /** The framework printed `<<<<< Finished` for the BIND_APPLICATION message. */
    static volatile boolean sBindFinished;
    /** W38: the app's `IApplicationThread` interface object and its ActivityThread. */
    static Object sClient;
    static Object sThread;
    /** App base context, used to resolve implicit intents the host accepted. */
    static android.content.Context sAppBase;
    /**
     * W38: token of the activity on top of the guest stack (a real Binder).
     * Guarded by {@link #sForegroundLock}; read it with {@link #currentToken}.
     */
    static IBinder sCurrentToken;
    /**
     * Serializes every change of the foreground Activity: a launch and a finish
     * handoff each check the owner and queue their lifecycle items as one step.
     * Nothing blocks while it is held (`scheduleTransaction` only posts).
     */
    static final Object sForegroundLock = new Object();

    static IBinder currentToken() {
        synchronized (sForegroundLock) {
            return sCurrentToken;
        }
    }

    static final java.util.ArrayList<IBinder> sActivityLaunchOrder = new java.util.ArrayList<>();

    static void recordActivityToken(IBinder token) {
        if (token == null) return;
        synchronized (sActivityLaunchOrder) {
            Object activities = sThread == null ? null : get(sThread, "mActivities");
            if (activities instanceof java.util.Map) {
                java.util.Map<?, ?> map = (java.util.Map<?, ?>) activities;
                for (int i = sActivityLaunchOrder.size() - 1; i >= 0; i--) {
                    IBinder existing = sActivityLaunchOrder.get(i);
                    if (existing != token && !map.containsKey(existing)) {
                        sActivityLaunchOrder.remove(i);
                    }
                }
            }
            for (int i = 0; i < sActivityLaunchOrder.size(); i++) {
                if (sActivityLaunchOrder.get(i) == token) return;
            }
            sActivityLaunchOrder.add(token);
        }
    }

    static int activityLaunchRank(Object token) {
        synchronized (sActivityLaunchOrder) {
            for (int i = 0; i < sActivityLaunchOrder.size(); i++) {
                if (sActivityLaunchOrder.get(i) == token) return i;
            }
            return Integer.MAX_VALUE;
        }
    }
    /** The host keeps this many captures per session (`intents.rs`). */
    static final int MAX_CAPTURES = 256;
    /**
     * Capture sequence number to the activity of this process that sent the
     * captured request (and the `resultWho` it sent): where that capture's
     * scripted result belongs. Guarded by `sResultRoutingLock`.
     */
    static final java.util.TreeMap<Long, ResultTarget> sResultRequesters =
            new java.util.TreeMap<Long, ResultTarget>();
    /**
     * Guards `sResultRequesters` against racing with `raydo-result-watcher`:
     * the host records a capture before `startActivity` returns here, so an
     * answer can arrive before the requester is stored.
     */
    static final Object sResultRoutingLock = new Object();
    static int sPendingStarts = 0;
    /** How long an answer waits for its requester to be recorded. */
    static long sPendingStartWaitMs = 5000L;
    /**
     * The host's private reply to a captured start is this base plus the
     * capture sequence number (`ams.rs`).
     */
    static final int START_CAPTURED_BASE = 0x40000000;
    static final int START_DECLINED_WITH_RESULT = 0x20000000;
    static final int START_CANCELED = -96;

    static IBinder extractRequester(java.lang.reflect.Method m, Object[] a) {
        if (m == null || a == null) return null;
        Class<?>[] types = m.getParameterTypes();
        boolean afterIntent = false;
        for (int i = 0; i + 2 < types.length && i + 2 < a.length; i++) {
            if (types[i] == android.content.Intent.class) {
                afterIntent = true;
            } else if (afterIntent && types[i] == IBinder.class) {
                return (a[i] instanceof IBinder) ? (IBinder) a[i] : null;
            }
        }
        return null;
    }

    static int extractRequestCode(java.lang.reflect.Method m, Object[] a) {
        if (m == null || a == null) return -1;
        Class<?>[] types = m.getParameterTypes();
        boolean afterIntent = false;
        for (int i = 0; i + 2 < types.length && i + 2 < a.length; i++) {
            if (types[i] == android.content.Intent.class) {
                afterIntent = true;
            } else if (afterIntent && types[i] == IBinder.class) {
                return (a[i + 2] instanceof Integer) ? (Integer) a[i + 2] : -1;
            }
        }
        return -1;
    }

    /**
     * The `resultWho` argument, which follows `resultTo`: the framework's name
     * for the platform `Fragment` awaiting the result, null for the activity.
     */
    static String extractResultWho(java.lang.reflect.Method m, Object[] a) {
        if (m == null || a == null) return null;
        Class<?>[] types = m.getParameterTypes();
        boolean afterIntent = false;
        for (int i = 0; i + 2 < types.length && i + 2 < a.length; i++) {
            if (types[i] == android.content.Intent.class) {
                afterIntent = true;
            } else if (afterIntent && types[i] == IBinder.class) {
                return (a[i + 1] instanceof String) ? (String) a[i + 1] : null;
            }
        }
        return null;
    }

    static void beginPendingStart() {
        synchronized (sResultRoutingLock) {
            sPendingStarts++;
        }
    }

    /** The capture sequence number in a start reply, or 0 when not captured. */
    static long capturedSeq(Object startResult) {
        if (!(startResult instanceof Integer)) return 0;
        int code = (Integer) startResult;
        return code > START_CAPTURED_BASE ? code - START_CAPTURED_BASE : 0;
    }

    /** Whether the host marked a start as declined with a queued result. */
    static boolean isDeclinedWithResult(Object startResult) {
        return startResult instanceof Integer
                && (Integer) startResult == START_DECLINED_WITH_RESULT;
    }

    /**
     * Result to an unresolved host start: a host-declined start with a queued
     * result keeps `START_SUCCESS`; every other unresolved `START_SUCCESS` is
     * refused with `START_CANCELED`.
     */
    static Object unresolvedHostStartResult(boolean declinedWithResult, Class<?> returnType) {
        if (declinedWithResult) return Integer.valueOf(0);
        return returnType == int.class ? Integer.valueOf(START_CANCELED) : null;
    }

    /**
     * Only a start the host captured records its requester, under its own
     * capture: an accepted start of an installed activity, or a refused one,
     * records nothing (`captureSeq` is 0).
     */
    static void finishPendingStart(long captureSeq, IBinder requester, String resultWho) {
        synchronized (sResultRoutingLock) {
            if (captureSeq > 0) {
                sResultRequesters.put(captureSeq,
                        new ResultTarget(requester, resultWho, null));
                while (sResultRequesters.size() > MAX_CAPTURES) {
                    sResultRequesters.pollFirstEntry();
                }
            }
            sPendingStarts--;
            sResultRoutingLock.notifyAll();
        }
    }

    /** The activity a scripted result goes to, or why none may receive it. */
    static final class ResultTarget {
        final IBinder token;
        /** `ResultInfo.mResultWho`; null for a request of the activity itself. */
        final String resultWho;
        final String refusal;

        ResultTarget(IBinder token, String resultWho, String refusal) {
            this.token = token;
            this.resultWho = resultWho;
            this.refusal = refusal;
        }
    }

    /** Whether the same answer may still find its requester on a later poll. */
    static boolean isTransientRefusal(String refusal) {
        return "pending-start-timeout".equals(refusal) || "interrupted".equals(refusal);
    }

    /**
     * The recorded requester of capture `captureSeq`, waiting while a start
     * that may be that capture is still in flight. A timeout or an interrupt
     * refuses: no other activity is guessed. A capture nobody awaits a result
     * for (`requestCode < 0`) records no requester and goes to the current
     * activity.
     */
    static ResultTarget resolveResultTarget(long captureSeq, int requestCode) {
        synchronized (sResultRoutingLock) {
            long deadline = System.currentTimeMillis() + sPendingStartWaitMs;
            while (true) {
                ResultTarget recorded = sResultRequesters.get(captureSeq);
                if (recorded != null) return recorded;
                if (requestCode < 0) return new ResultTarget(currentToken(), null, null);
                if (sPendingStarts <= 0) {
                    return new ResultTarget(null, null, "requester-not-recorded");
                }
                long remaining = deadline - System.currentTimeMillis();
                if (remaining <= 0) {
                    return new ResultTarget(null, null, "pending-start-timeout");
                }
                try {
                    sResultRoutingLock.wait(remaining);
                } catch (InterruptedException interrupted) {
                    Thread.currentThread().interrupt();
                    return new ResultTarget(null, null, "interrupted");
                }
            }
        }
    }

    /**
     * W27 item 3: replace the cached `IActivityTaskManager` service with a
     * dynamic proxy whose `startActivity*` methods are answered locally.
     * `startActivityIntentSender` goes to the host, which delivers the launch.
     *
     * <p>The proxy delegates every other method to the real binder, so the
     * launch path is untouched. `startActivity` returns
     * {@code ActivityManager.START_SUCCESS} after printing one
     * {@code RAYDOUNSUPPORTED} line; the host turns that line into a structured
     * {@code UNSUPPORTED_ANDROID_API} step result instead of the guest dying.
     * This is a documented capability gap, not a fake second Activity: no
     * ActivityRecord, lifecycle callback or window is invented.
     */
    static void installStartActivityGuard() {
        try {
            Class<?> atm = Class.forName("android.app.ActivityTaskManager");
            java.lang.reflect.Field singletonField = atm.getDeclaredField("IActivityTaskManagerSingleton");
            singletonField.setAccessible(true);
            Object singleton = singletonField.get(null);
            java.lang.reflect.Field instanceField = findField(singleton.getClass(), "mInstance");
            instanceField.setAccessible(true);
            Object real = instanceField.get(singleton);
            if (real == null) {
                real = atm.getMethod("getService").invoke(null);
            }
            Class<?> iface = Class.forName("android.app.IActivityTaskManager");
            final Object delegate = real;
            Object proxy = java.lang.reflect.Proxy.newProxyInstance(
                    iface.getClassLoader(), new Class<?>[]{iface},
                    new java.lang.reflect.InvocationHandler() {
                        @Override
                        public Object invoke(Object p, java.lang.reflect.Method m, Object[] a) throws Throwable {
                            String n = m.getName();
                            if (!n.equals("startActivityIntentSender")
                                    && (n.startsWith("startActivity")
                                            || n.startsWith("startActivities"))) {
                                String call = "android.app.IActivityTaskManager." + n;
                                android.content.Intent intent = n.startsWith("startActivities")
                                        ? null : findIntent(a);
                                if (intent == null) {
                                    // `startActivities` bundles its Intents in a list:
                                    // there is nothing to resolve one-by-one here, so
                                    // keep the structured marker and fabricate nothing.
                                    System.out.println("RAYDOUNSUPPORTED {\"code\":\"UNSUPPORTED_ANDROID_API\","
                                            + "\"call\":\"" + esc(call) + "\","
                                            + "\"detail\":\"Raydo cannot launch a bundled startActivities "
                                            + "request; no Activity was fabricated\"}");
                                    System.out.flush();
                                    return m.getReturnType() == int.class ? START_CANCELED : null;
                                }
                                // MPROC1: an implicit intent is decided by the
                                // **host** package manager, exactly as on a
                                // device. That is what lets the capture target
                                // stand in for an installed share sheet / browser
                                // / picker, and it is why this branch no longer
                                // rejects a component-less request here: the old
                                // short-circuit made the host unable to see the
                                // intent at all.
                                // Record it host-side first (W35 decodes the
                                // Intent and `AmsState` records the launch),
                                // then deliver what AMS would deliver.
                                IBinder requester = extractRequester(m, a);
                                int requestCode = extractRequestCode(m, a);
                                String resultWho = extractResultWho(m, a);
                                boolean mayCapture = intent.getComponent() == null
                                        && requester != null && requestCode >= 0;
                                if (mayCapture) beginPendingStart();
                                long captureSeq = 0;
                                boolean declinedWithResult = false;
                                Object result = null;
                                try {
                                    try {
                                        result = m.invoke(delegate, a);
                                    } catch (java.lang.reflect.InvocationTargetException e) {
                                        throw e.getCause() == null ? e : e.getCause();
                                    }
                                    declinedWithResult = isDeclinedWithResult(result);
                                    captureSeq = capturedSeq(result);
                                    // The app sees `START_SUCCESS`, as from a
                                    // device's share sheet or picker.
                                    if (captureSeq > 0 || declinedWithResult) {
                                        result = Integer.valueOf(0);
                                    }
                                } finally {
                                    if (mayCapture) {
                                        finishPendingStart(captureSeq, requester, resultWho);
                                    }
                                }
                                int code = (result instanceof Integer) ? (Integer) result : 0;
                                if (code < 0 || code > 3) {
                                    // The host refused the launch (START_*): do
                                    // not launch and do not report success.
                                    System.out.println("RAYDOLAUNCH MARK start-activity-refused call="
                                            + esc(call) + " code=" + code);
                                    System.out.flush();
                                    return result;
                                }
                                if (code != 0) {
                                    // AOSP non-fatal start results: 1 is
                                    // START_RETURN_INTENT_TO_CALLER,
                                    // 2/3 (START_TASK_TO_FRONT /
                                    // START_DELIVERED_TO_TOP) mean the host
                                    // reused an existing Activity and schedules
                                    // its NewIntentItem or resume transaction.
                                    // Do not create a second local instance.
                                    System.out.println("RAYDOLAUNCH MARK start-activity-reused call="
                                            + esc(call) + " code=" + code);
                                    System.out.flush();
                                    return result;
                                }
                                android.content.ComponentName target = intent.getComponent();
                                if (target == null && captureSeq == 0 && sAppBase != null) {
                                    // The host accepted an implicit intent that has an
                                    // installed target but returned no capture code. Resolve
                                    // it here through the package manager so the local
                                    // launch below can instantiate the real Activity.
                                    try {
                                        android.content.pm.ResolveInfo ri =
                                                sAppBase.getPackageManager().resolveActivity(intent, 0);
                                        if (ri != null && ri.activityInfo != null) {
                                            target = new android.content.ComponentName(
                                                    ri.activityInfo.packageName, ri.activityInfo.name);
                                            intent.setComponent(target);
                                        }
                                    } catch (Throwable ignored) {
                                    }
                                }
                                if (target != null
                                        && !sPkg.equals(target.getPackageName())) {
                                    // MPROC4 step 3b: the component lives in **another
                                    // installed package**, i.e. in another process. The
                                    // host has already recorded the launch (and the need
                                    // for that package's process); this process must not
                                    // instantiate another package's class. The process
                                    // that owns the component launches it (AMS starts it
                                    // and delivers the transaction there).
                                    System.out.println("RAYDOLAUNCH MARK start-activity-remote"
                                            + " package=" + esc(target.getPackageName())
                                            + " class=" + esc(target.getClassName()));
                                    System.out.flush();
                                    return result;
                                }
                                applyManifestLaunchFlags(intent, target,
                                        requester != null && requestCode >= 0);
                                if (System.getenv("RAYDOLAUNCH_HOST_SCHEDULES") != null) {
                                    // MPROC7 (ADR-0029 amendment): this process's
                                    // launches are host-built. The request is
                                    // already recorded host-side; the peer
                                    // delivers the `LaunchActivityItem` (or the
                                    // `NewIntentItem` for a reused top) to this
                                    // process's own app thread. The guest must
                                    // not instantiate a second activity with a
                                    // guest-minted token: that token is not the
                                    // one the host's `ActivityRecord` carries
                                    // (it would report the wrong token on
                                    // `activityResumed`/`finishActivity`).
                                    System.out.println("RAYDOLAUNCH MARK start-activity-host-scheduled"
                                            + " component=" + esc(String.valueOf(target))
                                            + " flags=0x" + Integer.toHexString(intent.getFlags()));
                                    System.out.flush();
                                    return result;
                                }
                                if (target == null) {
                                    if (captureSeq > 0) {
                                        // MPROC1: the host accepted the intent without
                                        // an installed target, i.e. the session's
                                        // **capture target** recorded it. The app is
                                        // told exactly what a device's share sheet
                                        // says ("handled"); the reply/control op says
                                        // `captured`. A scripted result arrives later
                                        // as a real ActivityResultItem transaction.
                                        System.out.println("RAYDOLAUNCH MARK start-activity-captured"
                                                + " action=" + esc(String.valueOf(intent.getAction()))
                                                + " type=" + esc(String.valueOf(intent.getType()))
                                                + " data=" + esc(String.valueOf(intent.getDataString())));
                                        System.out.flush();
                                        return result;
                                    }
                                    if (declinedWithResult) {
                                        // The host declined the start and queued
                                        // a result (`RESULT_CANCELED`), as a
                                        // device does for a disabled adapter.
                                        System.out.println("RAYDOLAUNCH MARK start-activity-declined-with-result"
                                                + " action=" + esc(String.valueOf(intent.getAction())));
                                        System.out.flush();
                                        return unresolvedHostStartResult(true, m.getReturnType());
                                    }
                                    // No capture code and no resolvable installed target:
                                    // report an honest failure instead of a fake success.
                                    System.out.println("RAYDOLAUNCH MARK start-activity-unresolved"
                                            + " action=" + esc(String.valueOf(intent.getAction()))
                                            + " type=" + esc(String.valueOf(intent.getType()))
                                            + " data=" + esc(String.valueOf(intent.getDataString())));
                                    System.out.flush();
                                    return unresolvedHostStartResult(false, m.getReturnType());
                                }
                                try {
                                    if (launchLocalActivity(intent, requester, requestCode)) return result;
                                } catch (Throwable t) {
                                    System.out.println("RAYDOUNSUPPORTED {\"code\":\"UNSUPPORTED_ANDROID_API\","
                                            + "\"call\":\"" + esc(call) + "\","
                                            + "\"detail\":\"stock ClientTransaction delivery failed: "
                                            + esc(String.valueOf(unwrap(t))) + "\"}");
                                    System.out.flush();
                                    // START_CANCELED, never a fabricated success.
                                    return m.getReturnType() == int.class ? START_CANCELED : null;
                                }
                                System.out.println("RAYDOUNSUPPORTED {\"code\":\"UNSUPPORTED_ANDROID_API\","
                                        + "\"call\":\"" + esc(call) + "\","
                                        + "\"detail\":\"the Intent names a component this package cannot "
                                        + "launch; no Activity was fabricated\"}");
                                System.out.flush();
                                return m.getReturnType() == int.class ? START_CANCELED : null;
                            }
                            try {
                                Object res = m.invoke(delegate, a);
                                if ("getActivityClientController".equals(n) && res != null) {
                                    return wrapActivityClientController(res);
                                }
                                return res;
                            } catch (java.lang.reflect.InvocationTargetException e) {
                                throw e.getCause() == null ? e : e.getCause();
                            }
                        }
                    });
            instanceField.set(singleton, proxy);
            System.out.println("RAYDOLAUNCH MARK start-activity-guard installed call=android.app.IActivityTaskManager");
        } catch (Throwable t) {
            System.out.println("RAYDOLAUNCH MARK start-activity-guard unavailable " + t);
        }
        System.out.flush();
    }

    /** Walk a class and its superclasses for a field (Singleton.mInstance). */
    static java.lang.reflect.Field findField(Class<?> cls, String name) throws NoSuchFieldException {
        for (Class<?> c = cls; c != null; c = c.getSuperclass()) {
            try {
                return c.getDeclaredField(name);
            } catch (NoSuchFieldException ignored) {
            }
        }
        throw new NoSuchFieldException(name);
    }

    /** The first `android.content.Intent` argument of a startActivity call. */
    static android.content.Intent findIntent(Object[] args) {
        if (args == null) return null;
        for (Object a : args) {
            if (a instanceof android.content.Intent) return (android.content.Intent) a;
        }
        return null;
    }

    /** `Looper.setMessageLogging`: the framework's own message trace. */
    static void installLooperTrace() {
        android.util.Printer printer = new android.util.Printer() {
            @Override
            public void println(String x) {
                if (x.startsWith("<<<<< Finished to ") && x.contains("android.app.ActivityThread$H")) {
                    sBindFinished = true;
                }
                System.out.println("RAYDOLAUNCH TRACE " + x);
            }
        };
        Looper.getMainLooper().setMessageLogging(printer);
    }

    /**
     * The AMS side of the launch protocol, driven by real framework state.
     *
     * <p>It waits for {@code ActivityThread.mInitialApplication} (set by the real
     * {@code handleBindApplication} immediately before
     * {@code mInstrumentation.callApplicationOnCreate(app)}), records the
     * `application-created` marker, and then — for `until=activity-resumed` —
     * pushes the one {@code ClientTransaction} that AMS sends to launch the
     * activity, and waits for the real {@code Activity.mResumed} *and* the first
     * traversal of its window (see {@link #awaitFirstTraversal}).
     */
    static void startWatcher(final Object thread, final Class<?> at, final IBinder appThread) {
        Thread t = new Thread(new Runnable() {
            @Override
            public void run() {
                try {
                    watch(thread, at, appThread);
                } catch (Throwable x) {
                    System.out.println("RAYDOLAUNCH MARK watcher-error " + x);
                    x.printStackTrace(System.out);
                } finally {
                    releaseHostLaunchObservation();
                }
                System.out.flush();
            }
        }, "raydo-launch-watcher");
        t.setDaemon(true);
        t.start();
    }

    /**
     * The uid facts a phone reports to an app: kernel uid/gid/groups/caps,
     * the user-namespace map, PMS's own uid answer, and which of the run's
     * mounts are writable. Printed once in the application-created marker.
     */
    static String uidFacts(android.content.Context base) {
        StringBuilder b = new StringBuilder();
        try {
            b.append("\nguest_uid=").append(android.os.Process.myUid());
        } catch (Throwable t) {
            b.append("\nguest_uid=error:").append(t);
        }
        try {
            b.append("\npms_uid=").append(base.getPackageManager().getPackageUid(sPkg, 0));
        } catch (Throwable t) {
            b.append("\npms_uid=error:").append(t);
        }
        try {
            b.append("\nuid_map=").append(readText("/proc/self/uid_map").trim());
        } catch (Throwable t) {
            b.append("\nuid_map=error:").append(t);
        }
        try {
            for (String line : readText("/proc/self/status").split("\n")) {
                for (String key : new String[]{"Uid:", "Gid:", "Groups:", "CapEff:"}) {
                    if (line.startsWith(key)) b.append("\nstatus_").append(line.trim());
                }
            }
        } catch (Throwable t) {
            b.append("\nstatus=error:").append(t);
        }
        try {
            java.io.File files = base.getFilesDir();
            b.append("\nfiles_dir=").append(files).append(" writable=")
                    .append(files != null && files.canWrite());
        } catch (Throwable t) {
            b.append("\nfiles_dir=error:").append(t);
        }
        try {
            String[] names = new java.io.File("/data/app-data").list();
            b.append("\napp_data_entries=").append(java.util.Arrays.toString(names));
        } catch (Throwable t) {
            b.append("\napp_data_entries=error:").append(t);
        }
        return b.toString();
    }

    static String readText(String path) throws java.io.IOException {
        java.io.FileInputStream in = new java.io.FileInputStream(path);
        try {
            byte[] buf = new byte[4096];
            int n = in.read(buf);
            return n <= 0 ? "" : new String(buf, 0, n, "UTF-8");
        } finally {
            in.close();
        }
    }

    /**
     * MPROC8: a process started for a component that is **not an activity**
     * (`bindService`, `startService`, a provider publish).
     *
     * <p>AOSP's `ActiveServices.realStartServiceLocked` runs after
     * `attachApplicationLocked`: the process attaches (`IApplicationThread` is
     * known to the host), `handleBindApplication` completes, and then the host
     * delivers `scheduleCreateService` + `scheduleBindService` onto this
     * process's looper. There is no launch transaction to wait for — waiting for
     * one (the old behaviour) made a bind-only process time out and exit before
     * its caller was ever answered.
     *
     * <p>So: report the dispatch checkpoint, write the marker and return to the
     * looper. The process stays resident (a bound service's process lives as long
     * as the bind, exactly like a device); the launcher ends it at session end or
     * when the activity manager's idle rule names it.
     */
    static void serviceResident() throws Exception {
        awaitBindDispatch(5000);
        write(new File(sOut, "service-resident.marker"),
                "package=" + sPkg
                        + "\nuid=" + android.os.Process.myUid()
                        + "\npid=" + android.os.Process.myPid()
                        + "\nuntil=" + sUntil
                        + "\nbind_application_dispatch_finished=" + sBindFinished + "\n");
        System.out.println("RAYDOLAUNCH MARK service-resident package=" + sPkg
                + " uid=" + android.os.Process.myUid()
                + " pid=" + android.os.Process.myPid()
                + " bind-application=" + sBindFinished);
        System.out.flush();
    }

    /**
     * Wait for the framework's own `<<<<< Finished` line for the BIND_APPLICATION
     * message: that is the proof the real `handleBindApplication` (and therefore
     * `Instrumentation.callApplicationOnCreate`) returned normally.
     */
    static boolean awaitBindDispatch(long ms) throws Exception {
        long bindDeadline = System.currentTimeMillis() + ms;
        while (!sBindFinished && System.currentTimeMillis() < bindDeadline) Thread.sleep(5);
        System.out.println("RAYDOLAUNCH MARK bind-application-dispatch-finished=" + sBindFinished);
        return sBindFinished;
    }

    static void watch(Object thread, Class<?> at, IBinder appThread) throws Exception {
        long deadline = System.currentTimeMillis() + 20000;
        Object app = get(thread, "mInitialApplication");
        while (app == null && System.currentTimeMillis() < deadline) {
            Thread.sleep(5);
            app = get(thread, "mInitialApplication");
        }
        if (app == null) {
            System.out.println("RAYDOLAUNCH MARK watchdog: application not created");
            dumpThreads();
            quit();
            return;
        }
        sApplicationCreated = true;
        Object instr = get(thread, "mInstrumentation");
        String appBase = "?";
        try {
            android.content.Context base = (android.content.Context) get(app, "mBase");
            sAppBase = base;
            if (base != null) appBase = base.getPackageName() + "/" + base.getApplicationInfo().sourceDir;
        } catch (Throwable ignored) {
        }
        String marker = "package=" + sPkg + "\napplication=" + app.getClass().getName()
                + "\napplication_classloader_is_apk=true"
                + "\napplication_base=" + appBase
                + "\ninstrumentation=" + (instr == null ? "null" : instr.getClass().getName())
                + "\ninstrumentation_source=framework (bind request instrumentationName="
                + sInstrumentation + ")"
                // W31: the flags the framework was given for this app, and where
                // they came from (manifest-derived vs the historical default).
                + "\napp_flags=0x" + Integer.toHexString(sAppFlags != -1 ? sAppFlags : (0x4 | 0x800000))
                + "\napp_flags_source=" + (sAppFlags != -1 ? sAppFlagsSource : "default")
                + "\nsourceDir=" + sApk
                + uidFacts((android.content.Context) get(app, "mBase")) + "\n";
        write(new File(sOut, "application-created.marker"), marker);
        System.out.println("RAYDOLAUNCH MARK application-created package=" + sPkg
                + " application=" + app.getClass().getName()
                + " base=" + appBase
                + " instrumentation=" + (instr == null ? "null" : instr.getClass().getName()));
        System.out.flush();

        // The runner owns an instrumented process: it starts activities itself
        // and the launcher ends the process after `finishInstrumentation`.
        if (instrumented()) {
            if (System.getenv("RAYDOLAUNCH_LIVE_PROBE") != null) {
                startLiveProbe(null);
                System.out.println("RAYDOLAUNCH MARK live-probe-started");
                System.out.flush();
            }
            return;
        }

        // MPROC8: a bind-only / service-only process (see `serviceResident`).
        // Checked before the activity paths: it has no activity to launch and
        // must never run one, and it must not quit while the host's service
        // deliveries (which arrive right after `attach`) are still in flight.
        if ("service-resident".equals(sUntil)) {
            serviceResident();
            return;
        }
        if (!"activity-resumed".equals(sUntil) || sActivity == null) {
            // Wait for the framework's own `<<<<< Finished` line for the
            // BIND_APPLICATION message: that is the proof the real
            // `handleBindApplication` (and therefore
            // `Instrumentation.callApplicationOnCreate`) returned normally.
            awaitBindDispatch(5000);
            awaitFrameProbe();
            quit();
            return;
        }
        // ---- the AMS step: one ClientTransaction to the app thread ---------
        awaitFrameProbe();
        // W38: the activity token is a real `Binder` created here, exactly as
        // `ActivityRecord.token` is a real binder in system_server. It has to be
        // delivered in-process (`IApplicationThread.scheduleTransaction` on the
        // local interface object): a parcel carrying a binder object cannot be
        // marshalled across the peer's byte pipe, which is why the token used to
        // be null (`no activity for token 0x0`). The transaction items are still
        // the framework's own (`LaunchActivityItem` + `ResumeActivityItem`).
        // MPROC7 (ADR-0029 amendment): for a **spawned secondary process** the
        // host builds and delivers the first launch. Its `ClientTransaction`
        // carries a system_server-side activity token, which a guest cannot
        // mint, so the guest waits for the host's
        // `IApplicationThread.scheduleTransaction` instead of marshalling its
        // own. The primary process keeps the local path (its token is the one
        // the guest itself must report back).
        Object hostLaunched = null;
        if (System.getenv("RAYDOLAUNCH_HOST_SCHEDULES") != null) {
            System.out.println("RAYDOLAUNCH MARK waiting-for-host-transaction activity="
                    + sActivity);
            System.out.flush();
            // The milestone is the **host's launch having executed**, not
            // `mResumed`: `ActivityThread.handleResumeActivity` skips
            // `performResumeActivity` for an `mFinished` Activity
            // (`ActivityThread.java:5290` "Skipping resume of ... activity is
            // finishing"), so an Activity that answers and finishes inside
            // `onCreate` (the already-granted permission request,
            // `GrantPermissionsActivity`'s short-circuit) never sets
            // `mResumed`. Waiting for `mResumed` here timed that *legitimate*
            // launch out (`host-transaction-timeout`, SYSUI1 finding) and the
            // `halt(0)` cut the finish/result handshake before the caller got
            // its result. `mCalled` is the framework's own onCreate/onStart
            // completion flag on the record the transaction created.
            Object launched = launchedActivity(thread);
            long hostDeadline = System.currentTimeMillis() + sResumeMs;
            while (launched == null) {
                long rem = hostDeadline - System.currentTimeMillis();
                if (rem <= 0) break;
                synchronized (sHostLaunchLock) {
                    launched = launchedActivity(thread);
                    if (launched != null) break;
                    sHostLaunchLock.wait(Math.min(5L, rem));
                }
                if (launched == null) {
                    launched = launchedActivity(thread);
                }
            }
            if (launched == null) {
                releaseHostLaunchObservation();
                System.out.println("RAYDOLAUNCH MARK host-transaction-timeout activity="
                        + sActivity + " timeout_ms=" + sResumeMs);
                write(new File(sOut, "activity-not-resumed.marker"),
                        "package=" + sPkg + "\nactivity=" + sActivity
                                + "\ntimeout_ms=" + sResumeMs
                                + "\nreason=HOST_TRANSACTION_TIMEOUT\n");
                dumpActivityState(thread, at);
                quit();
                return;
            }
            Object hostToken = get(launched, "mToken");
            if (hostToken instanceof IBinder) {
                synchronized (sForegroundLock) {
                    sCurrentToken = (IBinder) hostToken;
                }
                recordActivityToken((IBinder) hostToken);
                // ROT6: the Activity is the top of the task and the last one, so
                // when it finishes (`Activity.finish()`) the **server** owns the
                // rest of the lifecycle: this watcher delivers the three items
                // stock sends (`Pause(finished)`, `Stop`, `Destroy`), and the
                // host turns the app's `activityDestroyed` into the caller's
                // `ActivityResultItem`. It starts here for a resumed Activity
                // and for one that already finished inside `onCreate`: both owe
                // the same destroy before the caller's result can be delivered.
                startTopFinishWatcher((IBinder) hostToken);
            }
            boolean resumed = Boolean.TRUE.equals(get(launched, "mResumed"));
            boolean finishedDuringCreate = !resumed
                    && Boolean.TRUE.equals(get(launched, "mFinished"));
            if (finishedDuringCreate) {
                reportFinishDuringCreate(thread, launched);
                return;
            }
            hostLaunched = launched;
            releaseHostLaunchObservation();
            System.out.println("RAYDOLAUNCH MARK host-transaction-resumed activity="
                    + launched.getClass().getName()
                    + " token=" + tokenName(hostToken));
            System.out.flush();
        } else {
            try {
                IBinder token = mintHostActivityToken();
                Object tx = buildLaunchTransaction(sClient, token, app, sActivity);
                launchOverCurrent(token, tx);
                // ROT6: the Activity was launched, so it is the top of the task and the
                // last one: when the app finishes it (`Activity.finish()`), the *server*
                // side owns the rest of the lifecycle. Start the watcher that delivers
                // it (see [`startTopFinishWatcher`]).
                startTopFinishWatcher(token);
                System.out.println("RAYDOLAUNCH MARK schedule-transaction-delivered activity="
                        + sActivity + " token=binder:"
                        + Integer.toHexString(System.identityHashCode(token))
                        + " transport=local-iapplicationthread");
            } catch (Throwable x) {
                System.out.println("RAYDOLAUNCH MARK schedule-transaction-failed " + x);
                x.printStackTrace(System.out);
                dumpActivityState(thread, at);
                quit();
                return;
            }
            System.out.flush();
        }
        long adeadline = System.currentTimeMillis() + sResumeMs;
        while (System.currentTimeMillis() < adeadline) {
            Object activity = resumedActivity(thread);
            if (activity == null && hostLaunched != null
                    && Boolean.TRUE.equals(get(hostLaunched, "mFinished"))) {
                // `launchedActivity` selects on `mCalled`, which
                // `super.onCreate()` sets, so an Activity that finishes later
                // in the same `onCreate` (splash/trampoline) is selected
                // before it finishes. `ActivityThread.handleResumeActivity`
                // then skips its resume, so waiting for `mResumed` would time
                // out a legitimate launch. `mFinished` set without `mResumed`
                // is the same outcome as the early case above.
                reportFinishDuringCreate(thread, hostLaunched);
                return;
            }
            if (activity != null) {
                // O3: `mResumed` is set by Instrumentation *before* the
                // fixture's onResume() body runs, so observing it is not
                // readiness. Wait for the real resume message and the first
                // traversal instead of sleeping 200 ms.
                long readyDeadline = Math.min(
                        System.currentTimeMillis() + sResumeReadyMs, adeadline);
                if (!awaitFirstTraversal(thread, activity, readyDeadline)) {
                    System.out.println("RAYDOLAUNCH MARK activity-not-ready"
                            + " reason=first-traversal-timeout deadline_ms=" + sResumeReadyMs
                            + " draw_skip=" + (sTraversalSkipReason == null
                                    ? "none" : sTraversalSkipReason));
                    System.out.println("RAYDOLAUNCH {\"outcome\":\"crash\","
                            + "\"code\":\"POST_RESUME_NOT_READY\",\"activity_resumed\":true,"
                            + "\"reason\":\"first-traversal-timeout\",\"deadline_ms\":"
                            + sResumeReadyMs + ",\"draw_skip\":\""
                            + esc(sTraversalSkipReason == null ? "none" : sTraversalSkipReason)
                            + "\"}");
                    System.out.flush();
                    write(new File(sOut, "activity-not-resumed.marker"),
                            "package=" + sPkg + "\nactivity=" + sActivity
                                    + "\nreason=POST_RESUME_READY_TIMEOUT"
                                    + "\ntimeout_ms=" + sResumeReadyMs
                                    + "\nresume_timeout_ms=" + sResumeMs + "\n");
                    dumpActivityState(thread, at);
                    quit();
                    return;
                }
                sActivityResumed = true;
                writeResumeMarker(thread, activity, "resume_ready=first-traversal");
                // R3 test seam: crash *after* the window is up (the shape of the
                // RefApp 1/10 SIGSEGV), so the crash-evidence path is exercised by
                // a deliberate fault instead of waiting for a race. Diagnostic
                // only: the launcher forwards the variable, nothing else reads it.
                crashTestIfRequested(thread, activity);
                System.out.println("RAYDOLAUNCH MARK activity-resumed activity="
                        + activity.getClass().getName() + " window=" + get(activity, "mWindow")
                        + " resume_ready=first-traversal"
                        + " draw_skip=" + (sTraversalSkipReason == null
                                ? "none" : sTraversalSkipReason)
                        + " first_traversal=\"" + sFirstTraversalEvidence + "\"");
                // W10 interactive session: instead of a one-shot hold + quit,
                // keep the real main looper alive and publish a read-only view
                // tree sample every ~50 ms. The host's line-JSON session reads
                // these samples as the app's live UI; nothing is mutated.
                // Off unless the launcher forwards the variable.
                if (System.getenv("RAYDOLAUNCH_LIVE_PROBE") != null) {
                    if (System.getenv("RAYDOLAUNCH_GEOM_TRACE") != null) startGeometryTrace(activity);
                    startLiveProbe(activity);
                    System.out.println("RAYDOLAUNCH MARK live-probe-started");
                    System.out.flush();
                    return;
                }
                // Diagnostic hold (W5): the watcher's `quit()` stops the main
                // looper before the first traversal's draw, so a run that ends
                // at `activity-resumed` never reaches `lockCanvas`/`queueBuffer`.
                // Holding here keeps the real looper alive, which is the only
                // way to observe the frame path without inventing a second
                // stop point. Off unless the launcher forwards the variable.
                String hold = System.getenv("RAYDOLAUNCH_HOLD_MS");
                if (hold != null) {
                    try {
                        long ms = Long.parseLong(hold);
                        // I2: probe once the first traversal has laid the tree
                        // out, before the hold elapses, so the diagnostic touch
                        // listener is installed before a host-injected tap.
                        Thread.sleep(Math.min(400L, ms / 2));
                        probeInputTree(activity);
                        Thread.sleep(Math.max(0L, ms - Math.min(400L, ms / 2)));
                        System.out.println("RAYDOLAUNCH MARK held-after-resume ms=" + ms);
                        probeViewRoot(activity);
                        // I2: read-only live view tree probe. The tap
                        // coordinates come from the *live* post-layout bounds
                        // here, not from the offline renderer. The same probe
                        // after a host-injected tap shows the counter text.
                        probeInputTree(activity);
                    } catch (Throwable ignored) {
                    }
                }
                quit();
                return;
            }
            Thread.sleep(5);
        }
        System.out.println("RAYDOLAUNCH MARK watchdog: activity not resumed timeout_ms=" + sResumeMs);
        dumpActivityState(thread, at);
        write(new File(sOut, "activity-not-resumed.marker"),
                "package=" + sPkg + "\nactivity=" + sActivity + "\ntimeout_ms=" + sResumeMs + "\n");
        quit();
    }

    /**
     * O3: wait for the *completed* resume, not just `mResumed`.
     *
     * <p>{@code Instrumentation.callActivityOnResume} sets {@code mResumed}
     * before it calls the fixture's {@code onResume()}
     * ({@code base/core/java/android/app/Instrumentation.java:1721}), so a
     * watcher that publishes readiness on {@code mResumed} races the app's own
     * resume work — that race is what the removed 200 ms sleep papered over.
     * A post to the main looper runs behind the whole resume message: the
     * {@code LAUNCH_ACTIVITY} transaction on the main thread, in
     * {@code ActivityThread.handleResumeActivity}
     * ({@code base/core/java/android/app/ActivityThread.java:5268}), which is
     * where {@code performResumeActivity} (onResume), {@code addView} and
     * {@code makeVisible} complete. The posted check reports ready as soon as
     * a traversal exists, exactly as main does (S3PERF: waiting for the draw
     * here costs one frame on every launch). When the traversal has not run
     * yet, the check installs an {@code OnDrawListener} and
     * {@code ViewRootImpl.performDraw} dispatches it
     * ({@code base/core/java/android/view/ViewRootImpl.java:5227}) during the
     * first {@code performTraversals} ({@code ...:3159}), which the
     * {@code Choreographer} runs as its own main-thread callback.
     *
     * <p>A first traversal that skipped its draw is recorded as evidence
     * ({@code draw_skip=}, {@code first_traversal=} in the marker and the
     * {@code RAYDOLAUNCH MARK activity-resumed} line), not treated as a failure:
     * it is the normal pre-visibility traversal, and the host's oneway
     * {@code dispatchAppVisibility(true)} makes the next frame draw. The
     * launcher's no-frame loop bounds the genuinely-stuck case.
     *
     * <p>No timer stands in for the condition: the only time value is the hard
     * deadline. If it expires the caller publishes a structured
     * {@code POST_RESUME_NOT_READY} failure rather than reporting "ready".
     *
     * @return true when the first traversal completed, false on the deadline.
     */
    static boolean awaitFirstTraversal(
            final Object thread, final Object activity, long deadlineMs) {
        final java.util.concurrent.CountDownLatch latch =
                new java.util.concurrent.CountDownLatch(1);
        final java.util.concurrent.atomic.AtomicBoolean ready =
                new java.util.concurrent.atomic.AtomicBoolean(false);
        final android.os.Handler main = new android.os.Handler(Looper.getMainLooper());
        final Runnable[] self = new Runnable[1];
        final View[] watchedDecor = new View[1];
        final ViewTreeObserver.OnDrawListener[] watchedListener =
                new ViewTreeObserver.OnDrawListener[1];
        self[0] = new Runnable() {
            @Override
            public void run() {
                if (ready.get()) return;
                try {
                    // A launch trampoline can start another Activity and finish
                    // before its own window traverses. Track the current resumed
                    // Activity instead of the first one this watcher observed.
                    Object current = resumedActivity(thread);
                    if (current == null) current = activity;
                    Object window = current.getClass().getMethod("getWindow").invoke(current);
                    if (window == null) return;
                    Object decorObj = window.getClass().getMethod("getDecorView").invoke(window);
                    if (!(decorObj instanceof View)) return;
                    final View decor = (View) decorObj;
                    if (firstTraversalDone(decor)) {
                        String skip = drawSkipReason(decor);
                        sTraversalSkipReason = skip;
                        sFirstTraversalEvidence = firstTraversalEvidence(decor, skip);
                        System.out.println("RAYDOLAUNCH MARK "
                                + (skip == null ? "first-traversal-drew"
                                                : "first-traversal-skipped " + skip)
                                + " " + sFirstTraversalEvidence);
                        System.out.flush();
                        ready.set(true);
                        main.removeCallbacks(self[0]);
                        latch.countDown();
                        return;
                    }
                    if (watchedDecor[0] != decor) {
                        if (watchedDecor[0] != null && watchedListener[0] != null) {
                            try {
                                watchedDecor[0].getViewTreeObserver()
                                        .removeOnDrawListener(watchedListener[0]);
                            } catch (Throwable ignored) {
                            }
                        }
                        watchedDecor[0] = decor;
                        final ViewTreeObserver observer = decor.getViewTreeObserver();
                        watchedListener[0] = new ViewTreeObserver.OnDrawListener() {
                            @Override
                            public void onDraw() {
                                new android.os.Handler(Looper.getMainLooper()).post(self[0]);
                            }
                        };
                        observer.addOnDrawListener(watchedListener[0]);
                    }
                    if (System.currentTimeMillis() < deadlineMs) {
                        main.postDelayed(self[0], 50L);
                    }
                } catch (Throwable x) {
                    System.out.println("RAYDOLAUNCH MARK first-traversal-error " + x);
                }
            }
        };
        main.post(self[0]);
        long remaining = deadlineMs - System.currentTimeMillis();
        if (remaining <= 0) return false;
        try {
            return latch.await(remaining, java.util.concurrent.TimeUnit.MILLISECONDS)
                    && ready.get();
        } catch (InterruptedException x) {
            Thread.currentThread().interrupt();
            return false;
        }
    }

    /**
     * S3a: why the last completed traversal did not draw, or {@code null} when
     * it did. Reads only framework state that `performTraversals` itself
     * maintains (`mLastPerformTraversalsSkipDrawReason`,
     * `mLastPerformDrawSkippedReason`, `mLastDrawScreenOff`,
     * `mLastTraversalWasVisible`); no timer and no fabricated result.
     */
    static String drawSkipReason(View decor) {
        try {
            Object root = Class.forName("android.view.View")
                    .getMethod("getViewRootImpl").invoke(decor);
            if (root == null) return "no_view_root";
            Object traversalSkip = get(root, "mLastPerformTraversalsSkipDrawReason");
            if (traversalSkip != null) return "traversal:" + traversalSkip;
            Object drawSkip = get(root, "mLastPerformDrawSkippedReason");
            if (drawSkip != null) return "draw:" + drawSkip;
            if (Boolean.TRUE.equals(get(root, "mLastDrawScreenOff"))) return "draw:screen_off";
            if (Boolean.FALSE.equals(get(root, "mLastTraversalWasVisible"))) {
                return "traversal:not_visible";
            }
            return null;
        } catch (Throwable x) {
            return "probe_error:" + x;
        }
    }

    /**
     * S3a evidence: the framework state the readiness check saw. Read-only
     * reflection over `ViewRootImpl`; never changes the traversal or waits.
     */
    static String firstTraversalEvidence(View decor, String skip) {
        String appVisible = "?";
        try {
            Object root = Class.forName("android.view.View")
                    .getMethod("getViewRootImpl").invoke(decor);
            if (root != null) {
                Object v = get(root, "mAppVisible");
                if (v != null) appVisible = String.valueOf(v);
            }
        } catch (Throwable ignored) {
        }
        return "traversed=true app_visible=" + appVisible
                + " skip=" + (skip == null ? "none" : skip);
    }

    /** Whether the decor's `ViewRootImpl` has already completed a traversal. */
    static boolean firstTraversalDone(View decor) {
        try {
            Object root = Class.forName("android.view.View")
                    .getMethod("getViewRootImpl").invoke(decor);
            if (root == null) return false;
            return Boolean.FALSE.equals(get(root, "mFirst"));
        } catch (Throwable ignored) {
            return false;
        }
    }

    /**
     * Write the `activity-resumed` marker from real framework state.
     *
     * <p>Two callers, one source of truth: the watcher (when it observes
     * {@code Activity.mResumed}) and the looper-failure path (when the throw
     * happened *after* {@code performResumeActivity}, i.e. in
     * {@code WindowManagerGlobal.addView}). Both read the same
     * {@code Activity}/{@code ActivityClientRecord} fields, so the marker can
     * never claim more than the framework's own state — and `note` is where the
     * reason for the second case is recorded.
     */
    /**
     * ROT7: which half of the framework's back handling is armed for `activity`.
     *
     * <p>API 34 `Activity.onCreate` registers `mDefaultBackCallback`
     * (`this::onBackInvoked`) on the window's `OnBackInvokedDispatcher` when
     * `WindowOnBackInvokedDispatcher.isOnBackInvokedCallbackEnabled(activity)`
     * (targetSdk >= T). When it is registered,
     * `ViewRootImpl$NativePreImeInputStage.doOnBackKeyEvent` claims
     * `KEYCODE_BACK_UP` and calls `onBackInvoked()`; `Activity.onKeyUp`'s legacy
     * branch (`... && mDefaultBackCallback == null`) is then unreachable. When
     * it is not, `ViewRootImpl` registers a `CompatOnBackInvokedCallback` and
     * the legacy path runs. Both end in
     * `ActivityClient.onBackPressed(token, callback)`, so the reported facts are
     * what distinguish "who claimed the key" from "the server refused the
     * finish".
     */
    static String backDispatcherFacts(Object activity) {
        StringBuilder b = new StringBuilder();
        try {
            Class<?> wobi = Class.forName("android.window.WindowOnBackInvokedDispatcher");
            Object enabled = null;
            for (java.lang.reflect.Method m : wobi.getDeclaredMethods()) {
                if (!m.getName().equals("isOnBackInvokedCallbackEnabled")) continue;
                if (m.getParameterCount() != 1) continue;
                m.setAccessible(true);
                enabled = m.invoke(null, activity);
                break;
            }
            b.append("ahead_of_time=").append(enabled);
        } catch (Throwable t) {
            b.append("ahead_of_time=error:").append(unwrap(t));
        }
        Object callback = null;
        try {
            callback = get(activity, "mDefaultBackCallback");
        } catch (Throwable ignored) {
        }
        b.append(" mDefaultBackCallback=").append(callback == null ? "null" : "set");
        try {
            Object dispatcher = activity.getClass().getMethod("getOnBackInvokedDispatcher")
                    .invoke(activity);
            Object top = null;
            for (java.lang.reflect.Method m : dispatcher.getClass().getDeclaredMethods()) {
                if (!m.getName().equals("getTopCallback")) continue;
                m.setAccessible(true);
                top = m.invoke(dispatcher);
                break;
            }
            b.append(" top_callback=").append(top == null ? "null" : top.getClass().getName());
        } catch (Throwable t) {
            b.append(" top_callback=error:").append(unwrap(t));
        }
        return b.toString();
    }

    static String writeResumeMarker(Object thread, Object activity, String note) throws Exception {
        String am = "package=" + sPkg + "\nactivity=" + activity.getClass().getName()
                + "\nlifecycle=onCreate,onStart,onResume"
                + "\nresumed=" + get(activity, "mResumed")
                + "\ncalled=" + get(activity, "mCalled")
                + "\nstopped=" + get(activity, "mStopped")
                + "\nwindow=" + get(activity, "mWindow")
                + "\ntimeout_ms=" + sResumeMs
                // S3PERF: the skipped-draw evidence is published here (and in
                // the `activity-resumed` MARK line). It is diagnostic only: the
                // ready path is main's, and the launcher's no-frame loop reads
                // `draw_skip=` to bound a skip that never draws.
                + "\nfirst_traversal=" + (sFirstTraversalEvidence == null
                        ? "unknown" : sFirstTraversalEvidence)
                + "\ndraw_skip=" + (sTraversalSkipReason == null
                        ? "none" : sTraversalSkipReason)
                // ROT7: who owns a KEYCODE_BACK_UP for this Activity. API 34 has
                // two halves — the ahead-of-time `OnBackInvokedDispatcher` and
                // the legacy `Activity.onKeyUp` branch — and only one of them
                // can claim the key. Recorded, not forced.
                + "\nback_dispatcher=" + backDispatcherFacts(activity)
                + (note == null ? "" : "\n" + note) + "\n";
        write(new File(sOut, "activity-resumed.marker"), am);
        return am;
    }

    /**
     * Record the resume the framework reached before the main looper threw.
     *
     * <p>`handleResumeActivity` runs `performResumeActivity` (which calls
     * `Activity.onResume` and sets `mResumed`) before
     * `WindowManagerGlobal.addView`; a throw in the window path therefore leaves
     * a genuinely resumed activity behind. Returns whether one was found.
     */
    static boolean recordResumeAfterLooperFailure(Object thread, Class<?> at, Throwable fatal)
            throws Exception {
        Object activity = resumedActivity(thread);
        if (activity == null) return false;
        writeResumeMarker(thread, activity,
                "post_resume_failure=" + unwrap(fatal).getClass().getName() + ": " + unwrap(fatal).getMessage());
        sActivityResumed = true;
        System.out.println("RAYDOLAUNCH MARK activity-resumed activity=" + activity.getClass().getName()
                + " window=" + get(activity, "mWindow") + " recorded_after=looper-threw");
        System.out.flush();
        return true;
    }

    /**
     * The host-scheduled launch's outcome for an Activity that finished inside
     * `onCreate` and was never resumed (see the call sites).
     */
    static void reportFinishDuringCreate(Object thread, Object launched) throws Exception {
        // AOSP's own outcome for an Activity that finishes in onCreate:
        // created (and started), never resumed, then paused/stopped/
        // destroyed by the server. Report exactly that, and keep the
        // real main looper alive: the server drives the rest of the
        // lifecycle and the caller's `ActivityResultItem` follows the
        // destroy -- a halt here is what lost the result.
        sActivityResumed = true;
        sFinishDuringCreate = true;
        writeResumeMarker(thread, launched,
                "finish_during_create=true\n"
                        + "resume_skipped=finishing-in-onCreate "
                        + "(ActivityThread.handleResumeActivity)");
        System.out.println("RAYDOLAUNCH MARK activity-resumed activity="
                + launched.getClass().getName() + " window=" + get(launched, "mWindow")
                + " finish_during_create=true");
        System.out.flush();
        releaseHostLaunchObservation();
        if (System.getenv("RAYDOLAUNCH_LIVE_PROBE") != null) {
            startLiveProbe(null);
            System.out.println("RAYDOLAUNCH MARK live-probe-started");
            System.out.flush();
        }
    }

    /**
     * SYSUI2: the Activity the host's launch transaction created.
     *
     * <p>`mCalled` is what `Instrumentation.callActivityOnCreate`/
     * `callActivityOnStart` set on the Activity itself, so a record whose
     * Activity has it is a record whose `onCreate`/`onStart` ran — the proof
     * the host's `LaunchActivityItem` executed. It is deliberately *not*
     * `mResumed`: an Activity that finishes inside `onCreate` never reaches
     * resume (see the call site).
     */
    static Object launchedActivity(Object thread) {
        Object activities = get(thread, "mActivities");
        if (!(activities instanceof java.util.Map)) return null;
        for (Object rec : ((java.util.Map<?, ?>) activities).values()) {
            Object a = get(rec, "activity");
            if (a == null) continue;
            if (Boolean.TRUE.equals(get(a, "mCalled"))) return a;
        }
        return null;
    }

    static Object resumedActivity(Object thread) {
        Object activities = get(thread, "mActivities");
        if (!(activities instanceof java.util.Map)) return null;
        for (Object rec : ((java.util.Map<?, ?>) activities).values()) {
            Object a = get(rec, "activity");
            if (a == null) continue;
            if (Boolean.TRUE.equals(get(a, "mResumed"))) return a;
        }
        return null;
    }

    static void dumpActivityState(Object thread, Class<?> at) {
        for (String f : new String[]{"mBoundApplication", "mInitialApplication", "mInstrumentation",
                "mSystemThread"}) {
            try {
                System.out.println("RAYDOLAUNCH MARK " + f + "=" + get(thread, f));
            } catch (Throwable x) {
                System.out.println("RAYDOLAUNCH MARK " + f + " -> " + x);
            }
        }
        Object activities = get(thread, "mActivities");
        if (activities instanceof java.util.Map) {
            java.util.Map<?, ?> m = (java.util.Map<?, ?>) activities;
            System.out.println("RAYDOLAUNCH MARK mActivities=" + m.size());
            for (java.util.Map.Entry<?, ?> e : m.entrySet()) {
                Object rec = e.getValue();
                System.out.println("RAYDOLAUNCH MARK   token=" + e.getKey()
                        + " info=" + get(rec, "activityInfo")
                        + " activity=" + get(rec, "activity")
                        + " paused=" + get(rec, "paused")
                        + " stopped=" + get(rec, "stopped"));
                Object a = get(rec, "activity");
                if (a != null) {
                    System.out.println("RAYDOLAUNCH MARK   resumed=" + get(a, "mResumed")
                            + " called=" + get(a, "mCalled")
                            + " finished=" + get(a, "mFinished")
                            + " window=" + get(a, "mWindow"));
                }
            }
        }
        dumpThreads();
    }

    static void dumpThreads() {
        for (java.util.Map.Entry<Thread, StackTraceElement[]> e
                : Thread.getAllStackTraces().entrySet()) {
            System.out.println("RAYDOLAUNCH THREAD " + e.getKey().getName() + " "
                    + e.getKey().getState());
            int n = 0;
            for (StackTraceElement el : e.getValue()) {
                if (n++ >= 12) break;
                System.out.println("RAYDOLAUNCH   at " + el);
            }
        }
        System.out.flush();
    }

    /**
     * End the run. `prepareMainLooper()`'s queue is quit-disabled
     * (`MessageQueue.quit: "Main thread not allowed to quit"`), which is exactly
     * the "the process does not own its own lifetime" rule a real app lives
     * under; the harness is the thing that owns it, so it ends the process the
     * way AMS would (the markers are already on disk and flushed).
     */
    static void quit() {
        System.out.flush();
        Runtime.getRuntime().halt(0);
    }

    /** `Object` field read through the class hierarchy (framework fields). */
    static Object get(Object o, String name) {
        if (o == null) return null;
        for (Class<?> c = o.getClass(); c != null; c = c.getSuperclass()) {
            try {
                Field f = c.getDeclaredField(name);
                f.setAccessible(true);
                return f.get(o);
            } catch (NoSuchFieldException ignored) {
            } catch (Throwable t) {
                return "<" + t + ">";
            }
        }
        return null;
    }

    /** Construct libandroid_runtime's AndroidRuntime (driver JNI helper). */
    static native int initAndroidRuntime(String argv0);

    // ------------------------------------------------------------- natives

    /** True when the launcher selected a guest GLES provider (`raydo.guest.gles` set). */
    static boolean guestGlesSelected() {
        try {
            Class<?> c = Class.forName("android.os.SystemProperties");
            Object v = c.getMethod("get", String.class, String.class).invoke(null, "raydo.guest.gles", "");
            return v != null && !String.valueOf(v).isEmpty();
        } catch (Throwable t) {
            return false;
        }
    }

    static void registerNatives() {
        RenderNat.load();
        String[] names = {
                // ActivityThread's own natives (nInitZygoteChildHeapProfiling is
                // called from handleBindApplication).
                "register_android_app_ActivityThread",
                // W31: `Activity.performStart` reads
                // `getDlWarning()` only when the app's
                // `ApplicationInfo.flags` has FLAG_DEBUGGABLE. The guest used to
                // hardcode flags without it; once the manifest-derived flags are
                // truthful (RefApp debug is debuggable) the framework calls this
                // native, so the image's own registration must be present.
                // Symbol: `_ZN7android29register_android_app_ActivityEP7_JNIEnv`
                // (`nm -D .cache/art/sysroot/system/lib64/libandroid_runtime.so`).
                "register_android_app_Activity",
                "register_android_app_NativeActivity",
                // LoadedApk.createOrUpdateClassLoaderLocked -> libnativeloader
                // (the APK's class loader namespace).
                "register_com_android_internal_os_ClassLoaderFactory",
                "register_com_android_internal_content_NativeLibraryHelper",
                "register_android_util_Log",
                "register_android_util_EventLog",
                "register_android_util_jar_StrictJarFile",
                "register_android_os_Debug",
                "register_android_os_SystemProperties",
                "register_android_os_SystemClock",
                "register_android_os_Trace",
                "register_android_os_Parcel",
                "register_android_os_Binder",
                "register_android_os_MessageQueue",
                "register_android_os_FileObserver",
                "register_android_os_Process",
                "register_android_os_MemoryFile",
                // CTS os module: shared memory and HIDL blobs/binders use
                // stock JNI; performance hints use the local fake manager.
                "register_android_os_SharedMemory",
                "register_android_os_HwBlob",
                "register_android_os_HwBinder",
                "register_android_os_HwParcel",
                "register_android_os_HwRemoteBinder",
                "register_android_os_GraphicsEnvironment",
                "register_android_content_StringBlock",
                "register_android_content_XmlBlock",
                "register_android_content_AssetManager",
                "register_android_content_res_ApkAssets",
                "register_android_content_res_Configuration",
                "register_android_view_DisplayEventReceiver",
                // The real ViewRootImpl path (P4c → W1/V1) reaches
                // `SurfaceControl.<clinit>` (ViewRootImpl.java:670
                // `SurfaceControl$Transaction`) and then `SurfaceControl`
                // itself, so the class's natives must be registered. E4H §3.1
                // excluded this registration because registration itself ran
                // the class initialiser while the native was still missing;
                // the new launch DOES need the class, so the ordering issue is
                // now observable instead of avoided (L1.md).
                "register_android_view_SurfaceControl",
                // `ViewRootImpl.relayoutWindow` turns the `outSurfaceControl` from
                // `IWindowSession.relayout` into a Java `Surface` with
                // `Surface.copyFrom` -> `nativeGetFromSurfaceControl`. The
                // `Surface` natives were never registered either, so registering
                // `SurfaceControl` alone is not enough (W4).
                "register_android_view_Surface",
                "register_android_graphics_BLASTBufferQueue",
                // `ViewRootImpl.<init>` (line 724 on API 34) constructs a
                // `SurfaceSession`, whose Java constructor calls
                // `nativeCreate()` immediately.
                "register_android_view_SurfaceSession",
                // `ViewRootImpl.setView` (line 1318 on API 34) touches
                // `InputChannel`, whose `<clinit>` calls
                // `nativeGetFinalizer()`.
                "register_android_view_InputChannel",
                "register_android_view_InputQueue",
                // `ViewRootImpl.setView` (line 1455 on API 34) constructs
                // `WindowInputEventReceiver`, whose `InputEventReceiver.<init>`
                // calls `nativeInit(...)`. libandroid_runtime exports the
                // registration entry point; without it the class has no
                // native implementation (W3's wall). The InputChannel it is
                // handed is the real socketpair from `addToDisplayAsUser`.
                "register_android_view_InputEventReceiver",
                // REL3I: the bound IME turns the other way round — the app is the
                // sender. `InputMethodManager.sendInputEventOnMainLooperLocked`
                // constructs `ImeInputEventSender` (an `InputEventSender`), whose
                // constructor calls `nativeInit(..., InputChannel, MessageQueue)`.
                // The image exports the registration; without it the first key
                // offered to the IME aborts the looper with
                // `UnsatisfiedLinkError: InputEventSender.nativeInit`.
                "register_android_view_InputEventSender",
                // I2: the receiver's native `dispatchInputEvent` builds the
                // Java event with the framework's own static factories
                // (`MotionEvent.obtain` / `KeyEvent.obtain`). Those method ids
                // live in the MotionEvent/KeyEvent registrations; without them
                // the first published message aborts with
                // "mid == null in CallStaticObjectMethodV from
                //  MessageQueue.nativePollOnce" (the same allowlist class of
                // wall as W4's InputEventReceiver gap).
                "register_android_view_MotionEvent",
                "register_android_view_KeyEvent",
                "register_android_view_SurfaceControlHdrLayerInfoListener",
                "register_android_view_InputApplicationHandle",
                "register_android_view_InputWindowHandle",
                "register_android_view_CompositionSamplingListener",
                "register_android_view_TunnelModeEnabledListener",
                "register_android_view_MotionPredictor",
                "register_android_view_PointerIcon",
                "register_android_view_VerifiedKeyEvent",
                "register_android_view_VerifiedMotionEvent",
                "register_android_window_WindowInfosListener",
                "register_android_window_ScreenCapture",
                "register_jni_common",
                // `ViewRootImpl.performTraversals` -> `dispatchAttachedToWindow`
                // -> `TextView.drawableStateChanged` -> `StateListAnimator` runs
                // an `ObjectAnimator`, whose `PropertyValuesHolder` setup uses
                // the stock reflection helper natives.
                "register_android_animation_PropertyValuesHolder",
                // After the resume, `PhoneWindow.preparePanel` ->
                // `KeyCharacterMap.load` -> `InputManagerGlobal.getInputDevice`
                // -> `InputDevice.<init>` -> `KeyCharacterMap.<init>` ->
                // `nativeReadFromParcel`. Both registrations exist in the
                // image's libandroid_runtime; without them the looper throws
                // (`LOOPER_THREW`) right after `activity-resumed` (W5).
                "register_android_view_InputDevice",
                "register_android_view_KeyCharacterMap",
                "register_android_text_AndroidCharacter",
                "register_android_text_Hyphenator",
                "register_android_util_CharsetUtils",
                // W15: android.widget.Switch's constructor (and therefore any
                // ScrollView layout that inflates a Switch) calls
                // VelocityTracker.obtain() -> nativeInitialize. Without this
                // registration the Activity cannot inflate (widget-gallery).
                "register_android_view_VelocityTracker",
                // W15: SQLiteConnection's natives live in the framework
                // registration (libandroid_runtime exports it, implemented by
                // libsqlite); without it the first sqlite open is an
                // UnsatisfiedLinkError (sqlite-crud).
                "register_android_database_SQLiteConnection",
                // W15: the next sqlite wall after the connection registration:
                // the first query allocates a CursorWindow
                // (nativeCreate/nativeRead/nativeWrite). The image exports this
                // registration; without it the Activity dies on first read.
                "register_android_database_CursorWindow",
                // DisplayManagerGlobal's constructor reads OverlayProperties
                // (IDisplayManager.getOverlaySupport) even when the reply is
                // null; the CREATOR field reference runs <clinit>.
                "register_android_hardware_OverlayProperties",
                // W25: a React Native app's ReactActivityDelegate builds the
                // dev-support manager inside Activity.onCreate, and its shake
                // detector asks for SENSOR_SERVICE: SystemSensorManager.<init>
                // (line 148 on API 34) calls nativeClassInit(). The image's
                // libandroid_runtime exports
                // `register_android_hardware_SensorManager`; without it the
                // first third-party Activity dies with
                // `UnsatisfiedLinkError: No implementation found for void
                // android.hardware.SystemSensorManager.nativeClassInit()`
                // (RefApp, w25-refapp-launch).
                "register_android_hardware_SensorManager",
                // MODA11YNATIVE: an accessibility service's `takeScreenshot`
                // result is a `HardwareBuffer` the app reads with
                // `nReadHardwareBufferFromParcel`/the `nGet*` getters and uses
                // with `Bitmap.wrapHardwareBuffer`. The image's libandroid_runtime
                // exports the registration (and libui's `GraphicBuffer`
                // unflatten goes through the Raydo gralloc shim, which owns the
                // memfd), so the guest runs the REAL implementation — no
                // substitute native.
                "register_android_hardware_HardwareBuffer",
                "register_com_android_internal_util_VirtualRefBasePtr",
                // WV4 (wall 8): `android.net.LocalSocketImpl`'s socket natives.
                // The WebView provider's session transport is one `AF_UNIX`
                // stream socket per session (`results/handoff/WVB/WIRE.md` §0);
                // `RaydoSessionSocket.open` calls
                // `LocalSocket.connect(new LocalSocketAddress("/run/raydo/webview.sock",
                // Namespace.FILESYSTEM))`, i.e. `LocalSocketImpl.connectLocal`,
                // whose seven natives (connectLocal, bindLocal, read_native,
                // readba_native, write_native, writeba_native,
                // getPeerCredentials_native) live in the image's own
                // libandroid_runtime (`register_android_net_LocalSocketImpl`,
                // base/core/jni/android_net_LocalSocketImpl.cpp). Without the
                // registration the provider dies with `UnsatisfiedLinkError: No
                // implementation found for void
                // android.net.LocalSocketImpl.connectLocal(...)`. The image's
                // implementation is a real `connect(2)` with real errno ->
                // IOException (`socket_local_client_connect`), so the failure
                // with no broker is the honest ENOENT/ECONNREFUSED, never a
                // fabricated transport.
                "register_android_net_LocalSocketImpl",
                // CAMERA2/3: `CameraManagerGlobal.connectCameraServiceLocked()` calls
                // `CameraMetadataNative.setupGlobalVendorTagDescriptor()`,
                // `getCameraCharacteristics` unparcels `CameraMetadataNative` via
                // `libcamera_client.so` + `libcamera_metadata.so`, and
                // `OutputConfiguration(Surface)` calls `SurfaceUtils.getSurface*`.
                "register_android_hardware_camera2_CameraMetadata",
                "register_android_hardware_camera2_utils_SurfaceUtils",
                // U-fix: Open Camera 1.57 uses the Camera1 JNI surface
                // (`android.hardware.Camera.getNumberOfCameras()`) on its
                // launch path. The image's libandroid_runtime exports this
                // registration and the camera service's off node answers zero
                // cameras like a camera-less device.
                "register_android_hardware_Camera",
                "register_android_media_AudioAttributes",
                "register_android_media_AudioDeviceAttributes",
                "register_android_media_AudioEffectDescriptor",
                "register_android_media_AudioProductStrategies",
                "register_android_media_AudioSystem",
                "register_android_media_AudioRecord",
                "register_android_media_AudioTrack",
                "register_android_media_AudioVolumeGroupChangeHandler",
                "register_android_media_AudioVolumeGroups",
                "register_android_media_MicrophoneInfo",
                "register_android_media_ToneGenerator",
                "register_android_media_audio_common_AidlConversion",
        };
        String[] graphics = {
                "register_android_graphics_classes",
                "register_android_graphics_SurfaceTexture",
                "register_android_view_TextureView"};
        StringBuilder missing = new StringBuilder();
        for (String n : names) {
            if (sSystemPropertiesRegistered
                    && n.equals("register_android_os_SystemProperties")) {
                continue;
            }
            int rc;
            try {
                rc = RenderNat.register(n);
            } catch (Throwable t) {
                rc = -1;
            }
            if (rc != 1) missing.append(' ').append(n).append('=').append(rc);
        }
        for (String n : graphics) {
            int rc;
            try {
                rc = RenderNat.register(n);
            } catch (Throwable t) {
                rc = -1;
            }
            if (rc != 1) missing.append(' ').append(n).append('=').append(rc);
        }
        int performanceHint;
        try {
            performanceHint = RenderNat.registerPerformanceHint();
        } catch (Throwable t) {
            performanceHint = -1;
        }
        if (performanceHint != 1) missing.append(" PerformanceHintManager=").append(performanceHint);
        int textureView;
        try {
            textureView = RenderNat.registerTextureView();
        } catch (Throwable t) {
            textureView = -1;
        }
        if (textureView < 0) missing.append(" TextureViewOverlay=").append(textureView);
        int windowReplay;
        try {
            windowReplay = RenderNat.registerWindowReplay();
        } catch (Throwable t) {
            windowReplay = -1;
        }
        if (windowReplay < 0) missing.append(" RenderNodeOverlay=").append(windowReplay);
        // GLSPIKE4: android.opengl.EGL14/GLES20 natives, ONLY when a guest GLES
        // provider was selected (`RAYDO_GUEST_GLES`, property `raydo.guest.gles`
        // from crates/raydo-art/src/gles.rs). Default OFF is inert by
        // construction: with no provider staged libEGL has no driver, and a
        // registered EGL14 would turn a catchable UnsatisfiedLinkError in an
        // app that uses it into libEGL's `couldn't find an OpenGL ES
        // implementation` SIGABRT. The image's own libandroid_runtime exports
        // the registrations (`register_android_opengl_jni_EGL14` / `_GLES20`,
        // global scope); registering runs no Java class initialiser.
        if (guestGlesSelected()) {
            for (String n : new String[] {
                    "register_android_opengl_jni_EGL14",
                    "register_android_opengl_jni_EGL15",
                    "register_android_opengl_jni_EGLExt",
                    "register_android_opengl_jni_GLES20",
                    "register_com_google_android_gles_jni_EGLImpl",
                    "register_com_google_android_gles_jni_GLImpl"}) {
                int rc;
                try {
                    rc = RenderNat.register(n);
                } catch (Throwable t) {
                    rc = -1;
                }
                if (rc != 1) missing.append(' ').append(n).append('=').append(rc);
            }
        }
        // Canvas.setCompatibilityVersion needs libhwui's graphics natives; this
        // is the same probe E2D used to unblock ActivityThread.systemMain().
        try {
            Class<?> hr = Class.forName("android.graphics.HardwareRenderer");
            Method m = null;
            for (Method cand : hr.getDeclaredMethods()) {
                if (cand.getName().equals("nSetIsSystemOrPersistent")) { m = cand; break; }
            }
            if (m != null) {
                m.setAccessible(true);
                m.invoke(null, Boolean.FALSE);
            }
        } catch (Throwable t) {
            missing.append(" HardwareRenderer.nSetIsSystemOrPersistent=").append(t);
        }
        System.out.println("RAYDOLAUNCH MARK natives registered"
                + (missing.length() == 0 ? "" : " missing:" + missing));
    }

    /**
     * Diagnostic-only barrier: when the frame probe is enabled, let it collect
     * `PROBE_TARGET_FRAMES` real vsync callbacks before the activity transaction
     * runs. The transaction's `addToDisplayAsUser` reply is the next wall and
     * throws on the main thread, which would otherwise stop the probe after one
     * frame. No-op (and never waits) when the probe is disabled.
     */
    static void awaitFrameProbe() {
        if (sProbeFrames < 0) return;
        long deadline = System.currentTimeMillis() + 3000;
        while (sProbeFrames < PROBE_TARGET_FRAMES && System.currentTimeMillis() < deadline) {
            try {
                Thread.sleep(5);
            } catch (InterruptedException ignored) {
            }
        }
        System.out.println("RAYDOLAUNCH MARK vsync-probe frames=" + sProbeFrames
                + " target=" + PROBE_TARGET_FRAMES);
        if (sProbeFrames > 0) {
            StringBuilder deltas = new StringBuilder();
            boolean monotonic = true;
            long previous = 0;
            for (int i = 0; i < sProbeFrames; i++) {
                if (i > 0) deltas.append(',');
                deltas.append(sProbeDeltas[i]);
                if (i > 0 && sProbeDeltas[i] <= 0) monotonic = false;
                previous += sProbeDeltas[i];
            }
            boolean contiguous = sProbeLast - sProbeFirst == previous;
            System.out.println("RAYDOLAUNCH MARK vsync-probe-summary first=" + sProbeFirst
                    + " last=" + sProbeLast + " monotonic=" + monotonic
                    + " contiguous=" + contiguous + " deltasNanos=" + deltas);
        }
        System.out.flush();
    }

    /** Frame-clock probe: real vsync callbacks on the main looper. */
    static void postFrameProbe() {
        try {
            final android.view.Choreographer c = android.view.Choreographer.getInstance();
            sProbeFrames = 0;
            c.postFrameCallback(new android.view.Choreographer.FrameCallback() {
                int seen;
                long previous;

                @Override
                public void doFrame(long frameTimeNanos) {
                    seen++;
                    long delta = previous == 0 ? 0 : frameTimeNanos - previous;
                    previous = frameTimeNanos;
                    if (seen == 1) sProbeFirst = frameTimeNanos;
                    sProbeLast = frameTimeNanos;
                    if (seen <= PROBE_TARGET_FRAMES) sProbeDeltas[seen - 1] = delta;
                    sProbeFrames = seen;
                    System.out.println("RAYDOLAUNCH MARK vsync-frame count=" + seen
                            + " frameTimeNanos=" + frameTimeNanos
                            + " deltaNanos=" + delta);
                    if (seen < PROBE_TARGET_FRAMES) c.postFrameCallback(this);
                }
            });
            System.out.println("RAYDOLAUNCH MARK choreographer-ready");
        } catch (Throwable t) {
            System.out.println("RAYDOLAUNCH MARK choreographer-failed " + t);
        }
    }

    // ------------------------------------------------- bindApplication bytes

    /**
     * Marshal {@code IApplicationThread.bindApplication} exactly as the real
     * AMS does: every argument is written by the framework class that owns its
     * {@code writeToParcel}, in API-34 AIDL order. The request never touches a
     * hand-written codec; only the transport is Raydo's.
     */
    static ApplicationInfo buildAppInfo() throws Throwable {
        ApplicationInfo ai = new ApplicationInfo();
        ai.packageName = sPkg;
        ai.sourceDir = sApk;
        ai.publicSourceDir = sApk;
        set(ai, "scanSourceDir", sApk);
        set(ai, "scanPublicSourceDir", sApk);
        ai.dataDir = "/data/user/0/" + sPkg;
        ai.storageUuid = new java.util.UUID(
                0x412176649172527aL, 0xb3d5edabb50a7d69L);
        // W17: the per-run extracted `lib/<abi>` tree (installd's
        // `nativeLibraryDir`); `LoadedApk` adds it to the class loader's
        // native search path. An empty directory is bound too, so the path
        // always exists for apps without native code.
        String nativeLibraryDir = System.getenv("RAYDOLAUNCH_NATIVE_LIB_DIR");
        if (nativeLibraryDir == null || nativeLibraryDir.isEmpty()) {
            nativeLibraryDir = "/data/app-lib/x86_64";
        }
        String nativeLibraryRootDir = System.getenv("RAYDOLAUNCH_NATIVE_LIB_ROOT_DIR");
        if (nativeLibraryRootDir == null || nativeLibraryRootDir.isEmpty()) {
            nativeLibraryRootDir = "/data/app-lib";
        }
        String requiresIsa = System.getenv("RAYDOLAUNCH_NATIVE_LIB_REQUIRES_ISA");
        String primaryAbi = System.getenv("RAYDOLAUNCH_PRIMARY_ABI");
        if (primaryAbi != null && primaryAbi.isEmpty()) {
            primaryAbi = null;
        }
        ai.nativeLibraryDir = nativeLibraryDir;
        set(ai, "nativeLibraryRootDir", nativeLibraryRootDir);
        set(ai, "nativeLibraryRootRequiresIsa", Boolean.valueOf(!"0".equals(requiresIsa)));
        set(ai, "primaryCpuAbi", primaryAbi);
        set(ai, "secondaryCpuAbi", null);
        // W17: the APK's own Application class. Empty here means the base
        // `android.app.Application` (the platform default), which is what the
        // guest ran for every APK before this line existed.
        if (!sAppClass.isEmpty()) ai.className = sAppClass;
        // W24: `PackageParser`'s `android:label` fields. `ApplicationInfo.loadLabel`
        // reads `nonLocalizedLabel` first, then `labelRes`; with both unset the
        // activity title walk ends at `ActivityInfo.name` (W18 #1).
        ai.labelRes = sAppLabelRes;
        if (!sAppLabelText.isEmpty()) ai.nonLocalizedLabel = sAppLabelText;
        // W17: the manifest's `android:theme`, the resource `PackageParser`
        // copies into the activity's `ActivityInfo.theme`; AppCompat activities
        // abort without it (`Theme.AppCompat` check in createSubDecor).
        ai.theme = sAppTheme;
        ai.processName = sProcessName;
        ai.uid = android.os.Process.myUid();
        ai.minSdkVersion = 26;
        ai.targetSdkVersion = sTargetSdk;
        // W31: the flags `PackageParser.parseBaseApplication` derives from the
        // manifest (`raydo-apk::manifest::Manifest::application_flags`), plus
        // PMS's post-install `FLAG_INSTALLED`. The host supplies them; before
        // W31 this line hardcoded `0x4 | 0x800000`, so
        // `FLAG_USES_CLEARTEXT_TRAFFIC` (1<<27) was missing for an APK whose
        // manifest sets `android:usesCleartextTraffic="true"` and
        // `NetworkSecurityPolicy` denied RN's `http://localhost:8081` probe
        // (W28 §6.1).
        // FLAG_HARDWARE_ACCELERATED is deliberately absent: the platform default
        // for the software `ViewRootImpl` path is the only drawing route a
        // surface-less Raydo window can serve at all (P4b.md §4); the host clears
        // the bit the manifest asks for and the guest never re-adds it.
        if (sAppFlags != -1) {
            ai.flags = sAppFlags;
        } else {
            // FLAG_HAS_CODE(0x4) | FLAG_INSTALLED(0x800000)
            ai.flags = 0x4 | 0x800000;
        }
        System.out.println("RAYDOLAUNCH MARK app-flags flags=0x"
                + Integer.toHexString(ai.flags)
                + " source=" + (sAppFlags != -1 ? sAppFlagsSource : "default"));
        System.out.flush();
        if (sNetworkSecurityConfigRes != 0) {
            set(ai, "networkSecurityConfigRes", Integer.valueOf(sNetworkSecurityConfigRes));
        }
        // No `FLAG_HARDWARE_ACCELERATED`: the platform default for an app that
        // does not ask for it is the software ViewRootImpl path, which is the
        // only drawing route a surface-less Raydo window can serve at all
        // (P4b.md §4).
        set(ai, "deviceProtectedDataDir", "/data/user_de/0/" + sPkg);
        set(ai, "credentialProtectedDataDir", ai.dataDir);
        // K3d: the `<application>` `<meta-data>` `PackageParser` stores off to
        // the side (`Package.mAppMetaData`). `ActivityThread` hands
        // `data.appInfo` to `LoadedApk.makeApplication`, so an app that reads
        // `context.getApplicationInfo().metaData` sees its own declaration
        // instead of `null`. The host parses it with the same model PMS answers
        // `getApplicationInfo(GET_META_DATA)` from.
        String appMeta = System.getenv("RAYDOLAUNCH_APP_META");
        if (appMeta != null) ai.metaData = metaBundle(appMeta);
        applySplitAppInfo(ai);
        applySharedLibraryAppInfo(ai);
        set(ai, "compileSdkVersion", 34);
        set(ai, "appComponentFactory", "android.app.AppComponentFactory");
        set(ai, "enabled", Boolean.TRUE);
        set(ai, "enabledSetting", 0);
        return ai;
    }

    static void applySharedLibraryAppInfo(ApplicationInfo ai) throws Throwable {
        String rawFiles = System.getenv("RAYDOLAUNCH_SHARED_LIBRARY_FILES");
        if (rawFiles != null && rawFiles.length() > 0) {
            set(ai, "sharedLibraryFiles", rawFiles.split(":", -1));
        }
        String raw = System.getenv("RAYDOLAUNCH_SHARED_LIBRARY_INFOS");
        if (raw == null || raw.length() == 0) return;
        String[] entries = raw.split(";", -1);
        if (entries.length < 1) return;
        int topCount = Integer.parseInt(entries[0]);
        Class<?> sliCls = Class.forName("android.content.pm.SharedLibraryInfo");
        Class<?> vpCls = Class.forName("android.content.pm.VersionedPackage");
        java.lang.reflect.Constructor<?> vpCtor =
                vpCls.getDeclaredConstructor(String.class, long.class);
        vpCtor.setAccessible(true);
        java.lang.reflect.Constructor<?> ctor = sliCls.getDeclaredConstructor(
                String.class, String.class, java.util.List.class, String.class,
                long.class, int.class, vpCls, java.util.List.class, java.util.List.class,
                boolean.class);
        ctor.setAccessible(true);
        java.lang.reflect.Method addDep = sliCls.getDeclaredMethod("addDependency", sliCls);
        addDep.setAccessible(true);
        int count = entries.length - 1;
        Object[] infos = new Object[count];
        String[][] split = new String[count][];
        java.util.HashMap<String, Object> byName = new java.util.HashMap<String, Object>();
        for (int i = 0; i < count; i++) {
            String[] f = entries[i + 1].split("\\|", -1);
            split[i] = f;
            String name = f[0];
            String path = f[1].length() == 0 ? null : f[1];
            String pkgName = f[2].length() == 0 ? null : f[2];
            long version = Long.parseLong(f[3]);
            int type = Integer.parseInt(f[4]);
            Object declaring = null;
            if (f[5].length() > 0) {
                declaring = vpCtor.newInstance(f[5], Long.valueOf(Long.parseLong(f[6])));
            }
            java.util.List<Object> deps = null;
            if (f[8].length() > 0) deps = new java.util.ArrayList<Object>();
            boolean isNative = "1".equals(f[7]);
            Object info = ctor.newInstance(
                    path, pkgName, (java.util.List<?>) null, name,
                    Long.valueOf(version), Integer.valueOf(type), declaring,
                    (java.util.List<?>) null, deps, Boolean.valueOf(isNative));
            infos[i] = info;
            byName.put(name, info);
        }
        for (int i = 0; i < count; i++) {
            String depNames = split[i][8];
            if (depNames.length() == 0) continue;
            for (String depName : depNames.split(",")) {
                Object dep = byName.get(depName);
                if (dep != null) addDep.invoke(infos[i], dep);
            }
        }
        java.util.ArrayList<Object> top = new java.util.ArrayList<Object>();
        for (int i = 0; i < topCount && i < count; i++) top.add(infos[i]);
        set(ai, "sharedLibraryInfos", top);
    }

    static void applySplitAppInfo(ApplicationInfo ai) throws Throwable {
        String rawNames = System.getenv("RAYDOLAUNCH_SPLIT_NAMES");
        String rawDirs = System.getenv("RAYDOLAUNCH_SPLIT_DIRS");
        if (rawNames == null || rawNames.length() == 0 || rawDirs == null || rawDirs.length() == 0) {
            return;
        }
        String[] splitNames = rawNames.split(",", -1);
        String[] splitDirs = rawDirs.split(":", -1);
        if (splitNames.length == 0 || splitNames.length != splitDirs.length) {
            return;
        }
        ai.splitNames = splitNames;
        ai.splitSourceDirs = splitDirs;
        ai.splitPublicSourceDirs = splitDirs;
        String[] splitLoaders = new String[splitNames.length];
        String rawLoaders = System.getenv("RAYDOLAUNCH_SPLIT_CLASSLOADERS");
        if (rawLoaders != null) {
            String[] parts = rawLoaders.split(",", -1);
            for (int i = 0; i < splitLoaders.length && i < parts.length; i++) {
                splitLoaders[i] = parts[i].length() == 0 ? null : parts[i];
            }
        }
        set(ai, "splitClassLoaderNames", splitLoaders);
        if ("1".equals(System.getenv("RAYDOLAUNCH_ISOLATED_SPLITS"))) {
            int pf = ((Integer) get(ai, "privateFlags")).intValue();
            set(ai, "privateFlags", pf | (1 << 15));
            String rawDeps = System.getenv("RAYDOLAUNCH_SPLIT_DEPS");
            android.util.SparseArray<int[]> deps = new android.util.SparseArray<int[]>();
            if (rawDeps != null && rawDeps.length() > 0) {
                for (String entry : rawDeps.split(";")) {
                    int eq = entry.indexOf('=');
                    if (eq <= 0) continue;
                    int key = Integer.parseInt(entry.substring(0, eq));
                    String rhs = entry.substring(eq + 1);
                    String[] nums = rhs.length() == 0 ? new String[0] : rhs.split(",");
                    int[] arr = new int[nums.length];
                    for (int i = 0; i < nums.length; i++) {
                        arr[i] = Integer.parseInt(nums[i]);
                    }
                    deps.put(key, arr);
                }
            }
            set(ai, "splitDependencies", deps);
        }
    }

    static String componentSplitName(String className) {
        if (className == null || className.length() == 0) return null;
        String table = System.getenv("RAYDOLAUNCH_COMPONENT_SPLITS");
        if (table == null || table.length() == 0) return null;
        for (String entry : table.split(";")) {
            int eq = entry.lastIndexOf('=');
            if (eq <= 0) continue;
            if (entry.substring(0, eq).equals(className)) {
                String value = entry.substring(eq + 1);
                return value.length() == 0 ? null : value;
            }
        }
        return null;
    }

    /**
     * W47: the process launch `Configuration`, with the stock screen-layout
     * bits.
     *
     * `ResourcesManager.applyConfigurationToResourcesLocked` hands this object
     * to `AssetManager.nativeSetConfiguration`. Leaving `screenLayout` at its
     * default `0` leaves the resource size qualifier undefined, and
     * `ResTable_config::match` then accepts the `xlarge` variants:
     * `@dimen/dialog_min_width_minor` resolves to its `(xlarge)` 72% instead
     * of the default 95%. A `WRAP_CONTENT` AlertDialog therefore measures
     * 776 px instead of the stock 1024 px (940 px content after insets).
     *
     * The value is the host's WMS reference configuration
     * (`RAYDOLAUNCH_SCREEN_LAYOUT`); the fallback is the measured
     * `ldltr nrml long` for 411x842 dp. This is the framework's own
     * `Configuration.reduceScreenLayout` outcome, not a per-window rule.
     */
    /**
     * The panel the guest boots at: the Raydo reference device by default, or the
     * reference *phone* when the caller forwards its geometry
     * (`RAYDOLAUNCH_WIDTH/_PANEL_HEIGHT/_DENSITY/_STATUS_INSET/_NAV_INSET`).
     *
     * <p>The engine forwards those variables from `RAYDO_ART_*` so a verification
     * run can be compared pixel-for-pixel with a physical device at the same
     * density, insets and window size — the values the framework derives
     * (`Configuration.screenWidthDp`, `DisplayInfo.appWidth`, the window frame)
     * are computed from them rather than hardcoded, exactly as
     * `DisplayMetrics`/`Configuration` do on a device.
     */
    static int PANEL_W = envInt("RAYDOLAUNCH_WIDTH", 1080);
    static int PANEL_H = envInt("RAYDOLAUNCH_PANEL_HEIGHT", 2400);
    static int DENSITY_DPI = envInt("RAYDOLAUNCH_DENSITY", 420);
    static float sFontScale = envFloat("RAYDOLAUNCH_FONT_SCALE", 1.0f);
    /**
     * The display's nominal refresh rate, the same value `raydo-services`'
     * `DisplayInfo` serves (`60.000004` is what the API-34 emulator reports).
     * `Display.getRefreshRate()` is what the framework samples time against
     * (`AccessibilityService.calculateGestureSampleTimeMs`, `Choreographer`
     * frame math), so the guest must report a real rate, never `0`.
     */
    static final float REFRESH_RATE_HZ = 60.000004f;
    static int STATUS_INSET = envInt("RAYDOLAUNCH_STATUS_INSET", 128);
    static int NAV_INSET = envInt("RAYDOLAUNCH_NAV_INSET", 63);
    static int sUiMode = "dark".equalsIgnoreCase(env("RAYDOLAUNCH_THEME", "light"))
            ? (Configuration.UI_MODE_TYPE_NORMAL | Configuration.UI_MODE_NIGHT_YES)
            : (Configuration.UI_MODE_TYPE_NORMAL | Configuration.UI_MODE_NIGHT_NO);
    /** Live display locale (`wm set-locale`), normalized BCP-47. */
    static String sLocale = env("RAYDOLAUNCH_LOCALE", "en-US");
    /** Device pixels in the display's non-decor frame (`appWidth`/`appHeight`). */
    static int APP_W = PANEL_W;
    static int APP_H = PANEL_H - STATUS_INSET - NAV_INSET;

    static String env(String name, String fallback) {
        try {
            String v = System.getenv(name);
            if (v != null && v.trim().length() > 0) return v.trim();
        } catch (Throwable ignored) {
        }
        return fallback;
    }

    static int envInt(String name, int fallback) {
        try {
            String v = System.getenv(name);
            if (v != null && v.trim().length() > 0) return Integer.parseInt(v.trim());
        } catch (Throwable ignored) {
        }
        return fallback;
    }

    static float envFloat(String name, float fallback) {
        try {
            String v = System.getenv(name);
            if (v != null && v.trim().length() > 0) {
                float parsed = Float.parseFloat(v.trim());
                if (Float.isFinite(parsed) && parsed > 0.0f) return parsed;
            }
        } catch (Throwable ignored) {
        }
        return fallback;
    }

    /** dp for a device-pixel count at this density (framework rounding: px/density). */
    static int dp(int px) {
        return (int) Math.round(px * 160.0 / (double) DENSITY_DPI);
    }

    static String[] sAppAvailableLocales;
    static boolean sAppLocalesQueried;

    static android.content.res.Resources appResourcesForLocale(Object thread) {
        try {
            Object act = thread == null ? null : resumedActivity(thread);
            if (act != null) {
                Object r = act.getClass().getMethod("getResources").invoke(act);
                if (r instanceof android.content.res.Resources) {
                    return (android.content.res.Resources) r;
                }
            }
        } catch (Throwable ignored) {
        }
        try {
            Object app = thread == null ? null : get(thread, "mInitialApplication");
            if (app instanceof android.content.Context) {
                return ((android.content.Context) app).getResources();
            }
        } catch (Throwable ignored) {
        }
        return null;
    }

    static boolean isPseudoLocalesOnly(String[] locales) {
        if (locales == null) return true;
        try {
            java.lang.reflect.Method m = android.os.LocaleList.class
                    .getMethod("isPseudoLocalesOnly", String[].class);
            Object out = m.invoke(null, (Object) locales);
            if (out instanceof Boolean) return (Boolean) out;
        } catch (Throwable ignored) {
        }
        for (String tag : locales) {
            if (tag != null && !tag.isEmpty() && !"en-XA".equals(tag) && !"ar-XB".equals(tag)) {
                return false;
            }
        }
        return true;
    }

    static String[] appAvailableLocales(Object thread) {
        if (sAppLocalesQueried) return sAppAvailableLocales;
        android.content.res.Resources res = appResourcesForLocale(thread);
        if (res == null) return null;
        String[] available = null;
        try {
            java.lang.reflect.Method m = android.content.res.AssetManager.class
                    .getMethod("getNonSystemLocales");
            available = (String[]) m.invoke(res.getAssets());
        } catch (Throwable ignored) {
        }
        if (isPseudoLocalesOnly(available)) {
            try {
                java.lang.reflect.Method m = android.content.res.AssetManager.class
                        .getMethod("getLocales");
                available = (String[]) m.invoke(res.getAssets());
            } catch (Throwable ignored) {
                available = null;
            }
            if (isPseudoLocalesOnly(available)) available = null;
        }
        sAppAvailableLocales = available;
        sAppLocalesQueried = true;
        return available;
    }

    static String resolveLocaleTags(String tags, Object thread) {
        if (tags == null || tags.isEmpty()) return tags;
        try {
            android.os.LocaleList requested = android.os.LocaleList.forLanguageTags(tags);
            if (requested.isEmpty() || requested.size() == 1) return tags;
            String[] available = appAvailableLocales(thread);
            if (available == null) return tags;
            java.lang.reflect.Method match = android.os.LocaleList.class
                    .getMethod("getFirstMatchWithEnglishSupported", String[].class);
            Object best = match.invoke(requested, (Object) available);
            if (!(best instanceof java.util.Locale)) return tags;
            java.util.Locale bestLocale = (java.util.Locale) best;
            if (bestLocale.equals(requested.get(0))) return tags;
            java.util.Locale[] list = new java.util.Locale[requested.size() + 1];
            list[0] = bestLocale;
            for (int i = 0; i < requested.size(); i++) list[i + 1] = requested.get(i);
            return new android.os.LocaleList(list).toLanguageTags();
        } catch (Throwable ignored) {
            return tags;
        }
    }

    static boolean localeIsRtl(String tag) {
        if (tag == null || tag.isEmpty()) return false;
        String first = tag.split(",")[0].trim();
        if (first.isEmpty()) return false;
        String[] parts = first.split("-");
        String lang = parts[0].toLowerCase(java.util.Locale.ROOT);
        switch (lang) {
            case "ar":
            case "he":
            case "iw":
            case "fa":
            case "ur":
            case "ps":
            case "sd":
            case "ug":
            case "yi":
            case "ji":
            case "dv":
            case "ckb":
            case "arc":
            case "syr":
            case "nqo":
                return true;
            default:
                break;
        }
        for (int i = 1; i < parts.length; i++) {
            String p = parts[i];
            if (p.length() == 4 && p.matches("[A-Za-z]{4}")) {
                String script = p.toLowerCase(java.util.Locale.ROOT);
                switch (script) {
                    case "arab":
                    case "hebr":
                    case "thaa":
                    case "syrc":
                    case "nkoo":
                    case "adlm":
                    case "rohg":
                    case "mand":
                    case "samr":
                    case "mend":
                    case "yezi":
                    case "armi":
                    case "avst":
                    case "phnx":
                    case "phli":
                    case "phlp":
                    case "phlv":
                    case "prti":
                    case "sarb":
                    case "narb":
                    case "nabt":
                    case "hatr":
                    case "elym":
                    case "mani":
                    case "sogo":
                    case "sogd":
                    case "chrs":
                    case "orkh":
                    case "khar":
                    case "lydi":
                    case "cprt":
                    case "hung":
                        return true;
                    default:
                        return false;
                }
            }
        }
        return false;
    }

    /** `Configuration.screenLayout` size/long/layoutdir bits for a dp size. */
    static int screenLayoutForDp(int longDp, int shortDp, boolean rtl) {
        int size;
        if (longDp < 470) {
            size = 0x01;
        } else if (longDp >= 960 && shortDp >= 720) {
            size = 0x04;
        } else if (longDp >= 640 && shortDp >= 480) {
            size = 0x03;
        } else {
            size = 0x02;
        }
        boolean longEnough = longDp >= 470 && ((longDp * 3) / 5) >= (shortDp - 1);
        int longBits = longEnough ? 0x20 : 0x10;
        int dir = rtl ? 0x80 : 0x40;
        return dir | size | longBits;
    }

    /**
     * Populate display, app, and max bounds on a Configuration's
     * WindowConfiguration from the current panel size. The root display
     * configuration's app bounds are the non-decor frame
     * (DisplayPolicy.DecorInsets.Info.mNonDecorFrame), independent of the
     * window inset model.
     * Must not call rotatedConfiguration() (which calls displayConfiguration()).
     */
    static void applyDisplayBounds(Configuration cfg) {
        Object wc = get(cfg, "windowConfiguration");
        if (wc == null) {
            return;
        }
        android.graphics.Rect bounds = new android.graphics.Rect(0, 0, PANEL_W, PANEL_H);
        android.graphics.Rect app = new android.graphics.Rect(
                0, STATUS_INSET, PANEL_W, PANEL_H - NAV_INSET);
        try {
            wc.getClass().getMethod("setBounds", android.graphics.Rect.class).invoke(wc, bounds);
            wc.getClass().getMethod("setAppBounds", android.graphics.Rect.class).invoke(wc, app);
            wc.getClass().getMethod("setMaxBounds", android.graphics.Rect.class).invoke(wc, bounds);
            wc.getClass().getMethod("setDisplayRotation", int.class).invoke(wc, sRotation);
            wc.getClass().getMethod("setRotation", int.class).invoke(wc, sRotation);
        } catch (Throwable t) {
            System.out.println("RAYDOLAUNCH MARK display-window-configuration-failed " + unwrap(t));
        }
    }

    static Configuration displayConfiguration() {
        Configuration cfg = new Configuration();
        cfg.mcc = 310;
        cfg.mnc = 260;
        cfg.touchscreen = Configuration.TOUCHSCREEN_FINGER;
        cfg.keyboard = Configuration.KEYBOARD_QWERTY;
        cfg.keyboardHidden = Configuration.KEYBOARDHIDDEN_NO;
        cfg.hardKeyboardHidden = Configuration.HARDKEYBOARDHIDDEN_NO;
        cfg.navigation = Configuration.NAVIGATION_NONAV;
        cfg.navigationHidden = Configuration.NAVIGATIONHIDDEN_NO;
        cfg.fontWeightAdjustment = 0;
        cfg.densityDpi = DENSITY_DPI;
        int wDp = dp(PANEL_W);
        int hDp = dp(PANEL_H);
        cfg.screenWidthDp = wDp;
        cfg.screenHeightDp = hDp;
        cfg.smallestScreenWidthDp = Math.min(wDp, hDp);
        cfg.orientation = PANEL_W > PANEL_H
                ? Configuration.ORIENTATION_LANDSCAPE
                : Configuration.ORIENTATION_PORTRAIT;
        cfg.fontScale = sFontScale;
        sLocale = resolveLocaleTags(sLocale, sThread);
        int computed = screenLayoutForDp(Math.max(wDp, hDp), Math.min(wDp, hDp),
                localeIsRtl(sLocale));
        int layout = computed;
        String env = System.getenv("RAYDOLAUNCH_SCREEN_LAYOUT");
        if (env != null) {
            try {
                int base = Integer.decode(env.trim());
                layout = (base & ~0xc0) | (computed & 0xc0);
            } catch (NumberFormatException e) {
                System.out.println("RAYDOLAUNCH MARK bad-screen-layout " + env);
            }
        }
        cfg.screenLayout = layout;
        setFieldForce(Configuration.class, cfg, "compatScreenWidthDp", wDp);
        setFieldForce(Configuration.class, cfg, "compatScreenHeightDp", hDp);
        setFieldForce(Configuration.class, cfg, "compatSmallestScreenWidthDp",
                cfg.smallestScreenWidthDp);
        cfg.setLocales(android.os.LocaleList.forLanguageTags(sLocale));
        cfg.uiMode = sUiMode;
        applyDisplayBounds(cfg);
        return cfg;
    }

    static byte[] buildBindApplicationRequest() throws Throwable {
        ApplicationInfo ai = buildAppInfo();

        Object providerList = providerList(ai);

        Configuration cfg = displayConfiguration();

        Class<?> ci = Class.forName("android.content.res.CompatibilityInfo");
        Field df = ci.getDeclaredField("DEFAULT_COMPATIBILITY_INFO");
        df.setAccessible(true);
        Object compat = df.get(null);

        Bundle instrArgs;
        if (instrumented()) {
            instrArgs = metaBundle(System.getenv("RAYDOLAUNCH_INSTRUMENTATION_ARGS"));
        } else {
            instrArgs = new Bundle();
            instrArgs.putString("apk", sApk);
            instrArgs.putString("package", sPkg);
        }
        // AMS sends a real, non-null Bundle here; `handleSetCoreSettings` reads
        // keys unconditionally (an empty Bundle answers every key with null).
        Bundle coreSettings = new Bundle();
        Parcel p = Parcel.obtain();
        try {
            p.writeInterfaceToken("android.app.IApplicationThread");
            p.writeString(sPkg);                                   // packageName
            p.writeTypedObject(ai, 0);                             // ApplicationInfo
            p.writeString(sProcessName);                           // processName
            p.writeString(null);                                   // sdkSandbox volume
            p.writeTypedObject((android.os.Parcelable) providerList, 0); // ProviderInfoList
            // P4b: the real framework creates the Instrumentation. With a null
            // `instrumentationName`, `handleBindApplication` takes the else
            // branch: `mInstrumentation = new Instrumentation();
            // mInstrumentation.basicInit(this)`, then
            // `callApplicationOnCreate(app)`. Nothing in the APK or the guest
            // is involved, and no class loader seam is needed.
            p.writeTypedObject(instrumented()
                    ? android.content.ComponentName.unflattenFromString(sInstrumentation)
                    : null, 0);                                    // instrumentationName
            p.writeTypedObject(null, 0);                           // ProfilerInfo
            p.writeTypedObject(instrArgs, 0);                      // instrumentationArgs
            // The peer puts its own nodes here for an instrumented process:
            // `Parcel.marshall()` refuses a parcel with a real binder.
            if (instrumented()) sWatcherOffset = p.dataPosition();
            p.writeStrongBinder(null);                             // IInstrumentationWatcher
            if (instrumented()) sUiAutomationOffset = p.dataPosition();
            p.writeStrongBinder(null);                             // IUiAutomationConnection
            p.writeInt(0);                                         // debugMode
            p.writeInt(0);                                         // enableBinderTracking
            p.writeInt(0);                                         // trackAllocation
            p.writeInt(0);                                         // isRestrictedBackupMode
            p.writeInt(0);                                         // persistent
            p.writeTypedObject(cfg, 0);                            // Configuration
            p.writeTypedObject((android.os.Parcelable) compat, 0);      // CompatibilityInfo
            p.writeInt(0);                                         // services Map (empty)
            p.writeTypedObject(coreSettings, 0);                   // coreSettings
            p.writeString("raydo");                                 // buildSerial
            p.writeTypedObject(null, 0);                           // AutofillOptions
            p.writeTypedObject(null, 0);                           // ContentCaptureOptions
            p.writeLongArray(DISABLED_COMPAT_CHANGES);
            p.writeTypedObject(null, 0);                           // SharedMemory
            p.writeLong(0);                                        // startRequestedElapsed
            p.writeLong(0);                                        // startRequestedUptime
            byte[] raw = p.marshall();
            System.out.println("RAYDOLAUNCH MARK bind-request-marshalled appInfo=("
                    + ai.packageName + " sourceDir=" + ai.sourceDir + " uid=" + ai.uid + ") bytes="
                    + raw.length);
            return raw;
        } finally {
            p.recycle();
        }
    }

    /**
     * K3c: the app's own manifest-declared content providers, in the shape
     * {@code ActivityThread.handleBindApplication} consumes.
     *
     * <p>A real device's AMS fills {@code BindApplicationData.providers} from
     * {@code generateApplicationProvidersLocked} — every {@code <provider>} of
     * the package whose {@code android:process} resolves to this process. The
     * framework then runs {@code installContentProviders}: for each entry it
     * instantiates the class through {@code AppComponentFactory},
     * {@code attachInfo} (which runs {@code ContentProvider.onCreate}) and
     * reports the holder back through
     * {@code IActivityManager.publishContentProviders}. That is the stock order:
     * providers come up <em>after</em> {@code Application.attachBaseContext} and
     * <em>before</em> {@code Application.onCreate}, and nothing here calls a
     * provider by hand.
     *
     * <p>Before K3c this returned an empty list, so androidx.startup and
     * WorkManager's {@code InitializationProvider} never existed and
     * {@code ProcessLifecycleInitializer} could not be initialized lazily
     * (io.element.android.x, K2 §6).
     *
     * <p>The spec is host-parsed from the APK's AndroidManifest.xml
     * ({@code raydo-services::pms::PmsState}, the same model PMS answers
     * {@code getProviderInfo} from): one record per provider, newline
     * separated, fields {@code class|authorities|permission|exported|grantUri}.
     * The host
     * already dropped providers whose {@code android:process} is not this
     * process, exactly as {@code AMS.generateApplicationProvidersLocked} does.
     * Nothing is invented: a provider the manifest does not declare cannot
     * appear here.
     */
    static Object providerList(ApplicationInfo ai) throws Throwable {
        java.util.List<android.content.pm.ProviderInfo> list =
                new java.util.ArrayList<android.content.pm.ProviderInfo>();
        // AOSP's `queryContentProviders` uses `STOCK_PM_FLAGS` without
        // `GET_META_DATA`, so every provider's nested `ApplicationInfo.metaData`
        // is null. Copying the full bind `ApplicationInfo` would repeat the
        // application's meta-data inside each ProviderInfo and overflow the
        // `publishContentProviders` binder transaction (1 MB).
        ApplicationInfo providerAi = new ApplicationInfo(ai);
        providerAi.metaData = null;
        String spec = System.getenv("RAYDOLAUNCH_PROVIDERS");
        if (spec != null && spec.length() > 0) {
            for (String rec : spec.split("\n")) {
                if (rec.length() == 0) continue;
                String[] f = rec.split("\\|", -1);
                if (f.length < 4) continue;
                android.content.pm.ProviderInfo pi = new android.content.pm.ProviderInfo();
                pi.name = f[0];
                pi.packageName = sPkg;
                pi.authority = f[1];
                pi.readPermission = f[2].length() == 0 ? null : f[2];
                pi.writePermission = f[2].length() == 0 ? null : f[2];
                pi.exported = "1".equals(f[3]);
                pi.grantUriPermissions = f.length > 4 && "1".equals(f[4]);
                pi.processName = sProcessName;
                pi.splitName = componentSplitName(pi.name);
                pi.applicationInfo = providerAi;
                pi.enabled = true;
                int initOrder = 0;
                if (f.length > 6 && f[6].length() > 0) {
                    try {
                        initOrder = Integer.parseInt(f[6]);
                    } catch (NumberFormatException ignored) {
                        initOrder = 0;
                    }
                }
                pi.initOrder = initOrder;
                pi.isSyncable = false;
                pi.multiprocess = false;
                // K3d: the provider's own `<meta-data>`, host-parsed from the
                // APK's manifest by the same `PackageParser` model PMS answers
                // `getProviderInfo`/`resolveContentProvider` from. Empty when
                // the manifest declares none: the provider still has a
                // metadata map, it is just empty.
                pi.metaData = f.length > 5
                        ? metaBundle(f[5])
                        : new android.os.Bundle();
                list.add(pi);
            }
        }
        // Android installs ContentProviders in descending `initOrder` order
        // (preserving manifest declaration order on ties — `Collections.sort`
        // is guaranteed stable).
        java.util.Collections.sort(list,
                new java.util.Comparator<android.content.pm.ProviderInfo>() {
                    @Override
                    public int compare(
                            android.content.pm.ProviderInfo a,
                            android.content.pm.ProviderInfo b) {
                        return Integer.compare(b.initOrder, a.initOrder);
                    }
                });
        System.out.println("RAYDOLAUNCH MARK providers count=" + list.size());
        System.out.flush();
        Class<?> cls = Class.forName("android.content.pm.ProviderInfoList");
        Method fromList = cls.getMethod("fromList", java.util.List.class);
        return fromList.invoke(null, list);
    }

    /**
     * K3d: decode the host's `<meta-data>` field encoding
     * (`name=type+value` entries joined with `;`, `|`, `;`, `=` and newlines
     * escaped as `\|`, `\s`, `\e`, `\n`, and backslash as `\\`).
     *
     * <p>The value types are the four `Bundle` types
     * `PackageParser.parseMetaData` stores: `putString` (`s`), `putInt` (`i`,
     * which is also how an `android:resource` reference id is stored),
     * `putBoolean` (`b`) and `putFloat` (`f`). No other type reaches a bundle
     * on a device either.
     */
    static android.os.Bundle metaBundle(String spec) {
        android.os.Bundle bundle = new android.os.Bundle();
        if (spec == null || spec.length() == 0) return bundle;
        for (String entry : spec.split(";", -1)) {
            if (entry.length() == 0) continue;
            int eq = entry.indexOf('=');
            if (eq <= 0 || eq + 2 > entry.length()) continue;
            String key = metaUnescape(entry.substring(0, eq));
            char kind = entry.charAt(eq + 1);
            String raw = metaUnescape(entry.substring(eq + 2));
            try {
                switch (kind) {
                    case 's': bundle.putString(key, raw); break;
                    case 'i': bundle.putInt(key, Integer.parseInt(raw)); break;
                    case 'b': bundle.putBoolean(key, "1".equals(raw)); break;
                    case 'f': bundle.putFloat(key, Float.parseFloat(raw)); break;
                    default:
                        System.out.println("RAYDOLAUNCH WARN meta-data type " + kind
                                + " is not a Bundle type; dropped (" + key + ")");
                }
            } catch (NumberFormatException e) {
                System.out.println("RAYDOLAUNCH WARN meta-data value for " + key
                        + " is not a " + kind + ": " + raw);
            }
        }
        return bundle;
    }

    static String metaUnescape(String text) {
        StringBuilder out = new StringBuilder(text.length());
        for (int i = 0; i < text.length(); i++) {
            char c = text.charAt(i);
            if (c != '\\' || i + 1 >= text.length()) {
                out.append(c);
                continue;
            }
            char n = text.charAt(++i);
            switch (n) {
                case 'p': out.append('|'); break;
                case 's': out.append(';'); break;
                case 'e': out.append('='); break;
                case 'n': out.append('\n'); break;
                default: out.append(n); break;
            }
        }
        return out.toString();
    }

    // ------------------------------------------------------ conformance probe

    /**
     * Diagnostic (`RAYDOLAUNCH_PROBE=1`): have the framework marshal a real
     * {@code DisplayInfo} with the launch display values and print the bytes,
     * then read them back with the framework's own CREATOR. The peer's
     * {@code IDisplayManager.getDisplayInfo} reply must decode with the same
     * reader; a mismatch here is a parcel-codec bug, not a framework one.
     */
    static void probeDisplayInfoParcel() {
        try {
            Class<?> cls = Class.forName("android.view.DisplayInfo");
            Object info = cls.getDeclaredConstructor().newInstance();
            for (String[] kv : new String[][]{
                    {"displayId", "0"}, {"logicalWidth", Integer.toString(PANEL_W)},
                    {"logicalHeight", Integer.toString(PANEL_H)}, {"appWidth", Integer.toString(APP_W)},
                    {"appHeight", Integer.toString(APP_H)}, {"name", "Built-in Screen"},
                    {"flags", "0"}, {"type", "0"},
                    {"rotation", "0"}, {"modeId", "0"},
                    {"logicalDensityDpi", Integer.toString(DENSITY_DPI)}, {"state", "2"},
                    {"colorMode", "0"}, {"installOrientation", "0"}}) {
                String f = kv[0];
                java.lang.reflect.Field fd = cls.getField(f);
                if (fd.getType() == int.class) fd.setInt(info, Integer.parseInt(kv[1]));
                else if (fd.getType() == float.class) fd.setFloat(info, Float.parseFloat(kv[1]));
                else if (fd.getType() == String.class) fd.set(info, kv[1]);
            }
            // Sentinel map: every public int field gets a unique value so the
            // marshalled offsets identify the framework's field order.
            StringBuilder map = new StringBuilder();
            int sentinel = 1001;
            for (java.lang.reflect.Field fd : cls.getFields()) {
                if (fd.getType() != int.class) continue;
                if (java.lang.reflect.Modifier.isStatic(fd.getModifiers())) continue;
                fd.setInt(info, sentinel);
                map.append(' ').append(fd.getName()).append('=').append(sentinel);
                sentinel++;
            }
            System.out.println("RAYDOLAUNCH PROBE displayinfo-sentinels" + map);
            Parcel p = Parcel.obtain();
            ((android.os.Parcelable) info).writeToParcel(p, 0);
            byte[] raw = p.marshall();
            p.setDataPosition(0);
            StringBuilder hex = new StringBuilder();
            for (byte b : raw) hex.append(String.format("%02x", b));
            System.out.println("RAYDOLAUNCH PROBE displayinfo-write len=" + raw.length + " hex=" + hex);
            android.os.Parcelable back = cls.getField("CREATOR").get(null) instanceof android.os.Parcelable.Creator
                    ? (android.os.Parcelable) ((android.os.Parcelable.Creator<?>) cls.getField("CREATOR").get(null)).createFromParcel(p)
                    : null;
            System.out.println("RAYDOLAUNCH PROBE displayinfo-read-back ok=" + (back != null)
                    + " w=" + cls.getField("logicalWidth").getInt(back));
            p.recycle();
        } catch (Throwable t) {
            System.out.println("RAYDOLAUNCH PROBE displayinfo failed " + t);
        }
    }

    /**
     * Replies for `getDisplayInfo` / `getInstrumentationInfo(AsUser)`, marshalled
     * by the framework's own `writeToParcel`. Both parcels are complete AIDL
     * replies: the exception header (`0`) then `writeTypedObject`.
     *
     * <p>Why the framework writes them: `raydo-services`' DisplayInfo codec still
     * describes a pre-API-34 layout (the real writer has two `writeParcelable`s,
     * the supported-mode array, address/deviceProductInfo, uid/model, …), and
     * its PackageManager deliberately does not serve `<instrumentation>`. The
     * bytes come from the framework classes, as system_server does; the values
     * are the display Raydo serves and the instrumentation component this launch
     * harness declares (the same one the bind request names).
     */
    static byte[] buildDisplayInfoReply() throws Throwable {
        Class<?> cls = Class.forName("android.view.DisplayInfo");
        Object info = cls.getDeclaredConstructor().newInstance();
        setField(cls, info, "displayId", 0);
        setField(cls, info, "logicalWidth", PANEL_W);
        setField(cls, info, "logicalHeight", PANEL_H);
        setField(cls, info, "appWidth", APP_W);
        setField(cls, info, "appHeight", APP_H);
        setField(cls, info, "smallestNominalAppWidth", APP_W);
        setField(cls, info, "smallestNominalAppHeight", APP_H);
        setField(cls, info, "largestNominalAppWidth", APP_W);
        setField(cls, info, "largestNominalAppHeight", APP_H);
        setField(cls, info, "name", "Built-in Screen");
        setField(cls, info, "flags", 0);
        setField(cls, info, "type", 1);
        setField(cls, info, "rotation", sRotation);
        setField(cls, info, "modeId", 1);
        setField(cls, info, "defaultModeId", 1);
        // MPROC7: a real display always lists its modes. Without this array the
        // framework's `DisplayInfo.findMode()` throws `IllegalStateException:
        // Unable to locate mode id=1,supportedModes=[]` as soon as something
        // initialises hardware rendering (`HardwareRenderer.ProcessInitializer
        // .initDisplayInfo` from `ViewRootImpl.setView`) — which is exactly
        // what an activity with `ActivityInfo.FLAG_HARDWARE_ACCELERATED` does.
        Class<?> modeCls = Class.forName("android.view.Display$Mode");
        java.lang.reflect.Constructor<?> modeCtor = modeCls.getDeclaredConstructor(
                int.class, int.class, int.class, float.class);
        modeCtor.setAccessible(true);
        // MERGEMPROC: the Mode carries the display's **real** refresh rate, not a
        // rounded 60.0. `DisplayInfo.getRefreshRate()` answers from this mode
        // (`supportedModes[0].getRefreshRate()`), and an accessibility service
        // samples `dispatchGesture` against it — a 60.0 here made the app report
        // `refresh_rate=60.0` where the framework's own constant is 60.000004.
        int modeW = sBasePanelW > 0 ? sBasePanelW : PANEL_W;
        int modeH = sBasePanelH > 0 ? sBasePanelH : PANEL_H;
        Object mode = modeCtor.newInstance(1, modeW, modeH, REFRESH_RATE_HZ);
        Object modes = java.lang.reflect.Array.newInstance(modeCls, 1);
        java.lang.reflect.Array.set(modes, 0, mode);
        setField(cls, info, "supportedModes", modes);
        setField(cls, info, "logicalDensityDpi", DENSITY_DPI);
        setField(cls, info, "physicalXDpi", (float) DENSITY_DPI);
        setField(cls, info, "physicalYDpi", (float) DENSITY_DPI);
        setField(cls, info, "state", 2);
        setField(cls, info, "committedState", 2);
        setField(cls, info, "colorMode", 0);
        setField(cls, info, "installOrientation", 0);
        setField(cls, info, "renderFrameRate", REFRESH_RATE_HZ);
        setField(cls, info, "refreshRate", REFRESH_RATE_HZ);
        // `DisplayInfo.getRefreshRate()` (the image's own bytecode) reads
        // `refreshRateOverride > 0 ? it : (supportedModes.length == 0 ? 0 :
        // getMode().getRefreshRate())`, so the one mode above is also what makes
        // a non-zero rate available: with an EMPTY `supportedModes` every app
        // read `0 Hz`, and `AccessibilityService.calculateGestureSampleTimeMs`
        // turned that into `(int)(1000 / 0.0f) == Integer.MAX_VALUE` — a gesture
        // then had only its key-point steps (press and release, no `MOVE`s), so
        // a swipe never scrolled anything. A real display always carries the
        // mode it is driving.
        setField(cls, info, "refreshRateOverride", 0.0f);
        Parcel p = Parcel.obtain();
        try {
            p.writeInt(0); // AIDL reply: no exception
            p.writeTypedObject((android.os.Parcelable) info, 0);
            return p.marshall();
        } finally {
            p.recycle();
        }
    }

    // ------------------------------------------- the AMS step: ClientTransaction

    /**
     * The `ActivityInfo` a real `ActivityRecord` carries for this launch. The
     * values come from the APK's manifest (name, targetSdk) or are the platform
     * defaults `ActivityThread` itself would use for an unset field.
     */
    static Object buildActivityInfo(ApplicationInfo appInfo) throws Throwable {
        return buildActivityInfoNamed(appInfo, sActivity);
    }

    /**
     * W38: the `ActivityInfo` for one class of the launched package, so the
     * second-Activity launch transaction carries the target's own name instead
     * of the launcher entry's. Fields the manifest would supply for the target
     * (theme, label, launchMode) keep the platform defaults the launcher already
     * uses when the manifest does not set them.
     */
    static int activityConfigChanges(String activity, boolean launcherEntry) {
        String table = System.getenv("RAYDOLAUNCH_ACTIVITY_CONFIG_CHANGES");
        if (table != null) {
            for (String entry : table.split(",")) {
                int eq = entry.lastIndexOf('=');
                if (eq <= 0 || !entry.substring(0, eq).equals(activity)) continue;
                try {
                    return Integer.parseInt(entry.substring(eq + 1));
                } catch (NumberFormatException bad) {
                    break;
                }
            }
        }
        if (launcherEntry) return (int) envLong("RAYDOLAUNCH_CONFIG_CHANGES", 0);
        return android.content.pm.ActivityInfo.CONFIG_MCC | android.content.pm.ActivityInfo.CONFIG_MNC;
    }

    /**
     * The declared per-activity `android:windowSoftInputMode` from the manifest
     * table (`RAYDOLAUNCH_ACTIVITY_SOFT_INPUT_MODES`), falling back to the
     * launcher entry's own value and then to the platform default 0.
     */
    static int activitySoftInputMode(String activity, boolean launcherEntry) {
        String table = System.getenv("RAYDOLAUNCH_ACTIVITY_SOFT_INPUT_MODES");
        if (table != null) {
            for (String entry : table.split(",")) {
                int eq = entry.lastIndexOf('=');
                if (eq <= 0 || !entry.substring(0, eq).equals(activity)) continue;
                try {
                    return Integer.parseInt(entry.substring(eq + 1));
                } catch (NumberFormatException bad) {
                    break;
                }
            }
        }
        if (launcherEntry) return (int) envLong("RAYDOLAUNCH_SOFT_INPUT_MODE", 0);
        return 0;
    }

    /**
     * T2: the declared per-activity `android:theme` resource id from the
     * manifest table (`RAYDOLAUNCH_ACTIVITY_THEMES`). A missing entry or a
     * declared `0` lets `ActivityInfo.getThemeResource()` fall back to
     * `ApplicationInfo.theme`; `ApplicationInfo` itself stays unchanged.
     */
    static int activityTheme(String activity, boolean launcherEntry) {
        String table = System.getenv("RAYDOLAUNCH_ACTIVITY_THEMES");
        if (table != null && !table.isEmpty()) {
            for (String entry : table.split(",")) {
                int eq = entry.lastIndexOf('=');
                if (eq <= 0 || !entry.substring(0, eq).equals(activity)) continue;
                try {
                    return Integer.parseInt(entry.substring(eq + 1));
                } catch (NumberFormatException bad) {
                    break;
                }
            }
        }
        if (sAppBase != null && activity != null && !activity.isEmpty()) {
            try {
                android.content.pm.ActivityInfo pmInfo = sAppBase.getPackageManager()
                        .getActivityInfo(new android.content.ComponentName(sPkg, activity), 0);
                if (pmInfo != null) return pmInfo.theme;
            } catch (Throwable ignored) {
            }
        }
        return launcherEntry ? sAppTheme : 0;
    }

    static Object buildActivityInfoNamed(ApplicationInfo appInfo, String activity) throws Throwable {
        Class<?> cls = Class.forName("android.content.pm.ActivityInfo");
        Object ai = cls.getDeclaredConstructor().newInstance();
        setFieldForce(cls, ai, "applicationInfo", appInfo);
        setFieldForce(cls, ai, "name", activity);
        String splitName = componentSplitName(activity);
        if (splitName != null) {
            setFieldForce(cls, ai, "splitName", splitName);
        }
        setFieldForce(cls, ai, "packageName", sPkg);
        setFieldForce(cls, ai, "taskAffinity", sPkg);
        boolean first = activity.equals(sActivity);
        String targetActivity = first && !sTargetActivity.isEmpty() ? sTargetActivity : null;
        android.content.pm.ActivityInfo pmInfo = null;
        if (sAppBase != null) {
            try {
                pmInfo = sAppBase.getPackageManager()
                        .getActivityInfo(new ComponentName(sPkg, activity), 0);
            } catch (Throwable ignored) {
            }
        }
        if (!first && pmInfo != null && pmInfo.targetActivity != null
                && !pmInfo.targetActivity.isEmpty()) {
            targetActivity = pmInfo.targetActivity;
        }
        setFieldForce(cls, ai, "targetActivity", targetActivity);
        setFieldForce(cls, ai, "permission", pmInfo != null ? pmInfo.permission : null);
        setFieldForce(cls, ai, "launchMode", 0);
        setFieldForce(cls, ai, "theme", activityTheme(activity, first));
        // W24: the activity's own `android:label` (unset when the manifest has
        // none, so `loadLabel` falls through to the application label exactly
        // as stock `ActivityInfo.loadLabel` does).
        setFieldForce(cls, ai, "labelRes", sActivityLabelRes);
        setFieldForce(cls, ai, "nonLocalizedLabel",
                sActivityLabelText.isEmpty() ? null : sActivityLabelText);
        setFieldForce(cls, ai, "flags", 0);          // no FLAG_HARDWARE_ACCELERATED
        setFieldForce(cls, ai, "screenOrientation", -1);
        // ROT2: the manifest's `android:configChanges` bitmask (resolved by
        // `raydo_services::manifest_resolve`, forced MCC/MNC included), not 0:
        // `ActivityRecord.getRealConfigChanged()` compares exactly this field
        // when a display rotation has to decide re-create vs
        // `onConfigurationChanged`.
        setFieldForce(cls, ai, "configChanges", activityConfigChanges(activity, first));
        setFieldForce(cls, ai, "softInputMode", activitySoftInputMode(activity, first));
        setFieldForce(cls, ai, "uiOptions", 0);
        setFieldForce(cls, ai, "exported", pmInfo != null ? pmInfo.exported : true);
        setFieldForce(cls, ai, "enabled", true);
        return ai;
    }

    /**
     * Marshal `IApplicationThread.scheduleTransaction(ClientTransaction)` the way
     * AMS does: one `ClientTransaction` holding the `LaunchActivityItem` (a
     * callback) and the `ResumeActivityItem` (the final lifecycle state),
     * written by the framework's own `writeToParcel`. Only the transport is
     * Raydo's.
     *
     * <p>Every framework type on this path is `@hide`
     * (`android.app.servertransaction.*`), so it is reached by reflection — the
     * same way `ActivityThread`'s private members already are. The item
     * factories are called with arguments matched to the **image's** parameter
     * list (read from the method at runtime), not to a source tree: this image
     * is API 34 (`UE1A.230829.050`), whose `LaunchActivityItem.obtain` predates
     * the `android-14.0.0_r75` shape (no `ActivityWindowInfo`, no
     * `SceneTransitionInfo`, `ActivityOptions` instead, token carried by the
     * `ClientTransaction` itself).
     */
    static byte[] buildScheduleTransactionRequest(IBinder appThread, IBinder token, Object app)
            throws Throwable {
        Object client = iatClient(appThread);
        Object tx = buildLaunchTransaction(client, token, app, sActivity);
        Parcel p = Parcel.obtain();
        try {
            p.writeInterfaceToken("android.app.IApplicationThread");
            p.writeTypedObject((android.os.Parcelable) tx, 0);
            System.out.println("RAYDOLAUNCH MARK transaction-marshalled items=launch+resume activity="
                    + sActivity + " bytes=" + p.dataSize());
            return p.marshall();
        } finally {
            p.recycle();
        }
    }

    /** The real `IApplicationThread` interface object for the local app thread. */
    static Object iatClient(IBinder appThread) throws Throwable {
        Class<?> stub = Class.forName("android.app.IApplicationThread$Stub");
        return stub.getMethod("asInterface", IBinder.class).invoke(null, appThread);
    }

    /**
     * Deliver one stock `ClientTransaction` to the app thread through the real
     * `IApplicationThread.scheduleTransaction` on the local binder. No parcel is
     * built: binders (the activity token) travel as objects, and the framework's
     * own `TransactionExecutor` runs the items on the main thread.
     */
    static void scheduleLocal(Object tx) throws Throwable {
        Class<?> iatCls = Class.forName("android.app.IApplicationThread");
        Class<?> ctxCls = Class.forName("android.app.servertransaction.ClientTransaction");
        java.lang.reflect.Method m = iatCls.getMethod("scheduleTransaction", ctxCls);
        m.setAccessible(true);
        m.invoke(sClient, tx);
    }

    /** The current and override `Configuration` a launch item carries. */
    static Configuration[] currentAndOverrideConfig(Object app) throws Throwable {
        Configuration base = displayConfiguration();
        Configuration curConfig = new Configuration(base);
        try {
            android.content.Context baseCtx = (android.content.Context) get(app, "mBase");
            if (baseCtx != null) curConfig = new Configuration(baseCtx.getResources().getConfiguration());
        } catch (Throwable t) {
            System.out.println("RAYDOLAUNCH MARK cur-config-fallback " + t);
        }
        Configuration override = new Configuration();
        // An empty delta is not a zeroed Configuration: `Configuration.updateFrom`
        // only applies set fields, so an empty one is a no-op overlay.
        override.setTo(new Configuration());
        return new Configuration[]{curConfig, override};
    }

    /**
     * LAUNCHEXTRAS: the host-built launch `Intent`, unmarshalled through the
     * framework's own `Intent.CREATOR`.
     *
     * <p>ADR-0029 amendment: the host builds launch transactions. The caller's
     * `intent_action`, `data` and typed extras are written by the host's
     * `Intent.writeToParcel` encoder (byte-compared with real Java) and delivered
     * here as hex; this method only unmarshals them. `null` when the caller
     * declared nothing, in which case the guest builds the stock
     * ACTION_MAIN/CATEGORY_LAUNCHER Intent exactly as before.
     */
    static android.content.Intent hostLaunchIntent() throws Throwable {
        String hex = System.getenv("RAYDOLAUNCH_INTENT_BYTES");
        if (hex == null || hex.isEmpty()) return null;
        int n = hex.length() / 2;
        byte[] bytes = new byte[n];
        for (int i = 0; i < n; i++) {
            bytes[i] = (byte) Integer.parseInt(hex.substring(i * 2, i * 2 + 2), 16);
        }
        Parcel p = Parcel.obtain();
        try {
            p.unmarshall(bytes, 0, bytes.length);
            p.setDataPosition(0);
            android.content.Intent intent =
                    android.content.Intent.CREATOR.createFromParcel(p);
            System.out.println("RAYDOLAUNCH MARK launch-intent-unmarshalled action="
                    + intent.getAction() + " data=" + intent.getDataString()
                    + " component=" + intent.getComponent()
                    + " extras=" + intent.getExtras() + " bytes=" + bytes.length);
            System.out.flush();
            return intent;
        } finally {
            p.recycle();
        }
    }

    /**
     * The `ClientTransaction` a launch carries: the framework's
     * `LaunchActivityItem` callback plus the `ResumeActivityItem` lifecycle
     * request, keyed on `token` — the same shape `LaunchMain.watch` delivered
     * for the first Activity and `startActivity` now delivers for the next one.
     */
    static Object buildLaunchTransaction(Object client, IBinder token, Object app, String activity)
            throws Throwable {
        ApplicationInfo appInfo = buildAppInfo();
        Object activityInfo = buildActivityInfoNamed(appInfo, activity);
        Configuration[] cfg = currentAndOverrideConfig(app);

        android.content.Intent intent = hostLaunchIntent();
        if (intent == null) {
            intent = new android.content.Intent(android.content.Intent.ACTION_MAIN);
            intent.addCategory(android.content.Intent.CATEGORY_LAUNCHER);
            intent.setComponent(new ComponentName(sPkg, activity));
            intent.setFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK);
        }
        return buildLaunchTransactionForIntent(client, token, app, intent, activityInfo, cfg);
    }

    static Object buildLaunchTransactionForIntent(Object client, IBinder token, Object app,
            android.content.Intent intent, Object activityInfo, Configuration[] cfg) throws Throwable {
        Class<?> ctxCls = Class.forName("android.app.servertransaction.ClientTransaction");
        Class<?> iatCls = Class.forName("android.app.IApplicationThread");
        Class<?> launchCls = Class.forName("android.app.servertransaction.LaunchActivityItem");
        Class<?> resumeCls = Class.forName("android.app.servertransaction.ResumeActivityItem");

        Object tx = ctxCls.getMethod("obtain", iatCls, IBinder.class).invoke(null, client, token);
        Object launchItem = obtainItem(launchCls, intent, activityInfo, cfg[0], cfg[1]);
        Object resumeItem = obtainResume(resumeCls);
        // This image's `ClientTransaction` has no public `addTransactionItem`:
        // the items live in the two private fields the executor reads
        // (`mActivityCallbacks`, `mLifecycleStateRequest`), exactly as
        // `addCallback`/`setLifecycleStateRequest` fill them in system_server.
        java.util.ArrayList<Object> callbacks = new java.util.ArrayList<Object>();
        callbacks.add(launchItem);
        setPrivateField(ctxCls, tx, "mActivityCallbacks", callbacks);
        setPrivateField(ctxCls, tx, "mLifecycleStateRequest", resumeItem);
        setPrivateFieldIfPresent(ctxCls, tx, "mTransactionItems", callbacks);
        System.out.println("RAYDOLAUNCH MARK transaction-items launch=" + launchItem.getClass().getName()
                + " resume=" + resumeItem.getClass().getName());
        return tx;
    }

    /** The `ClientTransaction` that carries only a lifecycle-state request. */
    static Object lifecycleTransaction(IBinder token, Object lifecycleItem) throws Throwable {
        Class<?> ctxCls = Class.forName("android.app.servertransaction.ClientTransaction");
        Class<?> iatCls = Class.forName("android.app.IApplicationThread");
        Object tx = ctxCls.getMethod("obtain", iatCls, IBinder.class).invoke(null, sClient, token);
        setPrivateField(ctxCls, tx, "mActivityCallbacks", new java.util.ArrayList<Object>());
        setPrivateField(ctxCls, tx, "mLifecycleStateRequest", lifecycleItem);
        setPrivateFieldIfPresent(ctxCls, tx, "mTransactionItems", new java.util.ArrayList<Object>());
        return tx;
    }

    /**
     * Call one lifecycle item's own `obtain(...)` for this image's parameter
     * list: booleans in order from `booleans`, ints `0`, everything else null
     * (the same runtime-shaped matching `obtainItem` uses). The shape is logged
     * so a future image's change is a marker, not a silent wrong transition.
     */
    static Object obtainPrimitiveItem(Class<?> cls, boolean[] booleans) throws Throwable {
        java.lang.reflect.Method chosen = null;
        for (java.lang.reflect.Method m : cls.getDeclaredMethods()) {
            if (!m.getName().equals("obtain")) continue;
            Class<?>[] types = m.getParameterTypes();
            boolean primitivesOnly = types.length > 0;
            for (Class<?> t : types) {
                if (t != boolean.class && t != int.class) primitivesOnly = false;
            }
            if (!primitivesOnly) continue;
            if (chosen == null || types.length > chosen.getParameterCount()) chosen = m;
        }
        if (chosen == null) {
            for (java.lang.reflect.Method m : cls.getDeclaredMethods()) {
                if (m.getName().equals("obtain") && m.getParameterCount() == 0) {
                    chosen = m;
                    break;
                }
            }
        }
        if (chosen == null) {
            throw new NoSuchMethodException(cls.getName() + ".obtain(primitives)");
        }
        Class<?>[] types = chosen.getParameterTypes();
        chosen.setAccessible(true);
        Object[] args = new Object[types.length];
        int bi = 0;
        StringBuilder shape = new StringBuilder();
        for (int i = 0; i < types.length; i++) {
            if (types[i] == boolean.class) {
                args[i] = booleans[Math.min(bi++, booleans.length - 1)];
            } else if (types[i] == int.class) {
                args[i] = 0;
            }
            shape.append(' ').append(i).append(':').append(types[i].getSimpleName());
        }
        System.out.println("RAYDOLAUNCH MARK obtain-shape " + cls.getSimpleName() + shape);
        try {
            return chosen.invoke(null, args);
        } catch (java.lang.reflect.InvocationTargetException e) {
            throw e.getCause() != null ? e.getCause() : e;
        }
    }

    /**
     * Ask the peer for a host-owned activity token (strong binder). The
     * framework then treats the token as remote, so `recreate()` schedules the
     * local relaunch instead of ignoring a local `Binder` token.
     */
    static IBinder mintHostActivityToken() throws Throwable {
        return mintHostActivityTokenInfo().token;
    }

    static final class MintedToken {
        final IBinder token;
        final boolean autoEnteringPip;

        MintedToken(IBinder token, boolean autoEnteringPip) {
            this.token = token;
            this.autoEnteringPip = autoEnteringPip;
        }
    }

    static MintedToken mintHostActivityTokenInfo() throws Throwable {
        Class<?> sm = Class.forName("android.os.ServiceManager");
        Method get = sm.getDeclaredMethod("getService", String.class);
        get.setAccessible(true);
        IBinder launch = (IBinder) get.invoke(null, "raydo.launch");
        if (launch == null) throw new IllegalStateException("raydo.launch binder is null");
        Parcel data = Parcel.obtain();
        Parcel reply = Parcel.obtain();
        try {
            data.writeInterfaceToken("dev.acos.art.ILaunch");
            if (!launch.transact(4, data, reply, 0)) {
                throw new IllegalStateException("raydo.launch mint transact returned false");
            }
            reply.readException();
            IBinder token = reply.readStrongBinder();
            if (token == null) throw new IllegalStateException("raydo.launch mint returned null");
            boolean autoEnteringPip = reply.readBoolean();
            return new MintedToken(token, autoEnteringPip);
        } finally {
            data.recycle();
            reply.recycle();
        }
    }

    /**
     * Mirror `ActivityRecord` and `ActivityStarter.adjustLaunchFlagsToDocumentMode`
     * for a locally launched Activity: add the manifest `excludeFromRecents`
     * flag, the manifest `documentLaunchMode` flags, and the `NEW_TASK` flag of a
     * `singleTask` or `singleInstance` start.
     */
    static void applyManifestLaunchFlags(android.content.Intent intent,
            android.content.ComponentName target, boolean hasResultTo) {
        if (sAppBase == null || target == null || !sPkg.equals(target.getPackageName())) {
            return;
        }
        try {
            android.content.pm.ActivityInfo ai =
                    sAppBase.getPackageManager().getActivityInfo(target, 0);
            int flags = intent.getFlags();
            if ((ai.flags & 0x0000_0020) != 0) {
                flags |= 0x0080_0000;
            }
            int documentMode = ai.documentLaunchMode;
            if ((flags & 0x0008_0000) != 0 && (ai.launchMode == 2 || ai.launchMode == 3)) {
                flags &= ~(0x0008_0000 | 0x0800_0000);
            } else if (documentMode == 1 || documentMode == 2) {
                flags |= 0x0008_0000;
            } else if (documentMode == 3) {
                flags &= ~(0x0008_0000 | 0x0800_0000);
            }
            if (((flags & 0x0008_0000) != 0 && !hasResultTo)
                    || ai.launchMode == 2 || ai.launchMode == 3) {
                flags |= 0x1000_0000;
            }
            intent.setFlags(flags);
        } catch (Throwable ignored) {
        }
    }

    /**
     * Follow a foreground change that the host made: a launch it delivered itself
     * (a PendingIntent, a notification, the shell) or a task it brought to front.
     *
     * <p>`token` just resumed. When the host names it as the top Activity of this
     * process, it owns the foreground, the host's order replaces the recorded one,
     * and the Activities below stop, as after a local launch. The owner a local
     * launch set is left alone, so an Activity that resumes late under it changes
     * nothing.
     */
    static void adoptHostForeground(final IBinder token) {
        IBinder previous;
        synchronized (sForegroundLock) {
            previous = sCurrentToken;
        }
        if (token == null || previous == token || sHostLaunchAwaitingObservation) return;
        try {
            java.util.List<IBinder> chain = hostForegroundChain(token);
            if (!hostChainStartsAt(token, chain)) return;
            synchronized (sForegroundLock) {
                if (sCurrentToken != previous) return;
                recordOrderLocked(chain);
                sCurrentToken = token;
            }
            recordActivityToken(token);
            if (chain.size() > 1) startStopWatcher(token, chain.get(1));
            System.out.println("RAYDOLAUNCH MARK host-foreground token=" + tokenName(token)
                    + " previous=" + tokenName(previous) + " live=" + chain.size());
        } catch (Throwable x) {
            System.out.println("RAYDOLAUNCH MARK host-foreground-error " + x);
        }
        System.out.flush();
    }

    static boolean hostChainStartsAt(IBinder token, java.util.List<IBinder> chain) {
        return token != null && chain != null && !chain.isEmpty() && chain.get(0) == token;
    }

    /** Make `chain`, top first, the recorded order. Caller holds {@link #sForegroundLock}. */
    static void recordOrderLocked(java.util.List<IBinder> chain) {
        for (int i = 0; i < chain.size(); i++) {
            if (i + 1 < chain.size()) {
                sFinishPrevious.put(chain.get(i), chain.get(i + 1));
            } else {
                sFinishPrevious.remove(chain.get(i));
            }
        }
    }

    /**
     * Take the Activities below the finished foreground `token` from the host: a
     * start can move a task to the front under the new Activity, so the one it
     * covered is not always the one that returns.
     */
    static void followHostOrder(IBinder token) {
        try {
            java.util.List<IBinder> below = hostForegroundChain(token);
            if (below.isEmpty()) return;
            synchronized (sForegroundLock) {
                if (sCurrentToken != token) return;
                recordOrderLocked(below);
                sFinishPrevious.put(token, below.get(0));
            }
        } catch (Throwable x) {
            System.out.println("RAYDOLAUNCH MARK host-foreground-error " + x);
        }
    }

    /**
     * The live Activities of this process, top first, when `token` is the top one
     * or has finished; empty when it is a covered one.
     */
    static java.util.List<IBinder> hostForegroundChain(IBinder token) throws Throwable {
        Class<?> sm = Class.forName("android.os.ServiceManager");
        Method get = sm.getDeclaredMethod("getService", String.class);
        get.setAccessible(true);
        IBinder launch = (IBinder) get.invoke(null, "raydo.launch");
        if (launch == null) throw new IllegalStateException("raydo.launch binder is null");
        Parcel data = Parcel.obtain();
        Parcel reply = Parcel.obtain();
        try {
            data.writeInterfaceToken("dev.acos.art.ILaunch");
            data.writeStrongBinder(token);
            if (!launch.transact(5, data, reply, 0)) {
                throw new IllegalStateException("raydo.launch chain transact returned false");
            }
            reply.readException();
            java.util.List<IBinder> chain = new java.util.ArrayList<IBinder>();
            for (int left = reply.readInt(); left > 0; left--) {
                chain.add(reply.readStrongBinder());
            }
            return chain;
        } finally {
            data.recycle();
            reply.recycle();
        }
    }

    /**
     * W38: start the Activity the app asked for through the stock path.
     *
     * <p>The request has already been recorded host-side by
     * `IActivityTaskManager.startActivity`; this delivers what AMS delivers next:
     * pause the current Activity (its own `ClientTransaction`, because a
     * transaction carries one token), then a `LaunchActivityItem` +
     * `ResumeActivityItem` for a **new real `Binder` token**. Nothing is
     * fabricated when the component is unknown — the caller keeps the
     * structured unsupported path.
     */
    static boolean launchLocalActivity(android.content.Intent intent) throws Throwable {
        return launchLocalActivity(intent, null, -1);
    }

    /**
     * Round-trip an Intent through the framework's own {@code writeToParcel} /
     * {@code CREATOR}, as system_server does before delivering it back to the
     * app. Reading it back marks it and its nested parcelables with the
     * framework's "from parcel" local flags (for example
     * {@code UnsafeIntentLaunchViolation} checks).
     */
    static android.content.Intent parcelRoundTripIntent(android.content.Intent intent) {
        android.os.Parcel p = android.os.Parcel.obtain();
        try {
            intent.writeToParcel(p, 0);
            p.setDataPosition(0);
            return android.content.Intent.CREATOR.createFromParcel(p);
        } finally {
            p.recycle();
        }
    }

    static boolean launchLocalActivity(android.content.Intent intent, IBinder requester,
            int requestCode) throws Throwable {
        android.content.Intent delivered = parcelRoundTripIntent(intent);
        android.content.ComponentName cn = delivered.getComponent();
        if (cn == null) return false;
        String activity = cn.getClassName();
        String pkg = cn.getPackageName();
        if (!sPkg.equals(pkg)) return false;

        MintedToken minted = mintHostActivityTokenInfo();
        IBinder token = minted.token;
        if (requester != null && requestCode >= 0) {
            synchronized (sForegroundLock) {
                sFinishResultCaller.put(token, requester);
            }
        }
        ApplicationInfo appInfo = buildAppInfo();
        Object activityInfo = buildActivityInfoNamed(appInfo, activity);
        Configuration[] cfg = currentAndOverrideConfig(null);
        Object tx = buildLaunchTransactionForIntent(sClient, token, null, delivered, activityInfo, cfg);
        // `FLAG_ACTIVITY_NO_USER_ACTION` (0x0004_0000) clears the pause item's
        // userLeaving flag so the old activity gets no `onUserLeaveHint`.
        // A host-armed task-switch auto-PiP uses the stock PiP pause instead.
        boolean autoEnteringPip = minted.autoEnteringPip;
        boolean userLeaving = !autoEnteringPip && (delivered.getFlags() & 0x0004_0000) == 0;
        IBinder previous = launchOverCurrent(token, tx, userLeaving, autoEnteringPip);
        if (previous != null) {
            if (!autoEnteringPip) startStopWatcher(token, previous);
            startFinishWatcher(token);
        } else {
            startTopFinishWatcher(token);
        }
        System.out.println("RAYDOLAUNCH MARK start-activity-launched component=" + pkg + "/" + activity
                + " token=binder:" + Integer.toHexString(System.identityHashCode(token))
                + " previous=binder:" + (previous == null ? "null"
                        : Integer.toHexString(System.identityHashCode(previous))));
        System.out.flush();
        return true;
    }

    /**
     * Pause the foreground Activity, queue the launch `tx` of `token` over it and
     * make `token` the foreground, as one step. Returns the Activity it replaced,
     * or null.
     */
    static IBinder launchOverCurrent(IBinder token, Object tx) throws Throwable {
        return launchOverCurrent(token, tx, true);
    }

    static IBinder launchOverCurrent(IBinder token, Object tx, boolean userLeaving)
            throws Throwable {
        return launchOverCurrent(token, tx, userLeaving, false);
    }

    static IBinder launchOverCurrent(IBinder token, Object tx, boolean userLeaving,
            boolean autoEnteringPip) throws Throwable {
        IBinder previous;
        synchronized (sForegroundLock) {
            previous = sCurrentToken;
            if (previous != null) {
                sLifecycleStage.schedulePauseForLaunch(previous, userLeaving, autoEnteringPip);
                sFinishPrevious.put(token, previous);
                sLocallyWatchedFinishes.add(token);
            }
            sLifecycleStage.launch(tx);
            sCurrentToken = token;
        }
        recordActivityToken(token);
        if (previous != null) {
            System.out.println("RAYDOLAUNCH MARK activity-paused-for-launch token="
                    + tokenName(previous) + " by=" + tokenName(token));
        }
        return previous;
    }

    static String tokenName(Object token) {
        return token == null ? "none"
                : "binder:" + Integer.toHexString(System.identityHashCode(token));
    }

    /**
     * What a launch and a finish handoff ask of `ActivityThread` (the host-JVM
     * driver test replaces it).
     */
    interface LifecycleStage {
        /** Queue one item: pause-for-launch, pause-finished, resume, stop, destroy. */
        void schedule(IBinder token, String item) throws Throwable;

        /** Pause the old foreground activity for a launch. */
        default void schedulePauseForLaunch(IBinder token, boolean userLeaving) throws Throwable {
            schedule(token, "pause-for-launch");
        }

        /** Pause the old foreground activity for an auto-PiP task switch. */
        default void schedulePauseForLaunch(IBinder token, boolean userLeaving,
                boolean autoEnteringPip) throws Throwable {
            schedulePauseForLaunch(token, userLeaving);
        }

        /** Queue a launch transaction. */
        void launch(Object tx) throws Throwable;

        /** Run `read` on the main thread; false when it did not run in time. */
        boolean runOnMain(Runnable read) throws InterruptedException;

        /** True also when `token` has no Activity. */
        boolean isDestroyed(IBinder token) throws Throwable;

        boolean isFinishing(IBinder token);

        boolean isResumed(IBinder token);
    }

    static LifecycleStage sLifecycleStage = new LifecycleStage() {
        @Override
        public void schedulePauseForLaunch(IBinder token, boolean userLeaving) throws Throwable {
            schedulePauseForLaunch(token, userLeaving, false);
        }

        @Override
        public void schedulePauseForLaunch(IBinder token, boolean userLeaving,
                boolean autoEnteringPip) throws Throwable {
            Class<?> cls = Class.forName("android.app.servertransaction.PauseActivityItem");
            scheduleLocal(lifecycleTransaction(token,
                    obtainPrimitiveItem(cls, new boolean[]{false, userLeaving, false, autoEnteringPip})));
        }

        @Override
        public void schedule(IBinder token, String item) throws Throwable {
            String name;
            boolean[] args = {false};
            switch (item) {
                case "pause-for-launch":
                    name = "PauseActivityItem";
                    break;
                case "pause-finished":
                    name = "PauseActivityItem";
                    args = new boolean[]{true, false, false};
                    break;
                case "resume":
                    name = "ResumeActivityItem";
                    break;
                case "stop":
                    name = "StopActivityItem";
                    break;
                case "destroy":
                    name = "DestroyActivityItem";
                    args = new boolean[]{true, false, false};
                    break;
                default:
                    throw new IllegalArgumentException(item);
            }
            Class<?> cls = Class.forName("android.app.servertransaction." + name);
            scheduleLocal(lifecycleTransaction(token, "resume".equals(item)
                    ? obtainResume(cls) : obtainPrimitiveItem(cls, args)));
        }

        @Override
        public void launch(Object tx) throws Throwable {
            scheduleLocal(tx);
        }

        @Override
        public boolean runOnMain(final Runnable read) throws InterruptedException {
            final java.util.concurrent.CountDownLatch done =
                    new java.util.concurrent.CountDownLatch(1);
            new android.os.Handler(Looper.getMainLooper()).post(new Runnable() {
                @Override
                public void run() {
                    try {
                        read.run();
                    } finally {
                        done.countDown();
                    }
                }
            });
            return done.await(10, java.util.concurrent.TimeUnit.SECONDS);
        }

        @Override
        public boolean isDestroyed(IBinder token) throws Throwable {
            Object activity = activityForToken(token);
            return activity == null || Boolean.TRUE.equals(
                    activity.getClass().getMethod("isDestroyed").invoke(activity));
        }

        @Override
        public boolean isFinishing(IBinder token) {
            Object activity = activityForToken(token);
            return activity != null && Boolean.TRUE.equals(get(activity, "mFinished"));
        }

        @Override
        public boolean isResumed(IBinder token) {
            Object activity = activityForToken(token);
            return activity != null && Boolean.TRUE.equals(get(activity, "mResumed"));
        }
    };

    /** The live `Activity` object for a token, from `ActivityThread.mActivities`. */
    static Object activityForToken(IBinder token) {
        Object activities = get(sThread, "mActivities");
        if (!(activities instanceof java.util.Map)) return null;
        Object record = ((java.util.Map<?, ?>) activities).get(token);
        return record == null ? null : get(record, "activity");
    }

    /**
     * W38: stop the Activity the new one replaced, once the new one is up.
     *
     * <p>Stock AMS pauses the top before the launch and sends
     * `StopActivityItem(showWindow=false)` for it when the new Activity is
     * visible. The launch transaction only reaches resume, so this waits for the
     * second Activity to be resumed, lets its first traversal run, and then
     * delivers the stop transaction for the old token — a real `Main.onStop`,
     * not a fabricated one. (Visibility is a frame/traversal here; stock uses
     * `ActivityRecord.nowVisible`.)
     */
    static void startStopWatcher(final IBinder token, final IBinder previous) {
        Thread t = new Thread(new Runnable() {
            @Override
            public void run() {
                try {
                    long deadline = System.currentTimeMillis() + 10000;
                    Object activity = null;
                    while (System.currentTimeMillis() < deadline) {
                        activity = activityForToken(token);
                        if (activity != null && Boolean.TRUE.equals(get(activity, "mResumed"))) break;
                        Thread.sleep(10);
                    }
                    if (activity == null) {
                        System.out.println("RAYDOLAUNCH MARK stop-watcher-no-activity");
                        return;
                    }
                    // Let `handleResumeActivity` and the first traversal finish.
                    Thread.sleep(200);
                    synchronized (sForegroundLock) {
                        LifecycleStage stage = sLifecycleStage;
                        if (sCurrentToken == token && stage.isFinishing(token)) return;
                        // `previous` can be a trampoline that finished before its
                        // own stop watcher ran: the ones below it stop here too.
                        for (IBinder below = previous; below != null;
                                below = sFinishPrevious.get(below)) {
                            if (sCurrentToken == below || sPendingResumeTokens.contains(below)
                                    || stage.isResumed(below)) {
                                break;
                            }
                            if (stage.isFinishing(below) || sAffinityHandled.contains(below)) {
                                continue;
                            }
                            Object covered = activityForToken(below);
                            if (covered == null
                                    || Boolean.TRUE.equals(get(covered, "mStopped"))) {
                                continue;
                            }
                            stage.schedule(below, "stop");
                            System.out.println("RAYDOLAUNCH MARK activity-stopped-after-launch"
                                    + " token=" + tokenName(below));
                        }
                    }
                    System.out.flush();
                } catch (Throwable x) {
                    System.out.println("RAYDOLAUNCH MARK stop-watcher-error " + x);
                    x.printStackTrace(System.out);
                }
            }
        }, "raydo-stop-watcher");
        t.setDaemon(true);
        t.start();
    }

    /**
     * ROT6: deliver the lifecycle of a **finished top Activity**.
     *
     * <p>`Activity.finish()` only marks the record (`mFinished`) and tells the
     * server (`IActivityClientController.finishActivity`). Everything an app
     * observes after that — `onPause`, `onSaveInstanceState`/`onStop`,
     * `onDestroy` — is a `ClientTransaction` the *server* sends next. Raydo's
     * ATMS records the finish but has no transaction scheduler for the ART
     * guest, so a plain `back` on a single-Activity app marked the record and
     * then did nothing: the guest acked the key as handled (`Activity.onKeyDown`
     * tracks BACK, `onKeyUp` calls `onBackPressed`), and no lifecycle ran and no
     * frame changed.
     *
     * <p>This is the same shape W38's two-Activity path uses for the Activity it
     * replaced, extended to the three items stock sends for the last one:
     * `PauseActivityItem(finished=true)`, `StopActivityItem(showWindow=false)`,
     * `DestroyActivityItem(finished=true)` — each in its own transaction (a
     * transaction carries one token and one lifecycle state), executed by the
     * framework's own `TransactionExecutor` on the main thread, which is what
     * runs the real `ActivityThread.handlePauseActivity` /
     * `handleStopActivity` / `handleDestroyActivity` and therefore the app's own
     * callbacks. Nothing is fabricated: the items are the framework's, and the
     * trigger is the framework's own `mFinished` flag.
     */
    private static final java.util.Set<IBinder> sLocallyWatchedFinishes =
            java.util.Collections.synchronizedSet(new java.util.HashSet<IBinder>());
    /**
     * Tokens whose launch was for a result, mapped to the caller token that
     * waits for that result. Guarded by {@link #sForegroundLock}.
     */
    static final java.util.Map<IBinder, IBinder> sFinishResultCaller =
            new java.util.HashMap<IBinder, IBinder>();
    /** Tokens finished by a host `finishActivityAffinity` and torn down as one group. */
    private static final java.util.Set<IBinder> sAffinityHandled =
            java.util.Collections.synchronizedSet(new java.util.HashSet<IBinder>());
    /**
     * The Activity below each in-guest started Activity. An entry stays after the
     * finish: a handoff walks down past the ones that are gone. CR1FIX #10: a LATE
     * finish (the local watcher gives up after 60 s) uses it like the local path.
     */
    static final java.util.Map<IBinder, IBinder> sFinishPrevious =
            java.util.Collections.synchronizedMap(new java.util.HashMap<IBinder, IBinder>());
    /**
     * Tracks a previous Activity token whose finish-handoff resume is in flight
     * so the stop guard avoids stopping it without updating `sCurrentToken` before
     * resume scheduling succeeds. Guarded by {@link #sForegroundLock}.
     */
    private static final java.util.Set<IBinder> sPendingResumeTokens =
            new java.util.HashSet<IBinder>();
    /**
     * Tokens whose finish teardown has begun or completed, so a concurrent
     * finish handoff never selects or resumes them. Guarded by
     * {@link #sForegroundLock}.
     */
    static final java.util.Set<IBinder> sRetiredTokens =
            new java.util.HashSet<IBinder>();
    private static final java.util.Set<IBinder> sTopFinishHandled =
            java.util.Collections.synchronizedSet(new java.util.HashSet<IBinder>());
    private static final java.util.concurrent.atomic.AtomicBoolean sTopFinishWatcherStarted =
            new java.util.concurrent.atomic.AtomicBoolean(false);
    private static volatile boolean sTopFinishHookInstalled = false;
    private static final Object sHostLaunchLock = new Object();
    private static volatile boolean sHostLaunchAwaitingObservation = false;
    private static final java.util.List<IBinder> sDeferredTopFinishes =
            new java.util.ArrayList<IBinder>();
    private static volatile android.os.Handler sMainHandler;
    private static volatile Object sWrappedControllerProxy;
    private static volatile Object sWrappedControllerDelegate;
    private static Class<?> sPauseItemCls;
    private static Class<?> sStopItemCls;
    private static Class<?> sDestroyItemCls;

    static boolean deferTopFinishIfLaunchPending(IBinder tkn) {
        if (!sHostLaunchAwaitingObservation) return false;
        synchronized (sHostLaunchLock) {
            if (!sHostLaunchAwaitingObservation) return false;
            if (tkn != null && !sDeferredTopFinishes.contains(tkn)) {
                sDeferredTopFinishes.add(tkn);
            }
            sHostLaunchLock.notifyAll();
            return true;
        }
    }

    static void releaseHostLaunchObservation() {
        final java.util.List<IBinder> pending;
        synchronized (sHostLaunchLock) {
            sHostLaunchAwaitingObservation = false;
            if (sDeferredTopFinishes.isEmpty()) {
                sHostLaunchLock.notifyAll();
                return;
            }
            pending = new java.util.ArrayList<IBinder>(sDeferredTopFinishes);
            sDeferredTopFinishes.clear();
            sHostLaunchLock.notifyAll();
        }
        android.os.Handler h = sMainHandler;
        if (h == null) {
            h = new android.os.Handler(Looper.getMainLooper());
            sMainHandler = h;
        }
        h.post(new Runnable() {
            @Override
            public void run() {
                for (IBinder tkn : pending) {
                    dispatchTopFinishes(tkn, false, 0);
                }
            }
        });
    }

    static void installTopFinishHook() {
        try {
            if (sMainHandler == null) {
                sMainHandler = new android.os.Handler(Looper.getMainLooper());
            }
            Class<?> acCls = Class.forName("android.app.ActivityClient");
            java.lang.reflect.Field fSingleton = acCls.getDeclaredField("INTERFACE_SINGLETON");
            fSingleton.setAccessible(true);
            Object singleton = fSingleton.get(null);
            if (singleton == null) return;
            java.lang.reflect.Method getMethod =
                    Class.forName("android.util.Singleton").getMethod("get");
            getMethod.setAccessible(true);
            Object real = getMethod.invoke(singleton);
            if (real == null) {
                java.lang.reflect.Method gacc = acCls.getDeclaredMethod("getActivityClientController");
                gacc.setAccessible(true);
                real = gacc.invoke(null);
            }
            if (real == null) return;
            Object proxy = wrapActivityClientController(real);
            java.lang.reflect.Field fInstance = findField(singleton.getClass(), "mInstance");
            fInstance.setAccessible(true);
            fInstance.set(singleton, proxy);
            try {
                java.lang.reflect.Field fKnown = singleton.getClass().getDeclaredField("mKnownInstance");
                fKnown.setAccessible(true);
                if (fKnown.get(singleton) != null) {
                    fKnown.set(singleton, proxy);
                }
            } catch (NoSuchFieldException ignored) {
            }
            sTopFinishHookInstalled = true;
            android.util.Log.i("RaydoRot6", "RAYDOLAUNCH MARK top-finish-hook-installed");
        } catch (Throwable t) {
            System.out.println("RAYDOLAUNCH MARK top-finish-hook unavailable " + unwrap(t));
            System.out.flush();
        }
    }

    static synchronized Object wrapActivityClientController(final Object delegate)
            throws ClassNotFoundException {
        if (delegate == null) return null;
        if (delegate == sWrappedControllerProxy) return delegate;
        if (sWrappedControllerProxy != null && delegate == sWrappedControllerDelegate) {
            return sWrappedControllerProxy;
        }
        Class<?> iface = Class.forName("android.app.IActivityClientController");
        Object proxy = java.lang.reflect.Proxy.newProxyInstance(
                iface.getClassLoader(), new Class<?>[]{iface},
                new java.lang.reflect.InvocationHandler() {
                    @Override
                    public Object invoke(Object p, java.lang.reflect.Method m, Object[] a)
                            throws Throwable {
                        Object result;
                        try {
                            result = m.invoke(delegate, a);
                        } catch (java.lang.reflect.InvocationTargetException e) {
                            throw e.getCause() == null ? e : e.getCause();
                        }
                        String n = m.getName();
                        if ("activityResumed".equals(n)) {
                            adoptHostForeground((IBinder) a[0]);
                        }
                        if (Boolean.TRUE.equals(result) && "finishActivityAffinity".equals(n)) {
                            final IBinder token = (a != null && a.length > 0 && a[0] instanceof IBinder)
                                    ? (IBinder) a[0] : null;
                            java.util.List<IBinder> marked = collectHostFinishedActivities();
                            if (!marked.isEmpty()) {
                                handleAffinityFinished(marked, token);
                            } else {
                                scheduleTopFinishCheck(token, true, 0);
                            }
                        } else if (Boolean.TRUE.equals(result) && "finishActivity".equals(n)) {
                            final IBinder token = (a != null && a.length > 0 && a[0] instanceof IBinder)
                                    ? (IBinder) a[0] : null;
                            scheduleTopFinishCheck(token, false, 0);
                        }
                        return result;
                    }
                });
        sWrappedControllerDelegate = delegate;
        sWrappedControllerProxy = proxy;
        return proxy;
    }

    static boolean hostActivityFinished(IBinder token) throws Throwable {
        if (token == null) return false;
        Class<?> sm = Class.forName("android.os.ServiceManager");
        Method get = sm.getDeclaredMethod("getService", String.class);
        get.setAccessible(true);
        IBinder launch = (IBinder) get.invoke(null, "raydo.launch");
        if (launch == null) return false;
        Parcel data = Parcel.obtain();
        Parcel reply = Parcel.obtain();
        try {
            data.writeInterfaceToken("dev.acos.art.ILaunch");
            data.writeStrongBinder(token);
            if (!launch.transact(6, data, reply, 0)) return false;
            reply.readException();
            return reply.readInt() != 0;
        } finally {
            data.recycle();
            reply.recycle();
        }
    }

    static java.util.List<IBinder> collectHostFinishedActivities() {
        java.util.List<IBinder> found = new java.util.ArrayList<IBinder>();
        Object activities = sThread == null ? null : get(sThread, "mActivities");
        if (!(activities instanceof java.util.Map)) return found;
        try {
            for (java.util.Map.Entry<?, ?> entry :
                    ((java.util.Map<?, ?>) activities).entrySet()) {
                Object key = entry.getKey();
                if (!(key instanceof IBinder)) continue;
                IBinder tkn = (IBinder) key;
                if (sAffinityHandled.contains(tkn) || isRetired(tkn)) continue;
                Object rec = entry.getValue();
                Object activity = rec == null ? null : get(rec, "activity");
                if (activity == null) continue;
                if (Boolean.TRUE.equals(
                        activity.getClass().getMethod("isDestroyed").invoke(activity))) {
                    continue;
                }
                if (Boolean.TRUE.equals(get(activity, "mFinished"))
                        || hostActivityFinished(tkn)) {
                    found.add(tkn);
                }
            }
        } catch (Throwable x) {
            System.out.println("RAYDOLAUNCH MARK affinity-scan-error " + x);
        }
        return found;
    }

    static void handleAffinityFinished(java.util.List<IBinder> tokens, IBinder trigger) {
        final java.util.List<IBinder> ordered = new java.util.ArrayList<IBinder>(tokens);
        java.util.Collections.sort(ordered, new java.util.Comparator<IBinder>() {
            @Override
            public int compare(IBinder left, IBinder right) {
                return Integer.compare(activityLaunchRank(right), activityLaunchRank(left));
            }
        });
        if (trigger != null && !ordered.contains(trigger)) ordered.add(0, trigger);
        synchronized (sAffinityHandled) {
            sAffinityHandled.addAll(ordered);
        }
        synchronized (sForegroundLock) {
            for (IBinder tkn : ordered) {
                Object activity = activityForToken(tkn);
                if (activity != null && !Boolean.TRUE.equals(get(activity, "mFinished"))) {
                    set(activity, "mFinished", Boolean.TRUE);
                }
            }
        }
        Thread t = new Thread(new Runnable() {
            @Override
            public void run() {
                try {
                    for (IBinder tkn : ordered) {
                        runFinishSequence(tkn);
                    }
                } catch (Throwable x) {
                    System.out.println("RAYDOLAUNCH MARK affinity-finish-error " + x);
                    x.printStackTrace(System.out);
                }
            }
        }, "raydo-affinity-finish");
        t.setDaemon(true);
        t.start();
    }

    static void scheduleTopFinishCheck(final IBinder token, final boolean scanAll, final int attempt) {
        android.os.Handler h = sMainHandler;
        if (h == null) {
            h = new android.os.Handler(Looper.getMainLooper());
            sMainHandler = h;
        }
        Runnable r = new Runnable() {
            @Override
            public void run() {
                dispatchTopFinishes(token, scanAll, attempt);
            }
        };
        if (attempt == 0) {
            h.post(r);
        } else {
            h.postDelayed(r, 5);
        }
    }

    static void dispatchTopFinishes(final IBinder token, final boolean scanAll, final int attempt) {
        try {
            if (!scanAll && token != null) {
                if (sLocallyWatchedFinishes.contains(token) || sTopFinishHandled.contains(token)
                        || sAffinityHandled.contains(token)) {
                    return;
                }
                Object activity = activityForToken(token);
                if (activity == null) return;
                if (Boolean.TRUE.equals(
                        activity.getClass().getMethod("isDestroyed").invoke(activity))) {
                    return;
                }
                if (!Boolean.TRUE.equals(get(activity, "mFinished"))) {
                    // `Activity.finish()` writes `mFinished = true` immediately after
                    // `finishActivity()` returns true; if called off-main-thread, allow a brief
                    // bounded retry for that store to become visible.
                    if (attempt < 10) {
                        scheduleTopFinishCheck(token, false, attempt + 1);
                    }
                    return;
                }
                if (deferTopFinishIfLaunchPending(token)) return;
                deliverTopFinishTransactions(token);
                return;
            }
            Object activities = sThread == null ? null : get(sThread, "mActivities");
            boolean retryToken = false;
            if (activities instanceof java.util.Map) {
                java.util.List<IBinder> finishedTokens = new java.util.ArrayList<IBinder>();
                for (java.util.Map.Entry<?, ?> entry :
                        ((java.util.Map<?, ?>) activities).entrySet()) {
                    Object key = entry.getKey();
                    if (!(key instanceof IBinder)) continue;
                    IBinder tkn = (IBinder) key;
                    if (sLocallyWatchedFinishes.contains(tkn)
                            || sTopFinishHandled.contains(tkn)
                            || sAffinityHandled.contains(tkn)) {
                        continue;
                    }
                    Object rec = entry.getValue();
                    Object activity = rec == null ? null : get(rec, "activity");
                    if (activity == null) continue;
                    if (Boolean.TRUE.equals(
                            activity.getClass().getMethod("isDestroyed").invoke(activity))) {
                        continue;
                    }
                    if (!Boolean.TRUE.equals(get(activity, "mFinished"))) {
                        if (tkn == token && attempt < 10) retryToken = true;
                        continue;
                    }
                    finishedTokens.add(tkn);
                }
                for (IBinder tkn : finishedTokens) {
                    if (deferTopFinishIfLaunchPending(tkn)) continue;
                    deliverTopFinishTransactions(tkn);
                }
            }
            if (retryToken) {
                scheduleTopFinishCheck(token, true, attempt + 1);
            }
        } catch (Throwable x) {
            android.util.Log.i("RaydoRot6", "RAYDOLAUNCH MARK top-finish-hook-error " + x);
            x.printStackTrace(System.out);
        }
    }

    static void deliverTopFinishTransactions(final IBinder tkn) throws Throwable {
        if (sAffinityHandled.contains(tkn)) return;
        if (!sTopFinishHandled.add(tkn)) return;
        if (sFinishPrevious.containsKey(tkn)) {
            // The local watcher timed out before this finish: run the same
            // ordered sequence it would have (the previous Activity is resumed
            // before the finished one is stopped and destroyed).
            Thread t = new Thread(new Runnable() {
                @Override
                public void run() {
                    try {
                        followHostOrder(tkn);
                        runFinishSequence(tkn);
                    } catch (Throwable x) {
                        System.out.println("RAYDOLAUNCH MARK late-finish-error " + x);
                        x.printStackTrace(System.out);
                    }
                }
            }, "raydo-late-finish");
            t.setDaemon(true);
            t.start();
            return;
        }
        if (sPauseItemCls == null) {
            sPauseItemCls = Class.forName("android.app.servertransaction.PauseActivityItem");
            sStopItemCls = Class.forName("android.app.servertransaction.StopActivityItem");
            sDestroyItemCls = Class.forName("android.app.servertransaction.DestroyActivityItem");
        }
        synchronized (sForegroundLock) {
            if (!sRetiredTokens.add(tkn)) return;
            if (sCurrentToken == tkn) sCurrentToken = null;
            // PauseActivityItem.obtain(finished, userLeaving, configChanges, dontReport)
            scheduleLocal(lifecycleTransaction(tkn,
                    obtainPrimitiveItem(sPauseItemCls, new boolean[]{true, false, false})));
            scheduleLocal(lifecycleTransaction(tkn,
                    obtainPrimitiveItem(sStopItemCls, new boolean[]{false})));
            scheduleLocal(lifecycleTransaction(tkn,
                    obtainPrimitiveItem(sDestroyItemCls, new boolean[]{true, false, false})));
        }
        android.util.Log.i("RaydoRot6",
                "RAYDOLAUNCH MARK activity-destroyed-after-finish token=binder:"
                        + Integer.toHexString(System.identityHashCode(tkn))
                        + " order=Pause(finished)->Stop->Destroy");
    }

    static void startTopFinishWatcher(final IBinder token) {
        if (sTopFinishHookInstalled) {
            return;
        }
        if (!sTopFinishWatcherStarted.compareAndSet(false, true)) {
            return;
        }
        Thread t = new Thread(new Runnable() {
            @Override
            public void run() {
                try {
                    android.util.Log.i("RaydoRot6", "RAYDOLAUNCH MARK top-finish-watcher-started");
                    while (true) {
                        java.util.List<IBinder> finishedTokens = new java.util.ArrayList<IBinder>();
                        try {
                            Object activities = sThread == null ? null : get(sThread, "mActivities");
                            if (activities instanceof java.util.Map) {
                                for (java.util.Map.Entry<?, ?> entry :
                                        ((java.util.Map<?, ?>) activities).entrySet()) {
                                    Object key = entry.getKey();
                                    if (!(key instanceof IBinder)) continue;
                                    IBinder tkn = (IBinder) key;
                                    if (sLocallyWatchedFinishes.contains(tkn)
                                            || sTopFinishHandled.contains(tkn)) {
                                        continue;
                                    }
                                    Object rec = entry.getValue();
                                    Object activity = rec == null ? null : get(rec, "activity");
                                    if (activity == null) continue;
                                    if (!Boolean.TRUE.equals(get(activity, "mFinished"))) continue;
                                    if (Boolean.TRUE.equals(
                                            activity.getClass().getMethod("isDestroyed").invoke(activity))) {
                                        continue;
                                    }
                                    finishedTokens.add(tkn);
                                }
                            }
                        } catch (java.util.ConcurrentModificationException ignored) {
                            // `mActivities` is mutated on the main thread; retry on the next poll.
                        }
                        for (IBinder tkn : finishedTokens) {
                            deliverTopFinishTransactions(tkn);
                        }
                        Thread.sleep(10);
                    }
                } catch (Throwable x) {
                    android.util.Log.i("RaydoRot6", "RAYDOLAUNCH MARK top-finish-watcher-error " + x);
                    x.printStackTrace(System.out);
                }
            }
        }, "raydo-top-finish-watcher");
        t.setDaemon(true);
        t.start();
    }

    /**
     * W38: watch the Activity just launched and, when it has finished
     * (`Activity.finish()` → `IActivityClientController.finishActivity` succeeded
     * host-side), send the two transactions AMS sends next: `DestroyActivityItem`
     * for it, then `ResumeActivityItem` for the Activity below it.
     */
    static void startFinishWatcher(final IBinder token) {
        Thread t = new Thread(new Runnable() {
            @Override
            public void run() {
                try {
                    long deadline = System.currentTimeMillis() + 60000;
                    Object activity = null;
                    while (System.currentTimeMillis() < deadline) {
                        activity = activityForToken(token);
                        if (activity != null && Boolean.TRUE.equals(get(activity, "mFinished"))) break;
                        Thread.sleep(10);
                    }
                    if (activity == null || !Boolean.TRUE.equals(get(activity, "mFinished"))) {
                        System.out.println("RAYDOLAUNCH MARK finish-watcher-timeout");
                        // CR1FIX #10: hand a later finish back to the general
                        // dispatcher (it skips every token in this set).
                        sLocallyWatchedFinishes.remove(token);
                        return;
                    }
                    if (sAffinityHandled.contains(token)) return;
                    followHostOrder(token);
                    runFinishSequence(token);
                } catch (Throwable x) {
                    System.out.println("RAYDOLAUNCH MARK finish-watcher-error " + x);
                    x.printStackTrace(System.out);
                }
            }
        }, "raydo-finish-watcher");
        t.setDaemon(true);
        t.start();
    }

    /**
     * Ordered list of live, non-finishing Activities below `token`, or `null`
     * when `token` itself is already destroyed. Read on the main thread so
     * earlier queued task-clear destroys have run and a relaunch is never seen
     * half done. On timeout or read error, falls back to the recorded chain of
     * predecessors so the full sequence still runs.
     */
    static java.util.List<IBinder> finishSequenceCandidates(final IBinder token)
            throws InterruptedException {
        final LifecycleStage stage = sLifecycleStage;
        final java.util.List<IBinder> fallback = new java.util.ArrayList<IBinder>();
        java.util.Set<IBinder> seenFallback = new java.util.HashSet<IBinder>();
        for (IBinder prev = sFinishPrevious.get(token);
                prev != null && seenFallback.add(prev);
                prev = sFinishPrevious.get(prev)) {
            fallback.add(prev);
        }
        final java.util.concurrent.atomic.AtomicReference<java.util.List<IBinder>> result =
                new java.util.concurrent.atomic.AtomicReference<java.util.List<IBinder>>(fallback);
        boolean read = stage.runOnMain(new Runnable() {
            @Override
            public void run() {
                try {
                    if (stage.isDestroyed(token)) {
                        result.set(null);
                        return;
                    }
                    java.util.List<IBinder> live = new java.util.ArrayList<IBinder>();
                    java.util.Set<IBinder> seen = new java.util.HashSet<IBinder>();
                    for (IBinder below = sFinishPrevious.get(token);
                            below != null && seen.add(below);
                            below = sFinishPrevious.get(below)) {
                        if (!stage.isDestroyed(below) && !stage.isFinishing(below)) {
                            live.add(below);
                        }
                    }
                    result.set(live);
                } catch (Throwable x) {
                    System.out.println("RAYDOLAUNCH MARK finish-liveness-error " + x);
                }
            }
        });
        if (!read) System.out.println("RAYDOLAUNCH MARK finish-liveness-timeout");
        return result.get();
    }

    /**
     * Pick the nearest candidate that has not retired or begun finishing.
     * Caller holds {@link #sForegroundLock}.
     */
    static IBinder firstLiveCandidateLocked(java.util.List<IBinder> candidates,
            LifecycleStage stage) {
        if (candidates == null) return null;
        for (IBinder cand : candidates) {
            if (cand == null || sRetiredTokens.contains(cand)) continue;
            try {
                if (stage.isDestroyed(cand) || stage.isFinishing(cand)) continue;
            } catch (Throwable ignored) {
                // `mActivities` may be mutated on the main thread; `sRetiredTokens`
                // still excludes every token whose teardown has begun.
            }
            return cand;
        }
        return null;
    }

    static boolean isRetired(IBinder token) {
        synchronized (sForegroundLock) {
            return sRetiredTokens.contains(token);
        }
    }

    /**
     * The ordered teardown for a finished Activity that was started over another
     * one, shared by the local finish watcher and a late finish.
     *
     * <p>`token` owns the foreground and an Activity below it is live:
     * Pause(finished), Resume(below), Stop, Destroy (ROT8, the order stock ATMS
     * uses: the Activity below is redrawn while the finished one is still alive,
     * so the user never sees an empty task). Target selection and retirement are
     * serialized under {@link #sForegroundLock} so a predecessor that retires
     * while `token` pauses is skipped in favor of the next live predecessor (or
     * cleared ownership when none remains).
     *
     * <p>Nothing below is live (finished, retired, or destroyed by a task clear):
     * Pause(finished), Stop, Destroy, and no Activity owns the foreground.
     *
     * <p>A newer launch owns the foreground, before or during the pause: Stop and
     * Destroy only. That launch has paused `token`, and a second pause would
     * restart an Activity that is already stopped.
     *
     * <p>`token` is already destroyed or already retired: nothing.
     */
    static void runFinishSequence(IBinder token) throws Throwable {
        LifecycleStage stage = sLifecycleStage;
        java.util.List<IBinder> candidates = finishSequenceCandidates(token);
        if (candidates == null) {
            synchronized (sForegroundLock) {
                sRetiredTokens.add(token);
            }
            System.out.println("RAYDOLAUNCH MARK finish-already-destroyed token="
                    + tokenName(token));
            System.out.flush();
            return;
        }
        boolean owner;
        IBinder initialBelow = null;
        IBinder resultCaller = null;
        synchronized (sForegroundLock) {
            if (!sRetiredTokens.add(token)) return;
            owner = sCurrentToken == token;
            if (!owner) {
                stage.schedule(token, "stop");
                stage.schedule(token, "destroy");
            } else {
                stage.schedule(token, "pause-finished");
                initialBelow = firstLiveCandidateLocked(candidates, stage);
                IBinder caller = sFinishResultCaller.get(token);
                if (initialBelow != null && caller == initialBelow
                        && !sAffinityHandled.contains(token)) {
                    resultCaller = caller;
                }
                if (initialBelow == null) {
                    sCurrentToken = null;
                    stage.schedule(token, "stop");
                    stage.schedule(token, "destroy");
                } else if (resultCaller == null) {
                    sPendingResumeTokens.add(initialBelow);
                }
            }
        }
        if (!owner) {
            System.out.println("RAYDOLAUNCH MARK activity-destroyed-after-finish token="
                    + tokenName(token) + " below=none order=Stop->Destroy (superseded)");
            System.out.flush();
            return;
        }
        if (initialBelow == null) {
            System.out.println("RAYDOLAUNCH MARK activity-destroyed-after-finish token="
                    + tokenName(token) + " below=none order=Pause(finished)->Stop->Destroy");
            System.out.flush();
            return;
        }
        IBinder resumedBelow = null;
        try {
            long pdl = System.currentTimeMillis() + 5000;
            while (System.currentTimeMillis() < pdl && stage.isResumed(token)) {
                Thread.sleep(5);
            }
            if (resultCaller != null) {
                long rdl = System.currentTimeMillis() + 5000;
                while (System.currentTimeMillis() < rdl && currentToken() == token
                        && !isRetired(resultCaller) && !stage.isResumed(resultCaller)) {
                    Thread.sleep(5);
                }
                synchronized (sForegroundLock) {
                    if (sCurrentToken == token) sCurrentToken = resultCaller;
                }
            } else {
                synchronized (sForegroundLock) {
                    owner = sCurrentToken == token;
                    if (owner) {
                        resumedBelow = firstLiveCandidateLocked(candidates, stage);
                        if (resumedBelow != null) {
                            stage.schedule(resumedBelow, "resume");
                            sCurrentToken = resumedBelow;
                        } else {
                            sCurrentToken = null;
                        }
                    }
                }
            }
        } finally {
            synchronized (sForegroundLock) {
                if (initialBelow != null) sPendingResumeTokens.remove(initialBelow);
            }
        }
        String order = "Pause(finished)->";
        if (resultCaller != null) {
            order += "Result(caller)->";
            System.out.println("RAYDOLAUNCH MARK activity-result-handoff token="
                    + tokenName(token) + " caller=" + tokenName(resultCaller));
        } else if (owner && resumedBelow != null) {
            order += "Resume(previous)->";
            System.out.println("RAYDOLAUNCH MARK activity-resumed-after-finish token="
                    + tokenName(resumedBelow));
            long rdl = System.currentTimeMillis() + 10000;
            while (System.currentTimeMillis() < rdl && currentToken() == resumedBelow
                    && !isRetired(resumedBelow) && !stage.isResumed(resumedBelow)) {
                Thread.sleep(5);
            }
        }
        synchronized (sForegroundLock) {
            // The items run in order on the main thread.
            stage.schedule(token, "stop");
            stage.schedule(token, "destroy");
        }
        System.out.println("RAYDOLAUNCH MARK activity-destroyed-after-finish token="
                + tokenName(token) + " below="
                + tokenName(resultCaller != null ? resultCaller : resumedBelow)
                + " order=" + order + "Stop->Destroy" + (owner ? "" : " (superseded)"));
        System.out.flush();
    }

    /**
     * Call the item's own `obtain(...)` with the arguments its **actual**
     * parameter list needs. Values are the ones AMS passes for a normal launch;
     * a parameter type this method does not know is passed as `null` and named
     * in the marker, so a future image's shape change is a log line, not a
     * silent wrong launch.
     */
    static Object obtainItem(Class<?> cls, android.content.Intent intent, Object activityInfo,
            Configuration curConfig, Configuration override) throws Throwable {
        java.lang.reflect.Method obtain = null;
        for (java.lang.reflect.Method m : cls.getDeclaredMethods()) {
            if (!m.getName().equals("obtain")) continue;
            if (obtain == null || m.getParameterCount() > obtain.getParameterCount()) obtain = m;
        }
        if (obtain == null) throw new NoSuchMethodException(cls.getName() + ".obtain");
        obtain.setAccessible(true);
        Class<?>[] types = obtain.getParameterTypes();
        Object[] args = new Object[types.length];
        int ints = 0;
        int configs = 0;
        int booleans = 0;
        StringBuilder shape = new StringBuilder();
        for (int i = 0; i < types.length; i++) {
            Class<?> t = types[i];
            String n = t.getSimpleName();
            Object v = null;
            if (t == IBinder.class) {
                // `Parcel.marshall()` refuses a parcel that carries binder
                // objects ("Tried to marshall a Parcel that contains objects"),
                // and the Raydo transport is a byte pipe, not a binder
                // transaction. Every binder here is a system_server-side token
                // (activity token, assist/shareable/task-fragment tokens) whose
                // identity only matters to AMS; Raydo's AMS stand-in is the peer,
                // so they travel as null. See P4b.md §5.
                v = null;
            } else if (t == android.content.Intent.class) {
                v = intent;
            } else if (t == android.content.pm.ActivityInfo.class) {
                v = activityInfo;
            } else if (t == Configuration.class) {
                v = (configs++ == 0) ? curConfig : override;
            } else if (t == int.class) {
                // ident, deviceId, procState — in the order the record uses them.
                int[] values = {1, 0, 2};
                v = values[Math.min(ints++, values.length - 1)];
            } else if (t == boolean.class) {
                // isForward = true, launchedFromBubble = false.
                v = (booleans++ == 0);
            } else if (t == android.app.ActivityOptions.class) {
                // writeToParcel calls `mActivityOptions.toBundle()`.
                v = android.app.ActivityOptions.makeBasic();
            } else if (t == String.class) {
                v = null;
            }
            args[i] = v;
            shape.append(' ').append(i).append(':').append(n);
        }
        System.out.println("RAYDOLAUNCH MARK obtain-shape " + cls.getSimpleName() + shape);
        try {
            return obtain.invoke(null, args);
        } catch (java.lang.reflect.InvocationTargetException e) {
            throw e.getCause() != null ? e.getCause() : e;
        }
    }

    static void setPrivateField(Class<?> cls, Object o, String name, Object value) throws Throwable {
        java.lang.reflect.Field f = cls.getDeclaredField(name);
        f.setAccessible(true);
        f.set(o, value);
    }

    static void setPrivateFieldIfPresent(Class<?> cls, Object o, String name, Object value) {
        try {
            setPrivateField(cls, o, name, value);
        } catch (Throwable ignored) {
        }
    }

    static Object obtainResume(Class<?> cls) throws Throwable {
        for (java.lang.reflect.Method m : cls.getDeclaredMethods()) {
            if (!m.getName().equals("obtain")) continue;
            Class<?>[] t = m.getParameterTypes();
            m.setAccessible(true);
            Object v = null;
            if (t.length == 3 && t[0] == int.class && t[1] == boolean.class && t[2] == boolean.class) {
                v = m.invoke(null, 2, Boolean.TRUE, Boolean.FALSE);
            } else if (t.length == 2 && t[0] == boolean.class && t[1] == boolean.class) {
                v = m.invoke(null, Boolean.TRUE, Boolean.FALSE);
            }
            if (v != null) return v;
        }
        throw new NoSuchMethodException(cls.getName() + ".obtain(boolean,boolean)");
    }

    /** `static Method` lookup by name and arity, then invoke (framework `@hide`). */
    static Object callStatic(Class<?> cls, String name, Object... args) throws Throwable {
        for (java.lang.reflect.Method m : cls.getDeclaredMethods()) {
            if (!m.getName().equals(name)) continue;
            if (m.getParameterCount() != args.length) continue;
            m.setAccessible(true);
            try {
                return m.invoke(null, args);
            } catch (java.lang.reflect.InvocationTargetException e) {
                throw e.getCause() != null ? e.getCause() : e;
            }
        }
        throw new NoSuchMethodException(cls.getName() + "." + name + "/" + args.length);
    }

    /** Field write that fails loudly (an unset ActivityInfo field is a wrong launch). */
    static void setFieldForce(Class<?> cls, Object o, String name, Object value) {
        for (Class<?> c = cls; c != null && c != Object.class; c = c.getSuperclass()) {
            try {
                java.lang.reflect.Field f = c.getDeclaredField(name);
                f.setAccessible(true);
                f.set(o, value);
                return;
            } catch (NoSuchFieldException ignored) {
            } catch (Throwable t) {
                System.out.println("RAYDOLAUNCH MARK activityinfo-field " + name + " -> " + t);
                return;
            }
        }
        System.out.println("RAYDOLAUNCH MARK activityinfo-field " + name + " -> missing");
    }

    static void setField(Class<?> cls, Object o, String name, Object value) {
        try {
            java.lang.reflect.Field f = cls.getField(name);
            if (value instanceof Integer) f.setInt(o, (Integer) value);
            else if (value instanceof Float) f.setFloat(o, (Float) value);
            else f.set(o, value);
        } catch (Throwable t) {
            System.out.println("RAYDOLAUNCH MARK displayinfo-field " + name + " -> " + t);
        }
    }

    /** Hand a marshalled parcel to the peer-owned `raydo.launch` binder. */
    static void pushToPeer(int code, byte[] bytes, int... offsets) throws Throwable {
        Class<?> sm = Class.forName("android.os.ServiceManager");
        Method get = sm.getDeclaredMethod("getService", String.class);
        get.setAccessible(true);
        IBinder launch = (IBinder) get.invoke(null, "raydo.launch");
        if (launch == null) throw new IllegalStateException("raydo.launch binder is null");
        Parcel data = Parcel.obtain();
        Parcel reply = Parcel.obtain();
        try {
            data.writeInterfaceToken("dev.acos.art.ILaunch");
            data.writeByteArray(bytes);
            for (int offset : offsets) data.writeInt(offset);
            if (!launch.transact(code, data, reply, 0)) {
                throw new IllegalStateException("raydo.launch transact " + code + " returned false");
            }
            reply.readException();
        } finally {
            data.recycle();
            reply.recycle();
        }
    }

    /**
     * Register a reply parcel the peer will replay for `(descriptor, code)`.
     * Used where the host's service codec is not API-34-exact yet; the parcel is
     * produced by the framework class that owns the `writeToParcel`.
     */
    static void pushReplyTemplate(String descriptor, int code, byte[] replyBytes)
            throws Throwable {
        Class<?> sm = Class.forName("android.os.ServiceManager");
        Method get = sm.getDeclaredMethod("getService", String.class);
        get.setAccessible(true);
        IBinder launch = (IBinder) get.invoke(null, "raydo.launch");
        if (launch == null) throw new IllegalStateException("raydo.launch binder is null");
        Parcel data = Parcel.obtain();
        Parcel reply = Parcel.obtain();
        try {
            // The interface token carries the target descriptor, so the peer
            // reads it with the same string16 reader it uses everywhere else.
            data.writeInterfaceToken(descriptor);
            data.writeInt(code);
            data.writeByteArray(replyBytes);
            if (!launch.transact(2, data, reply, 0)) {
                throw new IllegalStateException("raydo.launch template transact returned false");
            }
            reply.readException();
        } finally {
            data.recycle();
            reply.recycle();
        }
    }

    // ---------------------------------------------- scripted activity results

    /**
     * MPROC1: watch for a scripted activity result and deliver it.
     *
     * <p>A session with no installed picker still has to be able to test what
     * the app does with the picture a picker returns. The capture target records
     * the intent; the agent scripts the answer (`resultCode` + a data `Intent`,
     * e.g. an image `content://` URI); this thread turns it into the stock
     * `ActivityResultItem` `ClientTransaction` and hands it to the real
     * `ActivityThread` — `onActivityResult` runs as it would on a device. The
     * file is inside this run's own tree; a JSON parse error is a marker, never
     * a silent drop.
     */
    static void startResultWatcher() {
        Thread t = new Thread(new Runnable() {
            @Override
            public void run() {
                java.io.File file = new java.io.File(sOut, "activity-result.json");
                java.io.File ack = new java.io.File(sOut, "activity-result.ack");
                long lastSeq = -1;
                long lastAttempt = -1;
                while (true) {
                    try {
                        Thread.sleep(50);
                        if (!file.isFile()) continue;
                        String text = readText(file.getPath());
                        if (text.isEmpty()) continue;
                        org.json.JSONObject o = new org.json.JSONObject(text);
                        long seq = o.optLong("capture_seq", -1);
                        long attempt = o.optLong("attempt", 0);
                        if (seq <= 0 || (seq == lastSeq && attempt == lastAttempt)) continue;
                        int requestCode = o.optInt("request_code", 0);
                        int resultCode = o.optInt("result_code", 0);
                        int flags = o.optInt("flags", 0);
                        org.json.JSONObject extras = o.optJSONObject("extras");
                        android.content.Intent data = null;
                        if (!o.isNull("data")
                                || !o.isNull("action")
                                || !o.isNull("mime_type")
                                || flags != 0
                                || (extras != null && extras.length() > 0)) {
                            data = new android.content.Intent();
                            if (!o.isNull("action")) data.setAction(o.optString("action"));
                            // `setData` and `setType` each clear the other on
                            // Android; a picker answer carries both, so they go
                            // in through `setDataAndType` (the framework's own
                            // API for exactly this).
                            if (!o.isNull("data") && !o.isNull("mime_type")) {
                                data.setDataAndType(
                                        android.net.Uri.parse(o.optString("data")),
                                        o.optString("mime_type"));
                            } else if (!o.isNull("data")) {
                                data.setData(android.net.Uri.parse(o.optString("data")));
                            } else if (!o.isNull("mime_type")) {
                                data.setType(o.optString("mime_type"));
                            }
                            if (flags != 0) {
                                data.addFlags(flags);
                            }
                            if (extras != null) {
                                java.util.Iterator<String> keys = extras.keys();
                                while (keys.hasNext()) {
                                    String key = keys.next();
                                    data.putExtra(key, extras.optString(key));
                                }
                            }
                        }
                        ResultOutcome outcome =
                                answerResult(seq, attempt, requestCode, resultCode, data);
                        if (outcome.refusal != null) {
                            // No ack: the host reports `delivered:false`. A
                            // transient refusal leaves the answer unconsumed,
                            // so the next poll resolves the requester again.
                            if (!isTransientRefusal(outcome.refusal)) {
                                lastSeq = seq;
                                lastAttempt = attempt;
                            }
                            System.out.println("RAYDOLAUNCH MARK activity-result-refused"
                                    + " seq=" + seq + " request_code=" + requestCode
                                    + " reason=" + outcome.refusal);
                            System.out.flush();
                            continue;
                        }
                        // Consumed only once acknowledged: a failed write is
                        // retried, and `answerResult` never delivers twice.
                        write(ack, outcome.ack);
                        lastSeq = seq;
                        lastAttempt = attempt;
                        if (outcome.deliveredAttempt != attempt) {
                            System.out.println("RAYDOLAUNCH MARK activity-result-already-delivered"
                                    + " seq=" + seq + " attempt=" + attempt
                                    + " delivered_attempt=" + outcome.deliveredAttempt);
                        } else {
                            System.out.println("RAYDOLAUNCH MARK activity-result-delivered seq="
                                    + seq + " request_code=" + requestCode
                                    + " result_code=" + resultCode
                                    + " data=" + (data == null ? "null"
                                            : String.valueOf(data.getDataString())));
                        }
                        System.out.flush();
                    } catch (Throwable e) {
                        System.out.println("RAYDOLAUNCH MARK activity-result-delivery-error "
                                + unwrap(e));
                        System.out.flush();
                        try {
                            Thread.sleep(200);
                        } catch (InterruptedException ignored) {
                        }
                    }
                }
            }
        });
        t.setDaemon(true);
        t.setName("raydo-result-watcher");
        t.start();
        System.out.println("RAYDOLAUNCH MARK activity-result-watcher started");
        System.out.flush();
    }

    /** How many captures' deliveries are remembered; the host keeps far fewer. */
    static final int MAX_DELIVERED_RESULTS = 256;
    /**
     * Capture sequence number to the answer attempt that was handed to the
     * framework for it, oldest delivery first. Only `raydo-result-watcher`
     * touches it.
     */
    static final java.util.LinkedHashMap<Long, Long> sDeliveredResults =
            new java.util.LinkedHashMap<Long, Long>();

    /** What the watcher does with one answer: write `ack`, or report `refusal`. */
    static final class ResultOutcome {
        final String ack;
        final String refusal;
        /** The attempt the app received for this capture (0 on a refusal). */
        final long deliveredAttempt;

        ResultOutcome(String ack, String refusal, long deliveredAttempt) {
            this.ack = ack;
            this.refusal = refusal;
            this.deliveredAttempt = deliveredAttempt;
        }
    }

    /**
     * Deliver answer `attempt` of capture `captureSeq`, unless an answer to that
     * capture was already handed to the framework: a request gets at most one
     * `ActivityResultItem`. The host may not have seen that delivery's ack in
     * time, so a replacement attempt is acknowledged as `already-delivered`,
     * naming the attempt the app received.
     */
    static ResultOutcome answerResult(long captureSeq, long attempt, int requestCode,
            int resultCode, android.content.Intent data) throws Throwable {
        Long delivered = sDeliveredResults.get(captureSeq);
        if (delivered == null) {
            String refusal = deliverScriptedResult(captureSeq, requestCode, resultCode, data);
            if (refusal != null) return new ResultOutcome(null, refusal, 0);
            delivered = attempt;
            sDeliveredResults.put(captureSeq, delivered);
            while (sDeliveredResults.size() > MAX_DELIVERED_RESULTS) {
                sDeliveredResults.remove(sDeliveredResults.keySet().iterator().next());
            }
        }
        String ack = "{\"capture_seq\":" + captureSeq + ",\"attempt\":" + attempt;
        if (delivered != attempt) {
            ack += ",\"outcome\":\"already-delivered\",\"delivered_attempt\":" + delivered;
        }
        ack += ",\"utc_ms\":" + System.currentTimeMillis() + "}";
        return new ResultOutcome(ack, null, delivered);
    }

    /** Hands one result to the framework (the host-JVM driver test replaces it). */
    interface ResultScheduler {
        void schedule(IBinder token, String resultWho, int requestCode, int resultCode,
                android.content.Intent data) throws Throwable;
    }

    static ResultScheduler sResultScheduler = new ResultScheduler() {
        @Override
        public void schedule(IBinder token, String resultWho, int requestCode, int resultCode,
                android.content.Intent data) throws Throwable {
            scheduleActivityResult(token, resultWho, requestCode, resultCode, data);
        }
    };

    /**
     * Deliver one `ActivityResultItem` to the Activity that made capture
     * `captureSeq` (see {@link #resolveResultTarget}) through the real
     * `IApplicationThread.scheduleTransaction` (the same path AMS uses).
     * Returns null once scheduled, else why no activity may receive it.
     */
    static String deliverScriptedResult(long captureSeq, int requestCode, int resultCode,
            android.content.Intent data) throws Throwable {
        ResultTarget target = resolveResultTarget(captureSeq, requestCode);
        if (target.refusal != null) return target.refusal;
        IBinder token = target.token;
        if (token == null) throw new IllegalStateException("no current activity token");
        // Never hand one activity another's result.
        if (requestCode >= 0 && !activityIsLive(token)) return "requester-gone";
        sResultScheduler.schedule(token, target.resultWho, requestCode, resultCode, data);
        return null;
    }

    /** Schedule the framework's own `ActivityResultItem` for activity `token`. */
    static void scheduleActivityResult(IBinder token, String resultWho, int requestCode,
            int resultCode, android.content.Intent data) throws Throwable {
        // `ResultInfo` has no public constructor on this image (only a `Parcel`
        // one, which is package-private for AMS). Build it the way the wire does:
        // write the fields with the framework's own writers
        // (`ResultInfo.writeToParcel` = String16 who, requestCode, resultCode,
        // data presence + `Intent.writeToParcel`) and let `CREATOR` read them
        // back. Nothing here is a hand-marshalled struct.
        Class<?> riCls = Class.forName("android.app.ResultInfo");
        android.os.Parcel rp = android.os.Parcel.obtain();
        Object resultInfo;
        try {
            rp.writeString(resultWho);
            rp.writeInt(requestCode);
            rp.writeInt(resultCode);
            if (data != null) {
                rp.writeInt(1);
                data.writeToParcel(rp, 0);
            } else {
                rp.writeInt(0);
            }
            rp.setDataPosition(0);
            java.lang.reflect.Field creator = riCls.getField("CREATOR");
            Object c = creator.get(null);
            resultInfo = ((android.os.Parcelable.Creator<?>) c).createFromParcel(rp);
        } finally {
            rp.recycle();
        }
        java.util.ArrayList<Object> list = new java.util.ArrayList<Object>();
        list.add(resultInfo);
        Class<?> itemCls =
                Class.forName("android.app.servertransaction.ActivityResultItem");
        Object item = null;
        for (java.lang.reflect.Method m : itemCls.getDeclaredMethods()) {
            if (!m.getName().equals("obtain")) continue;
            Class<?>[] types = m.getParameterTypes();
            if (types.length != 1 || !java.util.List.class.isAssignableFrom(types[0])) continue;
            m.setAccessible(true);
            item = m.invoke(null, list);
        }
        if (item == null) {
            throw new NoSuchMethodException("ActivityResultItem.obtain(List)");
        }
        Class<?> ctxCls = Class.forName("android.app.servertransaction.ClientTransaction");
        Class<?> iatCls = Class.forName("android.app.IApplicationThread");
        Object tx = ctxCls.getMethod("obtain", iatCls, IBinder.class)
                .invoke(null, sClient, token);
        java.util.ArrayList<Object> callbacks = new java.util.ArrayList<Object>();
        callbacks.add(item);
        setPrivateField(ctxCls, tx, "mActivityCallbacks", callbacks);
        setPrivateField(ctxCls, tx, "mLifecycleStateRequest", null);
        setPrivateFieldIfPresent(ctxCls, tx, "mTransactionItems", callbacks);
        scheduleLocal(tx);
    }

    /** Whether `ActivityThread` still holds an activity record for `token`. */
    static boolean activityIsLive(IBinder token) {
        Object activities = get(sThread, "mActivities");
        return !(activities instanceof java.util.Map)
                || ((java.util.Map<?, ?>) activities).containsKey(token);
    }

    // ------------------------------------------------------------- helpers

    // AOSP `ActivityThread.main`'s per-process mainline-module bootstrap.
    //
    // Hidden framework API (not in the SDK jar this guest source compiles
    // against), so it is reached by reflection the same way `AppMain` reaches
    // `ActivityThread`. A failure is fatal: on a device this call is not
    // guarded either, and a process that boots with null mainline managers
    // dies later in a constructor that names neither the manager nor this
    // call (MODA11Y7). The image dex is the authority for both the entry point
    // (`framework/classes.dex` `ActivityThread.main` insn 001c,
    // `invoke-static {}, Landroid/app/ActivityThread;.initializeMainlineModules:()V`)
    // and the list it installs.
    static void initializeMainlineModules() throws Throwable {
        try {
            Class<?> at = Class.forName("android.app.ActivityThread");
            Method init = at.getDeclaredMethod("initializeMainlineModules");
            init.setAccessible(true);
            init.invoke(null);
            System.out.println("RAYDOLAUNCH MARK mainline-modules initialized");
        } catch (InvocationTargetException e) {
            throw e.getCause() != null ? e.getCause() : e;
        }
    }

    static void set(Object o, String name, Object value) {
        for (Class<?> c = o.getClass(); c != null; c = c.getSuperclass()) {
            try {
                Field f = c.getDeclaredField(name);
                f.setAccessible(true);
                f.set(o, value);
                return;
            } catch (NoSuchFieldException ignored) {
            } catch (Throwable ignored) {
                return;
            }
        }
    }

    static Throwable unwrap(Throwable t) {
        while (t instanceof InvocationTargetException && t.getCause() != null) t = t.getCause();
        return t;
    }

    static String esc(String s) {
        return s.replace("\\", "\\\\").replace("\"", "\\\"")
                .replace("\n", "\\n").replace("\r", "\\r").replace("\t", "\\t");
    }

    /**
     * R4 evidence: the fatal throwable's own stack plus every cause's class,
     * message and stack. The one-line `message` names only the outermost
     * wrapper ("Unable to create application …"), which hides the real first
     * failing call that the cause carries.
     */
    static String crashDetail(Throwable t) {
        Throwable u = unwrap(t);
        StringBuilder b = new StringBuilder(1024);
        b.append(",\"exception\":\"").append(esc(u.getClass().getName())).append("\"");
        b.append(",\"stack\":").append(stackJson(u, 24));
        b.append(",\"causes\":[");
        Throwable c = u.getCause();
        boolean first = true;
        int guard = 0;
        while (c != null && c != u && guard++ < 8) {
            if (!first) b.append(',');
            first = false;
            b.append("{\"class\":\"").append(esc(c.getClass().getName()))
                    .append("\",\"message\":\"").append(esc(String.valueOf(c.getMessage())))
                    .append("\",\"stack\":").append(stackJson(c, 16)).append('}');
            Throwable next = c.getCause();
            if (next == c) break;
            c = next;
        }
        b.append("]");
        return b.toString();
    }

    static String stackJson(Throwable t, int max) {
        StackTraceElement[] frames = t.getStackTrace();
        StringBuilder b = new StringBuilder(256);
        b.append('[');
        int n = Math.min(frames.length, max);
        for (int i = 0; i < n; i++) {
            if (i > 0) b.append(',');
            b.append('"').append(esc(String.valueOf(frames[i]))).append('"');
        }
        b.append(']');
        return b.toString();
    }

    static void write(File f, String s) throws Exception {
        FileOutputStream out = new FileOutputStream(f);
        try {
            out.write(s.getBytes("UTF-8"));
        } finally {
            out.close();
        }
    }

    /**
     * R3: `RAYDOLAUNCH_CRASH_TEST` — deliberately fault the guest once it is up.
     *
     * <p>`segv` = store to an unmapped page on the main thread (SIGSEGV), `abort`
     * = SIGABRT, `thread` = the SIGSEGV on a secondary thread named
     * `raydo-crash-test` (proves the faulting thread name is captured, not the
     * main thread's). Unset: nothing happens. Only the launch guest calls this.
     */
    static void crashTestIfRequested(Object thread, Object activity) {
        String mode = System.getenv("RAYDOLAUNCH_CRASH_TEST");
        if (mode == null || mode.isEmpty()) return;
        mode = mode.trim();
        System.out.println("RAYDOLAUNCH MARK crash-test mode=" + mode);
        System.out.flush();
        if (mode.equals("main")) {
            // The fault on the framework's main thread (the thread a UI bug
            // usually faults on), posted so the looper is the one running it.
            new android.os.Handler(android.os.Looper.getMainLooper()).post(new Runnable() {
                public void run() {
                    System.out.println("RAYDOLAUNCH MARK crash-test-main tid="
                            + android.os.Process.myTid());
                    System.out.flush();
                    Nat.crashTest(0);
                }
            });
            return;
        }
        if (mode.equals("thread")) {
            Thread t = new Thread(new Runnable() {
                public void run() {
                    System.out.println("RAYDOLAUNCH MARK crash-test-thread tid="
                            + android.os.Process.myTid());
                    System.out.flush();
                    Nat.crashTest(0);
                }
            }, "raydo-crash-test");
            t.start();
            try {
                t.join(5000);
            } catch (InterruptedException ignored) {
            }
            return;
        }
        Nat.crashTest(mode.equals("abort") ? 1 : 0);
    }

    /**
     * CAMERA3 Option A: guest-side frame-sink binder registered once per app
     * process under {@code raydo.camera.frame_sink}. The host {@code hw.camera}
     * Session Controller drives stream registration, frame delivery, and stream
     * teardown over ordered oneway deliveries while pixels are written directly
     * into the app's own local {@code Surface} ({@code ANativeWindow}).
     */
    private static final String CAMERA_SINK_SERVICE = "raydo.camera.frame_sink";
    private static final String CAMERA_SINK_DESCRIPTOR = "dev.raydo.camera.ICameraFrameSink";
    private static final int CAMERA_SINK_OP_REGISTER = 1;
    private static final int CAMERA_SINK_OP_DELIVER = 2;
    private static final int CAMERA_SINK_OP_RELEASE = 3;
    private static final int CAMERA_SINK_OP_DELIVER_FD = 4;
    private static android.os.Binder sCameraFrameSink;
    private static final java.util.HashMap<Integer, android.view.Surface> sCameraSinkSurfaces =
            new java.util.HashMap<Integer, android.view.Surface>();

    static void registerCameraFrameSink() {
        try {
            sCameraFrameSink = new android.os.Binder() {
                @Override
                protected boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                        throws android.os.RemoteException {
                    if (code == CAMERA_SINK_OP_REGISTER) {
                        data.enforceInterface(CAMERA_SINK_DESCRIPTOR);
                        int streamId = data.readInt();
                        android.view.Surface surface =
                                android.view.Surface.CREATOR.createFromParcel(data);
                        int width = data.readInt();
                        int height = data.readInt();
                        int rc = RenderNat.cameraSinkRegister(streamId, surface, width, height);
                        if (rc != 0) {
                            System.out.println("RAYDOLAUNCH WARN camera-sink register stream="
                                    + streamId + " rc=" + rc);
                        }
                        if (surface != null) {
                            synchronized (sCameraSinkSurfaces) {
                                android.view.Surface prev =
                                        sCameraSinkSurfaces.put(streamId, surface);
                                if (prev != null) prev.release();
                            }
                        }
                        return true;
                    }
                    if (code == CAMERA_SINK_OP_DELIVER) {
                        data.enforceInterface(CAMERA_SINK_DESCRIPTOR);
                        int streamId = data.readInt();
                        int width = data.readInt();
                        int height = data.readInt();
                        long frameNumber = data.readLong();
                        long timestampNs = data.readLong();
                        int patternId = data.readInt();
                        int rc = RenderNat.cameraSinkDeliver(
                                streamId, width, height, frameNumber, timestampNs, patternId);
                        if (rc != 0) {
                            System.out.println("RAYDOLAUNCH WARN camera-sink deliver stream="
                                    + streamId + " frame=" + frameNumber + " rc=" + rc);
                        }
                        return true;
                    }
                    if (code == CAMERA_SINK_OP_DELIVER_FD) {
                        data.enforceInterface(CAMERA_SINK_DESCRIPTOR);
                        int streamId = data.readInt();
                        int width = data.readInt();
                        int height = data.readInt();
                        long frameNumber = data.readLong();
                        long timestampNs = data.readLong();
                        int patternId = data.readInt();
                        android.os.ParcelFileDescriptor pfd = data.readFileDescriptor();
                        int rc = -1;
                        try {
                            int fd = pfd != null ? pfd.getFd() : -1;
                            rc = RenderNat.cameraSinkDeliverFd(
                                    streamId, width, height, frameNumber, timestampNs, patternId, fd);
                        } finally {
                            if (pfd != null) {
                                try {
                                    pfd.close();
                                } catch (Throwable ignored) {
                                }
                            }
                        }
                        if (rc != 0) {
                            System.out.println("RAYDOLAUNCH WARN camera-sink deliverFd stream="
                                    + streamId + " frame=" + frameNumber + " rc=" + rc);
                        }
                        return true;
                    }
                    if (code == CAMERA_SINK_OP_RELEASE) {
                        data.enforceInterface(CAMERA_SINK_DESCRIPTOR);
                        int streamId = data.readInt();
                        RenderNat.cameraSinkRelease(streamId);
                        synchronized (sCameraSinkSurfaces) {
                            if (streamId < 0) {
                                for (android.view.Surface s : sCameraSinkSurfaces.values()) {
                                    if (s != null) s.release();
                                }
                                sCameraSinkSurfaces.clear();
                            } else {
                                android.view.Surface s = sCameraSinkSurfaces.remove(streamId);
                                if (s != null) s.release();
                            }
                        }
                        return true;
                    }
                    return super.onTransact(code, data, reply, flags);
                }
            };
            Class<?> sm = Class.forName("android.os.ServiceManager");
            Method add = sm.getMethod("addService", String.class, IBinder.class);
            add.invoke(null, CAMERA_SINK_SERVICE, sCameraFrameSink);
        } catch (Throwable t) {
            System.out.println("RAYDOLAUNCH WARN camera-sink register failed: " + t);
        }
    }
}
