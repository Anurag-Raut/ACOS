package dev.acos.fixtures.finishstart;

import android.app.Activity;
import android.os.Bundle;
import android.util.Log;

/** ROT8b fixture: the Activity the handoff lands on. */
public class HomeActivity extends Activity {
    private static final String TAG = "AcosFinishStart";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Log.i(TAG, "Home.onCreate");
        setContentView(R.layout.home);
    }

    @Override
    protected void onStart() {
        super.onStart();
        Log.i(TAG, "Home.onStart");
    }

    @Override
    protected void onResume() {
        super.onResume();
        Log.i(TAG, "Home.onResume");
    }

    @Override
    protected void onPause() {
        super.onPause();
        Log.i(TAG, "Home.onPause");
    }

    @Override
    protected void onStop() {
        super.onStop();
        Log.i(TAG, "Home.onStop");
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        Log.i(TAG, "Home.onDestroy");
    }
}
