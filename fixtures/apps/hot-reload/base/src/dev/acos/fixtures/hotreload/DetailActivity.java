package dev.acos.fixtures.hotreload;

import android.app.Activity;
import android.os.Bundle;
import android.widget.TextView;

/** A second screen, so that a reload has an activity below the visible one. */
public class DetailActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        TextView view = new TextView(this);
        view.setText("Details: " + new Greeter("detail reader").greeting());
        setContentView(view);
    }
}
