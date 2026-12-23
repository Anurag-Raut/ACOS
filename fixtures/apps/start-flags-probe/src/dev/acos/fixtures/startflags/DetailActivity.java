package dev.acos.fixtures.startflags;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.util.Log;
import android.widget.TextView;

public class DetailActivity extends Activity {
    private static final String TAG = "AcosStartFlags";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.detail);
        Intent intent = getIntent();
        String line = "ACOSPROBE detail flags=0x" + Integer.toHexString(intent.getFlags())
                + " data=" + intent.getDataString();
        Log.i(TAG, line);
        ((TextView) findViewById(R.id.detail_status)).setText(line);
    }
}
