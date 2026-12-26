package dev.acos.fixtures.traversalprobe;

import android.app.Activity;
import android.os.Bundle;
import android.os.SystemClock;
import android.util.Log;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewTreeObserver;

public class MainActivity extends Activity {
    private static final String TAG = "AcosTraversalProbe";
    private static final String PROBE = "ACOSPROBE ";

    private long startMs;
    private View decor;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        startMs = SystemClock.uptimeMillis();
        setContentView(R.layout.main);
        decor = getWindow().getDecorView();
        final ViewTreeObserver vto = decor.getViewTreeObserver();
        vto.addOnPreDrawListener(new ViewTreeObserver.OnPreDrawListener() {
            private boolean logged;

            @Override
            public boolean onPreDraw() {
                if (!logged) {
                    logged = true;
                    Log.i(TAG, PROBE + "pre-draw visibility="
                            + decor.getWindowVisibility() + " shown=" + decor.isShown());
                }
                return true;
            }
        });
        vto.addOnDrawListener(new ViewTreeObserver.OnDrawListener() {
            private boolean logged;

            @Override
            public void onDraw() {
                if (logged) return;
                logged = true;
                Log.i(TAG, PROBE + "first-draw elapsed_ms="
                        + (SystemClock.uptimeMillis() - startMs));
            }
        });
        View swap = findViewById(R.id.swap_surface);
        swap.setOnTouchListener(new View.OnTouchListener() {
            @Override
            public boolean onTouch(View v, MotionEvent event) {
                if (event.getActionMasked() == MotionEvent.ACTION_UP) {
                    swapSurface();
                }
                return true;
            }
        });
    }

    /**
     * Replaces the window's BLAST surface without a redraw, the relayout shape
     * of the Hoop Draw second observation: the old layer keeps the shown frame
     * and the newest UI layer is empty.
     */
    private void swapSurface() {
        try {
            Object vr = decor.getClass().getMethod("getViewRootImpl").invoke(decor);
            java.lang.reflect.Field queue = vr.getClass().getDeclaredField("mBlastBufferQueue");
            queue.setAccessible(true);
            queue.set(vr, null);
            java.lang.reflect.Method relayout = vr.getClass().getDeclaredMethod(
                    "relayoutWindow",
                    android.view.WindowManager.LayoutParams.class, int.class, boolean.class);
            relayout.setAccessible(true);
            Object result = relayout.invoke(vr, null, View.VISIBLE, false);
            Log.i(TAG, PROBE + "surface-swap result=" + result);
        } catch (Throwable t) {
            Log.i(TAG, PROBE + "surface-swap-error="
                    + t.getClass().getName() + ":" + t.getMessage());
        }
    }
}
