package dev.acos.fixtures.finishstart;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.util.Log;
import android.view.View;

public class AffinityActivity extends Activity {
    private static final String TAG = "AcosFinishStart";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Log.i(TAG, "Affinity.onCreate");
        setContentView(R.layout.affinity);
        findViewById(R.id.affinity_next).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                Log.i(TAG, "Affinity.next");
                startActivity(new Intent(AffinityActivity.this, AffinityChildActivity.class));
            }
        });
    }

    @Override
    protected void onStart() {
        super.onStart();
        Log.i(TAG, "Affinity.onStart");
    }

    @Override
    protected void onResume() {
        super.onResume();
        Log.i(TAG, "Affinity.onResume");
    }

    @Override
    protected void onPause() {
        super.onPause();
        Log.i(TAG, "Affinity.onPause");
    }

    @Override
    protected void onStop() {
        super.onStop();
        Log.i(TAG, "Affinity.onStop");
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        Log.i(TAG, "Affinity.onDestroy");
    }
}
