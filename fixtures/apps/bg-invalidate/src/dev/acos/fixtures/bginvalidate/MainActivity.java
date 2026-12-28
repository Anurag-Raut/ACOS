package dev.acos.fixtures.bginvalidate;

import android.app.Activity;
import android.os.Bundle;
import android.util.Log;
import android.view.View;
import android.view.ViewTreeObserver;
import android.widget.LinearLayout;
import android.widget.TextView;

public final class MainActivity extends Activity {
    private static final String TAG = "BgInvalidate";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);

        final TextView status = new TextView(this);
        status.setId(R.id.status);
        status.setText("pending");
        root.addView(status);

        final View target = new View(this);
        target.setLayoutParams(new LinearLayout.LayoutParams(100, 100));
        root.addView(target);

        setContentView(root);

        target.getViewTreeObserver().addOnGlobalLayoutListener(
                new ViewTreeObserver.OnGlobalLayoutListener() {
                    private boolean started;

                    @Override
                    public void onGlobalLayout() {
                        if (started) return;
                        started = true;
                        target.getViewTreeObserver().removeOnGlobalLayoutListener(this);
                        target.post(new Runnable() {
                            @Override
                            public void run() {
                                new Thread(new Runnable() {
                                    @Override
                                    public void run() {
                                        String inv = "ok";
                                        try {
                                            target.invalidate();
                                        } catch (Throwable t) {
                                            inv = t.getClass().getSimpleName();
                                        }
                                        String req = "ok";
                                        try {
                                            target.requestLayout();
                                        } catch (Throwable t) {
                                            req = t.getClass().getSimpleName();
                                        }
                                        final String summary = "invalidate=" + inv
                                                + " requestLayout=" + req;
                                        Log.i(TAG, summary);
                                        status.post(new Runnable() {
                                            @Override
                                            public void run() {
                                                status.setText(summary);
                                            }
                                        });
                                    }
                                }, "bg-invalidate-worker").start();
                            }
                        });
                    }
                });
    }
}
