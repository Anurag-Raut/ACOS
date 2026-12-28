package dev.acos.fixtures.mediaprojectionprobe;

import android.app.Activity;
import android.content.Intent;
import android.graphics.Color;
import android.graphics.PixelFormat;
import android.hardware.display.DisplayManager;
import android.hardware.display.VirtualDisplay;
import android.media.Image;
import android.media.ImageReader;
import android.media.MediaCodec;
import android.media.MediaCodecInfo;
import android.media.MediaCodecList;
import android.media.MediaRecorder;
import android.media.projection.MediaProjection;
import android.media.projection.MediaProjectionManager;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.Looper;
import android.util.Log;
import android.view.Gravity;
import android.view.View;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.TextView;

import java.io.File;
import java.nio.ByteBuffer;
import java.util.Locale;

public class MainActivity extends Activity {
    private static final String TAG = "AcosMpProbe";
    private static final int REQUEST_CAPTURE = 7;

    private TextView status;
    private MediaProjectionManager manager;
    private MediaProjection projection;
    private VirtualDisplay virtualDisplay;
    private ImageReader reader;
    private HandlerThread readerThread;
    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private int frameCount;
    private boolean reuseTried;
    private String lastFrameLog = "";

    private final MediaProjection.Callback projectionCallback = new MediaProjection.Callback() {
        @Override
        public void onStop() {
            Log.i(TAG, "STOP callback");
        }
    };

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        manager = getSystemService(MediaProjectionManager.class);
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setPadding(24, 24, 24, 24);

        TextView title = new TextView(this);
        title.setId(R.id.title);
        title.setTextSize(22);
        title.setText("MediaProjection Probe");
        root.addView(title);

        status = new TextView(this);
        status.setId(R.id.status);
        status.setTextSize(16);
        status.setText("READY mediaprojectionprobe");
        root.addView(status);

        addButton(root, R.id.request, "Request capture", this::requestCapture);
        addButton(root, R.id.reuse, "Reuse projection", this::reuseProjection);
        addButton(root, R.id.encoder, "Probe encoder", this::startEncoderProbe);

