package dev.acos.fixtures.animhwprobe;

import android.animation.ValueAnimator;
import android.app.Activity;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.ProgressBar;
import android.widget.TextView;

public class MainActivity extends Activity {
    private static final String TAG = "AcosAnimHwProbe";
    private final Handler handler = new Handler(Looper.getMainLooper());
    private int taps = 0;
    private int ticks = 0;
    private boolean ticking = false;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        final TextView animStatus = (TextView) findViewById(R.id.anim_status);
        final TextView shimmer = (TextView) findViewById(R.id.shimmer_bar);
        final TextView blink = (TextView) findViewById(R.id.blink_box);
        final ProgressBar progress = (ProgressBar) findViewById(R.id.anim_progress);
        final TextView tickText = (TextView) findViewById(R.id.tick_text);
        final TextView tapResult = (TextView) findViewById(R.id.tap_result);

        findViewById(R.id.start_shimmer).setOnClickListener(new View.OnClickListener() {
            @Override public void onClick(View v) {
                ValueAnimator a = ValueAnimator.ofFloat(0f, 320f);
                a.setDuration(800);
                a.setRepeatCount(ValueAnimator.INFINITE);
                a.setRepeatMode(ValueAnimator.REVERSE);
                a.addUpdateListener(new ValueAnimator.AnimatorUpdateListener() {
                    @Override public void onAnimationUpdate(ValueAnimator x) {
                        shimmer.setTranslationX((Float) x.getAnimatedValue());
                    }
                });
                a.start();
                animStatus.setText("anim-shimmer");
                Log.i(TAG, "anim shimmer started");
            }
        });
        findViewById(R.id.start_blink).setOnClickListener(new View.OnClickListener() {
            @Override public void onClick(View v) {
                ValueAnimator a = ValueAnimator.ofFloat(0.15f, 1f);
                a.setDuration(500);
                a.setRepeatCount(ValueAnimator.INFINITE);
                a.setRepeatMode(ValueAnimator.REVERSE);
                a.addUpdateListener(new ValueAnimator.AnimatorUpdateListener() {
                    @Override public void onAnimationUpdate(ValueAnimator x) {
                        blink.setAlpha((Float) x.getAnimatedValue());
                    }
                });
                a.start();
                animStatus.setText("anim-blink");
                Log.i(TAG, "anim blink started");
            }
        });
        findViewById(R.id.start_progress).setOnClickListener(new View.OnClickListener() {
            @Override public void onClick(View v) {
                progress.setVisibility(View.VISIBLE);
                animStatus.setText("anim-progress");
                Log.i(TAG, "anim progress started");
            }
        });
        findViewById(R.id.start_ticks).setOnClickListener(new View.OnClickListener() {
            @Override public void onClick(View v) {
                ticking = true;
                animStatus.setText("anim-ticks");
                handler.postDelayed(new Runnable() {
                    @Override public void run() {
                        if (!ticking) return;
                        ticks++;
                        tickText.setText("ticks: " + ticks);
                        handler.postDelayed(this, 100);
                    }
                }, 100);
                Log.i(TAG, "anim ticks started");
            }
        });
        ((Button) findViewById(R.id.tap_target)).setOnClickListener(new View.OnClickListener() {
            @Override public void onClick(View v) {
                taps++;
                tapResult.setText("taps: " + taps);
                Log.i(TAG, "tap_target taps=" + taps);
            }
        });
    }

    @Override
    protected void onDestroy() {
        ticking = false;
        super.onDestroy();
    }
}
