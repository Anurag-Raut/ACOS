package android.view;

import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Matrix;
import android.graphics.Paint;
import android.graphics.RectF;
import android.graphics.SurfaceTexture;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.util.WeakHashMap;

/**
 * Draws a {@link TextureView} on a software window canvas. The stock class makes
 * its {@link SurfaceTexture} and draws only on a hardware canvas, which an ACOS
 * window never has. This class does the same steps with a CPU copy of the newest
 * buffer: create the texture, tell the listener, take the buffer, draw it.
 *
 * <p>All calls are on the UI thread, as in the stock class.
 */
public final class TextureViewOverlay {
    private static final int FLIP_H = 1;
    private static final int FLIP_V = 2;
    private static final int ROT_90 = 4;

    private static final WeakHashMap<TextureView, TextureViewOverlay> STATES = new WeakHashMap<>();
    private static final Field SURFACE = field("mSurface");
    private static final Field UPDATE_SURFACE = field("mUpdateSurface");
    private static final Field UPDATE_LAYER = field("mUpdateLayer");
    private static final Field LOCK = field("mLock");
    private static final Field UPDATE_LISTENER = field("mUpdateListener");
    private static final Field LAYER_PAINT = field(View.class, "mLayerPaint");
    private static final Method CREATE_NATIVE_WINDOW = createNativeWindow();

    private final int[] info = new int[7];
    private boolean attached;
    private Bitmap frame;

    private TextureViewOverlay() {}

    /** The view, not a GL context, takes the buffers of {@code texture}. */
    private static native void attach(SurfaceTexture texture);

    private static native void detach(SurfaceTexture texture);

    /**
     * The newest buffer of {@code texture}, or 0 when there is none. {@code info}
     * receives width, height, the crop (left, top, right, bottom) and the buffer
     * transform. {@link #copy} releases the buffer.
     */
    private static native long acquire(SurfaceTexture texture, int[] info);

    private static native boolean copy(long buffer, Bitmap bitmap);

    /** {@code TextureView.draw} on a canvas that is not hardware accelerated. */
    public static void draw(TextureView view, Canvas canvas) {
        if (canvas.isHardwareAccelerated() || !view.isAttachedToWindow()) {
            return;
        }
        TextureViewOverlay state = STATES.get(view);
        if (state == null) {
            state = new TextureViewOverlay();
            STATES.put(view, state);
        }
        try {
            state.prepare(view);
            state.update(view);
            Paint layer = (Paint) LAYER_PAINT.get(view);
            state.paint(canvas, view.getWidth(), view.getHeight(), view.getTransform(null),
                    layer == null ? new Paint() : new Paint(layer), view.isOpaque());
        } catch (ReflectiveOperationException e) {
            throw new IllegalStateException("TextureView overlay", e);
        }
    }

    /**
     * {@code TextureView.getLayerType}. In a software window {@code View.draw} would
     * draw a view with a hardware layer through an opaque drawing cache, which hides
     * the window behind a transformed picture. The view draws itself there.
     */
    public static int layerType(TextureView view) {
        return view.isHardwareAccelerated() ? View.LAYER_TYPE_HARDWARE : View.LAYER_TYPE_NONE;
    }

    /** {@code TextureView.getBitmap}: the frame without the transform of the view. */
    public static void copyInto(TextureView view, Bitmap bitmap) {
        if (bitmap == null || view.isHardwareAccelerated() || !view.isAvailable()) {
            return;
        }
        TextureViewOverlay state = STATES.get(view);
        if (state == null) {
            return;
        }
        try {
            state.update(view);
        } catch (ReflectiveOperationException e) {
            throw new IllegalStateException("TextureView overlay", e);
        }
        state.paint(new Canvas(bitmap), bitmap.getWidth(), bitmap.getHeight(), null, new Paint(),
                view.isOpaque());
    }

    /** {@code TextureView.destroyHardwareLayer}: give the texture back. */
    public static void destroy(TextureView view) {
        TextureViewOverlay state = STATES.remove(view);
        if (state != null && state.attached && view.isAvailable()) {
            detach(view.getSurfaceTexture());
        }
    }

