package dev.acos.fixtures.finishstart;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

/**
 * ROT8b fixture: the "logout / splash handoff" shape. Tapping Go runs
 * finish() and startActivity(HomeActivity) in the same click handler, so the
 * Splash Activity is destroyed while Home's launch is still queued. Lifecycle
 * is logged under tag "AcosFinishStart", prefixed "Splash.".
 */
public class SplashActivity extends Activity {
    private static final String TAG = "AcosFinishStart";
    private int counter;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Log.i(TAG, "Splash.onCreate");
        setContentView(R.layout.splash);
        ((Button) findViewById(R.id.go)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                Log.i(TAG, "Splash.go");
                finish();
                startActivity(new Intent(SplashActivity.this, HomeActivity.class));
            }
        });
        ((Button) findViewById(R.id.upgrade)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                Log.i(TAG, "Splash.upgrade");
                startActivity(new Intent(SplashActivity.this, UpgradeActivity.class)
                        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TASK));
            }
        });
        ((Button) findViewById(R.id.stack)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                Log.i(TAG, "Splash.stack");
                startActivity(new Intent(SplashActivity.this, UpgradeActivity.class));
            }
        });
        ((Button) findViewById(R.id.cover)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                counter++;
                ((TextView) findViewById(R.id.counter)).setText("counter=" + counter);
                Log.i(TAG, "Splash.cover counter=" + counter);
                startActivity(new Intent(SplashActivity.this, CoveredActivity.class));
            }
        });
        ((Button) findViewById(R.id.result)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                Log.i(TAG, "Splash.result");
                startActivityForResult(new Intent(SplashActivity.this, ResultActivity.class), 5);
            }
        });
        ((Button) findViewById(R.id.affinity)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                Log.i(TAG, "Splash.affinity");
                startActivity(new Intent(SplashActivity.this, AffinityActivity.class));
            }
        });
    }

    @Override
    protected void onStart() {
        super.onStart();
        Log.i(TAG, "Splash.onStart");
    }

    @Override
    protected void onRestart() {
        super.onRestart();
        Log.i(TAG, "Splash.onRestart");
    }

    @Override
    protected void onResume() {
        super.onResume();
        Log.i(TAG, "Splash.onResume");
        Log.i(TAG, "Splash.resume counter=" + counter);
    }

    @Override
    protected void onPause() {
        super.onPause();
        Log.i(TAG, "Splash.onPause");
    }

    @Override
    protected void onStop() {
        super.onStop();
        Log.i(TAG, "Splash.onStop");
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        Log.i(TAG, "Splash.onDestroy");
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        String extra = data != null && data.hasExtra("result")
                ? " result=" + data.getStringExtra("result") : "";
        Log.i(TAG, "Splash.onActivityResult " + requestCode + " " + resultCode + extra);
        if (requestCode == 5) {
            startActivity(new Intent(SplashActivity.this, HomeActivity.class));
        }
    }
}
