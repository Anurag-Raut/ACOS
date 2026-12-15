package dev.acos.fixtures.themeconfigprobe;

import android.app.Activity;
import android.app.UiModeManager;
import android.content.Context;
import android.content.res.Configuration;
import android.os.Bundle;
import android.util.Log;
import android.view.View;
import android.widget.TextView;

public class MainActivity extends Activity {
    private static final String TAG = "AcosThemeConfig";

    private View root;
    private TextView label;
    private int configChanges = 0;

    private boolean isNight() {
        return (getResources().getConfiguration().uiMode
                & Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES;
    }

    private String bgHex() {
        int color = getResources().getColor(R.color.bg, getTheme());
        return String.format("%08x", color | 0xFF000000);
    }

    private String fgHex() {
        int color = getResources().getColor(R.color.fg, getTheme());
        return String.format("%08x", color | 0xFF000000);
    }

    private void applyResources() {
        int bg = getResources().getColor(R.color.bg, getTheme());
        int fg = getResources().getColor(R.color.fg, getTheme());
        root.setBackgroundColor(bg);
        label.setTextColor(fg);
        UiModeManager um = (UiModeManager) getSystemService(Context.UI_MODE_SERVICE);
        int mode = um == null ? -1 : um.getNightMode();
        label.setText("night=" + isNight() + " mode=" + mode + " cb=" + configChanges
                + " bg=" + bgHex() + " fg=" + fgHex());
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        root = findViewById(R.id.root);
        label = (TextView) findViewById(R.id.label);
        applyResources();
        Log.i(TAG, "onCreate night=" + isNight() + " bg=" + bgHex());
    }

    @Override
    public void onConfigurationChanged(Configuration newConfig) {
        super.onConfigurationChanged(newConfig);
        configChanges++;
        applyResources();
        Log.i(TAG, "onConfigurationChanged night=" + isNight() + " cb=" + configChanges
                + " bg=" + bgHex());
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        Log.i(TAG, "onDestroy");
    }
}
