package dev.acos.art;

/**
 * JNI bridge into the Raydo ART substrate shim
 * (crates/raydo-art/shim/render_shim.c, LD_PRELOAD-ed as
 * {@code /data/app/libacosart.so}).
 *
 * The same object also dlopens libandroid_runtime.so + libhwui.so into the
 * *default* linker namespace in its constructor, which is what makes the
 * framework's exported {@code android::register_*_JNIEnv} entry points
 * reachable at all (see results/art-feasibility/E2D.md).
 */
public final class RenderNat {
    private RenderNat() {}

    /** Load the substrate shim (already LD_PRELOADed; this binds JNI lookup). */
    public static void load() { System.load("/data/app/libacosart.so"); }

    /**
     * Resolve and call an exported {@code android::register_*_*(_JNIEnv*)} entry
     * point. Returns 1 on success, 0 if the symbol is missing, -1 if the call
     * left a Java exception pending.
     */
    public static native int register(String plainName);

    /** Resolve an exported symbol, for diagnostics. */
    public static native long sym(String plainName);

    /** Native-bridge pre-initialization for a translated arm64 child process. */
    public static native int armPreInitializeBridge(String appDataDir);

    /** Route translated guest native free callbacks through libndk_translation. */
    public static native int installGuestFreeFunction();

    /** Fork this process; returns child pid (>0), 0 in the child, or <0 on error. */
    public static native int forkProcess();

    /** Wait for a forked child and return its exit status (128 + signal on a signal). */
    public static native int waitForChild(int pid);

    /**
     * CAMERA3 Option A: attach to the app's local {@code Surface} ({@code ANativeWindow})
     * for {@code streamId} so frames can be dequeued, filled, and queued in-process.
     */
    public static native int cameraSinkRegister(int streamId, Object surface, int width, int height);

    /**
     * CAMERA3 Option A: dequeue a buffer on {@code streamId}, write the deterministic
     * Raydo test pattern for {@code (frameNumber, timestampNs, patternId)}, and queue it.
     */
    public static native int cameraSinkDeliver(
            int streamId, int width, int height, long frameNumber, long timestampNs, int patternId);

    /**
     * CAMERA4: dequeue a buffer on {@code streamId} and populate it from the
     * host-provided {@code raydo_cam_frame_blob_t} memfd {@code fd} (supporting
     * {@code YUV_420_888}, {@code BLOB}/JPEG, and {@code RGBA_8888}).
     */
    public static native int cameraSinkDeliverFd(
            int streamId,
            int width,
            int height,
            long frameNumber,
            long timestampNs,
            int patternId,
            int fd);

    /**
     * CAMERA3 Option A: disconnect and release {@code streamId} ({@code < 0} releases all).
     */
    public static native int cameraSinkRelease(int streamId);

    /**
     * Bind the natives of {@code android.os.PerformanceHintManager} to the
     * local fake performance-hint manager. Returns 1 on success, -1 on error.
     */
    public static native int registerPerformanceHint();

    /**
     * Bind the natives of {@code android.view.TextureViewOverlay}. Returns 1 on
     * success, 0 when the sysroot has no such class, -1 on a missing symbol.
     */
    public static native int registerTextureView();

    /**
     * Bind the natives of {@code android.view.RenderNodeOverlay} (window_replay.c).
     * Returns 1 on success, 0 when the sysroot has no such class, -1 on an error.
     */
    public static native int registerWindowReplay();

    /**
     * EMU-C: shift the guest's realtime clocks ({@code CLOCK_REALTIME},
     * {@code gettimeofday}, {@code time}) by {@code offsetMs} milliseconds.
     * Returns 1 when the shim applied it, 0 when the shim symbol is missing.
     */
    public static native int setTimeOffset(long offsetMs);
}
