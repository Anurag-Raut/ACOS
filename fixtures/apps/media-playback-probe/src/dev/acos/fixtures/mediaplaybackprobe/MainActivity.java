package dev.acos.fixtures.mediaplaybackprobe;

import android.app.Activity;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioTrack;
import android.media.MediaCodec;
import android.graphics.Bitmap;
import android.graphics.SurfaceTexture;
import android.media.MediaCodecInfo;
import android.media.MediaCodecList;
import android.media.MediaDrm;
import android.media.MediaExtractor;
import android.media.MediaFormat;
import android.media.MediaMetadataRetriever;
import android.media.MediaPlayer;
import android.media.MediaRouter;
import android.media.SoundPool;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.TextureView;
import android.widget.FrameLayout;
import android.widget.VideoView;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.view.Gravity;
import android.view.View;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.nio.ByteBuffer;
import java.util.ArrayList;
import java.util.List;
import java.util.Random;
import java.util.UUID;

public final class MainActivity extends Activity {
    private static final String TAG = "mediaplaybackprobe";

    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private TextView status;
    private BroadcastReceiver volumeReceiver;
    private AudioManager.OnAudioFocusChangeListener focusListener;
    private SurfaceView surfaceView;
    private volatile Surface videoSurface;
    private FrameLayout videoHost;
    private TextureView textureView;
    private MediaPlayer texturePlayer;
    private VideoView videoView;
    private MediaPlayer player;
    private SoundPool pool;
    private int loaded;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setPadding(24, 24, 24, 24);

        TextView title = new TextView(this);
        title.setId(R.id.title);
        title.setTextSize(20);
        title.setText("MEDIAPLAYBACKPROBE");
        root.addView(title);

        root.addView(buttonRow(
                button("Audio", v -> probeAudio()),
                button("Codecs", v -> probeCodecs())));
        root.addView(buttonRow(
                button("Extractor", v -> probeExtractor()),
                button("Retriever", v -> probeRetriever())));
        root.addView(buttonRow(
                button("Player", v -> probePlayer()),
                button("Ping", v -> log("PING alive"))));
        root.addView(buttonRow(
                button("Focus", v -> probeFocus()),
                button("TrackStream", v -> playTrackStream())));
        root.addView(buttonRow(
                button("TrackStatic", v -> playTrackStatic()),
                button("Volume", v -> probeVolume())));

        root.addView(buttonRow(
                button("AacDec", v -> decodeAac()),
                button("AvcBuf", v -> decodeAvc(false, false))));
        root.addView(buttonRow(
                button("AvcSurf", v -> decodeAvc(true, false)),
                button("Corrupt", v -> decodeAvc(false, true))));
        root.addView(buttonRow(
                button("Mp4Ex", v -> probeMp4Extractor()),
                button("Mmr", v -> probeMmr())));
        root.addView(buttonRow(
                button("PlayAV", v -> playAv("sample.mp4", "PLAYAV")),
                button("VideoView", v -> playVideoView())));
        root.addView(buttonRow(
                button("TextureView", v -> {
                    if (textureView == null) {
                        playTexture();
                    } else if (textureView.getTransform(null).isIdentity()) {
                        shrinkTexture();
                    } else {
                        moveTexture();
                    }
                }),
                button("Drm", v -> probeDrm())));
        root.addView(buttonRow(
                button("PlayWav", v -> playAv("sample.wav", "PLAYWAV")),
                button("PlayVid", v -> playAv("video-only.mp4", "PLAYVID"))));
        root.addView(buttonRow(
                button("SurfTex", v -> playSurfaceTexture()),
                button("SoundPool", v -> playSoundPool())));

