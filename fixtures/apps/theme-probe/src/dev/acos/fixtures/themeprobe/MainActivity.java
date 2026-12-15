package dev.acos.fixtures.themeprobe;

import android.app.Activity;
import android.app.UiModeManager;
import android.content.Context;
import android.content.res.Configuration;
import android.graphics.Color;
import android.os.Bundle;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

public class MainActivity extends Activity {
    private static final String TAG = "AcosTheme";
    private static final String KEY_COUNT = "count";

    private TextView label;
    private TextView countView;
    private int count = 0;

    private boolean isNight() {
        return (getResources().getConfiguration().uiMode
                & Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES;
    }

    private String bgHex() {
        int color = getResources().getColor(R.color.bg, getTheme());
        return String.format("%08x", color | 0xFF000000);
    }

    private void updateLabel() {
        UiModeManager um = (UiModeManager) getSystemService(Context.UI_MODE_SERVICE);
        int mode = um == null ? -1 : um.getNightMode();
        label.setText("night=" + isNight() + " mode=" + mode + " bg=" + bgHex());
        countView.setText(String.valueOf(count));
        Log.i(TAG, "label night=" + isNight() + " mode=" + mode + " bg=" + bgHex());
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        label = (TextView) findViewById(R.id.label);
        countView = (TextView) findViewById(R.id.count);
        if (savedInstanceState != null) {
            count = savedInstanceState.getInt(KEY_COUNT, 0);
        }
        updateLabel();
        Log.i(TAG, "onCreate count=" + count + " night=" + isNight());
        ((Button) findViewById(R.id.inc)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                count++;
                countView.setText(String.valueOf(count));
                Log.i(TAG, "increment value=" + count);
            }
        });
    }

    @Override
    public void onConfigurationChanged(Configuration newConfig) {
        super.onConfigurationChanged(newConfig);
        Log.i(TAG, "onConfigurationChanged night=" + isNight());
    }

    @Override
    protected void onSaveInstanceState(Bundle outState) {
        super.onSaveInstanceState(outState);
        outState.putInt(KEY_COUNT, count);
        Log.i(TAG, "onSaveInstanceState count=" + count);
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        Log.i(TAG, "onDestroy");
    }
}
