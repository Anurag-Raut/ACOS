package dev.acos.fixtures.gmsprobe;

import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.os.Handler;
import android.util.Log;
import android.widget.TextView;

/**
 * startService / stopService / stopSelf for a Service of the caller's OWN package, with AOSP's
 * ActiveServices rules (started and bound interplay, stopSelf start ids, startForegroundService).
 * One {@code name => result} line per observation; {@code STDONE} ends mode {@code started}
 * (the service is left running with onStartCommand returning START_REDELIVER_INTENT), and
 * {@code FGREADY} / {@code FGDONE} bracket mode {@code startedfg} (a tap on the report continues).
 */
public class StartedProbe {
    private static final String TAG = "AcosStartedProbe";
    private static final int WAIT_MS = 20000;
    private final StringBuilder out = new StringBuilder();
    private final Handler handler = new Handler();
    private final Context ctx;
    private final TextView report;
    private volatile boolean go;

    StartedProbe(Context ctx, TextView report) {
        this.ctx = ctx;
        this.report = report;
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

    private Intent svc(String cmd, String ret) {
        return new Intent(ctx, StartedService.class).putExtra("cmd", cmd).putExtra("ret", ret);
    }

    private String state() {
        return "create=" + StartedService.created + " bind=" + StartedService.bound
                + " unbind=" + StartedService.unbound + " start=" + StartedService.started
                + " destroy=" + StartedService.destroyed + " lastStartId=" + StartedService.lastStartId
                + " flags=" + StartedService.lastFlags + " cmd=" + StartedService.lastCmd;
    }

    private SameBindProbe.Conn conn;

    void startPlain() {
        line("st.start");
        phaseA();
    }

    private void phaseA() {
        StartedService.reset();
        ComponentName cn = ctx.startService(svc("first", "notsticky"));
        line("a.startService => " + cn);
        waitFor(() -> StartedService.started >= 1, WAIT_MS, () -> {
            line("a.state => " + state());
            phaseB();
        });
    }

    private void phaseB() {
        ctx.startService(svc("second", "notsticky"));
        waitFor(() -> StartedService.started >= 2, WAIT_MS, () -> {
            line("b.state => " + state());
            phaseC();
        });
    }

    private void phaseC() {
        boolean r = ctx.stopService(svc("", ""));
        line("c.stopService => " + r);
        waitFor(() -> StartedService.destroyed > 0, WAIT_MS, () -> {
            line("c.state => " + state());
            line("c.stopService again => " + ctx.stopService(svc("", "")));
            phaseD();
        });
    }

    private void phaseD() {
        StartedService.reset();
        conn = new SameBindProbe.Conn();
        ctx.bindService(svc("", ""), conn, Context.BIND_AUTO_CREATE);
        waitFor(() -> conn.connected, WAIT_MS, () -> {
            ctx.startService(svc("bound-then-started", "notsticky"));
            waitFor(() -> StartedService.started >= 1, WAIT_MS, () -> {
                line("d.bound then started => " + state());
                ctx.unbindService(conn);
                handler.postDelayed(() -> {
                    line("d.after last unbind (started) => " + state());
                    line("d.stopService => " + ctx.stopService(svc("", "")));
                    waitFor(() -> StartedService.destroyed > 0, WAIT_MS, () -> {
                        line("d.after stopService => " + state());
                        phaseE();
                    });
                }, 1000);
            });
        });
    }

    private void phaseE() {
        StartedService.reset();
        ctx.startService(svc("started-then-bound", "notsticky"));
        waitFor(() -> StartedService.started >= 1, WAIT_MS, () -> {
            conn = new SameBindProbe.Conn();
            ctx.bindService(svc("", ""), conn, Context.BIND_AUTO_CREATE);
            waitFor(() -> conn.connected, WAIT_MS, () -> {
                line("e.started then bound => " + state());
                line("e.stopService => " + ctx.stopService(svc("", "")));
                handler.postDelayed(() -> {
                    line("e.after stopService (still bound) => " + state());
                    ctx.unbindService(conn);
                    waitFor(() -> StartedService.destroyed > 0, WAIT_MS, () -> {
                        line("e.after last unbind => " + state());
                        phaseF();
                    });
                }, 1000);
            });
        });
    }

    private void phaseF() {
        StartedService.reset();
        ctx.startService(svc("stopself", "notsticky"));
        waitFor(() -> StartedService.destroyed > 0, WAIT_MS, () -> {
            line("f.stopSelf => " + state());
            phaseG();
        });
    }

    private void phaseG() {
        StartedService.reset();
        ctx.startService(svc("hold", "notsticky"));
        waitFor(() -> StartedService.started >= 1, WAIT_MS, () -> {
            ctx.startService(svc("selfresult", "notsticky"));
            waitFor(() -> StartedService.destroyed > 0, WAIT_MS, () -> {
                line("g.stopSelfResult(stale startId) => " + (StartedService.selfStale == 0 ? "false" : "true"));
                line("g.stopSelfResult(last startId) => " + (StartedService.selfLast == 1 ? "true" : "false"));
                line("g.state => " + state());
                phaseH();
            });
        });
    }

    private void phaseH() {
        StartedService.reset();
        ctx.startService(svc("keep", "redeliver"));
        waitFor(() -> StartedService.started >= 1, WAIT_MS, () -> {
            handler.postDelayed(() -> {
                line("h.running with START_REDELIVER_INTENT => " + state());
                phaseI();
            }, 500);
        });
    }

    private void phaseI() {
        ComponentName missing = ctx.startService(new Intent().setClassName(ctx.getPackageName(),
                "dev.acos.fixtures.gmsprobe.NoSuchService"));
        line("i.startService(undeclared class) => " + missing);
        line("i.stopService(undeclared class) => " + ctx.stopService(new Intent().setClassName(
                ctx.getPackageName(), "dev.acos.fixtures.gmsprobe.NoSuchService")));
        line("STDONE");
    }

    void startForeground() {
        line("fg.start");
        report.setOnClickListener(v -> go = true);
        StartedService.reset();
        ComponentName cn = ctx.startForegroundService(svc("fg", "sticky"));
        line("fg.startForegroundService => " + cn);
        waitFor(() -> StartedService.started >= 1, WAIT_MS, () -> {
            line("fg.state => " + state());
            line("FGREADY");
            waitFor(() -> go, 60000, () -> {
                line("fg.stopService => " + ctx.stopService(svc("", "")));
                waitFor(() -> StartedService.destroyed > 0, WAIT_MS, () -> {
                    line("fg.after stop => " + state());
                    line("FGDONE");
                });
            });
        });
    }
}
