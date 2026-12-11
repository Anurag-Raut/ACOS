package dev.acos.fixtures.gmsprobe;

import android.accounts.AccountManager;
import android.app.Activity;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.ServiceConnection;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.net.Uri;
import android.os.Bundle;
import android.os.IBinder;
import android.util.Log;
import android.widget.TextView;

import java.util.List;

/**
 * Google Play services "honest absent" probe: the framework calls Play Services client
 * libraries make on a device without GMS, one {@code name => result} line each (no GMS
 * jar involved). Results are {@code ok:<value>} or {@code THROW:<class>:<message>}.
 * The last block are controls on the probe's own service, receiver and package, which
 * must resolve: the "absent" answers are not an everything-is-null stub.
 */
public class MainActivity extends Activity {
    private static final String TAG = "AcosGmsProbe";
    private static final String GMS = "com.google.android.gms";
    private static final String OWN_ECHO = "dev.acos.fixtures.gmsprobe.ECHO";
    private static final String OWN_PING = "dev.acos.fixtures.gmsprobe.PING";
    private final StringBuilder out = new StringBuilder();
    private TextView report;

    interface Probe { String run() throws Throwable; }

    private void line(String text) {
        Log.i(TAG, text);
        out.append(text).append('\n');
    }

    private void probe(String name, Probe p) {
        String r;
        try { r = "ok:" + p.run(); }
        catch (Throwable t) { r = "THROW:" + t.getClass().getName() + ":" + t.getMessage(); }
        line(name + " => " + r);
    }

    private static String component(ResolveInfo ri) {
        if (ri == null) return "null";
        if (ri.serviceInfo != null) return "service:" + ri.serviceInfo.name;
        if (ri.activityInfo != null) return "activity:" + ri.activityInfo.name;
        return "other";
    }

    private static String components(List<ResolveInfo> list) {
        StringBuilder sb = new StringBuilder("[");
        for (ResolveInfo ri : list) sb.append(component(ri)).append(' ');
        return sb.append(']').toString();
    }

    private static boolean hasPackage(List<PackageInfo> list, String name) {
        for (PackageInfo pi : list) if (name.equals(pi.packageName)) return true;
        return false;
    }

