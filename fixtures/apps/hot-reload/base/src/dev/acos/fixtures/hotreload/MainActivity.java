package dev.acos.fixtures.hotreload;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.widget.TextView;

/** Shows a static field, a saved instance state and a preference beside the reloaded text. */
public class MainActivity extends Activity {
    /** Lives as long as the process. */
    private static int sTaps;
    private static final Greeter GREETER = new Greeter("reader");

    private int savedTaps;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        setContentView(R.layout.main);
        if (state != null) savedTaps = state.getInt("taps");
        findViewById(R.id.tap).setOnClickListener(v -> {
            sTaps++;
            savedTaps++;
            getPreferences(MODE_PRIVATE).edit().putInt("taps", sTaps).commit();
            show();
        });
        findViewById(R.id.details).setOnClickListener(
                v -> startActivity(new Intent(this, DetailActivity.class)));
        show();
    }

    @Override
    protected void onSaveInstanceState(Bundle state) {
        super.onSaveInstanceState(state);
        state.putInt("taps", savedTaps);
    }

    private void show() {
        ((TextView) findViewById(R.id.greeting)).setText(GREETER.greeting());
        ((TextView) findViewById(R.id.taps)).setText("Static taps: " + sTaps);
        ((TextView) findViewById(R.id.saved)).setText("Saved taps: " + savedTaps
                + ", stored taps: " + getPreferences(MODE_PRIVATE).getInt("taps", 0));
    }
}
