package dev.acos.fixtures.feedbacklab;

import android.app.Activity;
import android.app.Dialog;
import android.content.Intent;
import android.graphics.Color;
import android.graphics.PixelFormat;
import android.os.Bundle;
import android.util.Log;
import android.view.Gravity;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.view.WindowManager;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

public class MainActivity extends Activity {
    private static final String TAG = "FbLab";
    private FrameLayout root;
    private LinearLayout content;
    private TextView status;
    private Button underFade;
    private View fadeOverlay;
    private int screen = 0;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        System.out.println("FBLAB_STDOUT onCreate line");
        System.out.flush();
        System.err.println("FBLAB_STDERR onCreate line");
        System.err.flush();
        Log.i(TAG, "FBLAB_LOGCAT onCreate line");

        root = new FrameLayout(this);
        root.setBackgroundColor(Color.rgb(240, 240, 240));
        content = new LinearLayout(this);
        content.setOrientation(LinearLayout.VERTICAL);
        content.setPadding(dp(16), dp(16), dp(16), dp(16));
        root.addView(content, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));

        status = new TextView(this);
        status.setText("feedback-lab ready");
        status.setTextSize(20);
        status.setTextColor(Color.BLACK);
        content.addView(status);

        content.addView(button("Fade overlay", new View.OnClickListener() {
            @Override public void onClick(View v) { startFade(); }
        }));
        underFade = button("Under fade", new View.OnClickListener() {
            @Override public void onClick(View v) {
                status.setText("under_clicked");
                Log.i(TAG, "under_clicked");
            }
        });
        content.addView(underFade);
        content.addView(button("Show scroll dialog", new View.OnClickListener() {
            @Override public void onClick(View v) { showScrollDialog(); }
        }));
        content.addView(button("Change screen", new View.OnClickListener() {
            @Override public void onClick(View v) { changeScreen(); }
        }));
        content.addView(button("Open detail", new View.OnClickListener() {
            @Override public void onClick(View v) {
                Log.i(TAG, "open_detail_clicked");
                startActivity(new Intent(MainActivity.this, DetailActivity.class));
            }
        }));

        SwipeRow row1 = new SwipeRow(this, "Row 1", 1);
        SwipeRow row2 = new SwipeRow(this, "Row 2", 2);
        content.addView(row1);
        content.addView(row2);
        content.addView(button("Show message window", new View.OnClickListener() {
            @Override public void onClick(View v) { showMessageWindow(); }
        }));

        setContentView(root);
        Log.i(TAG, "layout_ready");
    }

    private int dp(int v) {
        return Math.round(v * getResources().getDisplayMetrics().density);
    }

    private Button button(String label, View.OnClickListener listener) {
        Button b = new Button(this);
        b.setText(label);
        b.setTextSize(18);
        b.setAllCaps(false);
        b.setOnClickListener(listener);
        b.setLayoutParams(new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, dp(56)));
        return b;
    }

    private void startFade() {
        if (fadeOverlay != null) {
            root.removeView(fadeOverlay);
        }
        fadeOverlay = new View(this);
        fadeOverlay.setBackgroundColor(Color.rgb(20, 40, 120));
        fadeOverlay.setClickable(true);
        fadeOverlay.setOnClickListener(new View.OnClickListener() {
            @Override public void onClick(View v) {
                status.setText("overlay_clicked");
                Log.i(TAG, "overlay_clicked");
            }
        });
        root.addView(fadeOverlay, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));
        Log.i(TAG, "fade_started");
        fadeOverlay.animate().alpha(0f).setDuration(3000).withEndAction(new Runnable() {
            @Override public void run() {
                Log.i(TAG, "fade_ended");
                if (fadeOverlay != null) {
                    fadeOverlay.setVisibility(View.GONE);
                }
            }
        }).start();
    }

    /** A window like a toast: no input, and gone after three seconds. */
    private void showMessageWindow() {
        final TextView message = new TextView(this);
        message.setText("message window");
        message.setGravity(Gravity.CENTER);
        message.setBackgroundColor(Color.rgb(200, 60, 40));
        WindowManager.LayoutParams params = new WindowManager.LayoutParams(
                dp(240), dp(64), WindowManager.LayoutParams.TYPE_APPLICATION,
                WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                        | WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE,
                PixelFormat.OPAQUE);
        params.gravity = Gravity.BOTTOM;
        params.y = dp(64);
        getWindowManager().addView(message, params);
        Log.i(TAG, "message_window_shown");
        root.postDelayed(new Runnable() {
            @Override public void run() {
                getWindowManager().removeViewImmediate(message);
                Log.i(TAG, "message_window_gone");
            }
        }, 3000);
    }

    private void showScrollDialog() {
        final Dialog dialog = new Dialog(this);
        dialog.requestWindowFeature(Window.FEATURE_NO_TITLE);
        ScrollView scroll = new ScrollView(this);
        final LinearLayout lines = new LinearLayout(this);
        lines.setOrientation(LinearLayout.VERTICAL);
        for (int i = 1; i <= 40; i++) {
            TextView line = new TextView(this);
            line.setText("Dialog line " + i);
            line.setTextSize(20);
            line.setTextColor(Color.BLACK);
            line.setPadding(dp(8), dp(12), dp(8), dp(12));
            lines.addView(line);
        }
        scroll.addView(lines);
        scroll.setOnScrollChangeListener(new View.OnScrollChangeListener() {
            @Override public void onScrollChange(View v, int sx, int sy, int osx, int osy) {
                Log.i(TAG, "dialog_scrolled y=" + sy);
            }
        });
        dialog.setContentView(scroll);
        dialog.show();
        Log.i(TAG, "scroll_dialog_shown");
    }

    private void changeScreen() {
        screen++;
        String label = "Screen B " + screen;
        content.removeAllViews();
        root.setBackgroundColor(Color.rgb(200, 230, 255));
        status = new TextView(this);
        status.setText(label);
        status.setTextSize(24);
        status.setTextColor(Color.BLACK);
        content.addView(status);
        Button again = button("Change screen", new View.OnClickListener() {
            @Override public void onClick(View v) { changeScreen(); }
        });
        content.addView(again);
        Log.i(TAG, "changed screen=" + screen);
    }

    static class SwipeRow extends TextView {
        private final int index;
        private final String label;
        private float downX;
        private float downY;
        private boolean moved;

        SwipeRow(MainActivity activity, String label, int index) {
            super(activity);
            this.label = label;
            this.index = index;
            setText(label);
            setTextSize(22);
            setTextColor(Color.WHITE);
            setBackgroundColor(index == 1 ? Color.rgb(60, 120, 60) : Color.rgb(120, 60, 60));
            setGravity(Gravity.CENTER_VERTICAL);
            setPadding(activity.dp(12), 0, activity.dp(12), 0);
            setClickable(true);
            setLayoutParams(new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, activity.dp(90)));
        }

        @Override
        public boolean onTouchEvent(MotionEvent event) {
            switch (event.getActionMasked()) {
                case MotionEvent.ACTION_DOWN:
                    downX = event.getRawX();
                    downY = event.getRawY();
                    moved = false;
                    setTranslationX(0);
                    Log.i(TAG, "row" + index + "_down x=" + downX + " y=" + downY);
                    return true;
                case MotionEvent.ACTION_MOVE:
                    float dx = event.getRawX() - downX;
                    if (!moved && Math.abs(dx) > 20 * getResources().getDisplayMetrics().density) {
                        moved = true;
                    }
                    if (moved) {
                        setTranslationX(dx);
                    }
                    Log.i(TAG, "row" + index + "_move dx=" + dx + " moved=" + moved);
                    return true;
                case MotionEvent.ACTION_UP:
                    float upDx = event.getRawX() - downX;
                    Log.i(TAG, "row" + index + "_up dx=" + upDx + " moved=" + moved);
                    setTranslationX(0);
                    if (moved && Math.abs(upDx) > 60 * getResources().getDisplayMetrics().density) {
                        setText(label + " opened");
                        Log.i(TAG, "row" + index + "_open dx=" + upDx);
                    } else {
                        Log.i(TAG, "row" + index + "_click");
                        performClick();
                    }
                    return true;
                case MotionEvent.ACTION_CANCEL:
                    setTranslationX(0);
                    Log.i(TAG, "row" + index + "_cancel");
                    return true;
                default:
                    return true;
            }
        }

        @Override
        public boolean performClick() {
            Log.i(TAG, "row" + index + "_performClick");
            getContext().startActivity(new Intent(getContext(), DetailActivity.class)
                    .putExtra("row", label));
            return true;
        }
    }
}
