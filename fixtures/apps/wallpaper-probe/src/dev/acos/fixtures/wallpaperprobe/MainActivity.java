package dev.acos.fixtures.wallpaperprobe;

import android.app.Activity;
import android.app.WallpaperManager;
import android.content.Intent;
import android.os.Bundle;
import android.util.Log;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.TextView;

public class MainActivity extends Activity {
    private static final String TAG = "AcosWallpaperProbe";
    private static final int REQUEST_CHOOSER = 7;

    private TextView mStatus;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        Button open = new Button(this);
        open.setId(android.R.id.button1);
        open.setText("Open chooser");
        open.setOnClickListener(v -> openChooser());
        mStatus = new TextView(this);
        mStatus.setId(android.R.id.text1);
        mStatus.setText("idle");
        root.addView(open);
        root.addView(mStatus);
        setContentView(root);
    }

    private void openChooser() {
        Intent intent = new Intent(WallpaperManager.ACTION_LIVE_WALLPAPER_CHOOSER);
        try {
            startActivityForResult(intent, REQUEST_CHOOSER);
            Log.i(TAG, "chooser-request action=" + intent.getAction()
                    + " request=" + REQUEST_CHOOSER);
            mStatus.setText("requested");
        } catch (Throwable t) {
            Log.w(TAG, "chooser-failed " + t, t);
            mStatus.setText("failed " + t);
        }
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == REQUEST_CHOOSER) {
            Log.i(TAG, "chooser-result request=" + requestCode + " result=" + resultCode);
            mStatus.setText("result=" + resultCode);
        }
    }
}
