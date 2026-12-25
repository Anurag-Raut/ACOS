package dev.acos.fixtures.themeconfigprobe;

import android.app.Activity;
import android.content.Context;
import android.content.pm.ActivityInfo;
import android.content.pm.PackageManager;
import android.content.res.Configuration;
import android.content.res.Resources;
import android.os.Bundle;
import android.view.ContextThemeWrapper;
import android.widget.Button;
import android.widget.TextView;

/** An app-local night mode: an override configuration first, then a runtime change, as AppCompat does. */
public class LocalNightActivity extends Activity {
    private TextView label;
    private int changes;

    @Override
    protected void attachBaseContext(Context base) {
        Configuration night = new Configuration();
        night.fontScale = 0;
        night.uiMode = Configuration.UI_MODE_NIGHT_YES;
        ContextThemeWrapper wrapped = new ContextThemeWrapper(base, R.style.AppTheme);
        wrapped.applyOverrideConfiguration(night);
        super.attachBaseContext(wrapped);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        setContentView(R.layout.main);
        label = findViewById(R.id.label);
        show();
        Button button = findViewById(R.id.inc);
        button.setText("Toggle");
        button.setOnClickListener(view -> {
            set(night(getResources()) ? Configuration.UI_MODE_NIGHT_NO : Configuration.UI_MODE_NIGHT_YES);
            show();
            view.postDelayed(this::show, 600);
        });
    }

    @Override
    public void onConfigurationChanged(Configuration newConfig) {
        super.onConfigurationChanged(newConfig);
        changes++;
        show();
    }

    private void set(int mode) {
        Resources resources = getResources();
        Configuration next = new Configuration(resources.getConfiguration());
        next.uiMode = mode | (next.uiMode & ~Configuration.UI_MODE_NIGHT_MASK);
        resources.updateConfiguration(next, null);
    }

    /** AppCompat asks this to choose between new resources and a new activity. */
    private boolean handlesUiMode() {
        try {
            return (getPackageManager().getActivityInfo(getComponentName(), 0).configChanges
                    & ActivityInfo.CONFIG_UI_MODE) != 0;
        } catch (PackageManager.NameNotFoundException e) {
            return false;
        }
    }

    private static boolean night(Resources resources) {
        return (resources.getConfiguration().uiMode & Configuration.UI_MODE_NIGHT_MASK)
                == Configuration.UI_MODE_NIGHT_YES;
    }

    private void show() {
        String color = String.format("%08x", getColor(R.color.bg));
        label.setText("local night=" + night(getResources()) + " bg=" + color + " app="
                + night(getApplicationContext().getResources()) + " cb=" + changes + " handles=" + handlesUiMode());
        android.util.Log.i(MainActivity.TAG, label.getText().toString());
    }
}
