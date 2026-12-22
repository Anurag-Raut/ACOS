package dev.acos.fixtures.slowfirstframe;

import android.app.Activity;
import android.content.Intent;
import android.graphics.PixelFormat;
import android.os.Bundle;
import android.view.Gravity;
import android.view.View;
import android.view.WindowManager;
import android.widget.Button;

/**
 * The first screen (flat red). It keeps an application overlay on top, so a
 * window that opens later is never the top window. The button changes colour on
 * press, which stores a frame of this window while the next one still draws.
 */
public class MainActivity extends Activity {
    static final int COLOR = 0xFFE02020;
    private View bubble;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        Button open = new Button(this);
        open.setText("Open second");
        open.setBackgroundColor(COLOR);
        open.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                v.setBackgroundColor(COLOR + 1);
                startActivity(new Intent(MainActivity.this, SecondActivity.class));
            }
        });
        setContentView(open);

        bubble = new View(this);
        bubble.setBackgroundColor(0xFF2040E0);
        WindowManager.LayoutParams params = new WindowManager.LayoutParams(
                160, 160, WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
                WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                        | WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE,
                PixelFormat.TRANSLUCENT);
        params.gravity = Gravity.TOP | Gravity.LEFT;
        params.y = 400;
        getSystemService(WindowManager.class).addView(bubble, params);
    }

    @Override
    protected void onDestroy() {
        getSystemService(WindowManager.class).removeView(bubble);
        super.onDestroy();
    }
}
