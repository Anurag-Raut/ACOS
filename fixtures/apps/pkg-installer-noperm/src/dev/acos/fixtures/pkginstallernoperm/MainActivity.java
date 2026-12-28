package dev.acos.fixtures.pkginstallernoperm;

import android.app.Activity;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageInstaller;
import android.os.Bundle;
import android.util.Log;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.TextView;

import java.io.InputStream;
import java.io.OutputStream;

public class MainActivity extends Activity {
    private static final String TAG = "PkgNoPerm";
    private static final String ACTION_RESULT =
            "dev.acos.fixtures.pkginstallernoperm.RESULT";

    private TextView statusView;
    private String lastResult = "READY";

    private final BroadcastReceiver receiver = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            int status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, -999);
            int legacy = intent.getIntExtra("android.content.pm.extra.LEGACY_STATUS", -999);
            String msg = intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE);
            Log.i(TAG, "RESULT status=" + status + " legacy=" + legacy + " msg=" + msg);
            if (status == PackageInstaller.STATUS_PENDING_USER_ACTION) {
                lastResult = "PENDING_USER_ACTION";
                refresh();
                Intent confirm = intent.getParcelableExtra(Intent.EXTRA_INTENT, Intent.class);
                if (confirm != null) {
                    confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                    startActivity(confirm);
                }
                return;
            }
            lastResult = "STATUS=" + status + " legacy=" + legacy + " msg=" + msg;
            refresh();
        }
    };

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setPadding(24, 48, 24, 24);

        statusView = new TextView(this);
        statusView.setTextSize(15f);
        root.addView(statusView);

        Button checkBtn = new Button(this);
        checkBtn.setText("Check CanInstall");
        checkBtn.setOnClickListener(v -> {
            try {
                boolean can = getPackageManager().canRequestPackageInstalls();
                lastResult = "CAN_INSTALL=" + can;
            } catch (Throwable t) {
                lastResult = "CAN_INSTALL_EXC=" + t.getClass().getSimpleName() + ":" + t.getMessage();
            }
            Log.i(TAG, lastResult);
            refresh();
        });
        root.addView(checkBtn);

        Button instBtn = new Button(this);
        instBtn.setText("Try Install");
        instBtn.setOnClickListener(v -> tryInstall());
        root.addView(instBtn);

        Button uninstBtn = new Button(this);
        uninstBtn.setText("Try Uninstall");
        uninstBtn.setOnClickListener(v -> tryUninstall());
        root.addView(uninstBtn);

        setContentView(root);
        registerReceiver(receiver, new IntentFilter(ACTION_RESULT), Context.RECEIVER_EXPORTED);
        refresh();
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        try {
            unregisterReceiver(receiver);
        } catch (Throwable ignored) {
        }
    }

    private void tryInstall() {
        try {
            PackageInstaller pi = getPackageManager().getPackageInstaller();
            PackageInstaller.SessionParams params = new PackageInstaller.SessionParams(
                    PackageInstaller.SessionParams.MODE_FULL_INSTALL);
            int sid = pi.createSession(params);
            try (PackageInstaller.Session s = pi.openSession(sid)) {
                try (InputStream in = getAssets().open("pkg-target-v1.apk");
                     OutputStream out = s.openWrite("base.apk", 0, -1)) {
                    byte[] buf = new byte[16384];
                    int n;
                    while ((n = in.read(buf)) > 0) {
                        out.write(buf, 0, n);
                    }
                    s.fsync(out);
                }
                Intent intent = new Intent(ACTION_RESULT);
                intent.setPackage(getPackageName());
                PendingIntent pending = PendingIntent.getBroadcast(
                        this,
                        1,
                        intent,
                        PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_MUTABLE);
                s.commit(pending.getIntentSender());
            }
            lastResult = "COMMITTED";
        } catch (Throwable t) {
            lastResult = "EXC:" + t.getClass().getSimpleName() + ":" + t.getMessage();
        }
        Log.i(TAG, lastResult);
        refresh();
    }

    private void tryUninstall() {
        try {
            PackageInstaller pi = getPackageManager().getPackageInstaller();
            Intent intent = new Intent(ACTION_RESULT);
            intent.setPackage(getPackageName());
            PendingIntent pending = PendingIntent.getBroadcast(
                    this,
                    2,
                    intent,
                    PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_MUTABLE);
            pi.uninstall("dev.acos.fixtures.pkgtarget", pending.getIntentSender());
            lastResult = "UNINSTALL_REQUESTED";
        } catch (Throwable t) {
            lastResult = "UNINSTALL_EXC:" + t.getClass().getSimpleName();
        }
        Log.i(TAG, lastResult);
        refresh();
    }

    private void refresh() {
        runOnUiThread(() -> statusView.setText("NOPERM: " + lastResult));
    }
}
