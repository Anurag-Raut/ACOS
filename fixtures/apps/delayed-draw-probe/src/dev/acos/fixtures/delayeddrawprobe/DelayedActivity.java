package dev.acos.fixtures.delayeddrawprobe;

import android.app.Activity;
import android.os.Bundle;
import android.os.SystemClock;
import android.util.Log;
import android.view.View;
import android.view.ViewTreeObserver;

public class DelayedActivity extends Activity {
    private static final String TAG = "AcosTraversalProbe";
    private static final String PROBE = "ACOSPROBE ";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        final long startMs = SystemClock.uptimeMillis();
        setContentView(R.layout.delayed);
        final View decor = getWindow().getDecorView();
        final ViewTreeObserver vto = decor.getViewTreeObserver();
        vto.addOnPreDrawListener(new ViewTreeObserver.OnPreDrawListener() {
            private boolean scheduled;
            private boolean released;

            @Override
            public boolean onPreDraw() {
                if (released) return true;
                if (!scheduled) {
                    scheduled = true;
                    Log.i(TAG, PROBE + "delayed-predraw-start elapsed_ms="
                            + (SystemClock.uptimeMillis() - startMs));
                    decor.postDelayed(new Runnable() {
                        @Override
                        public void run() {
                            released = true;
                            Log.i(TAG, PROBE + "delayed-predraw-release elapsed_ms="
                                    + (SystemClock.uptimeMillis() - startMs));
                            decor.invalidate();
                        }
                    }, 2600L);
                }
                return false;
            }
        });
        vto.addOnDrawListener(new ViewTreeObserver.OnDrawListener() {
            private boolean logged;

            @Override
            public void onDraw() {
                if (logged) return;
                logged = true;
                Log.i(TAG, PROBE + "delayed-first-draw elapsed_ms="
                        + (SystemClock.uptimeMillis() - startMs));
            }
        });
    }
}
