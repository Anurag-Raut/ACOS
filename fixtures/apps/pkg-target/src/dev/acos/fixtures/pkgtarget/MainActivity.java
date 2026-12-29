package dev.acos.fixtures.pkgtarget;

import android.app.Activity;
import android.content.pm.PackageInfo;
import android.os.Bundle;
import android.util.Log;
import android.widget.LinearLayout;
import android.widget.TextView;

public class MainActivity extends Activity {
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        String ver = "unknown";
        long code = -1;
        String installer = "null";
        String splits = "none";
        try {
            PackageInfo pi = getPackageManager().getPackageInfo(getPackageName(), 0);
            ver = String.valueOf(pi.versionName);
            code = pi.getLongVersionCode();
            installer = String.valueOf(getPackageManager().getInstallerPackageName(getPackageName()));
            if (pi.splitNames != null && pi.splitNames.length > 0) {
                StringBuilder sb = new StringBuilder();
                for (int i = 0; i < pi.splitNames.length; i++) {
                    if (i > 0) sb.append(",");
                    sb.append(pi.splitNames[i]);
                }
                splits = sb.toString();
            }
        } catch (Throwable t) {
            ver = "err:" + t.getMessage();
        }
        String extraStr = "no-split-res";
        int id = getResources().getIdentifier("split_marker", "string", getPackageName());
        if (id != 0) {
            try {
                extraStr = getResources().getString(id);
            } catch (Throwable t) {
                extraStr = "res-err";
            }
        }
        String summary = "PKGTARGET pkg=" + getPackageName()
                + " code=" + code
                + " ver=" + ver
                + " installer=" + installer
                + " splits=" + splits
                + " marker=" + extraStr;
        Log.i("PkgTarget", summary);

        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setPadding(32, 64, 32, 32);
        TextView tv = new TextView(this);
        tv.setText(summary);
        tv.setTextSize(18f);
        root.addView(tv);
        setContentView(root);
    }
}
