package dev.acos.fixtures.mediaprojectionprobe;

import android.app.Activity;
import android.content.Intent;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.PixelFormat;
import android.hardware.display.DisplayManager;
import android.hardware.display.VirtualDisplay;
import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioPlaybackCaptureConfiguration;
import android.media.AudioRecord;
import android.media.AudioTrack;
import android.media.Image;
import android.media.ImageReader;
import android.media.MediaCodec;
import android.media.MediaCodecInfo;
import android.media.MediaCodecList;
import android.media.MediaFormat;
import android.media.MediaRecorder;
import android.media.projection.MediaProjection;
import android.media.projection.MediaProjectionManager;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.Looper;
import android.util.Log;
import android.view.Gravity;
import android.view.Surface;
import android.view.View;
import android.view.WindowManager;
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
    private boolean recordMode;
    private boolean recordAudio;
    private boolean playbackCaptureMode;
    private View swatch;
    private MediaRecorder screenRecorder;
    private int recordWidth = 160;
    private int recordHeight = 284;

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
        addButton(root, R.id.input_surface, "Probe input surface", this::probeInputSurface);
        addButton(root, R.id.persistent_surface, "Probe persistent surface", this::probePersistentSurface);
        addButton(root, R.id.bytebuf, "Probe byte buffer", this::probeByteBuffer);
        addButton(root, R.id.rec_surface, "Probe recorder surface", this::probeRecorderSurface);
        addButton(root, R.id.rec_camera, "Probe recorder camera", this::probeRecorderCamera);
        addButton(root, R.id.record_screen, "Record screen", () -> requestScreenRecord(false));
        addButton(root, R.id.record_mic, "Record screen with mic", () -> requestScreenRecord(true));
        addButton(root, R.id.record_playback, "Capture playback audio", this::requestPlaybackCapture);
        addButton(root, R.id.rec_seq, "Probe sequential recorders", this::probeRecorderSequential);
        addButton(root, R.id.rec_par, "Probe parallel recorders", this::probeRecorderParallel);

        swatch = new View(this);
        swatch.setId(R.id.swatch);
        swatch.setBackgroundColor(Color.rgb(0x33, 0x66, 0x99));
        root.addView(swatch, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, 0, 1.0f));

        setContentView(root);
        if (getIntent().getBooleanExtra("secure", false)) {
            getWindow().addFlags(WindowManager.LayoutParams.FLAG_SECURE);
            Log.i(TAG, "secure flag set");
        }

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
        if (recordMode) {
            if (playbackCaptureMode) {
                startPlaybackCapture();
            } else {
                startScreenRecording();
            }
            return;
        }
        try {
            createDisplay();
        } catch (Throwable t) {
            Log.i(TAG, (skipCallback ? "NOCALLBACK" : "DISPLAY") + " err=" + errOf(t));
            setStatus((skipCallback ? "NOCALLBACK" : "DISPLAY") + " err="
                    + t.getClass().getSimpleName());
        }
    }

    private void requestScreenRecord(boolean withMic) {
        recordMode = true;
        recordAudio = withMic;
        playbackCaptureMode = false;
        try {
            Intent intent = manager.createScreenCaptureIntent();
            setStatus(withMic ? "requesting mic" : "requesting video");
            startActivityForResult(intent, REQUEST_CAPTURE);
        } catch (Throwable t) {
            Log.i(TAG, "RECORD request err=" + errOf(t));
            setStatus("RECORD err=" + t.getClass().getSimpleName());
        }
    }

    private void startScreenRecording() {
        Log.i(TAG, "RECORD start audio=" + recordAudio);
        setStatus("RECORD starting");
        new Thread(() -> {
            String tag = recordAudio ? "RECORDMIC" : "RECORD";
            File out = new File(getFilesDir(), recordAudio ? "screen-mic.mp4" : "screen.mp4");
            try {
                if (out.exists()) out.delete();
                MediaRecorder recorder = new MediaRecorder();
                screenRecorder = recorder;
                if (recordAudio) {
                    recorder.setAudioSource(MediaRecorder.AudioSource.MIC);
                }
                recorder.setVideoSource(MediaRecorder.VideoSource.SURFACE);
                recorder.setOutputFormat(MediaRecorder.OutputFormat.MPEG_4);
                if (recordAudio) {
                    recorder.setAudioEncoder(MediaRecorder.AudioEncoder.AAC);
                    recorder.setAudioSamplingRate(44100);
                    recorder.setAudioChannels(1);
                    recorder.setAudioEncodingBitRate(64000);
                }
                recorder.setVideoEncoder(MediaRecorder.VideoEncoder.H264);
                recorder.setVideoSize(recordWidth, recordHeight);
                recorder.setVideoFrameRate(15);
                recorder.setVideoEncodingBitRate(400000);
                recorder.setOutputFile(out.getAbsolutePath());
                recorder.prepare();
                Log.i(TAG, tag + " prepare=ok");
                recorder.start();
                Log.i(TAG, tag + " start=ok");
                Surface surface = recorder.getSurface();
                Log.i(TAG, tag + " surface=" + (surface != null));
                final Handler phaseHandler = new Handler(Looper.getMainLooper());
                phaseHandler.postDelayed(() -> {
                    swatch.setBackgroundColor(Color.rgb(0xcc, 0x66, 0x00));
                    Log.i(TAG, tag + " phase=1 color=#cc6600");
                }, 1000);
                phaseHandler.postDelayed(() -> {
                    swatch.setBackgroundColor(Color.rgb(0x00, 0x66, 0xcc));
                    Log.i(TAG, tag + " phase=2 color=#0066cc");
                }, 2000);
                VirtualDisplay vd = projection.createVirtualDisplay("ScreenRecord",
                        recordWidth, recordHeight, 320,
                        DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
                        surface, null, mainHandler);
                virtualDisplay = vd;
                Log.i(TAG, tag + " display=" + (vd != null));
                Thread.sleep(3000);
                vd.release();
                recorder.stop();
                phaseHandler.removeCallbacksAndMessages(null);
                runOnUiThread(() -> swatch.setBackgroundColor(Color.rgb(0x33, 0x66, 0x99)));
                Log.i(TAG, tag + " stop=ok bytes=" + out.length());
                int[][] pts = {{30, 260}, {80, 250}, {120, 270}};
                int[] first = {0x336699, 0x336699, 0x336699};
                int[] last = {0x0066cc, 0x0066cc, 0x0066cc};
                MpCheck.probeVideo(TAG, out, recordAudio ? "mic" : "screen",
                        pts, first, last, 45);
                if (recordAudio) {
                    MpCheck.probeAudio(TAG, out, "mic", 440.0, 44100, 1);
                }
                setStatus(tag + " ok bytes=" + out.length());
            } catch (Throwable t) {
                Log.i(TAG, tag + " err=" + errOf(t));
                setStatus(tag + " err=" + t.getClass().getSimpleName());
            } finally {
                if (screenRecorder != null) {
                    try { screenRecorder.reset(); } catch (Throwable ignored) {}
                    try { screenRecorder.release(); } catch (Throwable ignored) {}
                }
                try { projection.stop(); } catch (Throwable ignored) {}
            }
            Log.i(TAG, tag + " done");
        }, "screen-record").start();
    }

    private void requestPlaybackCapture() {
        recordMode = true;
        recordAudio = false;
        playbackCaptureMode = true;
        try {
            Intent intent = manager.createScreenCaptureIntent();
            setStatus("requesting playback");
            startActivityForResult(intent, REQUEST_CAPTURE);
        } catch (Throwable t) {
            Log.i(TAG, "AUDIOCAP request err=" + errOf(t));
            setStatus("AUDIOCAP err=" + t.getClass().getSimpleName());
        }
    }

    private static short[] generateSine440Stereo(int sampleRate, int frameCount) {
        short[] pcm = new short[frameCount * 2];
        for (int i = 0; i < frameCount; i++) {
            double angle = 2.0 * Math.PI * 440.0 * i / sampleRate;
            short v = (short) Math.round(Math.sin(angle) * 16000.0);
            pcm[i * 2] = v;
            pcm[i * 2 + 1] = v;
        }
        return pcm;
    }

    private void startPlaybackCapture() {
        Log.i(TAG, "AUDIOCAP start");
        setStatus("AUDIOCAP starting");
        new Thread(() -> {
            AudioRecord record = null;
            AudioTrack track = null;
            try {
                int sampleRate = 48000;
                int channels = 1;
                AudioPlaybackCaptureConfiguration config =
                        new AudioPlaybackCaptureConfiguration.Builder(projection)
                                .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
                                .build();
                AudioFormat format = new AudioFormat.Builder()
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setSampleRate(sampleRate)
                        .setChannelMask(AudioFormat.CHANNEL_IN_MONO)
                        .build();
                int minRec = AudioRecord.getMinBufferSize(sampleRate,
                        AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT);
                int recBuf = Math.max(minRec * 2, sampleRate * 2);
                record = new AudioRecord.Builder()
                        .setAudioFormat(format)
                        .setBufferSizeInBytes(recBuf)
                        .setAudioPlaybackCaptureConfig(config)
                        .build();
                int state = record.getState();
                Log.i(TAG, "AUDIOCAP record state=" + state + " minBuf=" + minRec
                        + " buf=" + recBuf);
                if (state != AudioRecord.STATE_INITIALIZED) {
                    throw new IllegalStateException("AudioRecord state=" + state);
                }

                int minTrack = AudioTrack.getMinBufferSize(sampleRate,
                        AudioFormat.CHANNEL_OUT_STEREO, AudioFormat.ENCODING_PCM_16BIT);
                short[] block = generateSine440Stereo(sampleRate, 2400);
                int trackBuf = Math.max(minTrack, block.length * 4);
                track = new AudioTrack.Builder()
                        .setAudioAttributes(new AudioAttributes.Builder()
                                .setUsage(AudioAttributes.USAGE_MEDIA)
                                .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                                .build())
                        .setAudioFormat(new AudioFormat.Builder()
                                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                                .setSampleRate(sampleRate)
                                .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                                .build())
                        .setBufferSizeInBytes(trackBuf)
                        .setTransferMode(AudioTrack.MODE_STREAM)
                        .build();

                final AudioRecord frecord = record;
                final AudioTrack ftrack = track;
                final int fRate = sampleRate;
                Thread player = new Thread(() -> {
                    try {
                        ftrack.play();
                        Log.i(TAG, "AUDIOCAP track state=" + ftrack.getState()
                                + " playing=true");
                        for (int i = 0; i < 30; i++) {
                            int w = ftrack.write(block, 0, block.length);
                            if (w <= 0) {
                                Log.i(TAG, "AUDIOCAP track write=" + w + " loop=" + i);
                                break;
                            }
                            Thread.sleep(45);
                        }
                        ftrack.stop();
                    } catch (Throwable t) {
                        Log.i(TAG, "AUDIOCAP track err=" + errOf(t));
                    }
                }, "capture-tone");

                record.startRecording();
                player.start();
                int want = fRate;
                short[] pcm = new short[want];
                int got = 0;
                int errors = 0;
                long deadline = System.currentTimeMillis() + 2500;
                while (got < pcm.length && System.currentTimeMillis() < deadline) {
                    int n = frecord.read(pcm, got, Math.min(pcm.length - got, fRate / 10));
                    if (n < 0) {
                        errors++;
                        Log.i(TAG, "AUDIOCAP read err=" + n);
                        break;
                    }
                    got += n;
                }
                player.join(4000);
                frecord.stop();
                int frames = got / channels;
                int peak = 0;
                double sumSq = 0.0;
                double re = 0.0;
                double im = 0.0;
                double omega = 2.0 * Math.PI * 440.0 / fRate;
                int n = Math.min(frames, fRate * 2);
                for (int i = 0; i < frames; i++) {
                    int v = pcm[i * channels];
                    int a = Math.abs(v);
                    if (a > peak) {
                        peak = a;
                    }
                    if (i < n) {
                        sumSq += (double) v * (double) v;
                        re += v * Math.cos(omega * i);
                        im += v * Math.sin(omega * i);
                    }
                }
                double rms = n > 0 ? Math.sqrt(sumSq / n) : 0.0;
                double amp440 = n > 0 ? 2.0 * Math.sqrt(re * re + im * im) / n : 0.0;
                double ratio = rms > 0.0 ? amp440 / rms : 0.0;
                boolean tone = amp440 >= 1000.0 && ratio >= 0.5;
                long durMs = frames * 1000L / fRate;
                Log.i(TAG, String.format(Locale.US,
                        "AUDIOCAP state=%d sr=%d ch=%d frames=%d dur_ms=%d rms=%.1f peak=%d "
                                + "amp440=%.1f ratio=%.2f tone=%s errors=%d",
                        state, fRate, channels, frames, durMs, rms, peak, amp440,
                        ratio, tone, errors));
                String statusLine = "AUDIOCAP ok frames=" + frames + " tone=" + tone;
                setStatus(statusLine);
            } catch (Throwable t) {
                Log.i(TAG, "AUDIOCAP err=" + errOf(t));
                setStatus("AUDIOCAP err=" + t.getClass().getSimpleName());
            } finally {
                if (record != null) {
                    try { record.release(); } catch (Throwable ignored) {}
                }
                if (track != null) {
                    try { track.release(); } catch (Throwable ignored) {}
                }
                try { projection.stop(); } catch (Throwable ignored) {}
            }
            Log.i(TAG, "AUDIOCAP done");
        }, "playback-capture").start();
    }

    private int recordSurfaceFile(File out, int baseColor, int durationMs,
            java.util.concurrent.CountDownLatch ready,
            java.util.concurrent.CountDownLatch go) throws Exception {
        if (out.exists()) out.delete();
        MediaRecorder recorder = new MediaRecorder();
        try {
            recorder.setVideoSource(MediaRecorder.VideoSource.SURFACE);
            recorder.setOutputFormat(MediaRecorder.OutputFormat.MPEG_4);
            recorder.setVideoEncoder(MediaRecorder.VideoEncoder.H264);
            recorder.setVideoSize(64, 64);
            recorder.setVideoFrameRate(15);
            recorder.setVideoEncodingBitRate(300000);
            recorder.setOutputFile(out.getAbsolutePath());
            recorder.prepare();
            recorder.start();
            Surface surface = recorder.getSurface();
            if (ready != null) {
                ready.countDown();
                go.await();
            }
            long end = System.currentTimeMillis() + durationMs;
            int frame = 0;
            while (System.currentTimeMillis() < end) {
                Canvas canvas = surface.lockCanvas(null);
                if (canvas != null) {
                    canvas.drawColor(baseColor);
                    int x = (frame * 6) % 52;
                    int y = (frame * 4) % 52;
                    android.graphics.Paint p = new android.graphics.Paint();
                    p.setColor(Color.WHITE);
                    canvas.drawRect(x, y, x + 12, y + 12, p);
                    surface.unlockCanvasAndPost(canvas);
                    frame++;
                }
                Thread.sleep(60);
            }
            Thread.sleep(120);
            recorder.stop();
            return (int) out.length();
        } finally {
            try { recorder.reset(); } catch (Throwable ignored) {}
            try { recorder.release(); } catch (Throwable ignored) {}
        }
    }

    private void logRecorderVideo(String label, File out, int baseColor) {
        int[][] pts = {{4, 20}, {60, 4}, {4, 60}, {60, 60}, {32, 32}};
        int[] expected = {baseColor, baseColor, baseColor, baseColor};
        MpCheck.probeVideo(TAG, out, label, pts, expected, expected, 40);
    }

    private void probeRecorderSequential() {
        Log.i(TAG, "RECSEQ start");
        setStatus("RECSEQ probing");
        new Thread(() -> {
            try {
                File a = new File(getFilesDir(), "seq-a.mp4");
                File b = new File(getFilesDir(), "seq-b.mp4");
                int ab = recordSurfaceFile(a, Color.rgb(0x33, 0x66, 0x99), 1000, null, null);
                log("RECSEQ a_bytes=" + ab);
                int bb = recordSurfaceFile(b, Color.rgb(0x99, 0x33, 0x66), 1000, null, null);
                log("RECSEQ b_bytes=" + bb);
                logRecorderVideo("seq_a", a, Color.rgb(0x33, 0x66, 0x99));
                logRecorderVideo("seq_b", b, Color.rgb(0x99, 0x33, 0x66));
                log("RECSEQ done ok=" + (ab > 0 && bb > 0));
                setStatus("RECSEQ ok a=" + ab + " b=" + bb);
            } catch (Throwable t) {
                log("RECSEQ err=" + errOf(t));
                setStatus("RECSEQ err=" + t.getClass().getSimpleName());
            }
        }, "probe-rec-seq").start();
    }

    private void probeRecorderParallel() {
        Log.i(TAG, "RECPAR start");
        setStatus("RECPAR probing");
        new Thread(() -> {
            File a = new File(getFilesDir(), "par-a.mp4");
            File b = new File(getFilesDir(), "par-b.mp4");
            java.util.concurrent.CountDownLatch ready = new java.util.concurrent.CountDownLatch(2);
            java.util.concurrent.CountDownLatch go = new java.util.concurrent.CountDownLatch(1);
            final int[] sizes = new int[2];
            final Throwable[] errors = new Throwable[2];
            Thread ta = new Thread(() -> {
                try {
                    sizes[0] = recordSurfaceFile(a, Color.rgb(0x33, 0x66, 0x99), 1000, ready, go);
                } catch (Throwable t) {
                    errors[0] = t;
                    ready.countDown();
                }
            }, "rec-par-a");
            Thread tb = new Thread(() -> {
                try {
                    sizes[1] = recordSurfaceFile(b, Color.rgb(0x99, 0x33, 0x66), 1000, ready, go);
                } catch (Throwable t) {
                    errors[1] = t;
                    ready.countDown();
                }
            }, "rec-par-b");
            try {
                ta.start();
                tb.start();
                ready.await();
                go.countDown();
                ta.join(15000);
                tb.join(15000);
                log("RECPAR a_bytes=" + sizes[0] + " b_bytes=" + sizes[1]);
                if (errors[0] != null) log("RECPAR a_err=" + errOf(errors[0]));
                if (errors[1] != null) log("RECPAR b_err=" + errOf(errors[1]));
                logRecorderVideo("par_a", a, Color.rgb(0x33, 0x66, 0x99));
                logRecorderVideo("par_b", b, Color.rgb(0x99, 0x33, 0x66));
                boolean ok = errors[0] == null && errors[1] == null
                        && sizes[0] > 0 && sizes[1] > 0;
                log("RECPAR done ok=" + ok);
                setStatus("RECPAR ok a=" + sizes[0] + " b=" + sizes[1]);
            } catch (Throwable t) {
                log("RECPAR err=" + errOf(t));
                setStatus("RECPAR err=" + t.getClass().getSimpleName());
            }
        }, "probe-rec-par").start();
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
            int y = h * 7 / 8;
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


    private static MediaFormat encoderFormat(String mime, int width, int height, int colorFormat) {
        MediaFormat fmt = MediaFormat.createVideoFormat(mime, width, height);
        fmt.setInteger(MediaFormat.KEY_COLOR_FORMAT, colorFormat);
        fmt.setInteger(MediaFormat.KEY_BIT_RATE, 500000);
        fmt.setInteger(MediaFormat.KEY_FRAME_RATE, 15);
        fmt.setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 1);
        return fmt;
    }

    private void probeInputSurface() {
        Log.i(TAG, "INPUT create start");
        setStatus("INPUT create");
        new Thread(() -> {
            MediaCodec codec = null;
            Surface surface = null;
            try {
                codec = MediaCodec.createEncoderByType("video/avc");
                MediaFormat fmt = encoderFormat("video/avc", 64, 64,
                        MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface);
                codec.configure(fmt, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE);
                Log.i(TAG, "INPUT create configured");
                surface = codec.createInputSurface();
                Log.i(TAG, "INPUT create surface=" + (surface != null));
                setStatus("INPUT create surface=" + (surface != null));
            } catch (Throwable t) {
                Log.i(TAG, "INPUT create err=" + errOf(t));
                setStatus("INPUT create err=" + t.getClass().getSimpleName());
            } finally {
                if (surface != null) {
                    try { surface.release(); } catch (Throwable ignored) {}
                }
                if (codec != null) {
                    try { codec.release(); } catch (Throwable ignored) {}
                }
            }
            Log.i(TAG, "INPUT create done");
        }, "probe-input-surface").start();
    }

    private void probePersistentSurface() {
        Log.i(TAG, "PERSIST start");
        setStatus("PERSIST probing");
        new Thread(() -> {
            MediaCodec codec = null;
            Surface surface = null;
            try {
                surface = MediaCodec.createPersistentInputSurface();
                Log.i(TAG, "PERSIST created=" + (surface != null));
                codec = MediaCodec.createEncoderByType("video/avc");
                MediaFormat fmt = encoderFormat("video/avc", 64, 64,
                        MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface);
                codec.configure(fmt, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE);
                Log.i(TAG, "PERSIST configured");
                codec.setInputSurface(surface);
                Log.i(TAG, "PERSIST setInputSurface ok");
                codec.start();
                Log.i(TAG, "PERSIST start ok");
                setStatus("PERSIST ok");
            } catch (Throwable t) {
                Log.i(TAG, "PERSIST err=" + errOf(t));
                setStatus("PERSIST err=" + t.getClass().getSimpleName());
            } finally {
                if (codec != null) {
                    try { codec.stop(); } catch (Throwable ignored) {}
                    try { codec.release(); } catch (Throwable ignored) {}
                }
                if (surface != null) {
                    try { surface.release(); } catch (Throwable ignored) {}
                }
            }
            Log.i(TAG, "PERSIST done");
        }, "probe-persistent-surface").start();
    }

    private void probeByteBuffer() {
        Log.i(TAG, "BYTEBUF start");
        setStatus("BYTEBUF probing");
        new Thread(() -> {
            MediaCodec codec = null;
            try {
                codec = MediaCodec.createEncoderByType("video/avc");
                MediaFormat fmt = encoderFormat("video/avc", 64, 64,
                        MediaCodecInfo.CodecCapabilities.COLOR_FormatYUV420Flexible);
                codec.configure(fmt, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE);
                codec.start();
                int inCount = 0;
                int outCount = 0;
                long deadline = System.nanoTime() + 4_000_000_000L;
                MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
                for (int i = 0; i < 8 && System.nanoTime() < deadline; i++) {
                    int in = codec.dequeueInputBuffer(500_000);
                    if (in >= 0) {
                        Image image = codec.getInputImage(in);
                        if (image != null) {
                            for (int p = 0; p < image.getPlanes().length; p++) {
                                ByteBuffer buf = image.getPlanes()[p].getBuffer();
                                buf.position(0);
                                while (buf.hasRemaining()) {
                                    buf.put((byte) 128);
                                }
                            }
                        }
                        codec.queueInputBuffer(in, 0, 64 * 64 * 3 / 2, i * 66_666L, 0);
                        inCount++;
                    }
                    int out = codec.dequeueOutputBuffer(info, 500_000);
                    if (out >= 0) {
                        outCount++;
                        codec.releaseOutputBuffer(out, false);
                    }
                }
                Log.i(TAG, "BYTEBUF in=" + inCount + " out=" + outCount);
                setStatus("BYTEBUF in=" + inCount + " out=" + outCount);
            } catch (Throwable t) {
                Log.i(TAG, "BYTEBUF err=" + errOf(t));
                setStatus("BYTEBUF err=" + t.getClass().getSimpleName());
            } finally {
                if (codec != null) {
                    try { codec.stop(); } catch (Throwable ignored) {}
                    try { codec.release(); } catch (Throwable ignored) {}
                }
            }
            Log.i(TAG, "BYTEBUF done");
        }, "probe-bytebuf").start();
    }

    private void probeRecorderSurface() {
        Log.i(TAG, "RECSURF start");
        setStatus("RECSURF probing");
        new Thread(() -> {
            MediaRecorder recorder = null;
            try {
                File out = new File(getFilesDir(), "surface.mp4");
                if (out.exists()) out.delete();
                recorder = new MediaRecorder();
                recorder.setVideoSource(MediaRecorder.VideoSource.SURFACE);
                recorder.setOutputFormat(MediaRecorder.OutputFormat.MPEG_4);
                recorder.setVideoEncoder(MediaRecorder.VideoEncoder.H264);
                recorder.setVideoSize(64, 64);
                recorder.setVideoFrameRate(10);
                recorder.setOutputFile(out.getAbsolutePath());
                Log.i(TAG, "RECSURF configured");
                recorder.prepare();
                Log.i(TAG, "RECSURF prepare=ok");
                recorder.start();
                Log.i(TAG, "RECSURF start=ok");
                Thread.sleep(500);
                recorder.stop();
                Log.i(TAG, "RECSURF stop=ok bytes=" + out.length());
                setStatus("RECSURF ok bytes=" + out.length());
            } catch (Throwable t) {
                Log.i(TAG, "RECSURF err=" + errOf(t));
                setStatus("RECSURF err=" + t.getClass().getSimpleName());
            } finally {
                if (recorder != null) {
                    try { recorder.reset(); } catch (Throwable ignored) {}
                    try { recorder.release(); } catch (Throwable ignored) {}
                }
            }
            Log.i(TAG, "RECSURF done");
        }, "probe-rec-surface").start();
    }

    private void probeRecorderCamera() {
        Log.i(TAG, "RECCAM start");
        setStatus("RECCAM probing");
        new Thread(() -> {
            MediaRecorder recorder = null;
            try {
                File out = new File(getFilesDir(), "camera.mp4");
                if (out.exists()) out.delete();
                recorder = new MediaRecorder();
                recorder.setVideoSource(MediaRecorder.VideoSource.CAMERA);
                recorder.setOutputFormat(MediaRecorder.OutputFormat.MPEG_4);
                recorder.setVideoEncoder(MediaRecorder.VideoEncoder.H264);
                recorder.setVideoSize(64, 64);
                recorder.setVideoFrameRate(10);
                recorder.setOutputFile(out.getAbsolutePath());
                Log.i(TAG, "RECCAM configured");
                recorder.prepare();
                Log.i(TAG, "RECCAM prepare=ok");
                recorder.start();
                Log.i(TAG, "RECCAM start=ok");
                Thread.sleep(500);
                recorder.stop();
                Log.i(TAG, "RECCAM stop=ok bytes=" + out.length());
                setStatus("RECCAM ok bytes=" + out.length());
            } catch (Throwable t) {
                Log.i(TAG, "RECCAM err=" + errOf(t));
                setStatus("RECCAM err=" + t.getClass().getSimpleName());
            } finally {
                if (recorder != null) {
                    try { recorder.reset(); } catch (Throwable ignored) {}
                    try { recorder.release(); } catch (Throwable ignored) {}
                }
            }
            Log.i(TAG, "RECCAM done");
        }, "probe-rec-camera").start();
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
                Surface surface = recorder.getSurface();
                Log.i(TAG, "ENCODER mediarecorder surface=" + (surface != null));
                int[] colors = {
                        Color.rgb(0x33, 0x66, 0x99),
                        Color.rgb(0xcc, 0x66, 0x00),
                        Color.rgb(0x00, 0x66, 0xcc),
                };
                for (int i = 0; i < colors.length; i++) {
                    Canvas canvas = surface.lockCanvas(null);
                    if (canvas == null) {
                        Log.i(TAG, "ENCODER mediarecorder lock=null");
                        break;
                    }
                    canvas.drawColor(colors[i]);
                    surface.unlockCanvasAndPost(canvas);
                    Thread.sleep(150);
                }
                recorder.stop();
                Log.i(TAG, "ENCODER mediarecorder stop=ok bytes=" + out.length());
                int[][] pts = {{4, 20}, {60, 4}, {4, 60}, {60, 60}};
                int[] first = {0x336699, 0x336699, 0x336699, 0x336699};
                int[] last = {0x0066cc, 0x0066cc, 0x0066cc, 0x0066cc};
                MpCheck.probeVideo(TAG, out, "encoder", pts, first, last, 45);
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
