package android.graphics.drawable;

import android.animation.AnimatorSet;
import android.os.Looper;
import android.view.Choreographer;

/** Redraws a running vector animation in the next frame of a software window. */
public final class AnimatorNextFrame implements Choreographer.FrameCallback {
    private final Drawable drawable;

    private AnimatorNextFrame(Drawable drawable) {
        this.drawable = drawable;
    }

    public static void onDraw(AnimatorSet set, Drawable drawable) {
        if (set == null || !set.isStarted()) {
            return;
        }
        if (Looper.myLooper() == null) {
            drawable.invalidateSelf();
            return;
        }
        Choreographer.getInstance().postFrameCallback(new AnimatorNextFrame(drawable));
    }

    @Override
    public void doFrame(long frameTimeNanos) {
        drawable.invalidateSelf();
    }
}
