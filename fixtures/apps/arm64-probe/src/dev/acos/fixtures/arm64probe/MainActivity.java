package dev.acos.fixtures.arm64probe;

import android.app.Activity;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.ServiceConnection;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.os.Process;
import android.util.Log;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.widget.FrameLayout;
import android.widget.TextView;

public class MainActivity extends Activity {
    private static final String TAG = "AcosArm64Probe";

    static {
        System.loadLibrary("arm64probe");
    }

    private native String probeNative();

    private native void crashNative();

    private native String probeSurface(Surface s);

    private native long selfStartTicks();

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        if (getIntent().getBooleanExtra("crash", false)) {
            crashNative();
        }
        FrameLayout root = new FrameLayout(this);
        SurfaceView sv = new SurfaceView(this);
        TextView tv = new TextView(this);
        tv.setText("ARM64 probe ready");
        root.addView(sv);
        root.addView(tv);
        setContentView(root);
        sv.getHolder().addCallback(new SurfaceHolder.Callback() {
            @Override public void surfaceCreated(SurfaceHolder h) {
                new Thread(() -> {
                    String r = probeSurface(h.getSurface());
                    Log.i(TAG, "SURFACE_RESULT\n" + r);
                    runOnUiThread(() -> tv.append("\n" + r));
                }).start();
            }
            @Override public void surfaceChanged(SurfaceHolder h, int f, int w, int hh) {}
            @Override public void surfaceDestroyed(SurfaceHolder h) {}
        });
        new Thread(() -> {
            final String result = probeNative();
            Log.i(TAG, "PROBE_RESULT\n" + result);
            runOnUiThread(() -> tv.append("\n" + result));
        }).start();
        Intent isolated = new Intent(this, IsolatedService.class);
        boolean bound = bindService(isolated, new ServiceConnection() {
            @Override
            public void onServiceConnected(ComponentName name, IBinder binder) {
                new Thread(() -> {
                    String info = "error=transact";
                    try {
                        Parcel data = Parcel.obtain();
                        Parcel reply = Parcel.obtain();
                        binder.transact(1, data, reply, 0);
                        reply.readException();
                        info = reply.readString();
                        reply.recycle();
                        data.recycle();
                    } catch (Throwable t) {
                        info = "error=" + t;
                    }
                    int servicePid = fieldInt(info, "pid=");
                    int serviceUid = fieldInt(info, "uid=");
                    String serviceStart = fieldText(info, "start=");
                    long ownStart = selfStartTicks();
                    int ownPid = Process.myPid();
                    int ownUid = Process.myUid();
                    boolean separate = !serviceStart.isEmpty()
                            && !serviceStart.equals(Long.toString(ownStart));
                    String line = "ACOSPROBE isolated " + info
                            + " own_pid=" + ownPid + " own_uid=" + ownUid
                            + " separate=" + (separate ? 1 : 0)
                            + " isolated=" + (serviceUid != ownUid && serviceUid >= 90000 ? 1 : 0);
                    Log.i(TAG, line);
                    final String lineForUi = line;
                    runOnUiThread(() -> tv.append("\n" + lineForUi));
                }).start();
            }

            @Override
            public void onServiceDisconnected(ComponentName name) {}
        }, Context.BIND_AUTO_CREATE);
        if (!bound) {
            Log.i(TAG, "ACOSPROBE isolated bind=0");
        }
    }

    private static String fieldText(String text, String key) {
        int at = text.indexOf(key);
        if (at < 0) return "";
        int start = at + key.length();
        int end = start;
        while (end < text.length() && Character.isDigit(text.charAt(end))) end++;
        if (end == start) return "";
        return text.substring(start, end);
    }

    private static int fieldInt(String text, String key) {
        int at = text.indexOf(key);
        if (at < 0) return -1;
        int start = at + key.length();
        int end = start;
        while (end < text.length() && Character.isDigit(text.charAt(end))) end++;
        if (end == start) return -1;
        return Integer.parseInt(text.substring(start, end));
    }
}
