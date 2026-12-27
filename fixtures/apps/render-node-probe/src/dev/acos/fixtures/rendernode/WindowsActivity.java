package dev.acos.fixtures.rendernode;

import android.app.Activity;
import android.app.Dialog;
import android.graphics.Color;
import android.graphics.RenderEffect;
import android.graphics.Shader;
import android.os.Bundle;
import android.os.Debug;
import android.view.View;
import android.widget.TextView;

/**
 * Opens and closes 200 windows that each have a blurred layer of 1.4 MB. The native
 * heap may grow by less than one such layer.
 */
public final class WindowsActivity extends Activity {
    private static final int WINDOWS = 200;
    private static final int WARM_UP = 40;
    private static final int LIMIT_KB = 1024;

    private TextView status;
    private long before;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        status = new TextView(this);
        status.setFitsSystemWindows(true);
        status.setTextSize(24);
        status.setText("Start");
        status.setOnClickListener(v -> {
            status.setText("Running");
            open(0);
        });
        setContentView(status);
    }

    private void open(int count) {
        if (count == WARM_UP) {
            before = nativeKb();
        }
        if (count == WINDOWS) {
            status.postDelayed(() -> {
                long grown = nativeKb() - before;
                status.setText((grown < LIMIT_KB ? "no leak: " : "LEAK: ") + WINDOWS
                        + " windows, grown_kb " + grown);
            }, 500);
            return;
        }
        Dialog dialog = new Dialog(this);
        View view = new View(this);
        view.setBackgroundColor(Color.BLUE);
        view.setRenderEffect(RenderEffect.createBlurEffect(20, 20, Shader.TileMode.CLAMP));
        dialog.setContentView(view, new android.view.ViewGroup.LayoutParams(600, 600));
        dialog.setOnDismissListener(d -> status.post(() -> open(count + 1)));
        dialog.show();
        view.postDelayed(dialog::dismiss, 50);
    }

    private static long nativeKb() {
        for (int i = 0; i < 3; i++) {
            Runtime.getRuntime().gc();
            System.runFinalization();
        }
        return Debug.getNativeHeapAllocatedSize() / 1024;
    }
}
