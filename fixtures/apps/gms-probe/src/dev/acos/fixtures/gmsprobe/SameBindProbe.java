package dev.acos.fixtures.gmsprobe;

import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.ServiceConnection;
import android.os.Handler;
import android.os.IBinder;
import android.util.Log;
import android.widget.TextView;

/**
 * bindService to a Service of the caller's OWN package: the connection must be answered
 * (onServiceConnected) with AOSP's ActiveServices lifecycle. One {@code name => result} line
 * per observation, phases p1..p5, then {@code SBDONE}. Run by MainActivity when the launch
 * extra {@code mode} is {@code samebind}.
 */
public class SameBindProbe {
    private static final String TAG = "AcosSameBind";
    private static final int WAIT_MS = 20000;
    private final StringBuilder out = new StringBuilder();
    private final Handler handler = new Handler();
    private final Context ctx;
    private final TextView report;

    SameBindProbe(Context ctx, TextView report) {
        this.ctx = ctx;
        this.report = report;
    }

    static final class Conn implements ServiceConnection {
        volatile boolean connected;
        volatile int disconnected;
        volatile int died;
        volatile IBinder binder;

        public void onServiceConnected(ComponentName n, IBinder s) {
            binder = s;
            connected = true;
            Log.i(TAG, "onServiceConnected " + n.getShortClassName());
        }

        public void onServiceDisconnected(ComponentName n) {
            disconnected++;
            Log.i(TAG, "onServiceDisconnected " + n.getShortClassName());
        }

        public void onBindingDied(ComponentName n) {
            died++;
            Log.i(TAG, "onBindingDied " + n.getShortClassName());
        }
    }

    interface Cond { boolean ok(); }

    private void line(String text) {
        Log.i(TAG, text);
        out.append(text).append('\n');
        report.setText(out.toString());
    }

    private void waitFor(final Cond cond, final long ms, final Runnable next) {
        final long deadline = System.currentTimeMillis() + ms;
        handler.post(new Runnable() {
            public void run() {
                if (cond.ok() || System.currentTimeMillis() >= deadline) next.run();
                else handler.postDelayed(this, 50);
            }
        });
    }

    private Intent svc() { return new Intent(ctx, SameBindService.class); }

    private String counts() {
        return "create=" + SameBindService.created + " bind=" + SameBindService.bound
                + " unbind=" + SameBindService.unbound + " destroy=" + SameBindService.destroyed
                + " start=" + SameBindService.started;
    }

    private Conn c1, c2, c4, c5;

    void start() {
        line("sb.start");
        phase1();
    }

    private void phase1() {
        SameBindService.reset();
        c1 = new Conn();
        boolean r = ctx.bindService(svc(), c1, Context.BIND_AUTO_CREATE);
        line("p1.bindService(auto_create) => " + r);
        waitFor(() -> c1.connected, WAIT_MS, () -> {
            line("p1.onServiceConnected => " + c1.connected + " binder=" + (c1.binder != null));
            line("p1.service => " + counts());
            phase2();
        });
    }

    private void phase2() {
        c2 = new Conn();
        boolean r = ctx.bindService(svc(), c2, Context.BIND_AUTO_CREATE);
        line("p2.second bindService => " + r);
        waitFor(() -> c2.connected, WAIT_MS, () -> {
            line("p2.second onServiceConnected => " + c2.connected + " sameBinder=" + (c1.binder == c2.binder));
            line("p2.service => " + counts());
            phase3();
        });
    }

    private void phase3() {
        ctx.unbindService(c1);
        handler.postDelayed(() -> {
            line("p3.after first unbind (still bound) => " + counts());
            ctx.unbindService(c2);
            waitFor(() -> SameBindService.destroyed > 0, WAIT_MS, () -> {
                line("p3.after last unbind => " + counts());
                line("p3.onServiceDisconnected callbacks => " + (c1.disconnected + c2.disconnected));
                line("p3.onBindingDied callbacks => " + (c1.died + c2.died));
                phase4();
            });
        }, 1000);
    }

    private void phase4() {
        SameBindService.reset();
        c4 = new Conn();
        boolean r = ctx.bindService(svc(), c4, 0);
        line("p4.bindService(no auto_create) => " + r);
        handler.postDelayed(() -> {
            line("p4.not brought up => connected=" + c4.connected + " " + counts());
            c5 = new Conn();
            boolean auto = ctx.bindService(svc(), c5, Context.BIND_AUTO_CREATE);
            line("p4.bindService(auto_create) => " + auto);
            waitFor(() -> c4.connected && c5.connected, WAIT_MS, () -> {
                line("p4.after auto_create bind => plain connected=" + c4.connected
                        + " auto connected=" + c5.connected + " " + counts());
                ctx.unbindService(c5);
                waitFor(() -> SameBindService.destroyed > 0 && c4.disconnected > 0 && c4.died > 0, WAIT_MS, () -> {
                    line("p4.after last auto_create unbind => " + counts());
                    line("p4.plain onServiceDisconnected => " + c4.disconnected);
                    line("p4.plain onBindingDied => " + c4.died);
                    ctx.unbindService(c4);
                    phase5();
                });
            });
        }, 1500);
    }

    private void phase5() {
        final Conn missing = new Conn();
        boolean r = ctx.bindService(new Intent().setClassName(ctx.getPackageName(), "dev.acos.fixtures.gmsprobe.NoSuchService"),
                missing, Context.BIND_AUTO_CREATE);
        line("p5.bindService(undeclared class) => " + r);
        handler.postDelayed(() -> {
            line("p5.undeclared connected => " + missing.connected);
            line("SBDONE");
        }, 1500);
    }
}
