package android.view;

import android.content.res.TypedArray;
import android.graphics.Canvas;
import android.graphics.PorterDuff;
import android.graphics.RecordingCanvas;
import android.graphics.RenderEffect;
import android.graphics.RenderEffectOverlay;
import android.graphics.RenderNode;
import android.util.DisplayMetrics;
import android.view.animation.AnimationUtils;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.WeakHashMap;

/**
 * Draws a window that needs {@link RenderNode}s. An Raydo window has a software
 * canvas, and a software canvas cannot draw a node, its blur or its shadow.
 *
 * <pre>
 *   ViewRootImpl.drawSoftware -> drawWindow
 *     window not switched:  View.draw(canvas), as in stock Android
 *        a node was drawn, or a node has a RenderEffect or a shadow?
 *          no:  done, nothing changed
 *          yes: switch the window, draw it again
 *     window switched:      record all views into one root node (as
 *                           ThreadedRenderer does), then replay it into the
 *                           canvas with hwui's own code (window_replay.c)
 * </pre>
 *
 * A switched window stays switched until it closes. When the native part does not
 * know the libhwui build, no window switches and the stock exception stays.
 */
public final class RenderNodeOverlay implements Runnable {
    private static final int PFLAG_DRAWN = 0x20;
    private static final int PFLAG_DRAWING_CACHE_VALID = 0x8000;
    private static final int PFLAG_INVALIDATED = 0x80000000;

    private static final Field ATTACH_INFO = field(View.class, "mAttachInfo");
    private static final Field PRIVATE_FLAGS = field(View.class, "mPrivateFlags");
    private static final Field RECREATE = field(View.class, "mRecreateDisplayList");
    private static final Method UPDATE_NODE = method(View.class, "updateDisplayListIfDirty");
    private static final Field RENDERER = field(ATTACH_INFO.getType(), "mThreadedRenderer");
    private static final Field ACCELERATED = field(ATTACH_INFO.getType(), "mHardwareAccelerated");
    private static final Field ANIMATING = field(ATTACH_INFO.getType(), "mPendingAnimatingRenderNodes");
    private static final Field WINDOW_LEFT = field(ATTACH_INFO.getType(), "mWindowLeft");
    private static final Field WINDOW_TOP = field(ATTACH_INFO.getType(), "mWindowTop");
    private static final Field TREE_OBSERVER = field(ATTACH_INFO.getType(), "mTreeObserver");
    private static final Field HANDLER = field(ATTACH_INFO.getType(), "mHandler");
    private static final Method CAPTURE_FRAME_COMMIT = method(
            ViewTreeObserver.class, "captureFrameCommitCallbacks");
    private static final Field NODE_POINTER = field(RenderNode.class, "mNativeRenderNode");
    private static final Field EFFECT_POINTER = field(RenderEffect.class, "mNativeRenderEffect");
    private static final Method SET_EFFECT = method(
            RenderNode.class, "nSetRenderEffect", long.class, long.class);
    private static final Field NODE_HOST = field(RenderNode.class, "mAnimationHost");
    private static final Field HOST_VIEW = field("android.view.ViewAnimationHostBridge", "mView");
    private static final Field CANVAS_POINTER = field(
            Canvas.class.getSuperclass(), "mNativeCanvasWrapper");

    private static final WeakHashMap<View, RenderNodeOverlay> WINDOWS = new WeakHashMap<>();
    /** Nodes with a RenderEffect: {the effect, the node size that it was made for}. */
    private static final WeakHashMap<RenderNode, Object[]> EFFECTS = new WeakHashMap<>();
    /** Nodes without a view that were raised. */
    private static final WeakHashMap<RenderNode, Boolean> RAISED = new WeakHashMap<>();
    /** Nodes that have asked for position updates. */
    private static final WeakHashMap<RenderNode, Boolean> POSITION_NODES = new WeakHashMap<>();
    private static final Field NODE_POSITION_LISTENER = field(
            RenderNode.class, "mCompositePositionUpdateListener");
    private static final Method POSITION_CHANGED = method(
            "android.graphics.RenderNode$PositionUpdateListener", "positionChanged",
            long.class, int.class, int.class, int.class, int.class);
    private static final ThreadLocal<RenderNodeOverlay> DRAWING = new ThreadLocal<>();

    private Canvas canvas;
    private boolean needed;
    private RenderNode root;
    private long replay;
    private final float[] light = new float[5];
    private DisplayMetrics display;
    private List<Runnable> commitCallbacks;

    private RenderNodeOverlay() {}

    private RenderNodeOverlay(List<Runnable> commitCallbacks) {
        this.commitCallbacks = commitCallbacks;
    }