    @Override protected void onCreate(Bundle b) {
        super.onCreate(b);
        setContentView(R.layout.main);
        report = (TextView) findViewById(R.id.report);
        if ("samebind".equals(getIntent().getStringExtra("mode"))) {
            new SameBindProbe(this, report).start();
            return;
        }
        if ("started".equals(getIntent().getStringExtra("mode"))) {
            new StartedProbe(this, report).startPlain();
            return;
        }
        if ("startedfg".equals(getIntent().getStringExtra("mode"))) {
            new StartedProbe(this, report).startForeground();
            return;
        }
        final PackageManager pm = getPackageManager();
        final Context c = this;
        final String own = getPackageName();

        // --- GMS / Play Store / GSF absent: what Android answers without them ---
        probe("pm.getPackageInfo(gms)", () -> String.valueOf(pm.getPackageInfo(GMS, 0)));
        probe("pm.getPackageInfo(gms,SIGNATURES)", () -> String.valueOf(pm.getPackageInfo(GMS, PackageManager.GET_SIGNATURES)));
        probe("pm.getPackageInfo(gms,SIGNING_CERTIFICATES)", () -> String.valueOf(pm.getPackageInfo(GMS, PackageManager.GET_SIGNING_CERTIFICATES)));
        probe("pm.getApplicationInfo(gms)", () -> String.valueOf(pm.getApplicationInfo(GMS, 0)));
        probe("pm.getPackageInfo(vending)", () -> String.valueOf(pm.getPackageInfo("com.android.vending", 0)));
        probe("pm.getPackageInfo(gsf)", () -> String.valueOf(pm.getPackageInfo("com.google.android.gsf", 0)));
        probe("pm.resolveService(c2dm.REGISTER@gms)", () -> String.valueOf(pm.resolveService(new Intent("com.google.android.c2dm.intent.REGISTER").setPackage(GMS), 0)));
        probe("pm.queryIntentServices(c2dm.REGISTER@gms)", () -> components(pm.queryIntentServices(new Intent("com.google.android.c2dm.intent.REGISTER").setPackage(GMS), 0)));
        probe("pm.queryBroadcastReceivers(iid.TOKEN_REQUEST@gms)", () -> components(pm.queryBroadcastReceivers(new Intent("com.google.iid.TOKEN_REQUEST").setPackage(GMS), 0)));
        probe("pm.checkSignatures(own, gms)", () -> String.valueOf(pm.checkSignatures(own, GMS)));
        probe("pm.checkPermission(c2dm.SEND, gms)", () -> String.valueOf(pm.checkPermission("com.google.android.c2dm.permission.SEND", GMS)));
        probe("pm.getInstalledPackages(0) has gms", () -> String.valueOf(hasPackage(pm.getInstalledPackages(0), GMS)));
        probe("pm.getInstalledPackages(0) has vending", () -> String.valueOf(hasPackage(pm.getInstalledPackages(0), "com.android.vending")));
        probe("pm.getInstalledPackages(0) has gsf", () -> String.valueOf(hasPackage(pm.getInstalledPackages(0), "com.google.android.gsf")));
        probe("pm.resolveContentProvider(gservices)", () -> String.valueOf(pm.resolveContentProvider("com.google.android.gsf.gservices", 0)));
        probe("AccountManager.getAccountsByType(com.google)", () -> String.valueOf(AccountManager.get(c).getAccountsByType("com.google").length));
        probe("startActivity(market://gms)", () -> { startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse("market://details?id=" + GMS)).setPackage("com.android.vending")); return "started"; });
        probe("bindService(gms action)", () -> String.valueOf(bindService(new Intent("com.google.android.gms.common.internal.service.START").setPackage(GMS),
                new ServiceConnection() {
                    public void onServiceConnected(ComponentName n, IBinder s) { Log.i(TAG, "UNEXPECTED CONNECTED " + n); }
                    public void onServiceDisconnected(ComponentName n) { }
                }, Context.BIND_AUTO_CREATE)));
        probe("bindService(gms explicit)", () -> String.valueOf(bindService(new Intent().setClassName(GMS, "com.google.android.gms.chimera.GmsIntentOperationService"),
                new ServiceConnection() {
                    public void onServiceConnected(ComponentName n, IBinder s) { Log.i(TAG, "UNEXPECTED CONNECTED " + n); }
                    public void onServiceDisconnected(ComponentName n) { }
                }, Context.BIND_AUTO_CREATE)));
        probe("startService(c2dm.REGISTER@gms)", () -> String.valueOf(startService(new Intent("com.google.android.c2dm.intent.REGISTER").setPackage(GMS))));
        probe("stopService(c2dm.REGISTER@gms)", () -> String.valueOf(stopService(new Intent("com.google.android.c2dm.intent.REGISTER").setPackage(GMS))));
        probe("startService(implicit, no package)", () -> String.valueOf(startService(new Intent("com.google.android.c2dm.intent.REGISTER"))));

        // --- controls: the probe's own components and signature resolve ---
        probe("own.getInstalledPackages(0) has own", () -> String.valueOf(hasPackage(pm.getInstalledPackages(0), own)));
        probe("own.queryIntentServices(ECHO)", () -> components(pm.queryIntentServices(new Intent(OWN_ECHO).setPackage(own), 0)));
        probe("own.resolveService(ECHO)", () -> component(pm.resolveService(new Intent(OWN_ECHO).setPackage(own), 0)));
        probe("own.queryBroadcastReceivers(PING)", () -> components(pm.queryBroadcastReceivers(new Intent(OWN_PING).setPackage(own), 0)));
        probe("own.startService(ECHO)", () -> String.valueOf(startService(new Intent(OWN_ECHO).setPackage(own))));
        probe("own.stopService(ECHO)", () -> String.valueOf(stopService(new Intent(OWN_ECHO).setPackage(own))));
        probe("own.checkSignatures(own, own)", () -> String.valueOf(pm.checkSignatures(own, own)));
        probe("own.checkSignatures(own, missing)", () -> String.valueOf(pm.checkSignatures(own, "no.such.package")));
        probe("own.signingInfo", () -> {
            PackageInfo pi = pm.getPackageInfo(own, PackageManager.GET_SIGNING_CERTIFICATES | PackageManager.GET_SIGNATURES);
            if (pi.signingInfo == null) return "null";
            boolean same = pi.signatures != null && pi.signatures.length == 1
                    && pi.signingInfo.getApkContentsSigners().length == 1
                    && pi.signingInfo.getApkContentsSigners()[0].equals(pi.signatures[0]);
            return "signers=" + pi.signingInfo.getApkContentsSigners().length
                    + " multiple=" + pi.signingInfo.hasMultipleSigners() + " matchesSignatures=" + same;
        });
        probe("own.signingInfo without flag", () -> String.valueOf(pm.getPackageInfo(own, 0).signingInfo));
        final ServiceConnection own_conn = new ServiceConnection() {
            public void onServiceConnected(ComponentName n, IBinder s) { Log.i(TAG, "own service connected " + n); }
            public void onServiceDisconnected(ComponentName n) { }
        };
        probe("own.bindService(ECHO)", () -> String.valueOf(bindService(new Intent(OWN_ECHO).setPackage(own), own_conn, Context.BIND_AUTO_CREATE)));

        line("DONE");
        report.setText(out.toString());
    }
}
