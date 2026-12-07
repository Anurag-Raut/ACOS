package dev.acos.fixtures.media3probe;

import android.app.Activity;
import android.net.Uri;
import android.os.Bundle;
import android.util.Log;
import android.view.SurfaceView;
import android.view.View;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;

import androidx.media3.common.MediaItem;
import androidx.media3.common.PlaybackException;
import androidx.media3.common.Player;
import androidx.media3.common.VideoSize;
import androidx.media3.exoplayer.ExoPlayer;

import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;

public final class MainActivity extends Activity {
    private static final String TAG = "media3probe";

    private TextView status;
    private SurfaceView surfaceView;
    private ExoPlayer player;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setPadding(24, 24, 24, 24);

        Button play = new Button(this);
        play.setText("PlayFile");
        play.setOnClickListener(v -> start(fileUri()));
        root.addView(play);

        Button http = new Button(this);
        http.setText("PlayHttp");
        http.setOnClickListener(v -> start(Uri.parse("http://localhost:18099/sample.mp4")));
        root.addView(http);

        Button hls = new Button(this);
        hls.setText("PlayHls");
        hls.setOnClickListener(v -> start(Uri.parse("http://localhost:18099/hls/index.m3u8")));
        root.addView(hls);

        FrameLayout host = new FrameLayout(this);
        surfaceView = new SurfaceView(this);
        host.addView(surfaceView, new FrameLayout.LayoutParams(256, 256));
        root.addView(host, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, 256));

        status = new TextView(this);
        status.setId(R.id.status);
        root.addView(status);
        setContentView(root);
        log("READY media3probe");
    }

    private Uri fileUri() {
        try {
            File f = new File(getFilesDir(), "sample.mp4");
            File tmp = File.createTempFile("sample", ".part", getFilesDir());
            boolean published = false;
            try {
                try (InputStream in = getAssets().open("sample.mp4");
                        FileOutputStream out = new FileOutputStream(tmp)) {
                    byte[] buf = new byte[8192];
                    int n;
                    while ((n = in.read(buf)) > 0) {
                        out.write(buf, 0, n);
                    }
                    out.getFD().sync();
                }
                if (tmp.length() == 0 || !tmp.renameTo(f)) {
                    throw new java.io.IOException("could not publish sample.mp4");
                }
                published = true;
            } finally {
                if (!published) {
                    tmp.delete();
                }
            }
            return Uri.fromFile(f);
        } catch (Throwable t) {
            log("EXO asset err=" + t);
            return Uri.EMPTY;
        }
    }

    private void start(Uri uri) {
        try {
            if (player != null) {
                player.release();
            }
            player = new ExoPlayer.Builder(this).build();
            player.setVideoSurfaceView(surfaceView);
            player.addListener(new Player.Listener() {
                @Override
                public void onPlaybackStateChanged(int state) {
                    String s = state == Player.STATE_IDLE ? "IDLE"
                            : state == Player.STATE_BUFFERING ? "BUFFERING"
                            : state == Player.STATE_READY ? "READY"
                            : state == Player.STATE_ENDED ? "ENDED" : "?" + state;
                    log("EXO state=" + s + " pos=" + player.getCurrentPosition());
                }

                @Override
                public void onVideoSizeChanged(VideoSize size) {
                    log("EXO videoSize=" + size.width + "x" + size.height);
                }

                @Override
                public void onRenderedFirstFrame() {
                    log("EXO firstFrame");
                }

                @Override
                public void onPlayerError(PlaybackException error) {
                    log("EXO error=" + error.getErrorCodeName() + " " + error.getMessage());
                }
            });
            player.setMediaItem(MediaItem.fromUri(uri));
            player.prepare();
            player.play();
            log("EXO started uri=" + uri);
        } catch (Throwable t) {
            log("EXO start err=" + t.getClass().getSimpleName() + ":" + t.getMessage());
        }
    }

    @Override
    protected void onDestroy() {
        if (player != null) {
            player.release();
            player = null;
        }
        super.onDestroy();
    }

    private void log(String line) {
        Log.i(TAG, line);
        runOnUiThread(() -> {
            CharSequence prev = status.getText();
            status.setText(prev == null || prev.length() == 0 ? line : prev + "\n" + line);
        });
    }
}
