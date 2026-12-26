package dev.acos.fixtures.audiorecordprobe;

import android.app.Activity;
import android.content.Context;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioRecord;
import android.media.AudioRecordingConfiguration;
import android.media.AudioTrack;
import android.media.MediaCodec;
import android.media.MediaExtractor;
import android.media.MediaFormat;
import android.media.MediaRecorder;
import android.os.Bundle;
import android.util.Log;
import android.view.Gravity;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.util.List;

/** Records with AudioRecord, measures level and frequency, and shows the results. */
public final class MainActivity extends Activity {
    private static final String TAG = "Audiorecordprobe";
    private static final int RECORD_MS = 500;

    private TextView status;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setPadding(16, 16, 16, 16);

        TextView title = new TextView(this);
        title.setId(R.id.title);
        title.setTextSize(20);
        title.setText("AUDIORECORDPROBE");
        root.addView(title);

        addButton(root, "MinBuf", this::minBuffer);
        addButton(root, "Record16", this::record16);
        addButton(root, "Record44", this::record44);
        addButton(root, "PlayFile", this::playFile);
        addButton(root, "Active", this::active);
        addButton(root, "Permit", this::permission);
        addButton(root, "MediaRecorder", this::mediaRecorder);
        addButton(root, "MediaRecorderAac", this::mediaRecorderAac);
        addButton(root, "MediaRecorderOgg", this::mediaRecorderOgg);
        addButton(root, "MediaRecorderPause", this::mediaRecorderPause);

