package dev.acos.fixtures.pkgstore;

import android.app.Activity;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageInstaller;
import android.icu.util.ULocale;
import android.os.Bundle;
import android.util.Log;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.TextView;

import java.io.InputStream;
import java.io.OutputStream;

public class MainActivity extends Activity {
    private static final String TAG = "PkgStore";
    private static final String TARGET_PKG = "dev.acos.fixtures.pkgtarget";
    private static final String ACTION_PREAPPROVAL_RESULT =
            "dev.acos.fixtures.pkgstore.PREAPPROVAL_RESULT";
    private static final String ACTION_COMMIT_RESULT =
            "dev.acos.fixtures.pkgstore.COMMIT_RESULT";

    private TextView statusView;
    private Button installButton;
    private PackageInstaller.Session activeSession;
    private int requestSeq = 200;

    private final BroadcastReceiver preapprovalReceiver = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            int status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, -999);
            int legacy = intent.getIntExtra("android.content.pm.extra.LEGACY_STATUS", -999);
            boolean preapproval = intent.getBooleanExtra(PackageInstaller.EXTRA_PRE_APPROVAL, false);
            Log.i(TAG, "PREAPPROVAL status=" + status + " legacy=" + legacy
                    + " preapproval=" + preapproval);
            if (status == PackageInstaller.STATUS_PENDING_USER_ACTION) {
                Intent confirm = intent.getParcelableExtra(Intent.EXTRA_INTENT, Intent.class);
                if (confirm != null) {
                    confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                    startActivity(confirm);
                    statusView.setText("STATUS: CONFIRMING");
                    return;
                }
            }
            if (status == PackageInstaller.STATUS_SUCCESS) {
                commitActiveSession();
                return;
            }
            abandonActiveSession();
            statusView.setText("STATUS: REJECTED status=" + status + " legacy=" + legacy);
        }
    };

    private final BroadcastReceiver commitReceiver = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            int status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, -999);
            int legacy = intent.getIntExtra("android.content.pm.extra.LEGACY_STATUS", -999);
            String pkg = intent.getStringExtra(PackageInstaller.EXTRA_PACKAGE_NAME);
            boolean preapproval = intent.getBooleanExtra(PackageInstaller.EXTRA_PRE_APPROVAL, false);
            Log.i(TAG, "COMMIT status=" + status + " legacy=" + legacy
                    + " pkg=" + pkg + " preapproval=" + preapproval);
            closeActiveSession();
            if (status == PackageInstaller.STATUS_SUCCESS) {
                statusView.setText("STATUS: INSTALLED pkg=" + pkg);
                installButton.setText("Installed");
                installButton.setEnabled(false);
            } else {
                statusView.setText("STATUS: FAILED status=" + status + " legacy=" + legacy);
            }
        }
    };

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setPadding(24, 48, 24, 24);

        TextView heading = new TextView(this);
        heading.setText("Pkg Store");
        heading.setTextSize(24f);
        root.addView(heading);

        TextView item = new TextView(this);
        item.setText("PkgTarget\nVersion 1.0");
        item.setTextSize(16f);
        item.setPadding(0, 32, 0, 16);
        root.addView(item);

        statusView = new TextView(this);
        statusView.setText("STATUS: READY");
        statusView.setTextSize(14f);
        statusView.setPadding(0, 0, 0, 16);
        root.addView(statusView);

        installButton = new Button(this);
        installButton.setText("Install");
        installButton.setOnClickListener(v -> startInstall());
        root.addView(installButton);

        setContentView(root);

        IntentFilter preapprovalFilter = new IntentFilter();
        preapprovalFilter.addAction(ACTION_PREAPPROVAL_RESULT);
        registerReceiver(preapprovalReceiver, preapprovalFilter, Context.RECEIVER_EXPORTED);

        IntentFilter commitFilter = new IntentFilter();
        commitFilter.addAction(ACTION_COMMIT_RESULT);
        registerReceiver(commitReceiver, commitFilter, Context.RECEIVER_EXPORTED);
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        closeActiveSession();
        try {
            unregisterReceiver(preapprovalReceiver);
        } catch (Throwable ignored) {
        }
        try {
            unregisterReceiver(commitReceiver);
        } catch (Throwable ignored) {
        }
    }

    private void startInstall() {
        try {
            PackageInstaller installer = getPackageManager().getPackageInstaller();
            PackageInstaller.SessionParams params = new PackageInstaller.SessionParams(
                    PackageInstaller.SessionParams.MODE_FULL_INSTALL);
            int sessionId = installer.createSession(params);
            installer.updateSessionAppLabel(sessionId, "PkgTarget");
            PackageInstaller.Session session = installer.openSession(sessionId);
            try (InputStream in = getAssets().open("pkg-target-v1.apk");
                 OutputStream out = session.openWrite("base.apk", 0, -1)) {
                byte[] buffer = new byte[16384];
                int count;
                while ((count = in.read(buffer)) > 0) {
                    out.write(buffer, 0, count);
                }
                session.fsync(out);
            }
            activeSession = session;
            Intent intent = new Intent(ACTION_PREAPPROVAL_RESULT);
            intent.setPackage(getPackageName());
            PendingIntent pending = PendingIntent.getBroadcast(
                    this,
                    requestSeq++,
                    intent,
                    PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_MUTABLE);
            PackageInstaller.PreapprovalDetails details =
                    new PackageInstaller.PreapprovalDetails.Builder()
                            .setLabel("PkgTarget")
                            .setLocale(ULocale.US)
                            .setPackageName(TARGET_PKG)
                            .build();
            session.requestUserPreapproval(details, pending.getIntentSender());
            statusView.setText("STATUS: PREAPPROVAL_REQUESTED sid=" + sessionId);
        } catch (Throwable t) {
            abandonActiveSession();
            Log.e(TAG, "startInstall failed", t);
            statusView.setText("STATUS: EXC " + t.getClass().getSimpleName() + ": " + t.getMessage());
        }
    }

    private void commitActiveSession() {
        if (activeSession == null) {
            statusView.setText("STATUS: NO_SESSION");
            return;
        }
        try {
            Intent intent = new Intent(ACTION_COMMIT_RESULT);
            intent.setPackage(getPackageName());
            PendingIntent pending = PendingIntent.getBroadcast(
                    this,
                    requestSeq++,
                    intent,
                    PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_MUTABLE);
            activeSession.commit(pending.getIntentSender());
            statusView.setText("STATUS: COMMITTING");
        } catch (Throwable t) {
            Log.e(TAG, "commit failed", t);
            statusView.setText("STATUS: EXC " + t.getClass().getSimpleName() + ": " + t.getMessage());
        }
    }

    private void abandonActiveSession() {
        if (activeSession != null) {
            try {
                activeSession.abandon();
            } catch (Throwable ignored) {
            }
        }
        closeActiveSession();
    }

    private void closeActiveSession() {
        if (activeSession != null) {
            try {
                activeSession.close();
            } catch (Throwable ignored) {
            }
            activeSession = null;
        }
    }
}
