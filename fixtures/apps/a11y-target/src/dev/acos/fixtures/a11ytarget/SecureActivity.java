package dev.acos.fixtures.a11ytarget;

import android.app.Activity;
import android.os.Bundle;
import android.util.Log;
import android.view.WindowManager;

/** A FLAG_SECURE window: a screenshot of it must be refused, not blank. */
public class SecureActivity extends Activity {
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        getWindow().setFlags(WindowManager.LayoutParams.FLAG_SECURE,
                WindowManager.LayoutParams.FLAG_SECURE);
        setContentView(R.layout.secure);
        Log.i("AcosA11yTarget", "secure_created");
    }
}
