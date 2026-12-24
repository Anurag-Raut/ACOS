package dev.acos.fixtures.audioeffectprobe;

import android.app.Activity;
import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioTimestamp;
import android.media.AudioTrack;
import android.media.MediaPlayer;
import android.media.PlaybackParams;
import android.media.audiofx.AudioEffect;
import android.media.audiofx.BassBoost;
import android.media.audiofx.DynamicsProcessing;
import android.media.audiofx.Equalizer;
import android.media.audiofx.LoudnessEnhancer;
import android.media.audiofx.Virtualizer;
import android.os.Bundle;
import android.os.SystemClock;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.TextView;

import java.io.File;
import java.io.FileOutputStream;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.concurrent.Callable;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/** Uses audio effects on the session of a playing AudioTrack and shows what the framework answered. */
public final class MainActivity extends Activity {
    private static final int RATE = 48000;

    private TextView status;
    private volatile AudioTrack track;
    private volatile boolean playing;
    private DynamicsProcessing effect;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setFitsSystemWindows(true);
        status = new TextView(this);
        status.setId(R.id.status);
        status.setText("READY audioeffectprobe");
        root.addView(status);
        addButton(root, "Play", this::play);
        addButton(root, "Parameters", this::parameters);
        addButton(root, "Handles", this::handles);
        addButton(root, "Library", this::library);
        addButton(root, "Destroy", this::destroyEffect);
        addButton(root, "Stream", this::streamClock);
        addButton(root, "Static", this::staticClock);
        addButton(root, "Clip", this::clipLength);
        setContentView(root);
    }

    @Override
    protected void onDestroy() {
        playing = false;
        super.onDestroy();
    }

    private void addButton(LinearLayout root, String name, Callable<String> action) {
        Button button = new Button(this);
        button.setAllCaps(false);
        button.setText(name);
        button.setOnClickListener(v -> new Thread(() -> {
            String result;
            try {
                result = action.call();
            } catch (Throwable t) {
                result = name + " threw " + t;
            }
            String shown = result;
            runOnUiThread(() -> status.setText(shown));
        }).start());
        root.addView(button);
    }

    /** Starts a 440 Hz tone and enables one DynamicsProcessing on its session, as VLC does. */
    private String play() throws Exception {
        int bytes = AudioTrack.getMinBufferSize(RATE, AudioFormat.CHANNEL_OUT_STEREO, AudioFormat.ENCODING_PCM_16BIT);
        track = new AudioTrack.Builder()
                .setAudioAttributes(new AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).build())
                .setAudioFormat(new AudioFormat.Builder().setSampleRate(RATE)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT).build())
                .setBufferSizeInBytes(bytes)
                .build();
        effect = new DynamicsProcessing(0, track.getAudioSessionId(), config());
        effect.setInputGainAllChannelsTo(-20f);
        int enabled = effect.setEnabled(true);
        track.play();
        playing = true;
        new Thread(this::writeTone).start();
        Thread.sleep(500);
        return "PLAY enable=" + enabled + " enabled=" + effect.getEnabled() + " control=" + effect.hasControl()
                + " head=" + track.getPlaybackHeadPosition();
    }

    private void writeTone() {
        short[] pcm = new short[RATE / 50 * 2];
        long frame = 0;
        while (playing) {
            for (int i = 0; i < pcm.length; i += 2, frame++) {
                short sample = (short) (8000 * Math.sin(2 * Math.PI * 440 * frame / RATE));
                pcm[i] = sample;
                pcm[i + 1] = sample;
            }
            if (track.write(pcm, 0, pcm.length) < 0) {
                return;
            }
        }
    }

    private static DynamicsProcessing.Config config() {
        return new DynamicsProcessing.Config.Builder(
                DynamicsProcessing.VARIANT_FAVOR_FREQUENCY_RESOLUTION, 2, true, 2, true, 1, false, 0, true).build();
    }

    private String parameters() {
        DynamicsProcessing.EqBand band = new DynamicsProcessing.EqBand(true, 440f, 3.5f);
        effect.setPreEqBandByChannelIndex(1, 1, band);
        effect.setInputGainbyChannel(1, -6f);
        DynamicsProcessing.EqBand read = effect.getPreEqBandByChannelIndex(1, 1);
        DynamicsProcessing.Limiter limiter = effect.getLimiterByChannelIndex(0);
        return "PARAMETERS channels=" + effect.getChannelCount()
                + " gain0=" + effect.getInputGainByChannelIndex(0)
                + " gain1=" + effect.getInputGainByChannelIndex(1)
                + " band=" + read.isEnabled() + "/" + read.getCutoffFrequency() + "/" + read.getGain()
                + " limiter=" + limiter.isInUse() + "/" + limiter.getRatio();
    }

    /**
     * Opens a lower and a higher handle on the effect and gives the control back. The lower one is
     * refused by the framework: its constructor sets the architecture, which needs control.
     */
    private String handles() throws Exception {
        CountDownLatch lost = new CountDownLatch(1);
        CountDownLatch returned = new CountDownLatch(1);
        effect.setControlStatusListener((e, control) -> (control ? returned : lost).countDown());
        int session = track.getAudioSessionId();
        String low = attempt(() -> new DynamicsProcessing(-1, session, config()));
        Runtime.getRuntime().gc();
        System.runFinalization();
        DynamicsProcessing high = new DynamicsProcessing(5, session, config());
        String result = "HANDLES low=" + low + " high=" + high.hasControl()
                + " lost=" + lost.await(5, TimeUnit.SECONDS)
                + " first=" + effect.hasControl() + " refused=" + effect.setEnabled(false)
                + " shared=" + high.getEnabled();
        high.release();
        result += " returned=" + returned.await(5, TimeUnit.SECONDS) + " first=" + effect.hasControl();
        return result;
    }

    private String library() {
        StringBuilder result = new StringBuilder("LIBRARY");
        for (AudioEffect.Descriptor d : AudioEffect.queryEffects()) {
            result.append(" [").append(d.name).append(']');
        }
        int session = track.getAudioSessionId();
        result.append(" Equalizer=").append(attempt(() -> new Equalizer(0, session)));
        result.append(" BassBoost=").append(attempt(() -> new BassBoost(0, session)));
        result.append(" Virtualizer=").append(attempt(() -> new Virtualizer(0, session)));
        result.append(" LoudnessEnhancer=").append(attempt(() -> new LoudnessEnhancer(session)));
        return result.toString();
    }

    private static String attempt(Callable<AudioEffect> create) {
        try {
            create.call().release();
            return "created";
        } catch (Exception e) {
            return "refused";
        }
    }

    /** Destroys the effect and shows that the tone still plays. */
    private String destroyEffect() throws Exception {
        effect.release();
        int before = track.getPlaybackHeadPosition();
        Thread.sleep(500);
        return "DESTROY playing=" + (track.getPlayState() == AudioTrack.PLAYSTATE_PLAYING)
                + " advanced=" + (track.getPlaybackHeadPosition() - before > RATE / 10);
    }

    private static AudioTrack newTrack(int mode, int bytes) {
        return new AudioTrack.Builder()
                .setAudioAttributes(new AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).build())
                .setAudioFormat(new AudioFormat.Builder().setSampleRate(RATE)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT).build())
                .setBufferSizeInBytes(bytes)
                .setTransferMode(mode)
                .build();
    }

    private static short[] tone(int frames) {
        short[] pcm = new short[frames];
        for (int i = 0; i < frames; i++) {
            pcm[i] = (short) (8000 * Math.sin(2 * Math.PI * 440 * i / RATE) + 1);
        }
        return pcm;
    }

    private static boolean within(long value, long low, long high) {
        return value >= low && value <= high;
    }

    /** Checks that a stream plays in real time, and pause, speed, timestamp and underrun. */
    private String streamClock() throws Exception {
        int session = 4321;
        AudioTrack stream = new AudioTrack(
                new AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).build(),
                new AudioFormat.Builder().setSampleRate(RATE).setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT).build(),
                RATE / 5 * 2, AudioTrack.MODE_STREAM, session);
        short[] pcm = tone(2 * RATE);
        stream.play();
        long start = SystemClock.elapsedRealtime();
        int written = stream.write(pcm, 0, pcm.length);
        long wroteMs = SystemClock.elapsedRealtime() - start;
        AudioTimestamp timestamp = new AudioTimestamp();
        boolean stamped = stream.getTimestamp(timestamp);
        int head = stream.getPlaybackHeadPosition();
        boolean behind = timestamp.framePosition > 0 && timestamp.framePosition <= head;
        stream.pause();
        Thread.sleep(100);
        int paused = stream.getPlaybackHeadPosition();
        Thread.sleep(200);
        boolean held = stream.getPlaybackHeadPosition() == paused;
        stream.flush();
        boolean flushed = stream.getPlaybackHeadPosition() == 0;

        stream.setPlaybackParams(new PlaybackParams().setSpeed(2f));
        stream.play();
        start = SystemClock.elapsedRealtime();
        stream.write(pcm, 0, pcm.length);
        long fastMs = SystemClock.elapsedRealtime() - start;
        Thread.sleep(500);
        boolean starved = stream.getUnderrunCount() > 0;
        int asked = stream.getAudioSessionId();
        stream.stop();
        stream.release();
        return "STREAM written=" + written + " realtime=" + within(wroteMs, 1600, 2600)
                + " timestamp=" + stamped + " behind=" + behind + " pause=" + held + " flush=" + flushed
                + " double=" + within(fastMs, 700, 1500) + " underrun=" + starved + " session=" + asked;
    }

    /** Checks that a static buffer plays for its length, and then with one repeat. */
    private String staticClock() throws Exception {
        AudioTrack once = newTrack(AudioTrack.MODE_STATIC, RATE * 2);
        once.write(tone(RATE), 0, RATE);
        once.play();
        Thread.sleep(500);
        boolean half = within(once.getPlaybackHeadPosition(), RATE / 4, RATE * 3 / 4);
        Thread.sleep(1000);
        int end = once.getPlaybackHeadPosition();
        once.stop();
        once.reloadStaticData();
        once.setLoopPoints(0, RATE, 1);
        once.play();
        Thread.sleep(1500);
        boolean repeating = within(once.getPlaybackHeadPosition(), RATE * 5 / 4, RATE * 7 / 4);
        Thread.sleep(1000);
        int looped = once.getPlaybackHeadPosition();
        once.stop();
        once.release();
        return "STATIC half=" + half + " end=" + end + " repeating=" + repeating + " looped=" + looped;
    }

    /** Plays a WAV file of two seconds with MediaPlayer and measures the time to its end. */
    private String clipLength() throws Exception {
        short[] pcm = tone(2 * RATE);
        ByteBuffer wav = ByteBuffer.allocate(44 + pcm.length * 2).order(ByteOrder.LITTLE_ENDIAN);
        wav.put("RIFF".getBytes()).putInt(36 + pcm.length * 2).put("WAVEfmt ".getBytes()).putInt(16)
                .putShort((short) 1).putShort((short) 1).putInt(RATE).putInt(RATE * 2)
                .putShort((short) 2).putShort((short) 16).put("data".getBytes()).putInt(pcm.length * 2);
        for (short sample : pcm) {
            wav.putShort(sample);
        }
        File file = new File(getCacheDir(), "clip.wav");
        try (FileOutputStream out = new FileOutputStream(file)) {
            out.write(wav.array());
        }
        MediaPlayer player = new MediaPlayer();
        CountDownLatch done = new CountDownLatch(1);
        player.setOnCompletionListener(p -> done.countDown());
        player.setDataSource(file.getPath());
        player.prepare();
        long start = SystemClock.elapsedRealtime();
        player.start();
        boolean ended = done.await(10, TimeUnit.SECONDS);
        long ms = SystemClock.elapsedRealtime() - start;
        player.release();
        return "CLIP duration=2000 ended=" + ended + " realtime=" + within(ms, 1800, 3000);
    }
}
