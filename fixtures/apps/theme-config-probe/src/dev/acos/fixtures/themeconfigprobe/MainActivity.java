package dev.acos.fixtures.themeconfigprobe;

import android.app.Activity;
import android.app.UiModeManager;
import android.content.Context;
import android.content.Intent;
import android.content.res.Configuration;
import android.os.Bundle;
import android.util.Log;
import android.util.TypedValue;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

public class MainActivity extends Activity {
    static final String TAG = "AcosThemeConfig";
    static final String ACTION_THEME_OVERRIDE =
            "dev.acos.fixtures.themeconfigprobe.ACTION_THEME_OVERRIDE";

    static final String ACTION_LOCAL_NIGHT =
            "dev.acos.fixtures.themeconfigprobe.ACTION_LOCAL_NIGHT";

    private View root;
    private TextView label;
    private int configChanges = 0;

    static int resolveThemeColor(Activity activity) {
        TypedValue value = new TypedValue();
        if (!activity.getTheme().resolveAttribute(android.R.attr.colorAccent, value, true)) {
            return 0xFF000000;
        }
        if (value.type >= TypedValue.TYPE_FIRST_COLOR_INT
                && value.type <= TypedValue.TYPE_LAST_COLOR_INT) {
            return value.data;
        }
        if (value.resourceId != 0) {
            return activity.getResources().getColor(value.resourceId, activity.getTheme());
        }
        return value.data;
    }

    static String themeHex(int color) {
        return String.format("%08x", color | 0xFF000000);
    }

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

    private void startThemeOverrideProbe() {
        int color = resolveThemeColor(this);
        root.setBackgroundColor(color);
        label.setText("theme-activity=main color=" + themeHex(color));
        ((TextView) findViewById(R.id.count)).setText("");
        Button next = (Button) findViewById(R.id.inc);
        next.setText("Alpha");
        next.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                startActivity(new Intent(MainActivity.this, AlphaActivity.class));
            }
        });
        Log.i(TAG, "themeOverride activity=main color=" + themeHex(color));
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        root = findViewById(R.id.root);
        label = (TextView) findViewById(R.id.label);
        if (ACTION_LOCAL_NIGHT.equals(getIntent().getAction())) {
            startActivity(new Intent(this, LocalNightActivity.class));
            finish();
            return;
        }
        if (ACTION_THEME_OVERRIDE.equals(getIntent().getAction())) {
            startThemeOverrideProbe();
            return;
        }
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
