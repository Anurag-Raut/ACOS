package dev.acos.fixtures.animhwprobe;

import android.animation.ValueAnimator;
import android.app.Activity;
import android.graphics.Bitmap;
import android.graphics.Bitmap.Config;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.ImageView;
import android.widget.ProgressBar;
import android.widget.TextView;

/** Probe fixture: endless animation patterns and HARDWARE bitmaps in a View. */
public class MainActivity extends Activity {
    private static final String TAG = "AcosAnimHwProbe";
    private final Handler handler = new Handler(Looper.getMainLooper());
    private int taps = 0;
    private int ticks = 0;
    private boolean ticking = false;
    private Bitmap hwBitmap;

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
        final ImageView hwImage = (ImageView) findViewById(R.id.hw_image);
        final TextView hwStatus = (TextView) findViewById(R.id.hw_status);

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
        ((Button) findViewById(R.id.hw_make)).setOnClickListener(new View.OnClickListener() {
            @Override public void onClick(View v) {
                try {
                    hwBitmap = makeHardware();
                    hwStatus.setText("hw-created config=" + hwBitmap.getConfig());
                    Log.i(TAG, "hw_make ok config=" + hwBitmap.getConfig());
                } catch (Throwable t) {
                    hwStatus.setText("hw-make-failed " + t);
                    Log.i(TAG, "hw_make failed " + t);
                }
            }
        });
        ((Button) findViewById(R.id.hw_readback)).setOnClickListener(new View.OnClickListener() {
            @Override public void onClick(View v) {
                try {
                    if (hwBitmap == null) hwBitmap = makeHardware();
                    Bitmap cpu = hwBitmap.copy(Config.ARGB_8888, false);
                    int left = cpu.getPixel(8, 8);
                    int right = cpu.getPixel(56, 8);
                    hwStatus.setText("hw-readback " + Integer.toHexString(left)
                            + " " + Integer.toHexString(right));
                    Log.i(TAG, "hw_readback left=" + Integer.toHexString(left)
                            + " right=" + Integer.toHexString(right));
                } catch (Throwable t) {
                    hwStatus.setText("hw-readback-failed " + t);
                    Log.i(TAG, "hw_readback failed " + t);
                }
            }
        });
        ((Button) findViewById(R.id.hw_sw_allow)).setOnClickListener(new View.OnClickListener() {
            @Override public void onClick(View v) {
                try {
                    if (hwBitmap == null) hwBitmap = makeHardware();
                    Bitmap cpu = Bitmap.createBitmap(64, 64, Config.ARGB_8888);
                    Canvas c = new Canvas(cpu);
                    Canvas.class.getMethod("setHwFeaturesInSwModeEnabled", boolean.class)
                            .invoke(c, true);
                    c.drawBitmap(hwBitmap, 0f, 0f, null);
                    int left = cpu.getPixel(8, 8);
                    int right = cpu.getPixel(56, 8);
                    hwStatus.setText("hw-sw-allow " + Integer.toHexString(left)
                            + " " + Integer.toHexString(right));
                    Log.i(TAG, "hw_sw_allow left=" + Integer.toHexString(left)
                            + " right=" + Integer.toHexString(right));
                } catch (Throwable t) {
                    hwStatus.setText("hw-sw-allow-failed " + t);
                    Log.i(TAG, "hw_sw_allow failed " + t);
                }
            }
        });
        ((Button) findViewById(R.id.hw_draw)).setOnClickListener(new View.OnClickListener() {
            @Override public void onClick(View v) {
                try {
                    if (hwBitmap == null) hwBitmap = makeHardware();
                    hwStatus.setText("hw-set config=" + hwBitmap.getConfig());
                    Log.i(TAG, "hw_draw setImageBitmap config=" + hwBitmap.getConfig());
                    hwImage.setImageBitmap(hwBitmap);
                } catch (Throwable t) {
                    hwStatus.setText("hw-draw-failed " + t);
                    Log.i(TAG, "hw_draw failed " + t);
                }
            }
        });
    }

    private static Bitmap makeHardware() {
        Bitmap cpu = Bitmap.createBitmap(64, 64, Config.ARGB_8888);
        Canvas c = new Canvas(cpu);
        Paint p = new Paint();
        p.setColor(Color.RED);
        c.drawRect(0, 0, 64, 64, p);
        p.setColor(Color.BLUE);
        c.drawRect(32, 0, 64, 64, p);
        Bitmap hw = cpu.copy(Config.HARDWARE, false);
        return hw;
    }

    @Override
    protected void onDestroy() {
        ticking = false;
        super.onDestroy();
    }
}
