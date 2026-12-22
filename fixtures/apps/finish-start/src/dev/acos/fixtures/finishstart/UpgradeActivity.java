package dev.acos.fixtures.finishstart;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.util.Log;
import android.view.View;

/**
 * CW-6 fixture: an Activity whose predecessor is already destroyed when it
 * finishes. Splash starts it with NEW_TASK | CLEAR_TASK, which destroys Splash.
 * Done then runs finish() and starts Home in the same click. Nothing below this
 * Activity can be resumed, so its own stop and destroy must follow at once.
 *
 * CW-FIX: Next starts Home and then runs finish(), with a live Splash below when
 * Splash's Stack button started this Activity. Home stays in front.
 */
public class UpgradeActivity extends Activity {
    private static final String TAG = "AcosFinishStart";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Log.i(TAG, "Upgrade.onCreate");
        setContentView(R.layout.upgrade);
        findViewById(R.id.done).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                Log.i(TAG, "Upgrade.done");
                finish();
                startActivity(new Intent(UpgradeActivity.this, HomeActivity.class)
                        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TASK));
            }
        });
        findViewById(R.id.next).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                Log.i(TAG, "Upgrade.next");
                startActivity(new Intent(UpgradeActivity.this, HomeActivity.class));
                finish();
            }
        });
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        Log.i(TAG, "Upgrade.onDestroy");
    }
}
