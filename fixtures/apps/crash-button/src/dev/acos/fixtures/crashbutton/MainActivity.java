package dev.acos.fixtures.crashbutton;

import android.app.Activity;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.view.View;

public class MainActivity extends Activity {
    private static final String TAG = "AcosCrash";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        Log.i(TAG, "onCreate");
        findViewById(R.id.crash).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View view) {
                Log.e(TAG, "crash-button-tapped");
                new Handler(Looper.getMainLooper()).postDelayed(new Runnable() {
                    @Override
                    public void run() {
                        Log.e(TAG, "crash-throwing");
                        throw new IllegalStateException("ACOS_TEST_CRASH_BOOM");
                    }
                }, 600);
            }
        });
    }
}
