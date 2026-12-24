package dev.acos.fixtures.finishstart;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.util.Log;
import android.view.View;

public class ResultActivity extends Activity {
    private static final String TAG = "AcosFinishStart";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Log.i(TAG, "Result.onCreate");
        setContentView(R.layout.result);
        findViewById(R.id.result_done).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                Log.i(TAG, "Result.finish");
                setResult(RESULT_OK, new Intent().putExtra("result", "42"));
                finish();
            }
        });
    }

    @Override
    protected void onStart() {
        super.onStart();
        Log.i(TAG, "Result.onStart");
    }

    @Override
    protected void onResume() {
        super.onResume();
        Log.i(TAG, "Result.onResume");
    }

    @Override
    protected void onPause() {
        super.onPause();
        Log.i(TAG, "Result.onPause");
    }

    @Override
    protected void onStop() {
        super.onStop();
        Log.i(TAG, "Result.onStop");
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        Log.i(TAG, "Result.onDestroy");
    }
}
