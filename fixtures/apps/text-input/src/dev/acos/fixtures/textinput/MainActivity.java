package dev.acos.fixtures.textinput;

import android.app.Activity;
import android.content.ComponentName;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.ActivityInfo;
import android.os.Bundle;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.EditText;
import android.widget.TextView;

/**
 * Text-input fixture: {@link EditText} + {@link Button} + {@link TextView} with
 * {@link SharedPreferences} persistence. Plain framework APIs only.
 *
 * Observable behaviour:
 *  - the text saved in the previous session is restored into the TextView on
 *    create (tag AcosText)
 *  - pressing Save writes the EditText value to SharedPreferences and updates
 *    the TextView to "Saved: &lt;value&gt;"
 */
public class MainActivity extends Activity {
    private static final String TAG = "AcosText";
    private static final String PREFS = "acos.textinput";
    private static final String KEY = "last";

    private EditText input;
    private TextView saved;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Intent launch = getIntent();
        if (launch != null && LongTextActivity.ACTION_LONG_TEXT.equals(launch.getAction())) {
            startActivity(new Intent(this, LongTextActivity.class));
            finish();
            return;
        }
        if (launch != null && ImeProbeActivity.ACTION_PROBE.equals(launch.getAction())) {
            startActivity(new Intent(this, VisibleEditorActivity.class));
            finish();
            return;
        }
        if (launch != null && KeyboardModeActivity.ACTION_RESIZE.equals(launch.getAction())) {
            startActivity(new Intent(this, KeyboardResizeActivity.class));
            finish();
            return;
        }
        if (launch != null && KeyboardModeActivity.ACTION_PAN.equals(launch.getAction())) {
            startActivity(new Intent(this, KeyboardPanActivity.class));
            finish();
            return;
        }
        if (launch != null && KeyboardModeActivity.ACTION_NOTHING.equals(launch.getAction())) {
            startActivity(new Intent(this, KeyboardNothingActivity.class));
            finish();
            return;
        }
        if (launch != null && SoftInputActivity.ACTION_PROBE.equals(launch.getAction())) {
            int pmMode = -1;
            try {
                ActivityInfo info = getPackageManager().getActivityInfo(getComponentName(), 0);
                pmMode = info.softInputMode;
            } catch (Exception e) {
                Log.e(SoftInputActivity.TAG, "activityInfo component=" + getComponentName() + " error=" + e);
            }
            int winMode = getWindow().getAttributes().softInputMode;
            Log.i(SoftInputActivity.TAG,
                    "activity=main component=" + getComponentName().getClassName()
                            + " pm=0x" + Integer.toHexString(pmMode)
                            + " win=0x" + Integer.toHexString(winMode));
            Intent aliasIntent = new Intent();
            aliasIntent.setComponent(new ComponentName(
                    this, "dev.acos.fixtures.textinput.ResizeAlias"));
            startActivity(aliasIntent);
            finish();
            return;
        }
        Log.i(TAG, "onCreate");
        setContentView(R.layout.main);
        input = (EditText) findViewById(R.id.input);
        saved = (TextView) findViewById(R.id.saved);

        SharedPreferences prefs = getSharedPreferences(PREFS, MODE_PRIVATE);
        String last = prefs.getString(KEY, null);
        if (last != null) {
            saved.setText("Saved: " + last);
            Log.i(TAG, "restored=" + last);
        }

        ((Button) findViewById(R.id.save)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                String value = input.getText().toString();
                getSharedPreferences(PREFS, MODE_PRIVATE)
                        .edit()
                        .putString(KEY, value)
                        .commit();
                saved.setText("Saved: " + value);
                Log.i(TAG, "save value=" + value);
            }
        });
    }

    @Override
    protected void onResume() {
        super.onResume();
        Log.i(TAG, "onResume");
    }
}
