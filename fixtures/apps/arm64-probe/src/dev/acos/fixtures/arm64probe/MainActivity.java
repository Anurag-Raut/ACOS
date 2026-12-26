package dev.acos.fixtures.arm64probe;

import android.app.Activity;
import android.os.Bundle;
import android.util.Log;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.widget.FrameLayout;
import android.widget.TextView;

public class MainActivity extends Activity {
    private static final String TAG = "AcosArm64Probe";

    static {
        System.loadLibrary("arm64probe");
    }

    private native String probeNative();

    private native void crashNative();

    private native String probeSurface(Surface s);

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        if (getIntent().getBooleanExtra("crash", false)) {
            crashNative();
        }
        FrameLayout root = new FrameLayout(this);
        SurfaceView sv = new SurfaceView(this);
        TextView tv = new TextView(this);
        tv.setText("ARM64 probe ready");
        root.addView(sv);
        root.addView(tv);
        setContentView(root);
        sv.getHolder().addCallback(new SurfaceHolder.Callback() {
            @Override public void surfaceCreated(SurfaceHolder h) {
                new Thread(() -> {
                    String r = probeSurface(h.getSurface());
                    Log.i(TAG, "SURFACE_RESULT\n" + r);
                    runOnUiThread(() -> tv.append("\n" + r));
                }).start();
            }
            @Override public void surfaceChanged(SurfaceHolder h, int f, int w, int hh) {}
            @Override public void surfaceDestroyed(SurfaceHolder h) {}
        });
        new Thread(() -> {
            final String result = probeNative();
            Log.i(TAG, "PROBE_RESULT\n" + result);
            runOnUiThread(() -> tv.append("\n" + result));
        }).start();
    }
}
