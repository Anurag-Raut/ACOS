package dev.acos.fixtures.hwbitmapprobe;

import android.app.Activity;
import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.Bitmap.Config;
import android.graphics.BitmapFactory;
import android.graphics.BitmapShader;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.ImageDecoder;
import android.graphics.Matrix;
import android.graphics.Paint;
import android.graphics.Shader;
import android.os.Bundle;
import android.os.Debug;
import android.util.Log;
import android.view.View;
import android.view.ViewGroup;
import android.widget.ImageView;
import android.widget.TextView;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.nio.ByteBuffer;

public class MainActivity extends Activity {
    private static final String TAG = "AcosHwBitmap";
    private static final int LEAK_ITERATIONS = 50;
    private static final long LEAK_LIMIT_KB = 2048;

    private ImageView image;
    private TextView status;
    private byte[] pngBytes;
    private ShaderView shaderView;

    public static class ShaderView extends View {
        private final Paint paint = new Paint();
        private final Matrix matrix = new Matrix();
        private Bitmap source;
        private BitmapShader shader;

        ShaderView(Context context) {
            super(context);
        }

        void setBitmap(Bitmap bitmap) {
            source = bitmap;
            shader = new BitmapShader(bitmap, Shader.TileMode.CLAMP, Shader.TileMode.CLAMP);
            paint.setShader(shader);
            updateMatrix(getWidth(), getHeight());
            invalidate();
        }

        private void updateMatrix(int width, int height) {
            if (shader == null || source == null || width <= 0 || height <= 0) {
                return;
            }
            matrix.reset();
            matrix.setScale((float) width / source.getWidth(),
                    (float) height / source.getHeight());
            shader.setLocalMatrix(matrix);
        }

        @Override
        protected void onSizeChanged(int w, int h, int oldw, int oldh) {
            super.onSizeChanged(w, h, oldw, oldh);
            updateMatrix(w, h);
        }

        @Override
        protected void onDraw(Canvas canvas) {
            if (shader != null) {
                canvas.drawRect(0, 0, getWidth(), getHeight(), paint);
            } else {
                super.onDraw(canvas);
            }
        }
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        image = (ImageView) findViewById(R.id.hw_image);
        status = (TextView) findViewById(R.id.status);
        image.setScaleType(ImageView.ScaleType.FIT_XY);
        pngBytes = encodePng(makeBitmap(64));
        shaderView = new ShaderView(this);
        shaderView.setVisibility(View.GONE);
        ViewGroup content = (ViewGroup) findViewById(android.R.id.content);
        content.addView(shaderView, 0,
                new ViewGroup.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT,
                        ViewGroup.LayoutParams.MATCH_PARENT));