    @Override
    public void run() {
        List<Runnable> callbacks = commitCallbacks;
        if (callbacks == null) return;
        for (int i = 0; i < callbacks.size(); i++) {
            callbacks.get(i).run();
        }
    }

    private static native boolean nAvailable();

    private static native long nOpen(long root);

    private static native void nAnimate(long replay, long node);

    private static native long nDraw(long replay, long canvas, int width, int height,
            long frameTimeNanos, float lightX, float lightY, float lightZ, float lightRadius,
            float ambientAlpha, float spotAlpha);

    private static native void nClose(long replay);

    /** {@code Canvas.drawRenderNode} on a canvas that is not a recording canvas. */
    public static void drawRenderNode(Canvas canvas, RenderNode node) {
        RenderNodeOverlay window = DRAWING.get();
        if (window == null || window.canvas != canvas || !nAvailable()) {
            throw new IllegalArgumentException(
                    "Software rendering doesn't support drawRenderNode");
        }
        window.needed = true;
    }

    /** {@code RenderNode.setRenderEffect}. */
    public static void onRenderEffect(RenderNode node, Object effect) {
        remember(EFFECTS, node, effect == null ? null : new Object[] {effect, null});
    }

    /**
     * {@code RenderNode.setElevation}. A node without a view is one that the app
     * draws itself (a Compose layer). The shadow of a view does not count.
     */
    public static void onElevation(RenderNode node, float elevation) {
        if (get(NODE_HOST, node) == null) {
            remember(RAISED, node, elevation > 0 ? true : null);
        }
    }

    /** {@code RenderNode.addPositionUpdateListener}: remember the node for software frames. */
    public static void onPositionListener(RenderNode node, Object listener) {
        synchronized (WINDOWS) {
            POSITION_NODES.put(node, Boolean.TRUE);
        }
    }

    /** Notify the position listeners of the nodes in a software window. */
    private static void notifyPositionListeners(View view) {
        View root = view.getRootView();
        List<RenderNode> nodes = new ArrayList<>();
        synchronized (WINDOWS) {
            nodes.addAll(POSITION_NODES.keySet());
        }
        for (int i = 0; i < nodes.size(); i++) {
            RenderNode node = nodes.get(i);
            Object host = get(NODE_HOST, node);
            View owner = host == null ? null : (View) get(HOST_VIEW, host);
            if (owner == null || owner.getRootView() != root
                    || !owner.isAttachedToWindow() || !owner.isShown()) {
                continue;
            }
            Object listener = get(NODE_POSITION_LISTENER, node);
            if (listener != null) {
                call(POSITION_CHANGED, listener, 0L, 0, 0, 0, 0);
            }
        }
    }

    private static <T> void remember(WeakHashMap<RenderNode, T> nodes, RenderNode node, T value) {
        synchronized (WINDOWS) {
            if (value != null) {
                nodes.put(node, value);
            } else if (!nodes.isEmpty()) {
                nodes.remove(node);
            }
        }
    }

    /** {@code View.canHaveDisplayList}: also true in a switched window. */
    public static boolean canHaveDisplayList(View view) {
        Object info = get(ATTACH_INFO, view);
        return info != null
                && (get(RENDERER, info) != null || (Boolean) get(ACCELERATED, info));
    }

    /**
     * The answer of {@code isHardwareAccelerated()} for framework code that gives
     * work to the RenderThread. No Raydo window has one.
     */
    public static boolean hasRenderThread(Object viewOrCanvas) {
        return false;
    }

    /** What the RenderNodes of a window became: "replay", "lost" or null. */
    public static String state(View view) {
        synchronized (WINDOWS) {
            RenderNodeOverlay window = WINDOWS.get(view);
            return window == null ? null : window.replay != 0 ? "replay" : "lost";
        }
    }

    /**
     * Drain and dispatch {@code ViewTreeObserver.registerFrameCommitCallback} listeners
     * after {@code Surface.unlockCanvasAndPost} commits a software frame.
     */
    public static void onSoftwareFrameCommitted(Object attachInfo) {
        if (attachInfo == null) return;
        Object observer = get(TREE_OBSERVER, attachInfo);
        if (observer == null) return;
        @SuppressWarnings("unchecked")
        List<Runnable> callbacks = (List<Runnable>) call(CAPTURE_FRAME_COMMIT, observer);
        if (callbacks == null || callbacks.isEmpty()) return;
        android.os.Handler handler = (android.os.Handler) get(HANDLER, attachInfo);
        if (handler == null) return;
        handler.postAtFrontOfQueue(new RenderNodeOverlay(callbacks));
    }

