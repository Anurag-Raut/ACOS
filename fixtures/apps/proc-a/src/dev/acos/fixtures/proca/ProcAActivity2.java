package dev.acos.fixtures.proca;

import android.app.Activity;
import android.os.Bundle;
import android.util.Log;
import android.view.View;
import android.widget.Button;

/** Second activity of the primary process (W-CALLS saved-state relaunch). */
public class ProcAActivity2 extends Activity {
    private static final String TAG = "AcosProcA2";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.activity_a2);
        Log.i(TAG, "ACOSPROBE a2 created");
        ((Button) findViewById(R.id.finish_a2)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                Log.i(TAG, "ACOSPROBE a2 finish");
                finish();
            }
        });
    }
}
