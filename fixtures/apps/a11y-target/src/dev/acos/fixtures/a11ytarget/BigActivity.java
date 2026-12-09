package dev.acos.fixtures.a11ytarget;

import android.app.Activity;
import android.os.Bundle;
import android.util.Log;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

/**
 * A screen with 600 labelled rows: a text search over it returns one node list
 * far above the 64 KiB a single binder reply carries inline, so the reply
 * crosses the process boundary through the slice's own continuation binder.
 */
public class BigActivity extends Activity {
    int rowCount() {
        return 600;
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        ScrollView scroll = new ScrollView(this);
        LinearLayout column = new LinearLayout(this);
        column.setOrientation(LinearLayout.VERTICAL);
        int count = rowCount();
        for (int i = 0; i < count; i++) {
            TextView row = new TextView(this);
            row.setText(String.format("row-%04d the quick brown fox jumps over the lazy dog", i));
            row.setContentDescription(String.format("row description %04d", i));
            column.addView(row);
        }
        scroll.addView(column);
        setContentView(scroll);
        Log.i("AcosA11yTarget", "big_created rows=" + count);
    }
}
