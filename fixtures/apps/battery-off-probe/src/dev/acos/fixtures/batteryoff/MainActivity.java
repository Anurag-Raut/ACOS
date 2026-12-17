package dev.acos.fixtures.batteryoff;

import android.app.Activity;
import android.content.Intent;
import android.content.IntentFilter;
import android.os.BatteryManager;
import android.os.Bundle;
import android.view.ViewGroup;
import android.widget.LinearLayout;
import android.widget.TextView;

public class MainActivity extends Activity {
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        TextView status = new TextView(this);
        status.setId(R.id.status);
        root.addView(status, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        TextView report = new TextView(this);
        report.setId(R.id.report);
        root.addView(report, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        setContentView(root);
        BatteryManager bm = getSystemService(BatteryManager.class);
        int cap = bm != null ? bm.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY) : -7;
        long charge = bm != null ? bm.getLongProperty(BatteryManager.BATTERY_PROPERTY_CHARGE_COUNTER) : -7L;
        int statusProp = bm != null ? bm.getIntProperty(BatteryManager.BATTERY_PROPERTY_STATUS) : -7;
        Intent sticky = registerReceiver(null, new IntentFilter(Intent.ACTION_BATTERY_CHANGED));
        String stickyText = sticky == null ? "null"
                : "present present=" + sticky.getBooleanExtra(BatteryManager.EXTRA_PRESENT, true);
        report.setText("battery int=" + cap + " long=" + charge
                + " status=" + statusProp + " sticky=" + stickyText);
        status.setText("done");
    }
}
