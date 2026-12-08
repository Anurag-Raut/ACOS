package dev.acos.fixtures.a11ybubble;

import android.app.Activity;
import android.graphics.PixelFormat;
import android.os.Bundle;
import android.util.Log;
import android.view.Gravity;
import android.view.WindowManager;
import android.widget.TextView;

/**
 * Tries to add a {@code TYPE_ACCESSIBILITY_OVERLAY} window from an activity
 * context, which holds no accessibility overlay token: the window manager must
 * refuse it with {@code BadTokenException}.
 */
public class MainActivity extends Activity {
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        final TextView status = (TextView) findViewById(R.id.status);
        final TextView alive = (TextView) findViewById(R.id.alive);
        findViewById(R.id.ping).setOnClickListener(new android.view.View.OnClickListener() {
            private int pings;

            @Override
            public void onClick(android.view.View v) {
                pings++;
                alive.setText("alive pings=" + pings);
            }
        });
        final TextView hugeStatus = (TextView) findViewById(R.id.huge_status);
        findViewById(R.id.send_huge).setOnClickListener(v -> {
            String result;
            try {
                startActivity(new android.content.Intent(this, MainActivity.class)
                        .putExtra("blob", new byte[2 * 1024 * 1024]));
                result = "huge_send ok";
            } catch (Throwable failure) {
                Throwable cause = failure.getCause();
                result = "huge_send error=" + failure.getClass().getSimpleName()
                        + (cause == null ? "" : " cause=" + cause.getClass().getSimpleName());
            }
            Log.i(BubbleService.TAG, result);
            hugeStatus.setText(result);
        });
        findViewById(R.id.add_no_token).setOnClickListener(v -> {
            String result;
            try {
                WindowManager wm = (WindowManager) getSystemService(WINDOW_SERVICE);
                WindowManager.LayoutParams params = new WindowManager.LayoutParams(
                        200, 100,
                        WindowManager.LayoutParams.TYPE_ACCESSIBILITY_OVERLAY,
                        WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE, PixelFormat.TRANSLUCENT);
                params.gravity = Gravity.TOP | Gravity.START;
                TextView view = new TextView(this);
                view.setText("no-token overlay");
                wm.addView(view, params);
                result = "no_token added=true";
            } catch (Throwable failure) {
                result = "no_token added=false error=" + failure.getClass().getSimpleName();
            }
            Log.i(BubbleService.TAG, result);
            status.setText(result);
        });
    }
}
