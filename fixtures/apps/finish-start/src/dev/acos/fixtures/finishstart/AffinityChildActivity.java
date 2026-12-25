package dev.acos.fixtures.finishstart;

import android.app.Activity;
import android.os.Bundle;
import android.util.Log;
import android.view.View;

public class AffinityChildActivity extends Activity {
    private static final String TAG = "AcosFinishStart";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Log.i(TAG, "AffinityChild.onCreate");
        setContentView(R.layout.affinity_child);
        findViewById(R.id.finish_affinity).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                Log.i(TAG, "AffinityChild.finishAffinity");
                finishAffinity();
            }
        });
    }

    @Override
    protected void onStart() {
        super.onStart();
        Log.i(TAG, "AffinityChild.onStart");
    }

    @Override
    protected void onResume() {
        super.onResume();
        Log.i(TAG, "AffinityChild.onResume");
    }

    @Override
    protected void onPause() {
        super.onPause();
        Log.i(TAG, "AffinityChild.onPause");
    }

    @Override
    protected void onStop() {
        super.onStop();
        Log.i(TAG, "AffinityChild.onStop");
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        Log.i(TAG, "AffinityChild.onDestroy");
    }
}