        videoHost = new FrameLayout(this);
        surfaceView = new SurfaceView(this);
        surfaceView.getHolder().addCallback(new SurfaceHolder.Callback() {
            @Override
            public void surfaceCreated(SurfaceHolder holder) {
                videoSurface = holder.getSurface();
            }

            @Override
            public void surfaceChanged(SurfaceHolder holder, int format, int w, int h) {
                videoSurface = holder.getSurface();
            }

            @Override
            public void surfaceDestroyed(SurfaceHolder holder) {
                videoSurface = null;
            }
        });
        videoHost.addView(surfaceView, new FrameLayout.LayoutParams(256, 256));
        root.addView(videoHost, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, 256));

        status = new TextView(this);
        status.setId(R.id.status);
        status.setTextIsSelectable(true);

        ScrollView scroll = new ScrollView(this);
        scroll.addView(status);
        root.addView(scroll, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, 0, 1.0f));
        setContentView(root);

        volumeReceiver = new BroadcastReceiver() {
            @Override
            public void onReceive(Context context, Intent intent) {
                if ("android.media.VOLUME_CHANGED_ACTION".equals(intent.getAction())) {
                    int stream = intent.getIntExtra("android.media.EXTRA_VOLUME_STREAM_TYPE", -1);
                    int val = intent.getIntExtra("android.media.EXTRA_VOLUME_STREAM_VALUE", -1);
                    log("VOLUME_EVENT stream=" + stream + " val=" + val);
                }
            }
        };
        registerReceiver(volumeReceiver, new IntentFilter("android.media.VOLUME_CHANGED_ACTION"), Context.RECEIVER_EXPORTED);

        log("READY mediaplaybackprobe");
    }

    @Override
    protected void onDestroy() {
        if (volumeReceiver != null) {
            try {
                unregisterReceiver(volumeReceiver);
            } catch (Throwable ignored) {
            }
            volumeReceiver = null;
        }
        super.onDestroy();
    }

    private LinearLayout buttonRow(Button left, Button right) {
        LinearLayout row = new LinearLayout(this);
        row.setOrientation(LinearLayout.HORIZONTAL);
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                0, LinearLayout.LayoutParams.WRAP_CONTENT, 1.0f);
        row.addView(left, lp);
        row.addView(right, new LinearLayout.LayoutParams(
                0, LinearLayout.LayoutParams.WRAP_CONTENT, 1.0f));
        return row;
    }

    private Button button(String label, View.OnClickListener onClick) {
        Button b = new Button(this);
        b.setText(label);
        b.setGravity(Gravity.CENTER);
        b.setOnClickListener(onClick);
        return b;
    }

    private void log(String line) {
        Log.i(TAG, line);
        if (Looper.myLooper() == Looper.getMainLooper()) {
            appendStatus(line);
        } else {
            mainHandler.post(() -> appendStatus(line));
        }
    }

    private void appendStatus(String line) {
        CharSequence prev = status.getText();
        status.setText(prev == null || prev.length() == 0 ? line : prev + "\n" + line);
    }

    private File ensureProbeWav() throws IOException {
        File f = new File(getFilesDir(), "probe.wav");
        if (f.exists() && f.length() == 1644) {
            return f;
        }
        int dataLen = 1600;
        int totalLen = 36 + dataLen;
        byte[] wav = new byte[44 + dataLen];
        wav[0] = 'R';
        wav[1] = 'I';
        wav[2] = 'F';
        wav[3] = 'F';
        writeIntLE(wav, 4, totalLen);
        wav[8] = 'W';
        wav[9] = 'A';
        wav[10] = 'V';
        wav[11] = 'E';
        wav[12] = 'f';
        wav[13] = 'm';
        wav[14] = 't';
        wav[15] = ' ';
        writeIntLE(wav, 16, 16);
        writeShortLE(wav, 20, (short) 1);
        writeShortLE(wav, 22, (short) 1);
        writeIntLE(wav, 24, 8000);
        writeIntLE(wav, 28, 16000);
        writeShortLE(wav, 32, (short) 2);
        writeShortLE(wav, 34, (short) 16);
        wav[36] = 'd';
        wav[37] = 'a';
        wav[38] = 't';
        wav[39] = 'a';
        writeIntLE(wav, 40, dataLen);
        try (FileOutputStream fos = new FileOutputStream(f)) {
            fos.write(wav);
        }
        return f;
    }

    private static void writeIntLE(byte[] buf, int offset, int v) {
        buf[offset] = (byte) (v & 0xff);
        buf[offset + 1] = (byte) ((v >> 8) & 0xff);
        buf[offset + 2] = (byte) ((v >> 16) & 0xff);
        buf[offset + 3] = (byte) ((v >> 24) & 0xff);
    }

    private static void writeShortLE(byte[] buf, int offset, short v) {
        buf[offset] = (byte) (v & 0xff);
        buf[offset + 1] = (byte) ((v >> 8) & 0xff);
    }

    private void probeAudio() {
        try {
            AudioManager am = (AudioManager) getSystemService(Context.AUDIO_SERVICE);
            int mode = am.getMode();
            boolean music = am.isMusicActive();
            boolean fixed = am.isVolumeFixed();
            int vol = am.getStreamVolume(AudioManager.STREAM_MUSIC);
            int minVol = am.getStreamMinVolume(AudioManager.STREAM_MUSIC);
            int maxVol = am.getStreamMaxVolume(AudioManager.STREAM_MUSIC);
            boolean mute = am.isStreamMute(AudioManager.STREAM_MUSIC);

            AudioAttributes attrs = new AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                    .build();
            AudioFocusRequest req = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                    .setAudioAttributes(attrs)
                    .build();
            int abandonRes = am.abandonAudioFocusRequest(req);

            String reqFocusRes;
            try {
                int r = am.requestAudioFocus(req);
                reqFocusRes = "ok:" + r;
            } catch (Throwable t) {
                reqFocusRes = "err:" + t.getClass().getSimpleName() + ":" + t.getMessage();
            }

            MediaRouter router = (MediaRouter) getSystemService(Context.MEDIA_ROUTER_SERVICE);
            MediaRouter.RouteInfo route =
                    router.getSelectedRoute(MediaRouter.ROUTE_TYPE_LIVE_AUDIO);
            log("ROUTER routes=" + router.getRouteCount()
                    + " default=" + (route == router.getDefaultRoute())
                    + " playback=" + route.getPlaybackType()
                    + " vol=" + route.getVolume() + "/" + route.getVolumeMax());
            log("AUDIO mode=" + mode
                    + " music=" + music
                    + " fixed=" + fixed
                    + " vol=" + vol
                    + " min=" + minVol
                    + " max=" + maxVol
                    + " mute=" + mute
                    + " abandon=" + abandonRes
                    + " reqFocus=" + reqFocusRes);
        } catch (Throwable t) {
            log("AUDIO error=" + t.getClass().getSimpleName() + ": " + t.getMessage());
        }
    }

    private void probeCodecs() {
        long t0 = System.nanoTime();
        int count = -1;
        String listErr = "none";
        try {
            MediaCodecList list = new MediaCodecList(MediaCodecList.ALL_CODECS);
            MediaCodecInfo[] infos = list.getCodecInfos();
            count = infos.length;
        } catch (Throwable t) {
            listErr = t.getClass().getSimpleName() + ":" + t.getMessage();
        }
        long listMs = (System.nanoTime() - t0) / 1_000_000L;

        long t1 = System.nanoTime();
        String decRes;
        MediaCodec codec = null;
        try {
            codec = MediaCodec.createDecoderByType("video/avc");
            decRes = "ok:" + codec.getName();
        } catch (Throwable t) {
            decRes = "err:" + t.getClass().getSimpleName() + ":" + t.getMessage();
        } finally {
            if (codec != null) {
                try {
                    codec.release();
                } catch (Throwable ignored) {
                }
            }
        }
        long decMs = (System.nanoTime() - t1) / 1_000_000L;

        log("CODECS codecs=" + count
                + " listErr=" + listErr
                + " listMs=" + listMs
                + " dec=" + decRes
                + " decMs=" + decMs);
    }

    private void probeExtractor() {
        long t0 = System.nanoTime();
        String res;
        MediaExtractor ex = null;
        try {
            File wav = ensureProbeWav();
            ex = new MediaExtractor();
            ex.setDataSource(wav.getAbsolutePath());
            res = "ok:tracks=" + ex.getTrackCount();
        } catch (Throwable t) {
            res = "err:" + t.getClass().getSimpleName() + ":" + t.getMessage();
        } finally {
            if (ex != null) {
                try {
                    ex.release();
                } catch (Throwable ignored) {
                }
            }
        }
        long ms = (System.nanoTime() - t0) / 1_000_000L;
        log("EXTRACTOR fast=" + (ms < 2000) + " ms=" + ms + " res=" + res);
    }

    private void probeRetriever() {
        long t0 = System.nanoTime();
        String res;
        MediaMetadataRetriever mmr = null;
        try {
            File wav = ensureProbeWav();
            mmr = new MediaMetadataRetriever();
            mmr.setDataSource(wav.getAbsolutePath());
            String dur = mmr.extractMetadata(MediaMetadataRetriever.METADATA_KEY_DURATION);
            res = "ok:dur=" + dur;
        } catch (Throwable t) {
            res = "err:" + t.getClass().getSimpleName() + ":" + t.getMessage();
        } finally {
            if (mmr != null) {
                try {
                    mmr.release();
                } catch (Throwable ignored) {
                }
            }
        }
        long ms = (System.nanoTime() - t0) / 1_000_000L;
        log("RETRIEVER fast=" + (ms < 2000) + " ms=" + ms + " res=" + res);
    }

    private void probePlayer() {
        long t0 = System.nanoTime();
        String res;
        MediaPlayer mp = null;
        try {
            File wav = ensureProbeWav();
            mp = new MediaPlayer();
            mp.setDataSource(wav.getAbsolutePath());
            mp.prepare();
            res = "ok:dur=" + mp.getDuration();
        } catch (Throwable t) {
            res = "err:" + t.getClass().getSimpleName() + ":" + t.getMessage();
        } finally {
            if (mp != null) {
                try {
                    mp.release();
                } catch (Throwable ignored) {
                }
            }
        }
        long ms = (System.nanoTime() - t0) / 1_000_000L;
        log("PLAYER fast=" + (ms < 2000) + " ms=" + ms + " res=" + res);
    }

    private void probeFocus() {
        try {
            AudioManager am = (AudioManager) getSystemService(Context.AUDIO_SERVICE);
            focusListener = change -> log("FOCUS_EVENT change=" + change);
            AudioAttributes attrs = new AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                    .build();
            AudioFocusRequest req = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                    .setAudioAttributes(attrs)
                    .setOnAudioFocusChangeListener(focusListener, mainHandler)
                    .build();
            int res = am.requestAudioFocus(req);
            log("FOCUS req=" + res);
        } catch (Throwable t) {
            log("FOCUS err=" + t.getClass().getSimpleName() + ":" + t.getMessage());
        }
    }

    private void probeVolume() {
        try {
            AudioManager am = (AudioManager) getSystemService(Context.AUDIO_SERVICE);
            int vol = am.getStreamVolume(AudioManager.STREAM_MUSIC);
            int min = am.getStreamMinVolume(AudioManager.STREAM_MUSIC);
            int max = am.getStreamMaxVolume(AudioManager.STREAM_MUSIC);
            am.setMode(AudioManager.MODE_IN_COMMUNICATION);
            int inCall = am.getMode();
            am.setMode(AudioManager.MODE_NORMAL);
            log("VOL stream=3 cur=" + vol + " min=" + min + " max=" + max
                    + " mode=" + inCall + "," + am.getMode());
        } catch (Throwable t) {
            log("VOL err=" + t.getClass().getSimpleName() + ":" + t.getMessage());
        }
    }

    private static short[] generateSine440(int sampleRate, int frameCount) {
        short[] pcm = new short[frameCount];
        for (int i = 0; i < frameCount; i++) {
            double angle = 2.0 * Math.PI * 440.0 * i / sampleRate;
            pcm[i] = (short) Math.round(Math.sin(angle) * 16000.0);
        }
        return pcm;
    }

    private void playTrackStream() {
        new Thread(() -> {
            AudioTrack track = null;
            try {
                int sampleRate = 48000;
                int minBuf = AudioTrack.getMinBufferSize(
                        sampleRate, AudioFormat.CHANNEL_OUT_MONO, AudioFormat.ENCODING_PCM_16BIT);
                short[] pcm = generateSine440(sampleRate, 4800);
                int bufBytes = Math.max(minBuf, pcm.length * 2);
                track = new AudioTrack.Builder()
                        .setAudioAttributes(new AudioAttributes.Builder()
                                .setUsage(AudioAttributes.USAGE_MEDIA)
                                .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                                .build())
                        .setAudioFormat(new AudioFormat.Builder()
                                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                                .setSampleRate(sampleRate)
                                .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                                .build())
                        .setBufferSizeInBytes(bufBytes)
                        .setTransferMode(AudioTrack.MODE_STREAM)
                        .build();
                AudioManager am = (AudioManager) getSystemService(Context.AUDIO_SERVICE);
                track.play();
                boolean activeDuring = am.isMusicActive();
                int written = track.write(pcm, 0, pcm.length);
                try {
                    Thread.sleep(40);
                } catch (InterruptedException ignored) {
                }
                int head = track.getPlaybackHeadPosition();
                track.pause();
                track.stop();
                boolean activeAfter = am.isMusicActive();
                int state = track.getState();
                log("TRACK_STREAM state=" + state
                        + " minBuf=" + minBuf
                        + " written=" + written
                        + " head=" + head
                        + " active=" + activeDuring
                        + " after=" + activeAfter);
            } catch (Throwable t) {
                log("TRACK_STREAM err=" + t.getClass().getSimpleName() + ":" + t.getMessage());
            } finally {
                if (track != null) {
                    try {
                        track.release();
                    } catch (Throwable ignored) {
                    }
                }
            }
        }).start();
    }

    private void playTrackStatic() {
        new Thread(() -> {
            AudioTrack track = null;
            try {
                int sampleRate = 48000;
                short[] pcm = generateSine440(sampleRate, 4800);
                track = new AudioTrack.Builder()
                        .setAudioAttributes(new AudioAttributes.Builder()
                                .setUsage(AudioAttributes.USAGE_MEDIA)
                                .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                                .build())
                        .setAudioFormat(new AudioFormat.Builder()
                                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                                .setSampleRate(sampleRate)
                                .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                                .build())
                        .setBufferSizeInBytes(pcm.length * 2)
                        .setTransferMode(AudioTrack.MODE_STATIC)
                        .build();
                int written = track.write(pcm, 0, pcm.length);
                track.play();
                try {
                    Thread.sleep(40);
                } catch (InterruptedException ignored) {
                }
                int head = track.getPlaybackHeadPosition();
                track.stop();
                int state = track.getState();
                log("TRACK_STATIC state=" + state
                        + " written=" + written
                        + " head=" + head);
            } catch (Throwable t) {
                log("TRACK_STATIC err=" + t.getClass().getSimpleName() + ":" + t.getMessage());
            } finally {
                if (track != null) {
                    try {
                        track.release();
                    } catch (Throwable ignored) {
                    }
                }
            }
        }).start();
    }

    private File asset(String name) throws IOException {
        File f = new File(getFilesDir(), name);
        File tmp = File.createTempFile("asset", ".part", getFilesDir());
        boolean published = false;
        try {
            try (InputStream in = getAssets().open(name);
                    FileOutputStream out = new FileOutputStream(tmp)) {
                byte[] buf = new byte[8192];
                int n;
                while ((n = in.read(buf)) > 0) {
                    out.write(buf, 0, n);
                }
                out.getFD().sync();
            }
            if (tmp.length() == 0 || !tmp.renameTo(f)) {
                throw new IOException("could not publish " + name);
            }
            published = true;
        } finally {
            if (!published) {
                tmp.delete();
            }
        }
        return f;
    }

    private byte[] assetBytes(String name) throws IOException {
        File f = asset(name);
        byte[] data = new byte[(int) f.length()];
        try (java.io.FileInputStream in = new java.io.FileInputStream(f)) {
            int off = 0;
            while (off < data.length) {
                int n = in.read(data, off, data.length - off);
                if (n < 0) {
                    break;
                }
                off += n;
            }
        }
        return data;
    }

    private void startWorker(Runnable r) {
        Thread t = new Thread(r);
        t.start();
    }

    private static String errOf(Throwable t) {
        return t.getClass().getSimpleName() + ":" + t.getMessage();
    }

    private void decodeAac() {
        startWorker(() -> {
            MediaCodec codec = null;
            AudioTrack track = null;
            try {
                byte[] adts = assetBytes("sample.aac");
                List<int[]> frames = new ArrayList<>();
                int pos = 0;
                while (pos + 7 <= adts.length) {
                    if ((adts[pos] & 0xff) != 0xff || (adts[pos + 1] & 0xf0) != 0xf0) {
                        break;
                    }
                    int hdr = (adts[pos + 1] & 1) == 0 ? 9 : 7;
                    int len = ((adts[pos + 3] & 3) << 11) | ((adts[pos + 4] & 0xff) << 3)
                            | ((adts[pos + 5] & 0xff) >> 5);
                    if (len <= hdr || pos + len > adts.length) {
                        break;
                    }
                    frames.add(new int[] {pos + hdr, len - hdr});
                    pos += len;
                }
                MediaFormat fmt = MediaFormat.createAudioFormat("audio/mp4a-latm", 44100, 1);
                fmt.setInteger(MediaFormat.KEY_AAC_PROFILE, 2);
                fmt.setByteBuffer("csd-0", ByteBuffer.wrap(new byte[] {0x12, 0x08}));
                codec = MediaCodec.createDecoderByType("audio/mp4a-latm");
                String name = codec.getName();
                Log.i(TAG, "DBG aac created");
                codec.configure(fmt, null, null, 0);
                codec.start();
                Log.i(TAG, "DBG aac started");
                int minBuf = AudioTrack.getMinBufferSize(
                        44100, AudioFormat.CHANNEL_OUT_MONO, AudioFormat.ENCODING_PCM_16BIT);
                track = new AudioTrack.Builder()
                        .setAudioAttributes(new AudioAttributes.Builder()
                                .setUsage(AudioAttributes.USAGE_MEDIA)
                                .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                                .build())
                        .setAudioFormat(new AudioFormat.Builder()
                                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                                .setSampleRate(44100)
                                .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                                .build())
                        .setBufferSizeInBytes(Math.max(minBuf, 16384))
                        .setTransferMode(AudioTrack.MODE_STREAM)
                        .build();
                track.play();
                Log.i(TAG, "DBG aac track playing");
                MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
                int fed = 0;
                boolean inEos = false;
                boolean outEos = false;
                long outBytes = 0;
                long pcmWritten = 0;
                int writeErr = 0;
                int peak = 0;
                int outBuffers = 0;
                long deadline = System.nanoTime() + 20_000_000_000L;
                while (!outEos && System.nanoTime() < deadline) {
                    if (!inEos) {
                        int idx = codec.dequeueInputBuffer(10_000);
                        if (idx >= 0) {
                            ByteBuffer in = codec.getInputBuffer(idx);
                            in.clear();
                            if (fed < frames.size()) {
                                int[] fr = frames.get(fed);
                                in.put(adts, fr[0], fr[1]);
                                codec.queueInputBuffer(idx, 0, fr[1], fed * 23220L, 0);
                                fed++;
                            } else {
                                codec.queueInputBuffer(idx, 0, 0, fed * 23220L,
                                        MediaCodec.BUFFER_FLAG_END_OF_STREAM);
                                inEos = true;
                            }
                        }
                    }
                    int oidx = codec.dequeueOutputBuffer(info, 10_000);
                    if (oidx >= 0) {
                        if (info.size > 0) {
                            ByteBuffer out = codec.getOutputBuffer(oidx);
                            byte[] pcm = new byte[info.size];
                            out.position(info.offset);
                            out.get(pcm);
                            for (int i = 0; i + 1 < pcm.length; i += 2) {
                                int v = Math.abs((short) ((pcm[i] & 0xff) | (pcm[i + 1] << 8)));
                                if (v > peak) {
                                    peak = v;
                                }
                            }
                            Log.i(TAG, "DBG aac out " + pcm.length);
                            outBytes += pcm.length;
                            outBuffers++;
                            int off = 0;
                            while (off < pcm.length && System.nanoTime() < deadline) {
                                int w = track.write(pcm, off, pcm.length - off,
                                        AudioTrack.WRITE_NON_BLOCKING);
                                if (w < 0) {
                                    writeErr = w;
                                    break;
                                }
                                if (w == 0) {
                                    Thread.sleep(5);
                                } else {
                                    off += w;
                                    pcmWritten += w;
                                }
                            }
                            if (off < pcm.length && writeErr == 0) {
                                writeErr = -1000;
                            }
                        }
                        codec.releaseOutputBuffer(oidx, false);
                        if ((info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0) {
                            outEos = true;
                        }
                        if (writeErr != 0) {
                            break;
                        }
                    }
                }
                if (writeErr != 0) {
                    throw new IllegalStateException("AudioTrack write failed code=" + writeErr
                            + " written=" + pcmWritten + " of=" + outBytes);
                }
                try {
                    Thread.sleep(60);
                } catch (InterruptedException ignored) {
                }
                int head = track.getPlaybackHeadPosition();
                track.stop();
                log("AACDEC codec=" + name + " adtsFrames=" + frames.size() + " fed=" + fed
                        + " outBuffers=" + outBuffers + " outBytes=" + outBytes
                        + " written=" + pcmWritten
                        + " peak=" + peak + " eos=" + outEos + " head=" + head);
            } catch (Throwable t) {
                log("AACDEC err=" + errOf(t));
            } finally {
                if (codec != null) {
                    try {
                        codec.stop();
                    } catch (Throwable ignored) {
                    }
                    try {
                        codec.release();
                    } catch (Throwable ignored) {
                    }
                }
                if (track != null) {
                    try {
                        track.release();
                    } catch (Throwable ignored) {
                    }
                }
            }
        });
    }

    private static List<byte[]> splitAnnexB(byte[] data) {
        List<int[]> nals = new ArrayList<>();
        int i = 0;
        int start = -1;
        while (i + 3 <= data.length) {
            boolean sc4 = i + 4 <= data.length && data[i] == 0 && data[i + 1] == 0
                    && data[i + 2] == 0 && data[i + 3] == 1;
            boolean sc3 = data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1;
            if (sc4 || sc3) {
                if (start >= 0) {
                    nals.add(new int[] {start, i});
                }
                start = i;
                i += sc4 ? 4 : 3;
            } else {
                i++;
            }
        }
        if (start >= 0) {
            nals.add(new int[] {start, data.length});
        }
        List<byte[]> units = new ArrayList<>();
        java.io.ByteArrayOutputStream pending = new java.io.ByteArrayOutputStream();
        for (int[] n : nals) {
            int hdr = data[n[0] + 2] == 1 ? 3 : 4;
            int type = data[n[0] + hdr] & 0x1f;
            pending.write(data, n[0], n[1] - n[0]);
            if (type == 1 || type == 5) {
                units.add(pending.toByteArray());
                pending.reset();
            }
        }
        return units;
    }

    private void decodeAvc(boolean toSurface, boolean corrupt) {
        final String tag = corrupt ? "CORRUPT" : (toSurface ? "AVCSURF" : "AVCBUF");
        startWorker(() -> {
            MediaCodec codec = null;
            try {
                List<byte[]> units;
                if (corrupt) {
                    units = new ArrayList<>();
                    Random rnd = new Random(7);
                    for (int i = 0; i < 6; i++) {
                        byte[] junk = new byte[400];
                        rnd.nextBytes(junk);
                        junk[0] = 0;
                        junk[1] = 0;
                        junk[2] = 0;
                        junk[3] = 1;
                        junk[4] = (byte) (i == 0 ? 0x65 : 0x41);
                        units.add(junk);
                    }
                } else {
                    units = splitAnnexB(assetBytes("sample.h264"));
                }
                Surface surface = null;
                if (toSurface) {
                    long wait = System.nanoTime() + 5_000_000_000L;
                    while (videoSurface == null && System.nanoTime() < wait) {
                        Thread.sleep(20);
                    }
                    surface = videoSurface;
                    if (surface == null) {
                        log(tag + " err=no-surface");
                        return;
                    }
                }
                MediaFormat fmt = MediaFormat.createVideoFormat("video/avc", 64, 64);
                codec = MediaCodec.createDecoderByType("video/avc");
                String name = codec.getName();
                codec.configure(fmt, surface, null, 0);
                codec.start();
                MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
                int fed = 0;
                boolean inEos = false;
                boolean outEos = false;
                int frames = 0;
                int lumaMax = 0;
                int lumaMin = 255;
                String fmtOut = "none";
                long t0 = System.nanoTime();
                long deadline = t0 + 20_000_000_000L;
                while (!outEos && System.nanoTime() < deadline) {
                    if (!inEos) {
                        int idx = codec.dequeueInputBuffer(10_000);
                        if (idx >= 0) {
                            ByteBuffer in = codec.getInputBuffer(idx);
                            in.clear();
                            if (fed < units.size()) {
                                byte[] u = units.get(fed);
                                in.put(u);
                                codec.queueInputBuffer(idx, 0, u.length, fed * 100_000L, 0);
                                fed++;
                            } else {
                                codec.queueInputBuffer(idx, 0, 0, fed * 100_000L,
                                        MediaCodec.BUFFER_FLAG_END_OF_STREAM);
                                inEos = true;
                            }
                        }
                    }
                    int oidx = codec.dequeueOutputBuffer(info, 10_000);
                    if (oidx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                        MediaFormat of = codec.getOutputFormat();
                        fmtOut = of.getInteger(MediaFormat.KEY_WIDTH) + "x"
                                + of.getInteger(MediaFormat.KEY_HEIGHT);
                    } else if (oidx >= 0) {
                        if (info.size > 0) {
                            frames++;
                            if (!toSurface) {
                                ByteBuffer out = codec.getOutputBuffer(oidx);
                                int n = Math.min(info.size, 64 * 64);
                                for (int i = 0; i < n; i++) {
                                    int y = out.get(info.offset + i) & 0xff;
                                    if (y > lumaMax) {
                                        lumaMax = y;
                                    }
                                    if (y < lumaMin) {
                                        lumaMin = y;
                                    }
                                }
                            }
                        }
                        codec.releaseOutputBuffer(oidx, toSurface && info.size > 0);
                        if (toSurface && info.size > 0) {
                            Thread.sleep(50);
                        }
                        if ((info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0) {
                            outEos = true;
                        }
                    }
                }
                long ms = (System.nanoTime() - t0) / 1_000_000L;
                log(tag + " codec=" + name + " units=" + units.size() + " fed=" + fed
                        + " frames=" + frames + " fmt=" + fmtOut + " luma=" + lumaMin + ".."
                        + lumaMax + " eos=" + outEos + " ms=" + ms);
                log(tag + "_DONE");
            } catch (Throwable t) {
                log(tag + " err=" + errOf(t));
                log(tag + "_DONE");
            } finally {
                if (codec != null) {
                    try {
                        codec.stop();
                    } catch (Throwable ignored) {
                    }
                    try {
                        codec.release();
                    } catch (Throwable ignored) {
                    }
                }
            }
        });
    }

    private void probeMp4Extractor() {
        startWorker(() -> {
            long t0 = System.nanoTime();
            MediaExtractor ex = new MediaExtractor();
            try {
                ex.setDataSource(asset("sample.mp4").getAbsolutePath());
                StringBuilder sb = new StringBuilder();
                int tracks = ex.getTrackCount();
                for (int i = 0; i < tracks; i++) {
                    MediaFormat f = ex.getTrackFormat(i);
                    String mime = f.getString(MediaFormat.KEY_MIME);
                    sb.append(' ').append(mime);
                    if (mime.startsWith("video/")) {
                        sb.append(' ').append(f.getInteger(MediaFormat.KEY_WIDTH)).append('x')
                                .append(f.getInteger(MediaFormat.KEY_HEIGHT));
                    } else {
                        sb.append(' ').append(f.getInteger(MediaFormat.KEY_SAMPLE_RATE));
                    }
                }
                ex.selectTrack(0);
                ByteBuffer buf = ByteBuffer.allocate(1 << 16);
                int samples = 0;
                long bytes = 0;
                while (true) {
                    int n = ex.readSampleData(buf, 0);
                    if (n < 0) {
                        break;
                    }
                    samples++;
                    bytes += n;
                    ex.advance();
                }
                long ms = (System.nanoTime() - t0) / 1_000_000L;
                log("MP4EX tracks=" + tracks + sb + " samples0=" + samples + " bytes0=" + bytes
                        + " ms=" + ms);
            } catch (Throwable t) {
                log("MP4EX err=" + errOf(t));
            } finally {
                ex.release();
            }
        });
    }

    private void probeMmr() {
        startWorker(() -> {
            MediaMetadataRetriever mmr = new MediaMetadataRetriever();
            try {
                mmr.setDataSource(asset("sample.mp4").getAbsolutePath());
                String dur = mmr.extractMetadata(MediaMetadataRetriever.METADATA_KEY_DURATION);
                String w = mmr.extractMetadata(MediaMetadataRetriever.METADATA_KEY_VIDEO_WIDTH);
                String h = mmr.extractMetadata(MediaMetadataRetriever.METADATA_KEY_VIDEO_HEIGHT);
                String mime = mmr.extractMetadata(MediaMetadataRetriever.METADATA_KEY_MIMETYPE);
                String frame = "null";
                boolean nonBlack = false;
                Bitmap bmp = mmr.getFrameAtTime(0, MediaMetadataRetriever.OPTION_CLOSEST_SYNC);
                if (bmp != null) {
                    frame = bmp.getWidth() + "x" + bmp.getHeight();
                    int[] px = new int[bmp.getWidth() * bmp.getHeight()];
                    bmp.getPixels(px, 0, bmp.getWidth(), 0, 0, bmp.getWidth(), bmp.getHeight());
                    for (int p : px) {
                        if ((p & 0xffffff) != 0) {
                            nonBlack = true;
                            break;
                        }
                    }
                }
                log("MMR dur=" + dur + " w=" + w + " h=" + h + " mime=" + mime
                        + " frame=" + frame + " nonBlack=" + nonBlack);
            } catch (Throwable t) {
                log("MMR err=" + errOf(t));
            } finally {
                try {
                    mmr.release();
                } catch (Throwable ignored) {
                }
            }
        });
    }

    private void playAv(String file, String tag) {
        final boolean needsSurface = !file.endsWith(".wav");
        final long wait = System.nanoTime() + 5_000_000_000L;
        mainHandler.post(new Runnable() {
            @Override
            public void run() {
                if (needsSurface && videoSurface == null) {
                    if (System.nanoTime() < wait) {
                        mainHandler.postDelayed(this, 20);
                    } else {
                        log(tag + " err=no-surface");
                    }
                    return;
                }
                startAv(file, tag, needsSurface);
            }
        });
    }

    private void startAv(String file, String tag, boolean needsSurface) {
        try {
            final MediaPlayer mp = new MediaPlayer();
            player = mp;
            mp.setAudioAttributes(new AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                    .build());
            mp.setDataSource(asset(file).getAbsolutePath());
            if (needsSurface) {
                mp.setSurface(videoSurface);
            }
            mp.setOnPreparedListener(m -> {
                log(tag + " prepared w=" + m.getVideoWidth() + " h=" + m.getVideoHeight()
                        + " dur=" + m.getDuration());
                m.start();
            });
            mp.setOnCompletionListener(m -> {
                log(tag + " completion pos=" + m.getCurrentPosition());
                m.release();
            });
            mp.setOnVideoSizeChangedListener((m, w, h) -> log(tag + " size=" + w + "x" + h));
            mp.setOnErrorListener((m, what, extra) -> {
                log(tag + " error what=" + what + " extra=" + extra);
                return true;
            });
            mp.prepareAsync();
        } catch (Throwable t) {
            log(tag + " err=" + errOf(t));
        }
    }

    /** Loads a short WAV four times (SoundPool uses several loader threads), plays the last one and logs the stream id. */
    private void playSoundPool() {
        try {
            pool = new SoundPool.Builder().setMaxStreams(2).build();
            pool.setOnLoadCompleteListener((p, id, loadStatus) -> {
                if (loadStatus == 0 && ++loaded < 4) {
                    return;
                }
                int stream = loadStatus == 0 ? p.play(id, 1f, 1f, 1, 0, 1f) : 0;
                mainHandler.postDelayed(() -> {
                    p.release();
                    log("SOUNDPOOL load=" + loadStatus + " playing=" + (stream != 0));
                }, 500);
            });
            String wav = asset("sample.wav").getAbsolutePath();
            loaded = 0;
            for (int i = 0; i < 4; i++) {
                log("SOUNDPOOL sample=" + pool.load(wav, 1));
            }
        } catch (Throwable t) {
            log("SOUNDPOOL err=" + errOf(t));
        }
    }

    private void playVideoView() {
        mainHandler.post(() -> {
            try {
                if (videoView == null) {
                    videoView = new VideoView(this);
                    videoHost.addView(videoView, new FrameLayout.LayoutParams(256, 256));
                }
                videoView.setOnPreparedListener(m -> log("VIDEOVIEW prepared w="
                        + m.getVideoWidth() + " h=" + m.getVideoHeight() + " dur="
                        + m.getDuration()));
                videoView.setOnCompletionListener(m -> log("VIDEOVIEW completion"));
                videoView.setOnErrorListener((m, what, extra) -> {
                    log("VIDEOVIEW error what=" + what + " extra=" + extra);
                    return true;
                });
                videoView.setVideoPath(asset("sample.mp4").getAbsolutePath());
                videoView.start();
            } catch (Throwable t) {
                log("VIDEOVIEW err=" + errOf(t));
            }
        });
    }

    /** Play a video on a TextureView and compare the end picture with getBitmap. */
    private void playTexture() {
        mainHandler.post(() -> {
            try {
                surfaceView.setVisibility(View.GONE);
                textureView = new TextureView(this);
                textureView.setSurfaceTextureListener(new TextureView.SurfaceTextureListener() {
                    private int updates;

                    @Override
                    public void onSurfaceTextureAvailable(SurfaceTexture texture, int w, int h) {
                        log("TEXTUREVIEW available " + w + "x" + h);
                        try {
                            playOnTexture(new Surface(texture), () -> updates);
                        } catch (Throwable t) {
                            log("TEXTUREVIEW err=" + errOf(t));
                        }
                    }

                    @Override
                    public void onSurfaceTextureSizeChanged(SurfaceTexture texture, int w, int h) {
                    }

                    @Override
                    public boolean onSurfaceTextureDestroyed(SurfaceTexture texture) {
                        return false;
                    }

                    @Override
                    public void onSurfaceTextureUpdated(SurfaceTexture texture) {
                        updates++;
                    }
                });
                videoHost.addView(textureView, new FrameLayout.LayoutParams(256, 256));
                log("TEXTUREVIEW attached hw=" + textureView.isHardwareAccelerated());
            } catch (Throwable t) {
                log("TEXTUREVIEW err=" + errOf(t));
            }
        });
    }

    private void playOnTexture(Surface surface, java.util.function.IntSupplier updates)
            throws java.io.IOException {
        MediaPlayer mp = new MediaPlayer();
        texturePlayer = mp;
        mp.setDataSource(asset("video-only.mp4").getAbsolutePath());
        mp.setSurface(surface);
        mp.setOnErrorListener((m, what, extra) -> {
            log("TEXTUREVIEW error what=" + what + " extra=" + extra);
            return true;
        });
        mp.setOnCompletionListener(m -> mainHandler.postDelayed(() -> {
            android.graphics.Bitmap copy = textureView.getBitmap();
            java.util.Set<Integer> colors = new java.util.HashSet<>();
            for (int x = 0; x < copy.getWidth(); x += 4) {
                colors.add(copy.getPixel(x, copy.getHeight() / 2));
            }
            log("TEXTUREVIEW completion updated=" + (updates.getAsInt() >= 3)
                    + " bitmap=" + copy.getWidth() + "x" + copy.getHeight()
                    + " colors=" + (colors.size() >= 6));
        }, 200));
        mp.prepare();
        mp.start();
    }

    private void shrinkTexture() {
        android.graphics.Matrix half = new android.graphics.Matrix();
        half.setScale(0.5f, 0.5f);
        textureView.setTransform(half);
        log("TEXTUREVIEW half");
    }

    /** Give the SurfaceTexture of the finished video to a new view, as video lists do. */
    private void moveTexture() {
        SurfaceTexture texture = textureView.getSurfaceTexture();
        videoHost.removeView(textureView);
        textureView = new TextureView(this);
        textureView.setSurfaceTexture(texture);
        videoHost.addView(textureView, new FrameLayout.LayoutParams(256, 256));
        log("TEXTUREVIEW moved");
    }

    private void playSurfaceTexture() {
        startWorker(() -> {
            android.opengl.EGLDisplay dpy = null;
            android.opengl.EGLContext ctx = null;
            android.opengl.EGLSurface pbuf = null;
            SurfaceTexture st = null;
            Surface surface = null;
            MediaPlayer mp = null;
            try {
                dpy = android.opengl.EGL14.eglGetDisplay(android.opengl.EGL14.EGL_DEFAULT_DISPLAY);
                int[] ver = new int[2];
                if (!android.opengl.EGL14.eglInitialize(dpy, ver, 0, ver, 1)) {
                    log("SURFTEX err=eglInitialize");
                    return;
                }
                int[] cfgAttr = {
                    android.opengl.EGL14.EGL_RENDERABLE_TYPE, android.opengl.EGL14.EGL_OPENGL_ES2_BIT,
                    android.opengl.EGL14.EGL_SURFACE_TYPE, android.opengl.EGL14.EGL_PBUFFER_BIT,
                    android.opengl.EGL14.EGL_NONE};
                android.opengl.EGLConfig[] cfgs = new android.opengl.EGLConfig[1];
                int[] n = new int[1];
                android.opengl.EGL14.eglChooseConfig(dpy, cfgAttr, 0, cfgs, 0, 1, n, 0);
                ctx = android.opengl.EGL14.eglCreateContext(dpy, cfgs[0],
                        android.opengl.EGL14.EGL_NO_CONTEXT,
                        new int[] {android.opengl.EGL14.EGL_CONTEXT_CLIENT_VERSION, 2,
                            android.opengl.EGL14.EGL_NONE}, 0);
                pbuf = android.opengl.EGL14.eglCreatePbufferSurface(dpy, cfgs[0],
                        new int[] {android.opengl.EGL14.EGL_WIDTH, 64, android.opengl.EGL14.EGL_HEIGHT, 64,
                            android.opengl.EGL14.EGL_NONE}, 0);
                if (!android.opengl.EGL14.eglMakeCurrent(dpy, pbuf, pbuf, ctx)) {
                    log("SURFTEX err=eglMakeCurrent " + android.opengl.EGL14.eglGetError());
                    return;
                }
                int[] tex = new int[1];
                android.opengl.GLES20.glGenTextures(1, tex, 0);
                android.opengl.GLES20.glBindTexture(0x8D65, tex[0]);
                st = new SurfaceTexture(tex[0]);
                final java.util.concurrent.atomic.AtomicInteger avail =
                        new java.util.concurrent.atomic.AtomicInteger();
                st.setOnFrameAvailableListener(x -> avail.incrementAndGet());
                final java.util.concurrent.atomic.AtomicBoolean done =
                        new java.util.concurrent.atomic.AtomicBoolean();
                final java.util.concurrent.atomic.AtomicBoolean failed =
                        new java.util.concurrent.atomic.AtomicBoolean();
                mp = new MediaPlayer();
                mp.setDataSource(asset("video-only.mp4").getAbsolutePath());
                surface = new Surface(st);
                mp.setSurface(surface);
                mp.setOnCompletionListener(m -> done.set(true));
                mp.setOnErrorListener((m, what, extra) -> {
                    log("SURFTEX error what=" + what + " extra=" + extra);
                    failed.set(true);
                    done.set(true);
                    return true;
                });
                mp.prepare();
                mp.start();
                int updated = 0;
                long lastTs = 0;
                long deadline = System.nanoTime() + 15_000_000_000L;
                while (!done.get() && System.nanoTime() < deadline) {
                    if (avail.get() > updated) {
                        st.updateTexImage();
                        updated++;
                        lastTs = st.getTimestamp();
                    } else {
                        Thread.sleep(5);
                    }
                }
                boolean completed = done.get() && !failed.get();
                if (!completed) {
                    try {
                        mp.stop();
                    } catch (Throwable ignored) {
                    }
                    try {
                        mp.release();
                    } catch (Throwable ignored) {
                    }
                    mp = null;
                }
                int frames = avail.get();
                while (updated < frames) {
                    st.updateTexImage();
                    updated++;
                    lastTs = st.getTimestamp();
                }
                int glErr = android.opengl.GLES20.glGetError();
                if (!completed) {
                    log("SURFTEX err=" + (failed.get() ? "playbackError" : "timeout")
                            + " frames=" + frames + " updated=" + updated + " glErr=" + glErr);
                } else if (updated != avail.get()) {
                    log("SURFTEX err=frameGap frames=" + avail.get() + " updated=" + updated);
                } else {
                    log("SURFTEX frames=" + frames + " updated=" + updated + " lastTs=" + lastTs
                            + " glErr=" + glErr);
                }
            } catch (Throwable t) {
                log("SURFTEX err=" + errOf(t));
            } finally {
                if (mp != null) {
                    try {
                        mp.release();
                    } catch (Throwable ignored) {
                    }
                }
                if (surface != null) {
                    try {
                        surface.release();
                    } catch (Throwable ignored) {
                    }
                }
                if (st != null) {
                    try {
                        st.release();
                    } catch (Throwable ignored) {
                    }
                }
                if (dpy != null) {
                    try {
                        android.opengl.EGL14.eglMakeCurrent(dpy,
                                android.opengl.EGL14.EGL_NO_SURFACE,
                                android.opengl.EGL14.EGL_NO_SURFACE,
                                android.opengl.EGL14.EGL_NO_CONTEXT);
                        if (pbuf != null) {
                            android.opengl.EGL14.eglDestroySurface(dpy, pbuf);
                        }
                        if (ctx != null) {
                            android.opengl.EGL14.eglDestroyContext(dpy, ctx);
                        }
                        android.opengl.EGL14.eglTerminate(dpy);
                    } catch (Throwable ignored) {
                    }
                }
                log("SURFTEX_DONE");
            }
        });
    }

    private void probeDrm() {
        startWorker(() -> {
            UUID widevine = new UUID(0xEDEF8BA979D64ACEL, 0xA3C827DCD51D21EDL);
            boolean supported;
            try {
                supported = MediaDrm.isCryptoSchemeSupported(widevine);
            } catch (Throwable t) {
                log("DRM supportedErr=" + errOf(t));
                supported = false;
            }
            try {
                MediaDrm drm = new MediaDrm(widevine);
                log("DRM supported=" + supported + " opened=true");
                drm.release();
            } catch (Throwable t) {
                log("DRM supported=" + supported + " opened=false err=" + errOf(t));
            }
        });
    }
}