    /**
     * {@code mView.draw(canvas)} in {@code ViewRootImpl.drawSoftware}. The frame that
     * switches the window covers only the dirty area, so a full frame follows it.
     */
    public static void drawWindow(View view, Canvas canvas) {
        RenderNodeOverlay window;
        synchronized (WINDOWS) {
            window = WINDOWS.get(view);
        }
        if (window != null && window.replay != 0) {
            window.drawReplay(view, canvas);
            return;
        }
        if (window == null) {
            window = new RenderNodeOverlay();
        }
        window.canvas = canvas;
        int save = canvas.save();
        DRAWING.set(window);
        try {
            notifyPositionListeners(view);
            view.draw(canvas);
        } finally {
            DRAWING.remove();
            window.canvas = null;
        }
        canvas.restoreToCount(save);
        if (!window.needed && !hasLostNode(view)) {
            return;
        }
        synchronized (WINDOWS) {
            WINDOWS.put(view, window);
        }
        if (!nAvailable()) {
            return;
        }
        window.open(view);
        canvas.drawColor(0, PorterDuff.Mode.CLEAR);
        window.drawReplay(view, canvas);
        view.invalidate();
    }

    /**
     * Whether {@code view}'s window shows a node whose effect or shadow is not drawn.
     * A node without a view can be in any window, so it counts for all of them.
     */
    private static boolean hasLostNode(View view) {
        synchronized (WINDOWS) {
            for (RenderNode node : EFFECTS.keySet()) {
                Object host = get(NODE_HOST, node);
                View owner = host == null ? null : (View) get(HOST_VIEW, host);
                if (owner == null ? node.hasDisplayList()
                        : owner.getRootView() == view && owner.isShown()) {
                    return true;
                }
            }
            for (RenderNode node : RAISED.keySet()) {
                if (node.hasDisplayList() && node.hasShadow() && node.getAlpha() > 0) {
                    return true;
                }
            }
        }
        return false;
    }

    private void open(View view) {
        set(ACCELERATED, get(ATTACH_INFO, view), true);
        root = (RenderNode) call(method(RenderNode.class, "adopt", long.class), null,
                call(method(android.graphics.HardwareRenderer.class, "nCreateRootRenderNode"), null));
        root.setClipToBounds(false);
        replay = nOpen((Long) get(NODE_POINTER, root));
        readLight(view);
        markDirty(view);
    }

    /** Make every view record its node again. */
    private static void markDirty(View view) {
        int flags = (Integer) get(PRIVATE_FLAGS, view);
        set(PRIVATE_FLAGS, view, (flags | PFLAG_INVALIDATED) & ~PFLAG_DRAWING_CACHE_VALID);
        if (view instanceof ViewGroup) {
            ViewGroup group = (ViewGroup) view;
            for (int i = 0; i < group.getChildCount(); i++) {
                markDirty(group.getChildAt(i));
            }
        }
    }

    /** Record what changed ({@code ThreadedRenderer.updateRootDisplayList}) and replay it. */
    private void drawReplay(View view, Canvas canvas) {
        int width = canvas.getWidth();
        int height = canvas.getHeight();
        int flags = (Integer) get(PRIVATE_FLAGS, view) | PFLAG_DRAWN;
        set(RECREATE, view, (flags & PFLAG_INVALIDATED) != 0);
        set(PRIVATE_FLAGS, view, flags & ~PFLAG_INVALIDATED);
        RenderNode content = (RenderNode) call(UPDATE_NODE, view);
        set(RECREATE, view, false);
        RecordingCanvas recording = root.beginRecording(width, height);
        try {
            recording.enableZ();
            recording.drawRenderNode(content);
            recording.disableZ();
        } finally {
            root.endRecording();
        }
        sizeEffects();
        Object info = get(ATTACH_INFO, view);
        List<?> animating = (List<?>) get(ANIMATING, info);
        if (animating != null) {
            for (Object node : animating) {
                nAnimate(replay, (Long) get(NODE_POINTER, node));
            }
            animating.clear();
        }
        if (display == null || root.getWidth() != width || root.getHeight() != height) {
            display = new DisplayMetrics();
            view.getDisplay().getRealMetrics(display);
        }
        root.setPosition(0, 0, width, height);
        float ratio = Math.min(display.widthPixels, display.heightPixels) / (450f * display.density);
        long next = nDraw(replay, (Long) get(CANVAS_POINTER, canvas), width, height,
                AnimationUtils.currentAnimationTimeMillis() * 1_000_000L,
                display.widthPixels / 2f - (Integer) get(WINDOW_LEFT, info),
                light[0] - (Integer) get(WINDOW_TOP, info),
                light[1] * (ratio + 2) / 3f, light[2], light[3], light[4]);
        if (next == 0) {
            view.invalidate();
        } else if (next > 0) {
            view.postInvalidateDelayed(next / 1_000_000L);
        }
    }

