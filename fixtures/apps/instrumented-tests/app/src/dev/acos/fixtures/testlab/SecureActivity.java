package dev.acos.fixtures.testlab;

import android.app.Activity;
import android.os.Bundle;
import android.view.WindowManager;

/** An activity whose window sets FLAG_SECURE. */
public final class SecureActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_SECURE);
        setContentView(R.layout.main);
    }
}
