package dev.acos.fixtures.finishstart;

import android.app.Activity;
import android.os.Bundle;
import android.util.Log;
import android.view.View;

public class CoveredActivity extends Activity {
    private static final String TAG = "AcosFinishStart";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Log.i(TAG, "Covered.onCreate");
        setContentView(R.layout.covered);
    }

    @Override
    protected void onStart() {
        super.onStart();
        Log.i(TAG, "Covered.onStart");
    }

    @Override
    protected void onResume() {
        super.onResume();
        Log.i(TAG, "Covered.onResume");
    }

    @Override
    protected void onPause() {
        super.onPause();
        Log.i(TAG, "Covered.onPause");
    }

    @Override
    protected void onStop() {
        super.onStop();
        Log.i(TAG, "Covered.onStop");
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        Log.i(TAG, "Covered.onDestroy");
    }
}
