package dev.acos.fixtures.feedbacklab;

import android.app.Activity;
import android.os.Bundle;
import android.util.Log;
import android.widget.TextView;

public class DetailActivity extends Activity {
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        String row = getIntent().getStringExtra("row");
        Log.i("FbLab", "detail_opened row=" + row);
        TextView text = new TextView(this);
        text.setText("Detail " + row);
        text.setTextSize(24);
        setContentView(text);
    }
}
