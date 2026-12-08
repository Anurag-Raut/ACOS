package dev.acos.fixtures.a11ytarget;

import android.app.Activity;
import android.os.Bundle;
import android.util.Log;

/** A second window of the target: opening it yields a window-state event. */
public class SecondActivity extends Activity {
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.second);
        Log.i("AcosA11yTarget", "second_created");
    }
}