    /** Give each node whose size changed the blur for that size, see {@link RenderEffectOverlay}. */
    private static void sizeEffects() {
        synchronized (WINDOWS) {
            for (Map.Entry<RenderNode, Object[]> entry : EFFECTS.entrySet()) {
                RenderNode node = entry.getKey();
                Object[] effect = entry.getValue();
                String size = node.getWidth() + "x" + node.getHeight() + node.getClipToBounds();
                if (size.equals(effect[1])) {
                    continue;
                }
                effect[1] = size;
                RenderEffect sized = RenderEffectOverlay.forSize((RenderEffect) effect[0],
                        node.getWidth(), node.getHeight(), node.getClipToBounds());
                if (sized != null) {
                    call(SET_EFFECT, null, get(NODE_POINTER, node), get(EFFECT_POINTER, sized));
                }
            }
        }
    }

    /** The theme's light source, as in {@code ThreadedRenderer}. */
    private void readLight(View view) {
        try {
            Class<?> styleable = Class.forName("com.android.internal.R$styleable");
            TypedArray a = view.getContext().obtainStyledAttributes(
                    null, (int[]) styleable.getField("Lighting").get(null), 0, 0);
            light[0] = a.getDimension(styleable.getField("Lighting_lightY").getInt(null), 0);
            light[1] = a.getDimension(styleable.getField("Lighting_lightZ").getInt(null), 0);
            light[2] = a.getDimension(styleable.getField("Lighting_lightRadius").getInt(null), 0);
            light[3] = a.getFloat(styleable.getField("Lighting_ambientShadowAlpha").getInt(null), 0);
            light[4] = a.getFloat(styleable.getField("Lighting_spotShadowAlpha").getInt(null), 0);
            a.recycle();
        } catch (ReflectiveOperationException e) {
            throw new IllegalStateException("RenderNode overlay", e);
        }
    }

    /**
     * {@code ViewRootImpl.destroyHardwareRenderer}. hwui aborts when a node dies with
     * a layer, so the empty root is synced once more to free the layers here.
     */
    public static void closeWindow(Object viewRoot) {
        View view = (View) get(field(viewRoot.getClass(), "mView"), viewRoot);
        RenderNodeOverlay window;
        synchronized (WINDOWS) {
            window = view == null ? null : WINDOWS.remove(view);
        }
        if (window == null || window.replay == 0) {
            return;
        }
        window.root.beginRecording();
        window.root.endRecording();
        nClose(window.replay);
        window.replay = 0;
        set(ACCELERATED, get(field(viewRoot.getClass(), "mAttachInfo"), viewRoot), false);
    }

    private static Field field(String owner, String name) {
        try {
            return field(Class.forName(owner), name);
        } catch (ClassNotFoundException e) {
            throw new IllegalStateException("RenderNode overlay", e);
        }
    }

    private static Field field(Class<?> owner, String name) {
        try {
            Field field = owner.getDeclaredField(name);
            field.setAccessible(true);
            return field;
        } catch (NoSuchFieldException e) {
            throw new IllegalStateException("RenderNode overlay", e);
        }
    }

    private static Method method(String owner, String name, Class<?>... parameters) {
        try {
            return method(Class.forName(owner), name, parameters);
        } catch (ClassNotFoundException e) {
            throw new IllegalStateException("RenderNode overlay", e);
        }
    }

    private static Method method(Class<?> owner, String name, Class<?>... parameters) {
        try {
            Method method = owner.getDeclaredMethod(name, parameters);
            method.setAccessible(true);
            return method;
        } catch (NoSuchMethodException e) {
            throw new IllegalStateException("RenderNode overlay", e);
        }
    }

    private static Object get(Field field, Object owner) {
        try {
            return field.get(owner);
        } catch (IllegalAccessException e) {
            throw new IllegalStateException("RenderNode overlay", e);
        }
    }

    private static void set(Field field, Object owner, Object value) {
        try {
            field.set(owner, value);
        } catch (IllegalAccessException e) {
            throw new IllegalStateException("RenderNode overlay", e);
        }
    }

    /** Call a method; an exception of the app's own drawing code comes out unchanged. */
    private static Object call(Method method, Object owner, Object... arguments) {
        try {
            return method.invoke(owner, arguments);
        } catch (InvocationTargetException e) {
            return rethrow(e.getCause());
        } catch (IllegalAccessException e) {
            throw new IllegalStateException("RenderNode overlay", e);
        }
    }

    @SuppressWarnings("unchecked")
    private static <T extends Throwable> Object rethrow(Throwable cause) throws T {
        throw (T) cause;
    }
}
