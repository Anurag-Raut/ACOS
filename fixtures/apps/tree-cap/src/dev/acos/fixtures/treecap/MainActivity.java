package dev.acos.fixtures.treecap;

import android.app.Activity;
import android.os.Bundle;
import android.view.View;
import android.widget.LinearLayout;

public class MainActivity extends Activity {
    private static final int NON_TEXT_VIEWS = 120;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        LinearLayout root = (LinearLayout) findViewById(R.id.root);
        for (int i = 0; i < NON_TEXT_VIEWS; i++) {
            View empty = new View(this);
            empty.setLayoutParams(new LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT, 2));
            root.addView(empty, i);
        }
    }
}
