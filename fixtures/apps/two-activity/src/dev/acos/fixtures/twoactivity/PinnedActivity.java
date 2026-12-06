package dev.acos.fixtures.twoactivity;

import android.app.Activity;
import android.os.Bundle;
import android.widget.TextView;

public class PinnedActivity extends Activity {
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        TextView text = new TextView(this);
        text.setText("pinned");
        setContentView(text);
    }
}
