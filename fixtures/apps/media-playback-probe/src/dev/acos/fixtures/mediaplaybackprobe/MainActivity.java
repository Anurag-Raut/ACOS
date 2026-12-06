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
import android.media.MediaCodecInfo;
import android.media.MediaCodecList;
import android.media.MediaExtractor;
import android.media.MediaMetadataRetriever;
import android.media.MediaPlayer;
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

public final class MainActivity extends Activity {
    private static final String TAG = "mediaplaybackprobe";

    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private TextView status;
    private BroadcastReceiver volumeReceiver;
    private AudioManager.OnAudioFocusChangeListener focusListener;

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
            log("VOL stream=3 cur=" + vol + " min=" + min + " max=" + max);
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
}
