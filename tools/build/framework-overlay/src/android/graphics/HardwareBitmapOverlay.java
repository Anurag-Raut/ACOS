package android.graphics;

import java.util.Collections;
import java.util.Map;
import java.util.WeakHashMap;

public final class HardwareBitmapOverlay {
    public static final String VERSION = "raydo-framework-overlay/v7";

    private static final Map<Bitmap, Bitmap> COPIES =
            Collections.synchronizedMap(new WeakHashMap<Bitmap, Bitmap>());

    private HardwareBitmapOverlay() {}

    public static Bitmap softwareCopy(Bitmap bitmap) {
        if (bitmap.isRecycled()) {
            onRecycle(bitmap);
            return bitmap;
        }
        if (bitmap.getConfig() != Bitmap.Config.HARDWARE) {
            return bitmap;
        }
        Bitmap copy;
        synchronized (COPIES) {
            copy = COPIES.get(bitmap);
            if (copy != null && copy.isRecycled()) {
                COPIES.remove(bitmap);
                copy = null;
            }
            if (copy == null) {
                copy = bitmap.copy(Bitmap.Config.ARGB_8888, false);
                if (copy == null) {
                    throw new IllegalStateException("Failed to copy hardware bitmap for software draw");
                }
                COPIES.put(bitmap, copy);
            }
        }
        return copy;
    }

    public static void onRecycle(Bitmap bitmap) {
        Bitmap copy;
        synchronized (COPIES) {
            copy = COPIES.remove(bitmap);
        }
        if (copy != null && !copy.isRecycled()) {
            copy.recycle();
        }
    }

    public static int cachedCopies() {
        synchronized (COPIES) {
            return COPIES.size();
        }
    }
}
