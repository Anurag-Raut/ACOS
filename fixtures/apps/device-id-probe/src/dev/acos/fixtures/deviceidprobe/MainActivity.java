package dev.acos.fixtures.deviceidprobe;

import android.app.Activity;
import android.os.Build;
import android.os.Bundle;
import android.util.Log;
import android.widget.TextView;

public class MainActivity extends Activity {
    private static final String TAG = "AcosDeviceIdProbe";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        TextView status = (TextView) findViewById(R.id.serial_status);
        try {
            String serial = Build.getSerial();
            Log.i(TAG, "ACOSPROBE serial=" + serial);
            status.setText("serial=" + serial);
        } catch (Throwable t) {
            Log.i(TAG, "ACOSPROBE serial-error=" + t.getClass().getName());
            status.setText("serial-error=" + t.getClass().getSimpleName());
        }
    }
}
