package dev.acos.fixtures.webview;

import android.app.Activity;
import android.net.Uri;
import android.os.Bundle;
import android.os.Process;
import android.os.SystemClock;
import android.util.Log;
import android.view.Gravity;
import android.view.ViewGroup;
import android.webkit.JavascriptInterface;
import android.webkit.ServiceWorkerClient;
import android.webkit.ServiceWorkerController;
import android.webkit.ServiceWorkerWebSettings;
import android.webkit.ValueCallback;
import android.webkit.WebChromeClient;
import android.webkit.WebMessage;
import android.webkit.WebMessagePort;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityNodeProvider;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.security.MessageDigest;

/**
 * WV6 end-to-end probe: two real WebViews, two real pages, one engine.
 *
 * <p>Page A is served from this APK's assets through the broker's request
 * interception (`file:///android_asset/test.html` -> `req.intercept` -> the
 * guest's own `AssetManager`), page B is a `data:` URL. The probe records every
 * stage in the {@code status} TextView (and logcat tag {@code WVProbe}); the
 * scenario asserts the page text through the ACOS UI tree (the WIRE v1.1
 * `ax` -> `AccessibilityNodeProvider` path), taps the page's own button by that
 * text, and checks that the page's JS changed it and that the JS bridge ran.
 */
public class MainActivity extends Activity {
    private static final String TAG = "WVProbe";

    private static final String DATA_PAGE =
            "<!doctype html><html><head><meta charset='utf-8'><title>acos data page</title></head>"
            + "<body style='font:18px sans-serif'><h1 id=h style='font-size:24px;margin:8px 0'>acos data page</h1>"
            + "<div id=out style='font:16px sans-serif'>data page body</div></body></html>";

    private static final String DATA_PAGE_B64;
    static {
        String b64 = "";
        try {
            b64 = android.util.Base64.encodeToString(
                    DATA_PAGE.getBytes("UTF-8"), android.util.Base64.NO_WRAP);
        } catch (Exception e) {
            b64 = "";
        }
        DATA_PAGE_B64 = b64;
    }

    /**
     * WVFAIR: the deliberately slow page. It loads instantly and then, on the
     * first timer tick, repaints a full-viewport canvas with 600 shadowed rects
     * every animation frame and keeps the engine's main thread busy in 1900 ms
     * slices — so one `beginFrame` on it costs ~2 s while the other WebView is
     * healthy. The page runs in the **host** engine (the guest only pulls
     * frames), which is exactly the contention the broker's fair frame gate has
     * to bound.
     */
    private static final String SLOW_PAGE =
            "<!doctype html><html><head><meta charset='utf-8'><title>acos slow page</title></head>"
            + "<body style='margin:0;background:#111'>"
            + "<canvas id=c width=900 height=560 style='filter:blur(3px)'></canvas>"
            + "<div id=out style='color:#fff;font:16px sans-serif'>slow page</div>"
            + "<script>setTimeout(function(){"
            + "var g=document.getElementById('c').getContext('2d');var n=0;"
            + "(function paint(){for(var i=0;i<600;i++){g.shadowBlur=40;"
            + "g.shadowColor='rgba(255,0,0,0.7)';"
            + "g.fillStyle='hsl('+((n+i)*7%360)+',85%,55%)';"
            + "g.fillRect((i*37+n*3)%900,(i*23)%560,300,220);}n++;"
            + "requestAnimationFrame(paint);})();"
            + "setInterval(function(){var t=performance.now();"
            + "while(performance.now()-t<1900){}},0);"
            + "},0);</script></body></html>";

    private static final String PINCH_PAGE =
            "<!doctype html><html><head><meta charset='utf-8'>"
            + "<meta name='viewport' content='width=device-width, initial-scale=1, maximum-scale=2'>"
            + "<title>acos pinch page</title></head>"
            + "<body style='font:18px sans-serif'><h1 id=h>acos pinch page</h1></body></html>";

    private static final String PINCH_PAGE_B64;
    static {
        String b64 = "";
        try {
            b64 = android.util.Base64.encodeToString(
                    PINCH_PAGE.getBytes("UTF-8"), android.util.Base64.NO_WRAP);
        } catch (Exception e) {
            b64 = "";
        }
        PINCH_PAGE_B64 = b64;
    }

    private static final String SLOW_PAGE_B64;
    static {
        String b64 = "";
        try {
            b64 = android.util.Base64.encodeToString(
                    SLOW_PAGE.getBytes("UTF-8"), android.util.Base64.NO_WRAP);
        } catch (Exception e) {
            b64 = "";
        }
        SLOW_PAGE_B64 = b64;
    }

    private static void loadData(WebView view, String base64) {
        view.loadUrl("data:text/html;base64," + base64);
    }

    private static final class ProbeProviderView extends android.view.View {
        ProbeProviderView(android.content.Context context) {
            super(context);
        }

        @Override
        public AccessibilityNodeProvider getAccessibilityNodeProvider() {
            return new AccessibilityNodeProvider() {
                @Override
                public AccessibilityNodeInfo createAccessibilityNodeInfo(int virtualViewId) {
                    AccessibilityNodeInfo info = AccessibilityNodeInfo.obtain();
                    info.setClassName("android.widget.TextView");
                    info.setText("non-WebView provider node");
                    info.setBoundsInScreen(new android.graphics.Rect(0, 0, 4, 4));
                    info.setVisibleToUser(true);
                    info.setEnabled(true);
                    return info;
                }

                @Override
                public java.util.List<AccessibilityNodeInfo> findAccessibilityNodeInfosByText(
                        String text, int virtualViewId) {
                    java.util.ArrayList<AccessibilityNodeInfo> out = new java.util.ArrayList<>();
                    out.add(createAccessibilityNodeInfo(1));
                    return out;
                }
            };
        }
    }

    private TextView status;
    private final StringBuilder log = new StringBuilder();

    /** A WebView that issues its navigation once the framework gave it a size. */
    private final class ProbeWebView extends WebView {
        private final String url;
        private final String label;
        private boolean loaded;
        private boolean deferLoad;

        ProbeWebView(android.content.Context context, String label, String url) {
            super(context);
            this.label = label;
            this.url = url;
        }

        @Override
        protected void onSizeChanged(int w, int h, int oldw, int oldh) {
            super.onSizeChanged(w, h, oldw, oldh);
            if (loaded || w <= 0 || h <= 0) {
                return;
            }
            loaded = true;
            append(label + " laid out " + w + "x" + h);
            if (deferLoad) {
                return;
            }
            // Post the navigation: `loadUrl` waits for the engine's load event,
            // and the launcher's first-traversal readiness must not be blocked
            // by a page (or its asset interception) on the UI thread.
            post(() -> {
                try {
                    loadUrl(url);
                    append(label + " loadUrl issued");
                } catch (Throwable t) {
                    append(label + " loadUrl FAILED: " + t);
                }
            });
        }
    }

    private static final class LiveBridge {
        private final MainActivity activity;

        LiveBridge(MainActivity activity) {
            this.activity = activity;
        }

        @JavascriptInterface
        public void report(String what) {
            activity.append("live report " + what);
        }
    }

