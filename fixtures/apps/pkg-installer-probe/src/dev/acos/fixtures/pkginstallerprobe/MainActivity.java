package dev.acos.fixtures.pkginstallerprobe;

import android.app.Activity;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.InstallSourceInfo;
import android.content.pm.PackageInfo;
import android.content.pm.PackageInstaller;
import android.net.Uri;
import android.os.Bundle;
import android.util.Log;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

import java.io.InputStream;
import java.io.OutputStream;

public class MainActivity extends Activity {
    private static final String TAG = "PkgProbe";
    private static final String TARGET_PKG = "dev.acos.fixtures.pkgtarget";
    private static final String ACTION_INSTALL_RESULT =
            "dev.acos.fixtures.pkginstallerprobe.INSTALL_RESULT";
    private static final String ACTION_UNINSTALL_RESULT =
            "dev.acos.fixtures.pkginstallerprobe.UNINSTALL_RESULT";

    private TextView statusView;
    private String lastResult = "READY";
    private String lastBroadcast = "NONE";
    private String lastCallback = "NONE";
    private int requestSeq = 100;

    private final PackageInstaller.SessionCallback sessionCallback =
            new PackageInstaller.SessionCallback() {
                @Override
                public void onCreated(int sessionId) {
                    lastCallback = "created:" + sessionId;
                    refresh();
                }

                @Override
                public void onBadgingChanged(int sessionId) {
                    lastCallback = "badging:" + sessionId;
                    refresh();
                }

                @Override
                public void onActiveChanged(int sessionId, boolean active) {
                    lastCallback = "active:" + sessionId + ":" + active;
                    refresh();
                }

                @Override
                public void onProgressChanged(int sessionId, float progress) {
                    lastCallback = "progress:" + sessionId + ":" + Math.round(progress * 100);
                    refresh();
                }

                @Override
                public void onFinished(int sessionId, boolean success) {
                    lastCallback = "finished:" + sessionId + ":" + success;
                    Log.i(TAG, "CALLBACK " + lastCallback);
                    refresh();
                }
            };

