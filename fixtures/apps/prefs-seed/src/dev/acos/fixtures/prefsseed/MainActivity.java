package dev.acos.fixtures.prefsseed;

import android.app.Activity;
import android.content.SharedPreferences;
import android.os.Bundle;
import android.util.Log;
import android.widget.TextView;

/**
 * App-data seeding fixture: reads {@code refapp_lookup_tally} from
 * {@link SharedPreferences} at create time and displays the value.
 *
 * Observable behaviour:
 *  - id=tally shows "Tally: &lt;value&gt;" when the preference exists
 *  - id=tally shows "Tally: none" when it is absent
 *  - tag AcosPrefs logs "tally=&lt;value&gt;" (or "tally=none")
 */
public class MainActivity extends Activity {
    private static final String TAG = "AcosPrefs";
    private static final String PREFS = "refapp_lookup_tally";
    private static final String KEY = "tally";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Log.i(TAG, "onCreate");
        setContentView(R.layout.main);
        SharedPreferences prefs = getSharedPreferences(PREFS, MODE_PRIVATE);
        String tally = prefs.getString(KEY, null);
        TextView view = (TextView) findViewById(R.id.tally);
        if (tally == null || tally.isEmpty()) {
            view.setText("Tally: none");
            Log.i(TAG, "tally=none");
        } else {
            view.setText("Tally: " + tally);
            Log.i(TAG, "tally=" + tally);
        }
    }
}