        View swatch = new View(this);
        swatch.setId(R.id.swatch);
        swatch.setBackgroundColor(Color.rgb(0x33, 0x66, 0x99));
        root.addView(swatch, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, 0, 1.0f));

        setContentView(root);

        if (getIntent().getBooleanExtra("fgs", false)) {
            Log.i(TAG, "fgs request");
            startForegroundService(new Intent(this, CaptureService.class));
        } else {
            Log.i(TAG, "fgs none");
        }
    }

    private boolean debugRecorderProbe() {
        return getIntent().getBooleanExtra("mediarecorder", false);
    }

    private void addButton(LinearLayout root, int id, String label, Runnable action) {
        Button button = new Button(this);
        button.setId(id);
        button.setText(label);
        button.setGravity(Gravity.CENTER);
        button.setOnClickListener(v -> action.run());
        root.addView(button);
    }

    private static String errOf(Throwable t) {
        return t.getClass().getName() + ": " + t.getMessage();
    }

    private void log(String line) {
        Log.i(TAG, line);
    }

    private void setStatus(String line) {
        runOnUiThread(() -> status.setText(line));
    }

    private void requestCapture() {
        try {
            Intent intent = manager.createScreenCaptureIntent();
            Log.i(TAG, "request component=" + intent.getComponent()
                    + " action=" + intent.getAction());
            setStatus("requesting");
            startActivityForResult(intent, REQUEST_CAPTURE);
        } catch (Throwable t) {
            Log.i(TAG, "request err=" + errOf(t));
            setStatus("REQUEST err=" + t.getClass().getSimpleName());
        }
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode != REQUEST_CAPTURE) {
            return;
        }
        Log.i(TAG, "consent result=" + resultCode + " data=" + (data != null));
        if (resultCode != RESULT_OK || data == null) {
            Log.i(TAG, "projection null");
            setStatus("CANCELED result=" + resultCode);
            return;
        }
        MediaProjection mp;
        try {
            mp = manager.getMediaProjection(resultCode, data);
        } catch (Throwable t) {
            Log.i(TAG, "projection err=" + errOf(t));
            setStatus("PROJECTION err=" + t.getClass().getSimpleName());
            return;
        }
        if (mp == null) {
            Log.i(TAG, "projection null");
            setStatus("PROJECTION null");
            return;
        }
        projection = mp;
        Log.i(TAG, "projection started");
        boolean skipCallback = getIntent().getBooleanExtra("nocallback", false);
        if (!skipCallback) {
            projection.registerCallback(projectionCallback, mainHandler);
            Log.i(TAG, "callback registered");
        }
        try {
            createDisplay();
        } catch (Throwable t) {
            Log.i(TAG, (skipCallback ? "NOCALLBACK" : "DISPLAY") + " err=" + errOf(t));
            setStatus((skipCallback ? "NOCALLBACK" : "DISPLAY") + " err="
                    + t.getClass().getSimpleName());
        }
    }

    private void createDisplay() {
        readerThread = new HandlerThread("mp-reader");
        readerThread.start();
        reader = ImageReader.newInstance(8, 8, PixelFormat.RGBA_8888, 2);
        reader.setOnImageAvailableListener(this::onImageAvailable,
                new Handler(readerThread.getLooper()));
        VirtualDisplay vd = projection.createVirtualDisplay("MediaProjectionProbe",
                8, 8, 320,
                DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
                reader.getSurface(), null, mainHandler);
        virtualDisplay = vd;
        Log.i(TAG, "display created=" + (vd != null));
        setStatus(vd != null ? "CAPTURE started" : "CAPTURE null");
    }

    private void onImageAvailable(ImageReader r) {
        Image image = null;
        try {
            image = r.acquireLatestImage();
            if (image == null) {
                return;
            }
            int w = image.getWidth();
            int h = image.getHeight();
            Image.Plane plane = image.getPlanes()[0];
            ByteBuffer buf = plane.getBuffer();
            int rowStride = plane.getRowStride();
            int pixelStride = plane.getPixelStride();
            int x = w / 2;
            int y = h / 2;
            int off = y * rowStride + x * pixelStride;
            String px = "out-of-range";
            if (off >= 0 && off + 3 < buf.limit()) {
                int red = buf.get(off) & 0xFF;
                int green = buf.get(off + 1) & 0xFF;
                int blue = buf.get(off + 2) & 0xFF;
                int alpha = buf.get(off + 3) & 0xFF;
                px = String.format(Locale.US, "#%02x%02x%02x%02x", alpha, red, green, blue);
            }
            frameCount++;
            String line = "FRAME w=" + w + " h=" + h + " px=" + px;
            if (frameCount <= 3 || !line.equals(lastFrameLog) || frameCount % 50 == 0) {
                lastFrameLog = line;
                Log.i(TAG, line + " frame=" + frameCount);
            }
            runOnUiThread(() -> {
                if (!reuseTried) {
                    status.setText(line);
                }
            });
        } catch (Throwable t) {
            Log.i(TAG, "FRAME err=" + errOf(t));
        } finally {
            if (image != null) {
                try {
                    image.close();
                } catch (Throwable ignored) {
                }
            }
        }
    }

    private void reuseProjection() {
        if (projection == null) {
            Log.i(TAG, "REUSE no-projection");
            setStatus("REUSE no-projection");
            return;
        }
        reuseTried = true;
        ImageReader second = null;
        try {
            second = ImageReader.newInstance(8, 8, PixelFormat.RGBA_8888, 1);
            VirtualDisplay vd = projection.createVirtualDisplay("MediaProjectionReuse",
                    8, 8, 320,
                    DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
                    second.getSurface(), null, mainHandler);
            Log.i(TAG, "REUSE unexpected=" + (vd != null));
            setStatus("REUSE unexpected");
        } catch (Throwable t) {
            Log.i(TAG, "REUSE err=" + errOf(t));
            setStatus("REUSE err=" + t.getClass().getSimpleName());
        } finally {
            if (second != null) {
                try {
                    second.close();
                } catch (Throwable ignored) {
                }
            }
        }
    }

    private void startEncoderProbe() {
        Log.i(TAG, "ENCODER start");
        setStatus("ENCODER probing");
        new Thread(() -> {
            probeEncoder();
            setStatus("ENCODER done");
        }, "mp-encoder").start();
    }

    private void probeEncoder() {
        try {
            MediaCodecInfo[] infos = new MediaCodecList(MediaCodecList.REGULAR_CODECS)
                    .getCodecInfos();
            StringBuilder enc = new StringBuilder();
            StringBuilder dec = new StringBuilder();
            for (MediaCodecInfo info : infos) {
                String name = info.getName();
                if (info.isEncoder()) {
                    if (enc.length() > 0) {
                        enc.append(',');
                    }
                    enc.append(name);
                } else {
                    if (dec.length() > 0) {
                        dec.append(',');
                    }
                    dec.append(name);
                }
            }
            Log.i(TAG, "ENCODER list count=" + infos.length
                    + " enc=[" + enc + "] dec=[" + dec + "]");
        } catch (Throwable t) {
            Log.i(TAG, "ENCODER list err=" + errOf(t));
        }
        String[] mimes = {
            "video/avc",
            "video/hevc",
            "video/mp4v-es",
            "video/3gpp",
            "video/x-vnd.on2.vp8",
            "video/x-vnd.on2.vp9",
        };
        for (String mime : mimes) {
            MediaCodec codec = null;
            try {
                codec = MediaCodec.createEncoderByType(mime);
                Log.i(TAG, "ENCODER create mime=" + mime + " ok name=" + codec.getName());
            } catch (Throwable t) {
                Log.i(TAG, "ENCODER create mime=" + mime + " err=" + errOf(t));
            } finally {
                if (codec != null) {
                    try {
                        codec.release();
                    } catch (Throwable ignored) {
                    }
                }
            }
        }
        if (debugRecorderProbe()) {
            MediaRecorder recorder = null;
            try {
                File out = new File(getFilesDir(), "probe.mp4");
                if (out.exists()) {
                    out.delete();
                }
                recorder = new MediaRecorder();
                recorder.setVideoSource(MediaRecorder.VideoSource.SURFACE);
                recorder.setOutputFormat(MediaRecorder.OutputFormat.MPEG_4);
                recorder.setVideoEncoder(MediaRecorder.VideoEncoder.H264);
                recorder.setVideoSize(64, 64);
                recorder.setVideoFrameRate(10);
                recorder.setOutputFile(out.getAbsolutePath());
                recorder.prepare();
                Log.i(TAG, "ENCODER mediarecorder prepare=ok");
                recorder.start();
                Log.i(TAG, "ENCODER mediarecorder start=ok");
                recorder.stop();
                Log.i(TAG, "ENCODER mediarecorder stop=ok");
            } catch (Throwable t) {
                Log.i(TAG, "ENCODER mediarecorder err=" + errOf(t));
            } finally {
                if (recorder != null) {
                    try {
                        recorder.reset();
                    } catch (Throwable ignored) {
                    }
                    try {
                        recorder.release();
                    } catch (Throwable ignored) {
                    }
                }
            }
        } else {
            Log.i(TAG, "ENCODER mediarecorder skipped");
        }
        Log.i(TAG, "ENCODER done");
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        if (virtualDisplay != null) {
            try {
                virtualDisplay.release();
            } catch (Throwable ignored) {
            }
        }
        if (projection != null) {
            try {
                projection.stop();
            } catch (Throwable ignored) {
            }
        }
        if (reader != null) {
            try {
                reader.close();
            } catch (Throwable ignored) {
            }
        }
        if (readerThread != null) {
            readerThread.quitSafely();
        }
    }
}
