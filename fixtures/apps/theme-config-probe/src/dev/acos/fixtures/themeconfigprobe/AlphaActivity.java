package dev.acos.fixtures.themeconfigprobe;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

public class AlphaActivity extends Activity {
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        int color = MainActivity.resolveThemeColor(this);
        ((View) findViewById(R.id.root)).setBackgroundColor(color);
        ((TextView) findViewById(R.id.label))
                .setText("theme-activity=alpha color=" + MainActivity.themeHex(color));
        ((TextView) findViewById(R.id.count)).setText("");
        Button next = (Button) findViewById(R.id.inc);
        next.setText("Beta");
        next.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                startActivity(new Intent(AlphaActivity.this, BetaActivity.class));
            }
        });
        Log.i(MainActivity.TAG, "themeOverride activity=alpha color="
                + MainActivity.themeHex(color));
    }
}