    private final BroadcastReceiver resultReceiver = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            String action = intent.getAction();
            int status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, -999);
            int legacy = intent.getIntExtra("android.content.pm.extra.LEGACY_STATUS", -999);
            String msg = intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE);
            String pkg = intent.getStringExtra(PackageInstaller.EXTRA_PACKAGE_NAME);
            int sid = intent.getIntExtra(PackageInstaller.EXTRA_SESSION_ID, -1);
            Log.i(TAG, "RESULT action=" + action + " status=" + status + " legacy=" + legacy
                    + " sid=" + sid + " pkg=" + pkg + " msg=" + msg);
            if (status == PackageInstaller.STATUS_PENDING_USER_ACTION) {
                lastResult = "PENDING_USER_ACTION sid=" + sid;
                refresh();
                Intent confirm = intent.getParcelableExtra(Intent.EXTRA_INTENT, Intent.class);
                if (confirm != null) {
                    confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                    startActivity(confirm);
                }
                return;
            }
            String kind = ACTION_UNINSTALL_RESULT.equals(action) ? "UNINSTALL" : "INSTALL";
            lastResult = kind + "_STATUS=" + status + " legacy=" + legacy + " pkg=" + pkg;
            refresh();
        }
    };

    private final BroadcastReceiver pkgReceiver = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            String action = intent.getAction();
            String data = intent.getDataString();
            boolean replacing = intent.getBooleanExtra(Intent.EXTRA_REPLACING, false);
            lastBroadcast = action + " data=" + data + " replacing=" + replacing;
            Log.i(TAG, "BROADCAST " + lastBroadcast);
            refresh();
        }
    };

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        ScrollView scroll = new ScrollView(this);
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setPadding(24, 48, 24, 24);

        statusView = new TextView(this);
        statusView.setTextSize(14f);
        root.addView(statusView);

        addButton(root, "Install v1", () -> installAssets(new String[]{"pkg-target-v1.apk"}));
        addButton(root, "Start Target", this::startTarget);
        addButton(root, "Update v2", () -> installAssets(new String[]{"pkg-target-v2.apk"}));
        addButton(root, "Install Split", () -> installAssets(new String[]{
                "pkg-target-split-base.apk", "pkg-target-split-feat.apk"
        }));
        addButton(root, "Uninstall", this::uninstallTarget);
        addButton(root, "Install Bad Sig", () -> installAssets(new String[]{"pkg-target-tampered.apk"}));
        addButton(root, "Install Wrong Key", () -> installAssets(new String[]{"pkg-target-badkey.apk"}));
        addButton(root, "Abandon Session", this::abandonDemo);
        addButton(root, "Install ActionView", this::installViaActionView);
        addButton(root, "Check State", this::checkState);

        scroll.addView(root);
        setContentView(scroll);

        getPackageManager().getPackageInstaller().registerSessionCallback(sessionCallback);

        IntentFilter resultFilter = new IntentFilter();
        resultFilter.addAction(ACTION_INSTALL_RESULT);
        resultFilter.addAction(ACTION_UNINSTALL_RESULT);
        registerReceiver(resultReceiver, resultFilter, Context.RECEIVER_EXPORTED);

        IntentFilter pkgFilter = new IntentFilter();
        pkgFilter.addAction(Intent.ACTION_PACKAGE_ADDED);
        pkgFilter.addAction(Intent.ACTION_PACKAGE_REPLACED);
        pkgFilter.addAction(Intent.ACTION_PACKAGE_REMOVED);
        pkgFilter.addDataScheme("package");
        registerReceiver(pkgReceiver, pkgFilter, Context.RECEIVER_EXPORTED);

        refresh();
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        try {
            getPackageManager().getPackageInstaller().unregisterSessionCallback(sessionCallback);
        } catch (Throwable ignored) {
        }
        try {
            unregisterReceiver(resultReceiver);
        } catch (Throwable ignored) {
        }
        try {
            unregisterReceiver(pkgReceiver);
        } catch (Throwable ignored) {
        }
    }

    private void addButton(LinearLayout parent, String label, Runnable action) {
        Button b = new Button(this);
        b.setText(label);
        b.setOnClickListener(v -> {
            try {
                action.run();
            } catch (Throwable t) {
                lastResult = "EXC:" + t.getClass().getSimpleName() + ":" + t.getMessage();
                Log.e(TAG, "action " + label + " threw", t);
                refresh();
            }
        });
        parent.addView(b);
    }

    private void installAssets(String[] assets) {
        PackageInstaller pi = getPackageManager().getPackageInstaller();
        PackageInstaller.SessionParams params = new PackageInstaller.SessionParams(
                PackageInstaller.SessionParams.MODE_FULL_INSTALL);
        try {
            int sid = pi.createSession(params);
            pi.updateSessionAppLabel(sid, "PkgTarget");
            try (PackageInstaller.Session session = pi.openSession(sid)) {
                for (int i = 0; i < assets.length; i++) {
                    String asset = assets[i];
                    String stageName = i == 0 ? "base.apk" : "split_" + i + ".apk";
                    try (InputStream in = getAssets().open(asset);
                         OutputStream out = session.openWrite(stageName, 0, -1)) {
                        byte[] buf = new byte[16384];
                        int n;
                        while ((n = in.read(buf)) > 0) {
                            out.write(buf, 0, n);
                        }
                        session.fsync(out);
                    }
                    session.setStagingProgress((float) (i + 1) / (float) assets.length);
                }
                Intent intent = new Intent(ACTION_INSTALL_RESULT);
                intent.setPackage(getPackageName());
                PendingIntent pending = PendingIntent.getBroadcast(
                        this,
                        requestSeq++,
                        intent,
                        PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_MUTABLE);
                session.commit(pending.getIntentSender());
                lastResult = "COMMITTED sid=" + sid;
                refresh();
            }
        } catch (Throwable t) {
            lastResult = "EXC:" + t.getClass().getSimpleName() + ":" + t.getMessage();
            Log.e(TAG, "installAssets failed", t);
            refresh();
        }
    }

    private void startTarget() {
        Intent launch = getPackageManager().getLaunchIntentForPackage(TARGET_PKG);
        if (launch == null) {
            lastResult = "START_TARGET:NOT_FOUND";
            refresh();
            return;
        }
        startActivity(launch);
        lastResult = "STARTED_TARGET";
        refresh();
    }

    private void uninstallTarget() {
        PackageInstaller pi = getPackageManager().getPackageInstaller();
        Intent intent = new Intent(ACTION_UNINSTALL_RESULT);
        intent.setPackage(getPackageName());
        PendingIntent pending = PendingIntent.getBroadcast(
                this,
                requestSeq++,
                intent,
                PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_MUTABLE);
        pi.uninstall(TARGET_PKG, pending.getIntentSender());
        lastResult = "UNINSTALL_REQUESTED";
        refresh();
    }

    private void abandonDemo() {
        try {
            PackageInstaller pi = getPackageManager().getPackageInstaller();
            PackageInstaller.SessionParams params = new PackageInstaller.SessionParams(
                    PackageInstaller.SessionParams.MODE_FULL_INSTALL);
            int sid = pi.createSession(params);
            try (PackageInstaller.Session session = pi.openSession(sid)) {
                try (OutputStream out = session.openWrite("base.apk", 0, 16)) {
                    out.write(new byte[16]);
                    session.fsync(out);
                }
                session.abandon();
            }
            PackageInstaller.SessionInfo after = pi.getSessionInfo(sid);
            lastResult = "ABANDONED sid=" + sid + " infoNull=" + (after == null);
            Log.i(TAG, lastResult);
            refresh();
        } catch (Throwable t) {
            lastResult = "EXC:" + t.getClass().getSimpleName() + ":" + t.getMessage();
            refresh();
        }
    }

    private void installViaActionView() {
        Uri uri = Uri.parse("content://" + ApkProvider.AUTHORITY + "/v1.apk");
        Intent intent = new Intent(Intent.ACTION_VIEW);
        intent.setDataAndType(uri, "application/vnd.android.package-archive");
        intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
        startActivity(intent);
        lastResult = "ACTION_VIEW_SENT";
        refresh();
    }

    private void checkState() {
        boolean canInstall = getPackageManager().canRequestPackageInstalls();
        String targetInfo = "ABSENT";
        try {
            PackageInfo pi = getPackageManager().getPackageInfo(TARGET_PKG, 0);
            InstallSourceInfo src = getPackageManager().getInstallSourceInfo(TARGET_PKG);
            targetInfo = "INSTALLED code=" + pi.getLongVersionCode()
                    + " ver=" + pi.versionName
                    + " installer=" + src.getInstallingPackageName();
        } catch (Throwable ignored) {
        }
        lastResult = "STATE canInstall=" + canInstall + " target=" + targetInfo;
        Log.i(TAG, lastResult);
        refresh();
    }

    private void refresh() {
        String text = "RESULT: " + lastResult
                + "\nBCAST: " + lastBroadcast
                + "\nCB: " + lastCallback;
        runOnUiThread(() -> statusView.setText(text));
    }
}
