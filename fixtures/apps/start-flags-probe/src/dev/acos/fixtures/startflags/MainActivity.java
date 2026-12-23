package dev.acos.fixtures.startflags;

import android.app.Activity;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

public class MainActivity extends Activity {
    private static final String TAG = "AcosStartFlags";
    private static final int GRANT_FLAGS = 0x1 | 0x2 | 0x40 | 0x80;

    private TextView status;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        status = (TextView) findViewById(R.id.status);
        ((Button) findViewById(R.id.only_if_needed)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                Intent self = new Intent(MainActivity.this, MainActivity.class);
                boolean started = startActivityIfNeeded(self, -1);
                String line = "ACOSPROBE only-if-needed started=" + started;
                Log.i(TAG, line);
                status.setText(line);
            }
        });
        ((Button) findViewById(R.id.start_detail)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                Intent detail = new Intent(MainActivity.this, DetailActivity.class);
                detail.setData(Uri.parse("content://dev.acos.fixtures.startflags/doc"));
                detail.addFlags(GRANT_FLAGS);
                startActivity(detail);
            }
        });
    }
}