        findViewById(R.id.btn_copy).setOnClickListener(new View.OnClickListener() {
            @Override public void onClick(View v) {
                runCopy();
            }
        });
        findViewById(R.id.btn_decode).setOnClickListener(new View.OnClickListener() {
            @Override public void onClick(View v) {
                runDecode();
            }
        });
        findViewById(R.id.btn_decoder).setOnClickListener(new View.OnClickListener() {
            @Override public void onClick(View v) {
                runImageDecoder();
            }
        });
        findViewById(R.id.btn_shader).setOnClickListener(new View.OnClickListener() {
            @Override public void onClick(View v) {
                runShader();
            }
        });
        findViewById(R.id.btn_leak).setOnClickListener(new View.OnClickListener() {
            @Override public void onClick(View v) {
                runLeak();
            }
        });
    }

    private static Bitmap makeBitmap(int size) {
        Bitmap cpu = Bitmap.createBitmap(size, size, Config.ARGB_8888);
        Canvas c = new Canvas(cpu);
        Paint p = new Paint();
        p.setAntiAlias(false);
        p.setColor(Color.RED);
        c.drawRect(0, 0, size / 2, size, p);
        p.setColor(Color.BLUE);
        c.drawRect(size / 2, 0, size, size, p);
        return cpu;
    }

    private static byte[] encodePng(Bitmap bitmap) {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        bitmap.compress(Bitmap.CompressFormat.PNG, 100, out);
        bitmap.recycle();
        return out.toByteArray();
    }

    private void showImage(Bitmap bitmap, String label) {
        String config = String.valueOf(bitmap.getConfig());
        Log.i(TAG, label + " config=" + config + " " + bitmap.getWidth() + "x" + bitmap.getHeight());
        status.setText(label + " config=" + config);
        shaderView.setVisibility(View.GONE);
        image.setVisibility(View.VISIBLE);
        image.setImageBitmap(bitmap);
    }

    private void runCopy() {
        try {
            Bitmap hw = makeBitmap(64).copy(Config.HARDWARE, false);
            showImage(hw, "copy");
        } catch (Throwable t) {
            Log.i(TAG, "copy failed " + t);
            status.setText("copy-failed " + t);
        }
    }

    private void runDecode() {
        try {
            BitmapFactory.Options opts = new BitmapFactory.Options();
            opts.inPreferredConfig = Config.HARDWARE;
            Bitmap decoded = BitmapFactory.decodeByteArray(pngBytes, 0, pngBytes.length, opts);
            showImage(decoded, "decode");
        } catch (Throwable t) {
            Log.i(TAG, "decode failed " + t);
            status.setText("decode-failed " + t);
        }
    }

    private void runImageDecoder() {
        try {
            ImageDecoder.Source source =
                    ImageDecoder.createSource(ByteBuffer.wrap(pngBytes));
            Bitmap decoded = ImageDecoder.decodeBitmap(source);
            showImage(decoded, "decoder");
        } catch (Throwable t) {
            Log.i(TAG, "decoder failed " + t);
            status.setText("decoder-failed " + t);
        }
    }

    private void runShader() {
        Bitmap hw = makeBitmap(64).copy(Config.HARDWARE, false);
        boolean appCanvasIae = false;
        boolean shaderIae = false;
        try {
            Bitmap out = Bitmap.createBitmap(64, 64, Config.ARGB_8888);
            new Canvas(out).drawBitmap(hw, 0f, 0f, null);
            Log.i(TAG, "appcanvas no-iae");
        } catch (IllegalArgumentException e) {
            appCanvasIae = true;
            Log.i(TAG, "appcanvas iae " + e.getMessage());
        }
        try {
            BitmapShader shader = new BitmapShader(hw, Shader.TileMode.CLAMP, Shader.TileMode.CLAMP);
            Paint paint = new Paint();
            paint.setShader(shader);
            Bitmap out = Bitmap.createBitmap(64, 64, Config.ARGB_8888);
            new Canvas(out).drawRect(0, 0, 64, 64, paint);
            Log.i(TAG, "shader no-iae");
        } catch (IllegalArgumentException e) {
            shaderIae = true;
            Log.i(TAG, "shader iae " + e.getMessage());
        }
        String label = appCanvasIae && shaderIae ? "shader-iae window-ok" : "shader-missing-iae window-ok";
        showWindowShader(hw, label);
    }

    private void showWindowShader(Bitmap hw, String label) {
        image.setVisibility(View.GONE);
        shaderView.setBitmap(hw);
        shaderView.setVisibility(View.VISIBLE);
        shaderView.invalidate();
        status.setText(label);
        Log.i(TAG, "window-shader ok");
    }

    private void runLeak() {
        try {
            final Bitmap hw = makeBitmap(256).copy(Config.HARDWARE, false);
            image.setVisibility(View.GONE);
            shaderView.setBitmap(hw);
            shaderView.setVisibility(View.VISIBLE);
            shaderView.invalidate();
            status.setText("leak-running");
            shaderView.postOnAnimation(new Runnable() {
                @Override public void run() {
                    shaderView.invalidate();
                    shaderView.postOnAnimation(new Runnable() {
                        @Override public void run() {
                            startLeakMeasure(hw);
                        }
                    });
                }
            });
        } catch (Throwable t) {
            Log.i(TAG, "leak failed " + t);
            status.setText("leak-failed " + t);
        }
    }

    private void startLeakMeasure(final Bitmap hw) {
        final long before = rssKb();
        final int[] count = {0};
        final Runnable step = new Runnable() {
            @Override public void run() {
                if (count[0] < LEAK_ITERATIONS) {
                    count[0]++;
                    shaderView.invalidate();
                    shaderView.postOnAnimation(this);
                    return;
                }
                long after = rssKb();
                long delta = after - before;
                boolean ok = Math.abs(delta) <= LEAK_LIMIT_KB;
                Log.i(TAG, "leak " + (ok ? "ok" : "fail")
                        + " before_kb=" + before + " after_kb=" + after
                        + " delta_kb=" + delta + " iterations=" + LEAK_ITERATIONS);
                status.setText(ok ? "leak-ok delta_kb=" + delta : "leak-fail delta_kb=" + delta);
                hw.recycle();
            }
        };
        shaderView.postOnAnimation(step);
    }

    private static long rssKb() {
        try {
            File statm = new File("/proc/self/statm");
            if (statm.canRead()) {
                FileInputStream in = new FileInputStream(statm);
                try {
                    byte[] buf = new byte[256];
                    int n = in.read(buf);
                    if (n > 0) {
                        String text = new String(buf, 0, n).trim();
                        String[] parts = text.split("\\s+");
                        if (parts.length >= 2) {
                            long pages = Long.parseLong(parts[1]);
                            return pages * 4;
                        }
                    }
                } finally {
                    in.close();
                }
            }
        } catch (Exception ignored) {
        }
        Debug.MemoryInfo info = new Debug.MemoryInfo();
        Debug.getMemoryInfo(info);
        return info.getTotalPss();
    }
}
