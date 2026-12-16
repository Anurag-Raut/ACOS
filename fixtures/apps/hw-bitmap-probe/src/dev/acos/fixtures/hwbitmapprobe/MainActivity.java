package dev.acos.fixtures.hwbitmapprobe;

import android.app.Activity;
import android.graphics.Bitmap;
import android.graphics.Bitmap.Config;
import android.graphics.BitmapFactory;
import android.graphics.BitmapShader;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.ImageDecoder;
import android.graphics.Paint;
import android.graphics.Shader;
import android.os.Bundle;
import android.os.Debug;
import android.util.Log;
import android.view.View;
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

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        image = (ImageView) findViewById(R.id.hw_image);
        status = (TextView) findViewById(R.id.status);
        image.setScaleType(ImageView.ScaleType.FIT_XY);
        pngBytes = encodePng(makeBitmap(64));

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
        try {
            Bitmap hw = makeBitmap(64).copy(Config.HARDWARE, false);
            BitmapShader shader = new BitmapShader(hw, Shader.TileMode.CLAMP, Shader.TileMode.CLAMP);
            Paint paint = new Paint();
            paint.setShader(shader);
            Bitmap out = Bitmap.createBitmap(64, 64, Config.ARGB_8888);
            Canvas canvas = new Canvas(out);
            canvas.drawRect(0, 0, 64, 64, paint);
            int left = out.getPixel(8, 8);
            int right = out.getPixel(56, 8);
            boolean ok = left == Color.RED && right == Color.BLUE;
            Log.i(TAG, "shader " + (ok ? "ok" : "fail")
                    + " left=" + Integer.toHexString(left)
                    + " right=" + Integer.toHexString(right));
            status.setText(ok ? "shader-ok" : "shader-fail");
        } catch (Throwable t) {
            Log.i(TAG, "shader failed " + t);
            status.setText("shader-failed " + t);
        }
    }

    private void runLeak() {
        try {
            Bitmap scratch = Bitmap.createBitmap(256, 256, Config.ARGB_8888);
            Canvas canvas = new Canvas(scratch);
            Bitmap hw = makeBitmap(256).copy(Config.HARDWARE, false);
            canvas.drawBitmap(hw, 0f, 0f, null);
            long before = rssKb();
            for (int i = 0; i < LEAK_ITERATIONS; i++) {
                canvas.drawBitmap(hw, 0f, 0f, null);
            }
            long after = rssKb();
            long delta = after - before;
            boolean ok = Math.abs(delta) <= LEAK_LIMIT_KB;
            Log.i(TAG, "leak " + (ok ? "ok" : "fail")
                    + " before_kb=" + before + " after_kb=" + after
                    + " delta_kb=" + delta + " iterations=" + LEAK_ITERATIONS);
            status.setText(ok ? "leak-ok delta_kb=" + delta : "leak-fail delta_kb=" + delta);
            hw.recycle();
            scratch.recycle();
        } catch (Throwable t) {
            Log.i(TAG, "leak failed " + t);
            status.setText("leak-failed " + t);
        }
    }

    private static long rssKb() throws Exception {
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
        Debug.MemoryInfo info = new Debug.MemoryInfo();
        Debug.getMemoryInfo(info);
        return info.getTotalPss();
    }
}