    private void prepare(TextureView view) throws ReflectiveOperationException {
        SurfaceTexture texture = view.getSurfaceTexture();
        boolean created = texture == null;
        if (created) {
            texture = new SurfaceTexture(false);
            SURFACE.set(view, texture);
            CREATE_NATIVE_WINDOW.invoke(view, texture);
        }
        if (!attached || created || UPDATE_SURFACE.getBoolean(view)) {
            attached = true;
            frame = null;
            attach(texture);
            UPDATE_SURFACE.setBoolean(view, false);
            texture.setDefaultBufferSize(view.getWidth(), view.getHeight());
            synchronized (LOCK.get(view)) {
                UPDATE_LAYER.setBoolean(view, true);
            }
        }
        texture.setOnFrameAvailableListener(
                (SurfaceTexture.OnFrameAvailableListener) UPDATE_LISTENER.get(view),
                view.getHandler());
        TextureView.SurfaceTextureListener listener = view.getSurfaceTextureListener();
        if (created && listener != null) {
            listener.onSurfaceTextureAvailable(texture, view.getWidth(), view.getHeight());
        }
    }

    private void update(TextureView view) throws ReflectiveOperationException {
        synchronized (LOCK.get(view)) {
            if (!UPDATE_LAYER.getBoolean(view)) {
                return;
            }
            UPDATE_LAYER.setBoolean(view, false);
        }
        SurfaceTexture texture = view.getSurfaceTexture();
        long buffer = acquire(texture, info);
        if (buffer != 0) {
            if (frame == null || frame.getWidth() != info[0] || frame.getHeight() != info[1]) {
                frame = Bitmap.createBitmap(info[0], info[1], Bitmap.Config.ARGB_8888);
            }
            if (!copy(buffer, frame)) {
                frame = null;
            }
        }
        TextureView.SurfaceTextureListener listener = view.getSurfaceTextureListener();
        if (listener != null) {
            listener.onSurfaceTextureUpdated(texture);
        }
    }

    /** Draw the frame over {@code width} x {@code height}, as hwui's {@code LayerDrawable}. */
    private void paint(Canvas canvas, int width, int height, Matrix viewTransform, Paint paint,
            boolean opaque) {
        if (frame == null) {
            return;
        }
        frame.setHasAlpha(!opaque);
        RectF crop = new RectF(info[2], info[3], info[4], info[5]);
        if (crop.isEmpty()) {
            crop.set(0, 0, info[0], info[1]);
        }
        Matrix matrix = new Matrix();
        matrix.setRectToRect(crop, new RectF(0, 0, 1, 1), Matrix.ScaleToFit.FILL);
        int transform = info[6];
        if ((transform & FLIP_H) != 0) {
            matrix.postScale(-1, 1, 0.5f, 0.5f);
        }
        if ((transform & FLIP_V) != 0) {
            matrix.postScale(1, -1, 0.5f, 0.5f);
        }
        if ((transform & ROT_90) != 0) {
            matrix.postRotate(90, 0.5f, 0.5f);
        }
        matrix.postScale(width, height);
        canvas.save();
        if (viewTransform != null) {
            canvas.concat(viewTransform);
        }
        canvas.clipRect(0, 0, width, height);
        paint.setFilterBitmap(true);
        canvas.drawBitmap(frame, matrix, paint);
        canvas.restore();
    }

    private static Field field(String name) {
        return field(TextureView.class, name);
    }

    private static Field field(Class<?> owner, String name) {
        try {
            Field field = owner.getDeclaredField(name);
            field.setAccessible(true);
            return field;
        } catch (NoSuchFieldException e) {
            throw new IllegalStateException("TextureView overlay", e);
        }
    }

    private static Method createNativeWindow() {
        try {
            Method method = TextureView.class
                    .getDeclaredMethod("nCreateNativeWindow", SurfaceTexture.class);
            method.setAccessible(true);
            return method;
        } catch (NoSuchMethodException e) {
            throw new IllegalStateException("TextureView overlay", e);
        }
    }
}
