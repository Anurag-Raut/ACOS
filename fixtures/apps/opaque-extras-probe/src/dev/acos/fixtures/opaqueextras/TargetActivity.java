package dev.acos.fixtures.opaqueextras;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.util.Log;
import android.widget.TextView;

/** Reports the extras that {@code getIntent()} and {@code onNewIntent} deliver. */
public class TargetActivity extends Activity {
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.target);
        show("getIntent", getIntent());
        findViewById(R.id.again).setOnClickListener(view -> startActivity(
                Extras.put(new Intent(this, TargetActivity.class), "again")));
        findViewById(R.id.finish).setOnClickListener(view -> {
            setResult(RESULT_OK, Extras.put(new Intent(), "result"));
            finish();
        });
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        show("onNewIntent", intent);
    }

    private void show(String source, Intent intent) {
        String line = Extras.describe(intent);
        Log.i(Extras.TAG, source + " " + line);
        ((TextView) findViewById(R.id.received)).setText(line);
    }
}