    private void runLiveReload() {
        String url = getIntent() == null ? null : getIntent().getStringExtra("url");
        if (url == null || url.isEmpty()) {
            url = "http://127.0.0.1:18081/";
        }
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        status = new TextView(this);
        status.setId(R.id.status);
        status.setTextSize(11f);
        status.setGravity(Gravity.START);
        status.setText("uid=" + Process.myUid() + " pid=" + Process.myPid() + "\n");
        root.addView(status, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 420));
        final String pageUrl = url;
        ProbeWebView wv = new ProbeWebView(this, "L", pageUrl);
        wv.setId(R.id.webview);
        if (getIntent() != null && getIntent().getBooleanExtra("defer", false)) {
            wv.deferLoad = true;
            android.widget.Button go = new android.widget.Button(this);
            go.setId(R.id.go);
            go.setText("go");
            go.setOnClickListener(v -> {
                append("live load requested");
                wv.loadUrl(pageUrl);
            });
            root.addView(go, new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                    ViewGroup.LayoutParams.WRAP_CONTENT));
        }
        WebSettings settings = wv.getSettings();
        settings.setJavaScriptEnabled(true);
        settings.setDomStorageEnabled(true);
        wv.addJavascriptInterface(new LiveBridge(this), "acosLive");
        wv.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String loadedUrl) {
                append("live finished url=" + loadedUrl);
            }

            @Override
            public void onReceivedError(WebView view, WebResourceRequest request,
                    android.webkit.WebResourceError error) {
                append("live error url=" + request.getUrl() + " code=" + error.getErrorCode()
                        + " message=" + error.getDescription());
            }
        });
        wv.setWebChromeClient(new WebChromeClient() {
            @Override
            public boolean onConsoleMessage(android.webkit.ConsoleMessage message) {
                append("live console " + message.message());
                return true;
            }
        });
        root.addView(wv, new LinearLayout.LayoutParams(900, 760));
        setContentView(root);
    }

    private static String readHeaderLine(InputStream in) throws java.io.IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        while (true) {
            int b = in.read();
            if (b < 0) {
                return out.size() == 0 ? null : out.toString("UTF-8");
            }
            if (b == '\n') {
                String s = out.toString("UTF-8");
                return s.endsWith("\r") ? s.substring(0, s.length() - 1) : s;
            }
            out.write(b);
        }
    }

    private static void handleLoopConnection(Socket socket, String tag, MainActivity activity)
            throws Exception {
        socket.setSoTimeout(3000);
        InputStream in = socket.getInputStream();
        OutputStream out = socket.getOutputStream();
        String request = readHeaderLine(in);
        if (request == null) {
            socket.close();
            return;
        }
        String[] parts = request.split(" ");
        String path = parts.length > 1 ? parts[1] : "/";
        String key = null;
        while (true) {
            String line = readHeaderLine(in);
            if (line == null || line.isEmpty()) {
                break;
            }
            int colon = line.indexOf(':');
            if (colon > 0 && line.substring(0, colon).trim().equalsIgnoreCase("Sec-WebSocket-Key")) {
                key = line.substring(colon + 1).trim();
            }
        }
        if (path.startsWith("/ws")) {
            if (key == null) {
                out.write("HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n".getBytes("UTF-8"));
                out.flush();
                socket.close();
                return;
            }
            MessageDigest sha1 = MessageDigest.getInstance("SHA-1");
            String accept = android.util.Base64.encodeToString(
                    sha1.digest((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").getBytes("UTF-8")),
                    android.util.Base64.NO_WRAP);
            String response = "HTTP/1.1 101 Switching Protocols\r\n"
                    + "Upgrade: websocket\r\n"
                    + "Connection: Upgrade\r\n"
                    + "Sec-WebSocket-Accept: " + accept + "\r\n\r\n";
            out.write(response.getBytes("UTF-8"));
            String message = "hello:" + tag;
            byte[] payload = message.getBytes("UTF-8");
            byte[] frame = new byte[2 + payload.length];
            frame[0] = (byte) 0x81;
            frame[1] = (byte) payload.length;
            System.arraycopy(payload, 0, frame, 2, payload.length);
            out.write(frame);
            out.flush();
            activity.append("loop ws sent=" + message);
            try {
                byte[] discard = new byte[256];
                while (in.read(discard) >= 0) {
                }
            } catch (Throwable ignored) {
            }
            socket.close();
            return;
        }
        if (path.equals("/") || path.startsWith("/?")) {
            String page = "<!doctype html><html><head><meta charset='utf-8'><title>loop page "
                    + tag + "</title></head><body><h1>loop page " + tag + "</h1><script>\n"
                    + "var ws = new WebSocket('ws://127.0.0.1:' + location.port + '/ws');\n"
                    + "ws.onopen = function() { acosLive.report('ws open tag=" + tag + "'); };\n"
                    + "ws.onmessage = function(e) { acosLive.report('ws message ' + e.data); };\n"
                    + "ws.onerror = function() { acosLive.report('ws error tag=" + tag + "'); };\n"
                    + "</script></body></html>";
            byte[] body = page.getBytes("UTF-8");
            String head = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n"
                    + "Content-Length: " + body.length + "\r\nCache-Control: no-store\r\n"
                    + "Connection: close\r\n\r\n";
            out.write(head.getBytes("UTF-8"));
            out.write(body);
            out.flush();
            activity.append("loop http path=" + path + " tag=" + tag);
            socket.close();
            return;
        }
        out.write("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .getBytes("UTF-8"));
        out.flush();
        socket.close();
    }

    private void runGuestLoopback() {
        int port = 18091;
        String tag = "local";
        if (getIntent() != null) {
            int extraPort = getIntent().getIntExtra("port", 0);
            if (extraPort > 0) {
                port = extraPort;
            }
            String extraTag = getIntent().getStringExtra("tag");
            if (extraTag != null && !extraTag.isEmpty()) {
                tag = extraTag;
            }
        }
        final int listenPort = port;
        final String listenTag = tag;
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        status = new TextView(this);
        status.setId(R.id.status);
        status.setTextSize(11f);
        status.setGravity(Gravity.START);
        status.setText("uid=" + Process.myUid() + " pid=" + Process.myPid() + "\n");
        root.addView(status, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 420));
        setContentView(root);
        new Thread(() -> {
            ServerSocket server = null;
            try {
                server = new ServerSocket();
                server.setReuseAddress(true);
                server.bind(new InetSocketAddress(
                        InetAddress.getByName("127.0.0.1"), listenPort), 16);
                append("loop server listening port=" + listenPort + " tag=" + listenTag);
                final ServerSocket accepting = server;
                runOnUiThread(() -> {
                    ProbeWebView wv = new ProbeWebView(this, "L",
                            "http://127.0.0.1:" + listenPort + "/");
                    wv.setId(R.id.webview);
                    WebSettings settings = wv.getSettings();
                    settings.setJavaScriptEnabled(true);
                    settings.setDomStorageEnabled(true);
                    wv.addJavascriptInterface(new LiveBridge(this), "acosLive");
                    wv.setWebViewClient(new WebViewClient() {
                        @Override
                        public void onPageFinished(WebView view, String loadedUrl) {
                            append("live finished url=" + loadedUrl);
                        }

                        @Override
                        public void onReceivedError(WebView view, WebResourceRequest request,
                                android.webkit.WebResourceError error) {
                            append("live error url=" + request.getUrl() + " code="
                                    + error.getErrorCode() + " message="
                                    + error.getDescription());
                        }
                    });
                    root.addView(wv, new LinearLayout.LayoutParams(900, 760));
                });
                while (true) {
                    final Socket socket = accepting.accept();
                    new Thread(() -> {
                        try {
                            handleLoopConnection(socket, listenTag, this);
                        } catch (Throwable t) {
                            append("loop conn error=" + t);
                            try {
                                socket.close();
                            } catch (Throwable ignored) {
                            }
                        }
                    }).start();
                }
            } catch (Throwable t) {
                append("loop server FAILED=" + t);
                if (server != null) {
                    try {
                        server.close();
                    } catch (Throwable ignored) {
                    }
                }
            }
        }).start();
    }

    private static final class Bridge {
        private final MainActivity activity;

        Bridge(MainActivity activity) {
            this.activity = activity;
        }

        @JavascriptInterface
        public void report(String what) {
            activity.append("JS->Java: " + what);
            if ("tapped".equals(what) && activity.mFairArm) {
                long down = activity.mTapDownNanos;
                long ms = down == 0 ? -1 : (System.nanoTime() - down) / 1_000_000L;
                activity.append("fair: tap -> page click " + ms + " ms");
                // WVTAIL: the tap is measured; now prove the *slow* page still
                // gets frames through it. A touch on B makes the guest dispatch
                // input to B, and the provider's own invalidate pulls B's next
                // frame (`frame decoded view=2 seq=N`), which the scenario
                // asserts with `since_previous_step: true`. The broker abandons
                // a non-input frame attempt for a queued input frame, so a slow
                // page that stopped producing frames would fail there.
                activity.touchSlowView();
                return;
            }
            if ("tapped".equals(what)) {
                // The page's own click: the input steps are done, so the
                // viewport arms can run without starving them.
                new android.os.Handler(android.os.Looper.getMainLooper())
                        .post(activity::startViewportArms);
            }
        }
    }

    // -- WV8 viewport arms -------------------------------------------------
    //
    // One extra WebView carries every arm so the probe stays at two views: a
    // session with four engine targets serialises so many frames on the broker
    // that the tap's guest ack arrived 2 s late (measured) and the input was
    // lost. The arms are therefore sequential, and each one is a real load:
    //
    //   1. `B` is created with `setUseWideViewPort(true)` **before** its first
    //      load (where an app sets it), so the provider replays the switch right
    //      after `view.create` — the page has `<meta viewport content='width=640'>`
    //      and lays out at 640 CSS px.
    //   2. the same view loads a page without a meta tag: the wide arm's default
    //      is Chromium's 980 CSS px.
    //   3. the switch goes back to the default (narrow) and the same page is
    //      loaded again: the layout viewport is the View's CSS width.
    // -- WVFAIR: the two-WebView fairness arm ---------------------------------
    //
    // `scenarios/webview-fair.yaml` taps the probe's own "start slow page in B"
    // button: page A stays the cheap tappable page and B loads the deliberately
    // slow page. The probe then times the next tap end to end — MotionEvent down
    // -> the page's own click JS reaching the Java bridge — and logs it, so the
    // scenario asserts a *number*: before the broker's fair gate this took ~2 s
    // and the click was sometimes lost (WV8 §5). The fair gate keeps it at the
    // cost of one bounded beginFrame attempt.
    private volatile boolean mFairArm;
    private ProbeWebView mSlowView;
    private ProbeWebView mFastView;
    private volatile long mTapDownNanos;

    private volatile int mViewportArm;
    private volatile boolean mViewportArmsStarted;
    private ProbeWebView mViewportView;

    /**
     * The arms start when the page's own button calls the Java bridge
     * (`window.acosBridge.report("tapped")`), i.e. after the scenario's input
     * steps. Two engine targets that are both loading pages serialise their
     * frame pulls on the broker, and the guest's UI thread blocks in `onDraw`
     * waiting for one: the tap's own ack arrived ~2 s late and the click was
     * lost (`Choreographer: Skipped 119 frames`). Input fidelity is measured
     * first, then the viewport arms run on the same connection.
     */
    private void startViewportArms() {
        if (mViewportArmsStarted) {
            return;
        }
        mViewportArmsStarted = true;
        append("viewport arms: start (after the tap)");
        advanceViewportArm();
    }

    private void advanceViewportArm() {
        final WebView view = mViewportView;
        if (view == null) {
            return;
        }
        final int arm = ++mViewportArm;
        new android.os.Handler(android.os.Looper.getMainLooper()).post(() -> {
            try {
                if (arm == 1) {
                    append("arm 2: wide, page without <meta viewport>");
                    loadData(view, DATA_PAGE_B64);
                } else if (arm == 2) {
                    append("arm 3: back to the default (narrow) arm");
                    view.getSettings().setUseWideViewPort(false);
                    view.getSettings().setLoadWithOverviewMode(false);
                    loadData(view, DATA_PAGE_B64);
                }
            } catch (Throwable t) {
                append("viewport arm " + arm + " FAILED: " + t);
            }
        });
    }

    /**
     * WVTAIL: touch the slow view once, on the UI thread, at a corner of its
     * canvas (no page handler there — the point is the frame pull the guest's
     * own input dispatch and the provider's invalidate set off, not a click).
     */
    private static android.view.MotionEvent twoPointer(
            long down, long event, int action, float x0, float y0, float x1, float y1) {
        android.view.MotionEvent.PointerProperties[] props =
                new android.view.MotionEvent.PointerProperties[2];
        for (int i = 0; i < 2; i++) {
            props[i] = new android.view.MotionEvent.PointerProperties();
            props[i].id = i;
            props[i].toolType = android.view.MotionEvent.TOOL_TYPE_FINGER;
        }
        android.view.MotionEvent.PointerCoords[] coords =
                new android.view.MotionEvent.PointerCoords[2];
        coords[0] = new android.view.MotionEvent.PointerCoords();
        coords[0].x = x0;
        coords[0].y = y0;
        coords[0].pressure = 1f;
        coords[0].size = 1f;
        coords[1] = new android.view.MotionEvent.PointerCoords();
        coords[1].x = x1;
        coords[1].y = y1;
        coords[1].pressure = 1f;
        coords[1].size = 1f;
        return android.view.MotionEvent.obtain(
                down, event, action, 2, props, coords, 0, 0, 1f, 1f, 0, 0, 0, 0);
    }

    private void runPinch(WebView view) {
        try {
            long now = android.os.SystemClock.uptimeMillis();
            float cx = 450f;
            float cy = 280f;
            view.dispatchTouchEvent(twoPointer(
                    now, now, android.view.MotionEvent.ACTION_DOWN, cx - 50, cy, cx + 50, cy));
            view.dispatchTouchEvent(twoPointer(
                    now, now + 40, android.view.MotionEvent.ACTION_MOVE, cx - 400, cy, cx + 400, cy));
            view.dispatchTouchEvent(twoPointer(
                    now, now + 80, android.view.MotionEvent.ACTION_UP, cx - 400, cy, cx + 400, cy));
            append("pinch dispatched");
            final double[] max = {1.0};
            final double[] last = {1.0};
            final int[] samples = {0};
            final Runnable[] poll = new Runnable[1];
            poll[0] = () -> view.evaluateJavascript(
                    "(function(){return (window.visualViewport?window.visualViewport.scale:1).toFixed(4);})()",
                    value -> {
                        try {
                            double s = Double.parseDouble(
                                    String.valueOf(value).replace("\"", ""));
                            last[0] = s;
                            if (s > max[0]) {
                                max[0] = s;
                            }
                        } catch (Throwable ignored) {
                        }
                        if (++samples[0] >= 10) {
                            append(String.format(java.util.Locale.US,
                                    "pinch result scale=%.2f max=%.2f increased=%s clamped=%s",
                                    last[0], max[0], max[0] > 1.0, max[0] <= 2.0001));
                        } else {
                            view.postDelayed(poll[0], 100);
                        }
                    });
            view.postDelayed(poll[0], 100);
        } catch (Throwable t) {
            append("pinch FAILED=" + t);
        }
    }

    private void touchSlowView() {
        final ProbeWebView view = mSlowView;
        if (view == null) {
            return;
        }
        view.post(() -> {
            try {
                long now = android.os.SystemClock.uptimeMillis();
                android.view.MotionEvent down = android.view.MotionEvent.obtain(
                        now, now, android.view.MotionEvent.ACTION_DOWN, 8, 8, 0);
                android.view.MotionEvent up = android.view.MotionEvent.obtain(
                        now, now + 40, android.view.MotionEvent.ACTION_UP, 8, 8, 0);
                view.dispatchTouchEvent(down);
                view.dispatchTouchEvent(up);
                down.recycle();
                up.recycle();
                append("fair: slow view touched for a frame");
            } catch (Throwable t) {
                append("fair: slow view touch FAILED: " + t);
            }
        });
    }

    private void append(String line) {
        Log.i(TAG, line);
        runOnUiThread(() -> {
            log.append(line).append('\n');
            if (status != null) {
                status.setText(log.toString());
            }
        });
    }

    /**
     * WVFAIR: the fairness arm's page tap needs an *immediate* native reaction.
     *
     * A tap step asserts that the screen changed within its settle window, and
     * the page's own reaction is a virtual node inside the WebView — with the
     * second WebView pulling frames it arrives one bounded engine attempt later
     * (~1.5 s on ART), after the step's window. The touch listener is the honest
     * "the app received this touch" marker: it changes the status text at once
     * and lets the WebView handle the gesture unchanged (`return false`). The
     * page's click and its end-to-end latency are still asserted separately.
     */
    private void watchFairTouch(ProbeWebView view) {
        view.setOnTouchListener((v, event) -> {
            if (event.getActionMasked() == android.view.MotionEvent.ACTION_DOWN) {
                // Posted, not written inline: a change made *inside* the touch
                // dispatch is already in the tap step's baseline sample, and the
                // step's state-change rule then sees "nothing changed". The
                // marker is appended a few times over ~0.8 s so it is *inside*
                // the step's content-stable window whatever the exact baseline
                // sample was.
                for (long delay : new long[] {100, 400, 800}) {
                    v.postDelayed(() -> append("fair: touch down on A"), delay);
                }
            }
            return false;
        });
    }

    private ProbeWebView addWebView(LinearLayout root, int id, String label, String url) {
        return addWebView(root, id, label, url, false, false);
    }

    /**
     * WV8: the viewport arms. `wide` sets `useWideViewPort` (and
     * `loadWithOverviewMode`) **before** the first load — i.e. before the
     * provider created its engine view, which is where an app normally sets
     * them — and `reportViewport` asks the page for its layout width and page
     * scale, which is the assertion the scenario makes.
     */
    private ProbeWebView addWebView(
            LinearLayout root, int id, String label, String url, boolean wide, boolean reportViewport) {
        ProbeWebView wv = new ProbeWebView(this, label, url);
        wv.setId(id);
        WebSettings settings = wv.getSettings();
        settings.setJavaScriptEnabled(true);
        if (wide) {
            settings.setUseWideViewPort(true);
            settings.setLoadWithOverviewMode(true);
        }
        wv.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String loadedUrl) {
                String shown = loadedUrl != null && loadedUrl.startsWith("data:")
                        ? "data:text/html;base64,…" : String.valueOf(loadedUrl);
                append(label + " onPageFinished " + shown);
                view.evaluateJavascript(
                        "(function(){var h=document.getElementById('h');return h?h.textContent:''})()",
                        new ValueCallback<String>() {
                            @Override
                            public void onReceiveValue(String value) {
                                append(label + " evaluateJavascript -> " + value);
                            }
                        });
                if (reportViewport) {
                    // The layout viewport width and the page scale, straight from
                    // the page: `clientWidth` is the CSS px the document is laid
                    // out at, `visualViewport.scale` is what overview mode did.
                    view.evaluateJavascript(
                            "(function(){var w=document.documentElement.clientWidth;"
                            + "var s=(window.visualViewport?window.visualViewport.scale:1);"
                            + "return w+'x'+s.toFixed(2)})()",
                            new ValueCallback<String>() {
                                @Override
                                public void onReceiveValue(String value) {
                                    if (label.equals("B")) {
                                        append(label + " viewport#" + mViewportArm + " -> " + value);
                                        // #0 is the create-path arm (before the
                                        // tap); every later report advances the
                                        // sequence.
                                        if (mViewportArmsStarted) {
                                            advanceViewportArm();
                                        }
                                    } else {
                                        append(label + " viewport -> " + value);
                                    }
                                }
                            });
                }
            }
        });
        wv.setWebChromeClient(new WebChromeClient());
        root.addView(wv, new LinearLayout.LayoutParams(900, 560));
        return wv;
    }

    /** The tap's own down time: the start of the end-to-end input measurement. */
    @Override
    public boolean dispatchTouchEvent(android.view.MotionEvent event) {
        if (event.getActionMasked() == android.view.MotionEvent.ACTION_DOWN) {
            mTapDownNanos = System.nanoTime();
        }
        return super.dispatchTouchEvent(event);
    }

    /**
     * WVFAIR: after page A has loaded, put the slow page in B and leave A
     * tappable. The scenario then taps A's button while B is at its most
     * expensive and asserts both the page's own click and its bounded latency.
     */
    private void startFairArm() {
        if (mFairArm) {
            return;
        }
        mFairArm = true;
        append("fair: slow page started in B");
        if (mSlowView != null) {
            loadData(mSlowView, SLOW_PAGE_B64);
        }
        ProbeWebView fast = mFastView;
        if (fast != null) {
            watchFairTouch(fast);
        }
    }

    private static final String CACHE_BASE = "http://127.0.0.1:18081/cache-page?step=";

    private void runCache() {
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        status = new TextView(this);
        status.setId(R.id.status);
        status.setTextSize(11f);
        status.setGravity(Gravity.START);
        status.setText("uid=" + Process.myUid() + " pid=" + Process.myPid() + "\n");
        root.addView(status, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 760));
        final String[] steps = {
                "cold", "warm", "after-false-cold", "after-false-warm",
                "after-true-cold", "after-true-warm"
        };
        final ProbeWebView wv = new ProbeWebView(
                this, "C", CACHE_BASE + "cold");
        wv.setId(R.id.webview);
        wv.getSettings().setJavaScriptEnabled(true);
        wv.getSettings().setDomStorageEnabled(true);
        wv.setWebViewClient(new WebViewClient() {
            private int finished;

            private void loadNext(String step) {
                append("cache load next step=" + step);
                wv.loadUrl(CACHE_BASE + step);
            }

            @Override
            public void onReceivedError(WebView view, int errorCode, String description, String failingUrl) {
                append("cache error url=" + failingUrl + " code=" + errorCode + " message=" + description);
            }

            @Override
            public void onPageFinished(WebView view, String url) {
                finished++;
                final int n = finished;
                final String step = n >= 1 && n <= steps.length ? steps[n - 1] : "extra-" + n;
                append("cache finish#" + n + " step=" + step + " url=" + url);
                view.evaluateJavascript(
                        "(async function(){"
                        + "try{"
                        + "if(" + (n == 1) + "){document.cookie='wv_cache_cookie=keep; path=/; max-age=3600';"
                        + "localStorage.setItem('wv_cache_ls','keep');}"
                        + "if(window.__dataReady){await window.__dataReady;}"
                        + "var cr=await fetch('/__counts',{cache:'no-store'});"
                        + "var c=await cr.json();"
                        + "var ck=document.cookie.indexOf('wv_cache_cookie=keep')>=0?'keep':'miss';"
                        + "var ls=String(localStorage.getItem('wv_cache_ls'));"
                        + "var js=String(window.__jsMarker||'none');"
                        + "var css=getComputedStyle(document.body).getPropertyValue('--acos-css').trim();"
                        + "var im=document.getElementById('im');var img=String(!!(im&&im.complete&&im.naturalWidth>0));"
                        + "var data=String(window.__dataPrefix||'none');"
                        + "return 'step=" + step + " js='+js+' css='+css+' img='+img+' data='+data"
                        + "+' scriptCount='+(c['/res/shared.js']||0)"
                        + "+' cssCount='+(c['/res/shared.css']||0)"
                        + "+' imgCount='+(c['/res/shared.svg']||0)"
                        + "+' dataCount='+(c['/res/data.txt']||0)"
                        + "+' cookie='+ck+' ls='+ls+' hist='+history.length+' href='+location.href;"
                        + "}catch(e){return 'step=" + step + " error='+e;}"
                        + "})()",
                        new ValueCallback<String>() {
                            @Override
                            public void onReceiveValue(String value) {
                                String shown = value == null ? "null" : value;
                                if (shown.length() >= 2 && shown.startsWith("\"") && shown.endsWith("\"")) {
                                    shown = shown.substring(1, shown.length() - 1);
                                }
                                append("cache state#" + n + " " + shown);
                                if (n == 1) {
                                    loadNext("warm");
                                } else if (n == 2) {
                                    append("cache call clearCache(false)");
                                    wv.clearCache(false);
                                    loadNext("after-false-cold");
                                } else if (n == 3) {
                                    loadNext("after-false-warm");
                                } else if (n == 4) {
                                    append("cache call clearCache(true)");
                                    wv.clearCache(true);
                                    loadNext("after-true-cold");
                                } else if (n == 5) {
                                    loadNext("after-true-warm");
                                } else {
                                    append("cache done");
                                }
                            }
                        });
            }
        });
        root.addView(wv, new LinearLayout.LayoutParams(900, 560));
        setContentView(root);
    }

    /**
     * Two-Session cache arm: role A clears the Session cache after both
     * Sessions are warm; role B loads again after each clear. Server-side
     * gates order the steps across sessions so B's post-clear loads are real
     * measurements, not races, and each role keeps its own cookie and
     * localStorage value.
     */
    private void runCachePair() {
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        status = new TextView(this);
        status.setId(R.id.status);
        status.setTextSize(11f);
        status.setGravity(Gravity.START);
        status.setText("uid=" + Process.myUid() + " pid=" + Process.myPid() + "\n");
        root.addView(status, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 760));
        final String role = getIntent() == null
                ? "" : String.valueOf(getIntent().getStringExtra("role"));
        final String rawBase = getIntent() == null
                ? "" : String.valueOf(getIntent().getStringExtra("base"));
        if (!("A".equals(role) || "B".equals(role)) || rawBase.isEmpty()) {
            append("pair error role=" + role + " base=" + rawBase);
            setContentView(root);
            return;
        }
        final boolean isA = "A".equals(role);
        final String baseUrl = rawBase.endsWith("/")
                ? rawBase.substring(0, rawBase.length() - 1) : rawBase;
        final String pageBase = baseUrl + "/cache-page?role=" + role + "&step=";
        final String[] steps = isA
                ? new String[]{"cold", "warm", "after-false-cold", "after-false-warm",
                        "after-true-cold", "after-true-warm"}
                : new String[]{"cold", "warm", "after-false-warm", "after-true-warm"};
        append("pair start role=" + role + " pid=" + Process.myPid() + " base=" + baseUrl);
        final ProbeWebView wv = new ProbeWebView(this, "P", pageBase + "cold");
        wv.setId(R.id.webview);
        wv.getSettings().setJavaScriptEnabled(true);
        wv.getSettings().setDomStorageEnabled(true);
        wv.setWebViewClient(new WebViewClient() {
            private int finished;

            private void loadNext(String step) {
                append("pair load next role=" + role + " step=" + step);
                wv.loadUrl(pageBase + step);
            }

            private void gate(final String phase, final Runnable next) {
                wv.evaluateJavascript(
                        "(async function(){try{"
                        + "var r=await fetch('/cache-gate?role=" + role + "&phase=" + phase
                        + "',{cache:'no-store'});"
                        + "if(!r.ok){return 'error:http '+r.status;}"
                        + "return 'ok';"
                        + "}catch(e){return 'error:'+e;}})()",
                        new ValueCallback<String>() {
                            @Override
                            public void onReceiveValue(String value) {
                                String shown = value == null ? "null" : value;
                                if (shown.length() >= 2 && shown.startsWith("\"") && shown.endsWith("\"")) {
                                    shown = shown.substring(1, shown.length() - 1);
                                }
                                if ("ok".equals(shown)) {
                                    append("pair gate role=" + role + " phase=" + phase + " ok");
                                    next.run();
                                } else {
                                    append("pair gate role=" + role + " phase=" + phase + " " + shown);
                                }
                            }
                        });
            }

            @Override
            public void onReceivedError(WebView view, int errorCode, String description, String failingUrl) {
                append("pair error url=" + failingUrl + " code=" + errorCode + " message=" + description);
            }

            @Override
            public void onPageFinished(WebView view, String url) {
                finished++;
                final int n = finished;
                final String step = n >= 1 && n <= steps.length ? steps[n - 1] : "extra-" + n;
                append("pair finish#" + n + " role=" + role + " step=" + step + " url=" + url);
                view.evaluateJavascript(
                        "(async function(){"
                        + "try{"
                        + "var role='" + role + "';"
                        + "if(" + (n == 1) + "){document.cookie='wv_cache_cookie=keep-'+role+'; path=/; max-age=3600';"
                        + "localStorage.setItem('wv_cache_ls','keep-'+role);}"
                        + "if(window.__dataReady){await window.__dataReady;}"
                        + "var cr=await fetch('/__counts',{cache:'no-store'});"
                        + "var c=await cr.json();"
                        + "var ck=document.cookie.indexOf('wv_cache_cookie=keep-'+role)>=0?'keep-'+role:'miss';"
                        + "var ls=String(localStorage.getItem('wv_cache_ls'));"
                        + "var js=String(window.__jsMarker||'none');"
                        + "var css=getComputedStyle(document.body).getPropertyValue('--acos-css').trim();"
                        + "var im=document.getElementById('im');var img=String(!!(im&&im.complete&&im.naturalWidth>0));"
                        + "var data=String(window.__dataPrefix||'none');"
                        + "return 'role='+role+' step=" + step + " js='+js+' css='+css+' img='+img+' data='+data"
                        + "+' scriptCount='+(c['/res/shared.js']||0)"
                        + "+' cssCount='+(c['/res/shared.css']||0)"
                        + "+' imgCount='+(c['/res/shared.svg']||0)"
                        + "+' dataCount='+(c['/res/data.txt']||0)"
                        + "+' cookie='+ck+' ls='+ls+' hist='+history.length+' href='+location.href;"
                        + "}catch(e){return 'role='+role+' step=" + step + " error='+e;}"
                        + "})()",
                        new ValueCallback<String>() {
                            @Override
                            public void onReceiveValue(String value) {
                                String shown = value == null ? "null" : value;
                                if (shown.length() >= 2 && shown.startsWith("\"") && shown.endsWith("\"")) {
                                    shown = shown.substring(1, shown.length() - 1);
                                }
                                append("pair state#" + n + " " + shown);
                                if (shown.contains(" error=")) {
                                    return;
                                }
                                if (n == 1) {
                                    loadNext(steps[1]);
                                } else if (n == 2) {
                                    gate("warm", new Runnable() {
                                        @Override
                                        public void run() {
                                            if (isA) {
                                                append("pair call clearCache(false)");
                                                wv.clearCache(false);
                                                loadNext(steps[2]);
                                            } else {
                                                gate("b-after-false-wait", new Runnable() {
                                                    @Override
                                                    public void run() {
                                                        loadNext(steps[2]);
                                                    }
                                                });
                                            }
                                        }
                                    });
                                } else if (isA) {
                                    if (n == 3) {
                                        loadNext(steps[3]);
                                    } else if (n == 4) {
                                        gate("a-false-done", new Runnable() {
                                            @Override
                                            public void run() {
                                                append("pair call clearCache(true)");
                                                wv.clearCache(true);
                                                loadNext(steps[4]);
                                            }
                                        });
                                    } else if (n == 5) {
                                        loadNext(steps[5]);
                                    } else if (n == 6) {
                                        gate("a-true-done", new Runnable() {
                                            @Override
                                            public void run() {
                                                append("pair done role=" + role);
                                            }
                                        });
                                    } else {
                                        append("pair error unexpected finish#" + n);
                                    }
                                } else {
                                    if (n == 3) {
                                        gate("b-false-done", new Runnable() {
                                            @Override
                                            public void run() {
                                                loadNext(steps[3]);
                                            }
                                        });
                                    } else if (n == 4) {
                                        append("pair done role=" + role);
                                    } else {
                                        append("pair error unexpected finish#" + n);
                                    }
                                }
                            }
                        });
            }
        });
        root.addView(wv, new LinearLayout.LayoutParams(900, 560));
        setContentView(root);
    }

    private void runNav() {
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        status = new TextView(this);
        status.setId(R.id.status);
        status.setTextSize(11f);
        status.setGravity(Gravity.START);
        status.setText("uid=" + Process.myUid() + " pid=" + Process.myPid() + "\n");
        root.addView(status, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 760));
        final ProbeWebView wv = new ProbeWebView(
                this, "nav", "file:///android_asset/test.html");
        wv.setId(R.id.webview);
        wv.getSettings().setJavaScriptEnabled(true);
        wv.setWebViewClient(new WebViewClient() {
            private int started;
            private int finished;
            private int errors;
            private boolean secondRequested;
            private boolean fragmentRequested;
            private boolean missingRequested;
            private boolean summaryPosted;

            private String titleOf(WebView view) {
                String title = view.getTitle();
                return title == null ? "" : title;
            }

            private void scheduleSummary() {
                if (summaryPosted) {
                    return;
                }
                summaryPosted = true;
                new android.os.Handler(android.os.Looper.getMainLooper()).postDelayed(() -> {
                    append("nav summary finishes=" + finished + " errors=" + errors
                            + " started=" + started);
                    append("nav done");
                }, 1500);
            }

            @Override
            public void onPageStarted(WebView view, String url, android.graphics.Bitmap favicon) {
                started++;
                append("nav start#" + started + " url=" + url + " title=" + titleOf(view));
            }

            @Override
            public void onPageFinished(WebView view, String url) {
                finished++;
                append("nav finish#" + finished + " url=" + url + " title=" + titleOf(view));
                if (!secondRequested && url.endsWith("/test.html")) {
                    secondRequested = true;
                    append("nav step: load second file:///android_asset/nav.html");
                    view.loadUrl("file:///android_asset/nav.html");
                } else if (url.startsWith("file:///android_asset/nav.html")
                        && !url.contains("#detail") && !fragmentRequested) {
                    fragmentRequested = true;
                    append("nav step: load fragment file:///android_asset/nav.html#detail");
                    view.loadUrl("file:///android_asset/nav.html#detail");
                } else if (url.startsWith("file:///android_asset/nav.html#detail")
                        && !missingRequested) {
                    missingRequested = true;
                    append("nav step: load missing file:///android_asset/nav-missing.html");
                    view.loadUrl("file:///android_asset/nav-missing.html");
                }
            }

            @Override
            public void onReceivedError(WebView view, int errorCode, String description, String failingUrl) {
                errors++;
                append("nav error#" + errors + " url=" + failingUrl + " code=" + errorCode
                        + " message=" + description);
                if (missingRequested) {
                    scheduleSummary();
                }
            }
        });
        root.addView(wv, new LinearLayout.LayoutParams(900, 560));
        append("nav step: load first file:///android_asset/test.html");
        setContentView(root);
    }

    private static String unquote(String value) {
        if (value == null) {
            return "null";
        }
        if (value.length() >= 2 && value.startsWith("\"") && value.endsWith("\"")) {
            return value.substring(1, value.length() - 1);
        }
        return value;
    }

    private static String mimeFor(String path) {
        String lower = path.toLowerCase(java.util.Locale.ROOT);
        if (lower.endsWith(".html") || lower.endsWith(".htm")) {
            return "text/html";
        }
        if (lower.endsWith(".css")) {
            return "text/css";
        }
        if (lower.endsWith(".js")) {
            return "text/javascript";
        }
        if (lower.endsWith(".txt")) {
            return "text/plain";
        }
        if (lower.endsWith(".svg")) {
            return "image/svg+xml";
        }
        return "application/octet-stream";
    }


    private static final String ANIM_PAGE =
            "<!doctype html><html><head><meta charset='utf-8'><title>acos anim page</title>"
            + "<style>html,body{margin:0;height:100%;background:#ff0000}"
            + "@keyframes acosanim{from{background:#ff0000}to{background:#0000ff}}"
            + "body{animation:acosanim 300ms linear forwards}</style></head>"
            + "<body></body></html>";

    private static final String ANIM_PAGE_B64;
    static {
        String b64 = "";
        try {
            b64 = android.util.Base64.encodeToString(
                    ANIM_PAGE.getBytes("UTF-8"), android.util.Base64.NO_WRAP);
        } catch (Exception e) {
            b64 = "";
        }
        ANIM_PAGE_B64 = b64;
    }

    private void runAnimation() {
        final LinearLayout root = statusRoot();
        final ProbeWebView wv = new ProbeWebView(this, "anim", "data:text/html;base64," + ANIM_PAGE_B64);
        wv.setId(R.id.webview);
        wv.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String url) {
                append("anim page finished");
                view.postDelayed(() -> {
                    android.graphics.Bitmap bmp = android.graphics.Bitmap.createBitmap(
                            900, 560, android.graphics.Bitmap.Config.ARGB_8888);
                    android.graphics.Canvas canvas = new android.graphics.Canvas(bmp);
                    view.draw(canvas);
                    int px = bmp.getPixel(450, 280);
                    int r = android.graphics.Color.red(px);
                    int g = android.graphics.Color.green(px);
                    int b = android.graphics.Color.blue(px);
                    append("anim pixel r=" + r + " g=" + g + " b=" + b
                            + (b > 180 && r < 60 ? " anim blue" : " anim stuck"));
                    append("anim done");
                }, 800);
            }
        });
        root.addView(wv, new LinearLayout.LayoutParams(900, 560));
        setContentView(root);
    }



    private static final String COST_PAGE =
            "<!doctype html><html><body style='margin:0;background:#ff0000'>"
            + "<div style='font:24px sans-serif;color:#ffffff'>cost normal page</div>"
            + "</body></html>";

    private static final String COST_PAGE_B64;
    static {
        String b64 = "";
        try {
            b64 = android.util.Base64.encodeToString(
                    COST_PAGE.getBytes("UTF-8"), android.util.Base64.NO_WRAP);
        } catch (Exception e) {
            b64 = "";
        }
        COST_PAGE_B64 = b64;
    }

    private void runCostNormal() {
        LinearLayout root = statusRoot();
        setContentView(root);
        final WebView wv = new WebView(this);
        wv.setId(R.id.webview);
        final long[] start = {0};
        wv.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String url) {
                long ms = SystemClock.uptimeMillis() - start[0];
                append("cost-normal finished ms=" + ms);
                append("cost-normal done");
            }
        });
        root.addView(wv, new LinearLayout.LayoutParams(900, 560));
        wv.postDelayed(() -> {
            start[0] = SystemClock.uptimeMillis();
            append("cost-normal start");
            wv.loadUrl("data:text/html;base64," + COST_PAGE_B64);
        }, 600);
    }

    private void runCostIntercept() {
        LinearLayout root = statusRoot();
        setContentView(root);
        final WebView wv = new WebView(this);
        wv.setId(R.id.webview);
        wv.getSettings().setJavaScriptEnabled(true);
        final int many = 40;
        final String one = "https://localhost/cost/one.html";
        final String all = "https://localhost/cost/many.html";
        final long[] start = {0};
        final int[] finished = {0};
        wv.setWebViewClient(new WebViewClient() {
            @Override
            public WebResourceResponse shouldInterceptRequest(WebView view, WebResourceRequest request) {
                String url = request.getUrl().toString();
                if (!"https".equals(request.getUrl().getScheme()) || !"localhost".equals(request.getUrl().getHost())) {
                    return null;
                }
                if (one.equals(url)) {
                    String html = "<!doctype html><html><body><script>"
                            + "var x=new XMLHttpRequest();x.open('GET','/r0',false);x.send();"
                            + "</script><h1>one</h1></body></html>";
                    return new WebResourceResponse("text/html", "utf-8",
                            new ByteArrayInputStream(html.getBytes()));
                }
                if (all.equals(url)) {
                    StringBuilder html = new StringBuilder("<!doctype html><html><body><script>");
                    for (int i = 0; i < many; i++) {
                        html.append("var x").append(i).append("=new XMLHttpRequest();x")
                                .append(i).append(".open('GET','/r").append(i)
                                .append("',false);x").append(i).append(".send();");
                    }
                    html.append("</script><h1>many</h1></body></html>");
                    return new WebResourceResponse("text/html", "utf-8",
                            new ByteArrayInputStream(html.toString().getBytes()));
                }
                if (request.getUrl().getPath() != null && request.getUrl().getPath().startsWith("/r")) {
                    return new WebResourceResponse("text/plain", "utf-8",
                            new ByteArrayInputStream("ok".getBytes()));
                }
                return null;
            }

            @Override
            public void onPageFinished(WebView view, String url) {
                long ms = SystemClock.uptimeMillis() - start[0];
                finished[0]++;
                if (finished[0] == 1) {
                    append("cost-intercept one ms=" + ms);
                    start[0] = SystemClock.uptimeMillis();
                    wv.loadUrl(all);
                } else {
                    append("cost-intercept many ms=" + ms);
                    append("cost-intercept done");
                }
            }
        });
        root.addView(wv, new LinearLayout.LayoutParams(900, 560));
        wv.postDelayed(() -> {
            start[0] = SystemClock.uptimeMillis();
            append("cost-intercept start");
            wv.loadUrl(one);
        }, 600);
    }

    private void runServiceWorker() {
        LinearLayout root = statusRoot();
        setContentView(root);
        try {
            ServiceWorkerController one = ServiceWorkerController.getInstance();
            ServiceWorkerController two = ServiceWorkerController.getInstance();
            append("sw getInstance=" + (one != null) + " singleton=" + (one == two));
            ServiceWorkerWebSettings settings = one.getServiceWorkerWebSettings();
            append("sw settings=" + (settings != null));
            int defaultCache = settings.getCacheMode();
            boolean defaultContent = settings.getAllowContentAccess();
            boolean defaultFile = settings.getAllowFileAccess();
            boolean defaultBlock = settings.getBlockNetworkLoads();
            settings.setCacheMode(WebSettings.LOAD_NO_CACHE);
            settings.setAllowContentAccess(false);
            settings.setAllowFileAccess(false);
            settings.setBlockNetworkLoads(true);
            append("sw settings cache=" + settings.getCacheMode()
                    + " content=" + settings.getAllowContentAccess()
                    + " file=" + settings.getAllowFileAccess()
                    + " block=" + settings.getBlockNetworkLoads());
            one.setServiceWorkerClient(new ServiceWorkerClient() {
                @Override
                public WebResourceResponse shouldInterceptRequest(WebResourceRequest request) {
                    return null;
                }
            });
            append("sw client set");
            one.setServiceWorkerClient(null);
            append("sw client cleared");
            settings.setCacheMode(defaultCache);
            settings.setAllowContentAccess(defaultContent);
            settings.setAllowFileAccess(defaultFile);
            settings.setBlockNetworkLoads(defaultBlock);
            append("sw defaults cache=" + defaultCache + " content=" + defaultContent
                    + " file=" + defaultFile + " block=" + defaultBlock);
            append("sw done");
        } catch (Throwable t) {
            append("sw FAILED: " + t.getClass().getName() + ": " + t.getMessage());
        }
    }

    private void runHybrid() {
        final LinearLayout root = statusRoot();
        final String origin = "https://localhost";
        final ProbeWebView wv = new ProbeWebView(this, "hybrid", origin + "/index.html");
        wv.setId(R.id.webview);
        wv.getSettings().setJavaScriptEnabled(true);
        final java.util.HashMap<String, String> emptyHeaders = new java.util.HashMap<>();
        final boolean[] finished = {false};
        wv.setWebViewClient(new WebViewClient() {
            @Override
            public WebResourceResponse shouldInterceptRequest(WebView view, WebResourceRequest request) {
                Uri uri = request.getUrl();
                if (!"https".equals(uri.getScheme()) || !"localhost".equals(uri.getHost())) {
                    append("hybrid bypass " + request.getMethod() + " " + uri
                            + " main=" + request.isForMainFrame());
                    return null;
                }
                String path = uri.getPath();
                if (path == null || path.isEmpty()) {
                    path = "/";
                }
                if (path.contains("..")) {
                    append("hybrid traversal denied path=" + path);
                    return new WebResourceResponse("text/plain", "utf-8", 403, "Forbidden",
                            emptyHeaders,
                            new java.io.ByteArrayInputStream("forbidden".getBytes()));
                }
                String asset = path.startsWith("/") ? path.substring(1) : path;
                if (asset.isEmpty()) {
                    asset = "index.html";
                }
                try {
                    InputStream in = getAssets().open("hybrid/" + asset);
                    append("hybrid intercept " + request.getMethod() + " " + path
                            + " main=" + request.isForMainFrame() + " status=200");
                    return new WebResourceResponse(mimeFor(asset), "utf-8", 200, "OK",
                            emptyHeaders, in);
                } catch (java.io.IOException e) {
                    append("hybrid intercept " + request.getMethod() + " " + path
                            + " main=" + request.isForMainFrame() + " status=404");
                    return new WebResourceResponse("text/plain", "utf-8", 404, "Not Found",
                            emptyHeaders,
                            new java.io.ByteArrayInputStream(("missing:" + path).getBytes()));
                }
            }

            @Override
            public void onPageFinished(final WebView view, String url) {
                append("hybrid page finished " + url);
                waitReady(view, 0);
            }

            private void waitReady(final WebView view, final int n) {
                view.evaluateJavascript("String(window.__ready === true)", value -> {
                    if ("\"true\"".equals(value) || "true".equals(value)) {
                        startChannel(view);
                    } else if (n < 100) {
                        view.postDelayed(() -> waitReady(view, n + 1), 100);
                    } else {
                        append("hybrid TIMEOUT waiting ready");
                    }
                });
            }

            private void startChannel(final WebView view) {
                final WebMessagePort[] channel = view.createWebMessageChannel();
                channel[0].setWebMessageCallback(new WebMessagePort.WebMessageCallback() {
                    @Override
                    public void onMessage(WebMessagePort port, WebMessage message) {
                        String data = message.getData();
                        append("hybrid port app<-page " + data);
                        if ("page-ready".equals(data)) {
                            new android.os.Handler(android.os.Looper.getMainLooper())
                                    .post(() -> channel[0].postMessage(
                                            new WebMessage("app-on-port")));
                        } else if (data.startsWith("page-reply:")) {
                            finishHybrid(view, finished);
                        }
                    }
                });
                view.postWebMessage(new WebMessage("blocked"), Uri.parse("https://wrong.example"));
                view.postWebMessage(
                        new WebMessage("hello-from-app", new WebMessagePort[] {channel[1]}),
                        Uri.parse(origin));
                view.postDelayed(() -> {
                    if (!finished[0]) {
                        append("hybrid TIMEOUT waiting port reply");
                    }
                }, 12000);
            }
        });
        root.addView(wv, new LinearLayout.LayoutParams(900, 560));
        setContentView(root);
    }

    private void finishHybrid(WebView view, boolean[] finished, int attempt) {
        if (finished[0]) {
            return;
        }
        if (attempt >= 50) {
            append("hybrid TIMEOUT waiting frame");
            return;
        }
        view.evaluateJavascript(
                "(function(){var f=document.getElementById('f');var fc='pending';"
                + "try{var d=f&&f.contentDocument;var el=d&&d.getElementById('fh');"
                + "if(el&&el.textContent){fc=el.textContent;}}catch(e){fc='err';}"
                + "return 'css='+getComputedStyle(document.getElementById('styled')).color"
                + "+' module='+window.__module"
                + "+' fetch='+window.__fetch"
                + "+' missing='+window.__missing"
                + "+' frame='+fc"
                + "+' blocked='+window.__blocked"
                + "+' fromApp='+window.__fromApp"
                + "+' portFromApp='+window.__portFromApp"
                + "+' outside='+window.__outside;})()",
                value -> {
                    String shown = unquote(value);
                    if (shown.contains("frame=pending")) {
                        view.postDelayed(() -> finishHybrid(view, finished, attempt + 1), 100);
                        return;
                    }
                    finished[0] = true;
                    append("hybrid summary " + shown);
                    append("hybrid done");
                });
    }

    private void finishHybrid(WebView view, boolean[] finished) {
        finishHybrid(view, finished, 0);
    }

    private LinearLayout statusRoot() {
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        status = new TextView(this);
        status.setId(R.id.status);
        status.setTextSize(11f);
        status.setGravity(Gravity.START);
        status.setText("uid=" + Process.myUid() + " pid=" + Process.myPid() + "\n");
        root.addView(status, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 760));
        return root;
    }

    /** Keeps the engine loading for 1.5 s, so a load is in flight at destroy. */
    private static final String BUSY_URL = "data:text/html,<script>"
            + "var e=Date.now()+1500;while(Date.now()<e){}</script>busy";

    /**
     * Teardown arm: each round loads a page in a new WebView and destroys it
     * with work queued or in flight on the view worker. No callback may reach
     * the destroyed view and the process must survive to load a last page.
     */
    private void runTeardown() {
        LinearLayout root = statusRoot();
        setContentView(root);
        teardownRound(root, 1, new int[1]);
    }

    private void teardownRound(LinearLayout root, int round, int[] late) {
        final ProbeWebView wv = new ProbeWebView(
                this, "T" + round, "file:///android_asset/test.html");
        wv.setId(R.id.webview);
        wv.getSettings().setJavaScriptEnabled(true);
        wv.setWebViewClient(new WebViewClient() {
            private boolean started;
            private boolean tornDown;

            private void destroyNow() {
                root.removeView(wv);
                tornDown = true;
                wv.destroy();
                append("teardown destroyed round=" + round);
                root.postDelayed(() -> teardownRound(root, round + 1, late), 2000);
            }

            @Override
            public void onReceivedError(WebView view, int errorCode, String description, String failingUrl) {
                if (tornDown) {
                    late[0]++;
                }
                append("teardown error round=" + round + " url=" + failingUrl + " " + description);
            }

            @Override
            public void onPageFinished(WebView view, String url) {
                if (tornDown) {
                    late[0]++;
                    append("teardown late finish round=" + round + " url=" + url);
                    return;
                }
                if (started) {
                    append("teardown unexpected finish round=" + round + " url=" + url);
                    return;
                }
                started = true;
                switch (round) {
                    case 1: // load, clear and destroy back to back
                        wv.loadUrl(BUSY_URL);
                        wv.clearCache(true);
                        destroyNow();
                        break;
                    case 2: // a load in flight with a clear queued behind it
                        wv.loadUrl(BUSY_URL);
                        wv.clearCache(true);
                        root.postDelayed(this::destroyNow, 400);
                        break;
                    case 3: // a clear on its own, racing the destroy
                    case 4:
                    case 5:
                        wv.clearCache(true);
                        destroyNow();
                        break;
                    default:
                        append("teardown summary rounds=5 late=" + late[0]
                                + " survivor=" + view.getTitle());
                }
            }
        });
        root.addView(wv, new LinearLayout.LayoutParams(900, 560));
    }

    /**
     * Callback counts for loads that never replace the page, against the
     * devserver: a pushed route, an overridden link, a 204 reply, and fragments
     * that Chromium normalizes.
     */
    private void runNavAbort() {
        LinearLayout root = statusRoot();
        final String page = "http://127.0.0.1:18081/cache-page";
        final ProbeWebView wv = new ProbeWebView(this, "abort", page);
        wv.setId(R.id.webview);
        wv.getSettings().setJavaScriptEnabled(true);
        wv.setWebViewClient(new WebViewClient() {
            private int finished;
            private int errors;

            @Override
            public boolean shouldOverrideUrlLoading(WebView view, String url) {
                append("abort override url=" + url);
                return url.startsWith("acos:");
            }

            @Override
            public void onReceivedError(WebView view, int errorCode, String description, String failingUrl) {
                errors++;
                append("abort error url=" + failingUrl + " " + description);
            }

            @Override
            public void onPageFinished(WebView view, String url) {
                finished++;
                append("abort finish#" + finished + " url=" + url);
                switch (finished) {
                    case 1:
                        view.evaluateJavascript("history.pushState(null,'','/route');1", null);
                        view.postDelayed(() -> {
                            append("abort route finishes=" + finished + " getUrl=" + view.getUrl());
                            view.evaluateJavascript("location.href='acos://external';1", null);
                        }, 1000);
                        break;
                    case 2:
                        view.loadUrl("http://127.0.0.1:18081/favicon.ico");
                        break;
                    case 3:
                        view.loadUrl("http://127.0.0.1:18081/route#my note");
                        break;
                    case 4:
                        view.evaluateJavascript("location.hash='clicked';1", null);
                        break;
                    case 5:
                        view.postDelayed(() -> append("abort summary finishes=" + finished
                                + " errors=" + errors), 1000);
                        break;
                    default:
                        break;
                }
            }
        });
        root.addView(wv, new LinearLayout.LayoutParams(900, 560));
        setContentView(root);
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        if (getIntent() != null && "teardown".equals(getIntent().getStringExtra("arm"))) {
            runTeardown();
            return;
        }
        if (getIntent() != null && "nav-abort".equals(getIntent().getStringExtra("arm"))) {
            runNavAbort();
            return;
        }
        if (getIntent() != null && "nav".equals(getIntent().getStringExtra("arm"))) {
            runNav();
            return;
        }
        if (getIntent() != null && "hybrid".equals(getIntent().getStringExtra("arm"))) {
            runHybrid();
            return;
        }
        if (getIntent() != null && "anim".equals(getIntent().getStringExtra("arm"))) {
            runAnimation();
            return;
        }
        if (getIntent() != null && "sw".equals(getIntent().getStringExtra("arm"))) {
            runServiceWorker();
            return;
        }
        if (getIntent() != null && "cost-normal".equals(getIntent().getStringExtra("arm"))) {
            runCostNormal();
            return;
        }
        if (getIntent() != null && "cost-intercept".equals(getIntent().getStringExtra("arm"))) {
            runCostIntercept();
            return;
        }
        if (getIntent() != null && "cache".equals(getIntent().getStringExtra("arm"))) {
            runCache();
            return;
        }
        if (getIntent() != null && "cache-pair".equals(getIntent().getStringExtra("arm"))) {
            runCachePair();
            return;
        }
        if (getIntent() != null && "live-reload".equals(getIntent().getStringExtra("arm"))) {
            runLiveReload();
            return;
        }
        if (getIntent() != null && "guest-ws".equals(getIntent().getStringExtra("arm"))) {
            runGuestLoopback();
            return;
        }
        if (getIntent() != null && getIntent().getBooleanExtra("pinch", false)) {
            LinearLayout pinchRoot = new LinearLayout(this);
            pinchRoot.setOrientation(LinearLayout.VERTICAL);
            status = new TextView(this);
            status.setId(R.id.status);
            status.setTextSize(11f);
            pinchRoot.addView(status, new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, 520));
            ProbeWebView wv = new ProbeWebView(
                    this, "P", "data:text/html;base64," + PINCH_PAGE_B64);
            wv.setId(R.id.webview);
            WebSettings settings = wv.getSettings();
            settings.setDisplayZoomControls(false);
            settings.setBuiltInZoomControls(true);
            settings.setSupportZoom(true);
            settings.setUseWideViewPort(true);
            wv.setWebViewClient(new WebViewClient() {
                @Override
                public void onPageFinished(WebView view, String url) {
                    append("pinch page finished");
                    view.postDelayed(() -> runPinch(view), 100);
                }
            });
            pinchRoot.addView(wv, new LinearLayout.LayoutParams(900, 560));
            setContentView(pinchRoot);
            return;
        }
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        status = new TextView(this);
        status.setId(R.id.status);
        status.setTextSize(12f);
        status.setGravity(Gravity.START);
        status.setText("uid=" + Process.myUid() + " pid=" + Process.myPid() + "\n");
        // Fixed height: the probe's own log must not push the WebViews around
        // (a wrap-content status TextView outgrew the screen and left page A
        // clipped). The full text is still the node's `text` for assertions.
        root.addView(status, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 420));
        ScrollView scroll = new ScrollView(this);
        scroll.addView(root);
        setContentView(scroll);

        try {
            append("hasSystemFeature(android.software.webview)="
                    + getPackageManager().hasSystemFeature("android.software.webview"));
            append("WebView.getCurrentWebViewPackage()=" + WebView.getCurrentWebViewPackage());

            // Page A: the broker intercepts file:///android_asset/test.html and
            // asks this process for the APK asset bytes (WIRE.md §4.3).
            ProbeWebView a = addWebView(
                    root, R.id.webview, "A", "file:///android_asset/test.html", false, true);
            mFastView = a;
            append("WebView created: " + a);
            a.addJavascriptInterface(new Bridge(this), "acosBridge");

            // Page B (WV8): the viewport arms. Created with the wide switch on
            // *before* the first load, and pointed at a page that declares
            // `<meta name="viewport" content="width=640">`; `advanceViewportArm`
            // then walks the remaining arms (see the comment there).
            ProbeWebView b = addWebView(root, R.id.webview2,
                    "B", "file:///android_asset/viewport-meta.html", true, true);
            mViewportView = b;
            mSlowView = b;
            append("WebView created: " + b);
            // WVFAIR: the fairness arm's trigger. Tapping this loads the
            // deliberately slow page in B, so the *next* tap on A happens while
            // the engine is being kept busy by the second WebView. The WV8
            // scenario never taps it, so B keeps its viewport arms there.
            android.widget.TextView slow = new android.widget.TextView(this);
            slow.setId(R.id.slow);
            slow.setText("start slow page in B");
            slow.setTextSize(14f);
            slow.setPadding(8, 8, 8, 8);
            slow.setOnClickListener(v -> {
                // The button's own text is the tap's visible effect (a tap step
                // asserts the tree changed); the slow page then starts in B.
                slow.setText("slow page started in B");
                startFairArm();
            });
            root.addView(slow, new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, 60));
            ProbeProviderView providerProbe = new ProbeProviderView(this);
            root.addView(providerProbe, new LinearLayout.LayoutParams(4, 4));
        } catch (Throwable t) {
            StringBuilder where = new StringBuilder();
            StackTraceElement[] st = t.getStackTrace();
            for (int i = 0; i < Math.min(5, st.length); i++) {
                where.append("\n  at ").append(st[i]);
            }
            append("WebView FAILED: " + t.getClass().getName() + ": " + t.getMessage() + where);
        }
    }
}
