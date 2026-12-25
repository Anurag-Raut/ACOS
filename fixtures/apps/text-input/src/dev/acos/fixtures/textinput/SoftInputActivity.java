package dev.acos.fixtures.textinput;

import android.app.Activity;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.os.Bundle;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

/**
 * Shared soft-input probe: reads the manifest {@code android:windowSoftInputMode}
 * back from the PackageManager {@link ActivityInfo} and the Activity window
 * attributes, then exposes both values in the label and the AcosSoftInput log.
 */
public abstract class SoftInputActivity extends Activity {
    static final String TAG = "AcosSoftInput";
    static final String ACTION_PROBE = "dev.acos.fixtures.textinput.ACTION_SOFT_INPUT_PROBE";

    abstract String probeName();

    abstract Class<?> nextActivity();

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.soft_mode);
        String component = getComponentName() == null
                ? "?" : getComponentName().getClassName();
        int pmMode = -1;
        try {
            ActivityInfo info = getPackageManager().getActivityInfo(getComponentName(), 0);
            pmMode = info.softInputMode;
        } catch (Exception e) {
            Log.e(TAG, "activityInfo component=" + component + " error=" + e);
        }
        int winMode = getWindow().getAttributes().softInputMode;
        String line = "activity=" + probeName()
                + " component=" + component
                + " pm=0x" + Integer.toHexString(pmMode)
                + " win=0x" + Integer.toHexString(winMode);
        ((TextView) findViewById(R.id.soft_label)).setText(line);
        Log.i(TAG, line);

        Button next = (Button) findViewById(R.id.soft_next);
        final Class<?> target = nextActivity();
        if (target == null) {
            next.setVisibility(View.GONE);
        } else {
            next.setOnClickListener(new View.OnClickListener() {
                @Override
                public void onClick(View v) {
                    startActivity(new Intent(SoftInputActivity.this, target));
                }
            });
        }
    }
}