        status = new TextView(this);
        status.setId(R.id.status);
        status.setTextIsSelectable(true);
        status.setText("READY audiorecordprobe");
        ScrollView scroll = new ScrollView(this);
        scroll.addView(status);
        root.addView(scroll, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, 0, 1.0f));
        setContentView(root);
    }

    private void addButton(LinearLayout root, String name, Runnable action) {
        Button button = new Button(this);
        button.setText(name);
        button.setGravity(Gravity.CENTER);
        button.setOnClickListener(v -> new Thread(() -> {
            try {
                action.run();
            } catch (Throwable t) {
                log(name + " threw " + errOf(t));
            }
        }).start());
        root.addView(button);
    }

    private static String errOf(Throwable t) {
        return t.getClass().getName() + ": " + t.getMessage();
    }

    private void log(String line) {
        Log.i(TAG, line);
        runOnUiThread(() -> status.setText(line));
    }

    private void minBuffer() {
        int mono16 = AudioRecord.getMinBufferSize(
                16000, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT);
        int stereo44 = AudioRecord.getMinBufferSize(
                44100, AudioFormat.CHANNEL_IN_STEREO, AudioFormat.ENCODING_PCM_16BIT);
        int mono48 = AudioRecord.getMinBufferSize(
                48000, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT);
        int stereo48 = AudioRecord.getMinBufferSize(
                48000, AudioFormat.CHANNEL_IN_STEREO, AudioFormat.ENCODING_PCM_16BIT);
        log("MINBUF size=" + mono16 + " stereo44=" + stereo44 + " mono48=" + mono48
                + " stereo48=" + stereo48);
    }

    private AudioRecord build(int rate, int channelMask) {
        int minBuf = AudioRecord.getMinBufferSize(rate, channelMask, AudioFormat.ENCODING_PCM_16BIT);
        int bufBytes = Math.max(minBuf * 2, rate * 2);
        return new AudioRecord.Builder()
                .setAudioSource(MediaRecorder.AudioSource.MIC)
                .setAudioFormat(new AudioFormat.Builder()
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setSampleRate(rate)
                        .setChannelMask(channelMask)
                        .build())
                .setBufferSizeInBytes(bufBytes)
                .build();
    }

    private void record(int rate, int channelMask, int channels, String file, String tag) {
        AudioRecord rec = null;
        try {
            rec = build(rate, channelMask);
            int state = rec.getState();
            rec.startRecording();
            int totalFrames = rate * RECORD_MS / 1000;
            short[] pcm = new short[totalFrames * channels];
            int got = 0;
            int errors = 0;
            long deadline = System.currentTimeMillis() + RECORD_MS + 2000;
            while (got < pcm.length && System.currentTimeMillis() < deadline) {
                int n = rec.read(pcm, got, Math.min(pcm.length - got, rate / 10 * channels));
                if (n < 0) {
                    errors++;
                    break;
                }
                got += n;
            }
            rec.stop();
            int frames = got / channels;
            int peak = 0;
            double sum = 0.0;
            int crossings = 0;
            double firstCross = -1.0;
            double lastCross = -1.0;
            int prev = 0;
            for (int i = 0; i < frames; i++) {
                int v = pcm[i * channels];
                int a = Math.abs(v);
                if (a > peak) {
                    peak = a;
                }
                sum += (double) v * (double) v;
                if (i > 0 && prev <= 0 && v > 0) {
                    double frac = prev == v ? 0.0 : (double) (-prev) / (double) (v - prev);
                    double pos = (i - 1) + frac;
                    if (firstCross < 0.0) {
                        firstCross = pos;
                    }
                    lastCross = pos;
                    crossings++;
                }
                prev = v;
            }
            double rms = frames > 0 ? Math.sqrt(sum / frames) : 0.0;
            int freq = 0;
            if (crossings > 1 && lastCross > firstCross) {
                freq = (int) Math.round((crossings - 1) * 1000.0 * rate / ((lastCross - firstCross) * 1000.0));
            }
            int saved = saveWav(file, pcm, got, rate, channels);
            log(tag + " state=" + state + " frames=" + frames + " rms=" + Math.round(rms)
                    + " peak=" + peak + " freq=" + freq + " errors=" + errors + " saved=" + saved);
        } catch (Throwable t) {
            log(tag + " threw " + errOf(t));
        } finally {
            if (rec != null) {
                try {
                    rec.release();
                } catch (Throwable ignored) {
                }
            }
        }
    }

    private void record16() {
        record(16000, AudioFormat.CHANNEL_IN_MONO, 1, "recorded16.wav", "RECORD16");
    }

    private void record44() {
        record(44100, AudioFormat.CHANNEL_IN_STEREO, 2, "recorded44.wav", "RECORD44");
    }

    private int saveWav(String name, short[] pcm, int samples, int rate, int channels) throws IOException {
        int dataLen = samples * 2;
        byte[] wav = new byte[44 + dataLen];
        wav[0] = 'R';
        wav[1] = 'I';
        wav[2] = 'F';
        wav[3] = 'F';
        putInt(wav, 4, 36 + dataLen);
        wav[8] = 'W';
        wav[9] = 'A';
        wav[10] = 'V';
        wav[11] = 'E';
        wav[12] = 'f';
        wav[13] = 'm';
        wav[14] = 't';
        wav[15] = ' ';
        putInt(wav, 16, 16);
        putShort(wav, 20, 1);
        putShort(wav, 22, channels);
        putInt(wav, 24, rate);
        putInt(wav, 28, rate * channels * 2);
        putShort(wav, 32, channels * 2);
        putShort(wav, 34, 16);
        wav[36] = 'd';
        wav[37] = 'a';
        wav[38] = 't';
        wav[39] = 'a';
        putInt(wav, 40, dataLen);
        for (int i = 0; i < samples; i++) {
            short v = pcm[i];
            wav[44 + i * 2] = (byte) (v & 0xff);
            wav[44 + i * 2 + 1] = (byte) ((v >> 8) & 0xff);
        }
        File f = new File(getFilesDir(), name);
        try (FileOutputStream out = new FileOutputStream(f)) {
            out.write(wav);
        }
        return samples;
    }

    private static void putInt(byte[] b, int off, int v) {
        b[off] = (byte) (v & 0xff);
        b[off + 1] = (byte) ((v >> 8) & 0xff);
        b[off + 2] = (byte) ((v >> 16) & 0xff);
        b[off + 3] = (byte) ((v >> 24) & 0xff);
    }

    private static void putShort(byte[] b, int off, int v) {
        b[off] = (byte) (v & 0xff);
        b[off + 1] = (byte) ((v >> 8) & 0xff);
    }

    private void playFile() {
        AudioTrack track = null;
        try {
            File f = new File(getFilesDir(), "recorded16.wav");
            byte[] all = readAll(f);
            int dataLen = all.length - 44;
            short[] pcm = new short[dataLen / 2];
            for (int i = 0; i < pcm.length; i++) {
                pcm[i] = (short) ((all[44 + i * 2] & 0xff) | (all[44 + i * 2 + 1] << 8));
            }
            int minBuf = AudioTrack.getMinBufferSize(
                    16000, AudioFormat.CHANNEL_OUT_MONO, AudioFormat.ENCODING_PCM_16BIT);
            track = new AudioTrack.Builder()
                    .setAudioFormat(new AudioFormat.Builder()
                            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                            .setSampleRate(16000)
                            .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                            .build())
                    .setBufferSizeInBytes(Math.max(minBuf, pcm.length * 2))
                    .setTransferMode(AudioTrack.MODE_STREAM)
                    .build();
            track.play();
            int written = 0;
            int off = 0;
            while (off < pcm.length) {
                int n = track.write(pcm, off, Math.min(pcm.length - off, 1600));
                if (n <= 0) {
                    break;
                }
                off += n;
                written += n;
            }
            Thread.sleep(600);
            int head = track.getPlaybackHeadPosition();
            track.stop();
            log("PLAYFILE bytes=" + dataLen + " frames=" + pcm.length + " written=" + written
                    + " head=" + head + " state=" + track.getState());
        } catch (Throwable t) {
            log("PLAYFILE threw " + errOf(t));
        } finally {
            if (track != null) {
                try {
                    track.release();
                } catch (Throwable ignored) {
                }
            }
        }
    }

    private static byte[] readAll(File f) throws IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        try (FileInputStream in = new FileInputStream(f)) {
            byte[] buf = new byte[4096];
            int n;
            while ((n = in.read(buf)) > 0) {
                out.write(buf, 0, n);
            }
        }
        return out.toByteArray();
    }

    private void active() {
        AudioRecord rec = null;
        try {
            AudioManager am = (AudioManager) getSystemService(Context.AUDIO_SERVICE);
            List<AudioRecordingConfiguration> idle = am.getActiveRecordingConfigurations();
            log("ACTIVE_IDLE count=" + idle.size());
            rec = build(16000, AudioFormat.CHANNEL_IN_MONO);
            rec.startRecording();
            short[] buf = new short[1600];
            int read = rec.read(buf, 0, buf.length);
            List<AudioRecordingConfiguration> list = am.getActiveRecordingConfigurations();
            String detail = "none";
            if (!list.isEmpty()) {
                AudioRecordingConfiguration c = list.get(0);
                AudioFormat cf = c.getClientFormat();
                detail = "count=" + list.size()
                        + " source=" + c.getClientAudioSource()
                        + " session=" + (c.getClientAudioSessionId() > 0)
                        + " rate=" + cf.getSampleRate()
                        + " ch=" + cf.getChannelCount()
                        + " encoding=" + cf.getEncoding()
                        + " silenced=" + c.isClientSilenced();
            }
            log("ACTIVE read=" + read + " " + detail);
            rec.stop();
            rec.release();
            rec = null;
            log("ACTIVE_IDLE_AFTER count=" + am.getActiveRecordingConfigurations().size());
        } catch (Throwable t) {
            log("ACTIVE threw " + errOf(t));
        } finally {
            if (rec != null) {
                try {
                    rec.release();
                } catch (Throwable ignored) {
                }
            }
        }
    }

    private void permission() {
        AudioRecord rec = null;
        String builder;
        try {
            rec = build(16000, AudioFormat.CHANNEL_IN_MONO);
            String start;
            try {
                rec.startRecording();
                start = "ok";
            } catch (Throwable t) {
                start = errOf(t);
            }
            builder = "ok state=" + rec.getState() + " start=" + start;
        } catch (Throwable t) {
            builder = "threw " + errOf(t);
        } finally {
            if (rec != null) {
                try {
                    rec.release();
                } catch (Throwable ignored) {
                }
            }
        }
        AudioRecord direct = null;
        String directResult;
        try {
            int minBuf = Math.max(AudioRecord.getMinBufferSize(
                    16000, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT), 16000);
            direct = new AudioRecord(MediaRecorder.AudioSource.MIC, 16000,
                    AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT, minBuf);
            int state = direct.getState();
            String start;
            try {
                direct.startRecording();
                start = "ok";
            } catch (Throwable t) {
                start = errOf(t);
            }
            directResult = "state=" + state + " start=" + start;
        } catch (Throwable t) {
            directResult = "threw " + errOf(t);
        } finally {
            if (direct != null) {
                try {
                    direct.release();
                } catch (Throwable ignored) {
                }
            }
        }
        log("PERM builder=" + builder + " direct=" + directResult);
    }

    private void mediaRecorder() {
        recordMedia("MEDIARECORDER", MediaRecorder.OutputFormat.THREE_GPP,
                MediaRecorder.AudioEncoder.AMR_NB, "mr.3gp", false);
    }

    private void mediaRecorderAac() {
        recordMedia("MEDIARECORDER_AAC", MediaRecorder.OutputFormat.MPEG_4,
                MediaRecorder.AudioEncoder.AAC, "mr.m4a", false);
    }

    private void mediaRecorderOgg() {
        recordMedia("MEDIARECORDER_OGG", MediaRecorder.OutputFormat.OGG,
                MediaRecorder.AudioEncoder.OPUS, "mr.ogg", false);
    }

    private void mediaRecorderPause() {
        recordMedia("MEDIARECORDER_PAUSE", MediaRecorder.OutputFormat.THREE_GPP,
                MediaRecorder.AudioEncoder.AMR_NB, "mrpause.3gp", true);
    }

    private void recordMedia(String tag, int format, int encoder, String name, boolean pause) {
        MediaRecorder mr = null;
        try {
            File f = new File(getFilesDir(), name);
            mr = new MediaRecorder();
            mr.setAudioSource(MediaRecorder.AudioSource.MIC);
            mr.setOutputFormat(format);
            mr.setAudioEncoder(encoder);
            mr.setOutputFile(f.getAbsolutePath());
            mr.prepare();
            mr.start();
            mr.getMaxAmplitude();
            int amp = 0;
            if (pause) {
                Thread.sleep(400);
                amp = Math.max(amp, mr.getMaxAmplitude());
                mr.pause();
                Thread.sleep(500);
                mr.resume();
                Thread.sleep(400);
                amp = Math.max(amp, mr.getMaxAmplitude());
            } else {
                Thread.sleep(500);
                amp = Math.max(amp, mr.getMaxAmplitude());
                Thread.sleep(500);
                amp = Math.max(amp, mr.getMaxAmplitude());
            }
            mr.stop();
            String decoded = decodeFile(f);
            log(tag + " ok bytes=" + f.length() + " amp=" + amp + " " + decoded);
        } catch (Throwable t) {
            log(tag + " err=" + errOf(t));
        } finally {
            if (mr != null) {
                try {
                    mr.reset();
                } catch (Throwable ignored) {
                }
                try {
                    mr.release();
                } catch (Throwable ignored) {
                }
            }
        }
    }

    private static String decodeFile(File f) throws Exception {
        MediaExtractor ex = new MediaExtractor();
        MediaCodec codec = null;
        try {
            ex.setDataSource(f.getAbsolutePath());
            int track = -1;
            MediaFormat fmt = null;
            for (int i = 0; i < ex.getTrackCount(); i++) {
                MediaFormat cur = ex.getTrackFormat(i);
                String mime = cur.getString(MediaFormat.KEY_MIME);
                if (mime != null && mime.startsWith("audio/")) {
                    track = i;
                    fmt = cur;
                    break;
                }
            }
            if (track < 0) {
                throw new IllegalStateException("no audio track");
            }
            ex.selectTrack(track);
            String mime = fmt.getString(MediaFormat.KEY_MIME);
            int rate = fmt.getInteger(MediaFormat.KEY_SAMPLE_RATE);
            int channels = fmt.getInteger(MediaFormat.KEY_CHANNEL_COUNT);
            codec = MediaCodec.createDecoderByType(mime);
            String codecName = codec.getName();
            codec.configure(fmt, null, null, 0);
            codec.start();
            MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
            ByteArrayOutputStream pcm = new ByteArrayOutputStream();
            boolean inEos = false;
            boolean outEos = false;
            long deadline = System.nanoTime() + 20_000_000_000L;
            while (!outEos && System.nanoTime() < deadline) {
                if (!inEos) {
                    int idx = codec.dequeueInputBuffer(10_000);
                    if (idx >= 0) {
                        ByteBuffer in = codec.getInputBuffer(idx);
                        in.clear();
                        int n = ex.readSampleData(in, 0);
                        long pts = ex.getSampleTime();
                        if (n < 0) {
                            codec.queueInputBuffer(idx, 0, 0, 0,
                                    MediaCodec.BUFFER_FLAG_END_OF_STREAM);
                            inEos = true;
                        } else {
                            codec.queueInputBuffer(idx, 0, n, pts, 0);
                            ex.advance();
                        }
                    }
                }
                int oidx = codec.dequeueOutputBuffer(info, 10_000);
                if (oidx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    MediaFormat out = codec.getOutputFormat();
                    if (out.containsKey(MediaFormat.KEY_SAMPLE_RATE)) {
                        rate = out.getInteger(MediaFormat.KEY_SAMPLE_RATE);
                    }
                    if (out.containsKey(MediaFormat.KEY_CHANNEL_COUNT)) {
                        channels = out.getInteger(MediaFormat.KEY_CHANNEL_COUNT);
                    }
                } else if (oidx >= 0) {
                    if (info.size > 0) {
                        ByteBuffer out = codec.getOutputBuffer(oidx);
                        byte[] chunk = new byte[info.size];
                        out.position(info.offset);
                        out.get(chunk);
                        pcm.write(chunk, 0, info.size);
                    }
                    codec.releaseOutputBuffer(oidx, false);
                    if ((info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0) {
                        outEos = true;
                    }
                }
            }
            byte[] raw = pcm.toByteArray();
            int channelsOut = Math.max(1, channels);
            int frameBytes = channelsOut * 2;
            int frames = raw.length / frameBytes;
            int durationMs = rate > 0 ? frames * 1000 / rate : 0;
            int peak = 0;
            double sum = 0.0;
            int crossings = 0;
            double firstCross = -1.0;
            double lastCross = -1.0;
            int prev = 0;
            for (int i = 0; i < frames; i++) {
                int off = i * frameBytes;
                int v = (short) ((raw[off] & 0xff) | (raw[off + 1] << 8));
                int a = Math.abs(v);
                if (a > peak) {
                    peak = a;
                }
                sum += (double) v * (double) v;
                if (i > 0 && prev <= 0 && v > 0) {
                    double frac = prev == v ? 0.0 : (double) (-prev) / (double) (v - prev);
                    double pos = (i - 1) + frac;
                    if (firstCross < 0.0) {
                        firstCross = pos;
                    }
                    lastCross = pos;
                    crossings++;
                }
                prev = v;
            }
            double rms = frames > 0 ? Math.sqrt(sum / frames) : 0.0;
            int freq = 0;
            if (crossings > 1 && lastCross > firstCross) {
                freq = (int) Math.round((crossings - 1) * 1000.0 * rate
                        / ((lastCross - firstCross) * 1000.0));
            }
            return "mime=" + mime + " codec=" + codecName + " rate=" + rate
                    + " ch=" + channelsOut + " frames=" + frames + " durMs=" + durationMs
                    + " freq=" + freq + " rms=" + Math.round(rms) + " peak=" + peak
                    + " eos=" + outEos;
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
            ex.release();
        }
    }
}
