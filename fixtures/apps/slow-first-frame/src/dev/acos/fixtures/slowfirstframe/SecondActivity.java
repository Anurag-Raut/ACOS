package dev.acos.fixtures.slowfirstframe;

import android.app.Activity;
import android.content.Context;
import android.graphics.Canvas;
import android.os.Bundle;
import android.os.SystemClock;
import android.view.Gravity;
import android.widget.TextView;

/** The second screen (flat green). Its first draw takes 400 ms. */
public class SecondActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        SlowText text = new SlowText(this);
        text.setText("Second screen");
        text.setGravity(Gravity.BOTTOM);
        text.setBackgroundColor(0xFF20A040);
        setContentView(text);
    }

    private static final class SlowText extends TextView {
        private boolean drawn;

        SlowText(Context context) {
            super(context);
        }

        @Override
        protected void onDraw(Canvas canvas) {
            if (!drawn) {
                drawn = true;
                SystemClock.sleep(400);
            }
            super.onDraw(canvas);
        }
    }
}
