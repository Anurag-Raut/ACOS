package dev.acos.fixtures.webviewsettings;

import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.Message;
import android.util.Base64;
import android.util.Log;
import android.view.Gravity;
import android.view.ViewGroup;
import android.webkit.CookieManager;
import android.webkit.DownloadListener;
import android.webkit.ValueCallback;
import android.webkit.WebBackForwardList;
import android.webkit.WebChromeClient;
import android.webkit.WebHistoryItem;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.webkit.WebViewDatabase;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.TextView;
import java.io.File;
import java.io.FileOutputStream;
import java.nio.charset.StandardCharsets;
import java.util.Collections;

public class MainActivity extends Activity {
    private static final String TAG = "WVSettings";

    private static final class SettingsWebView extends WebView {
        private String pendingUrl;
        private boolean loaded;
        private Runnable pendingRun;

        SettingsWebView(Context context) {
            super(context);
        }

        void loadWhenSized(String url) {
            pendingUrl = url;
            if (!loaded && getWidth() > 0 && getHeight() > 0) {
                loaded = true;
                post(() -> loadUrl(pendingUrl));
            }
        }

        void runWhenSized(Runnable run) {
            pendingRun = run;
            if (getWidth() > 0 && getHeight() > 0) {
                post(run);
            }
        }

        @Override
        protected void onSizeChanged(int w, int h, int oldw, int oldh) {
            super.onSizeChanged(w, h, oldw, oldh);
            if (!loaded && pendingUrl != null && w > 0 && h > 0) {
                loaded = true;
                post(() -> loadUrl(pendingUrl));
            }
            if (pendingRun != null && w > 0 && h > 0) {
                Runnable run = pendingRun;
                pendingRun = null;
                post(run);
            }
        }
    }

    private TextView status;
    private volatile boolean mStopSwap;
    private volatile int mSwapInside;
    private volatile int mSwapOutside;
    private volatile int mSwapErrors;
    private final StringBuilder log = new StringBuilder();

    @Override
    protected void onDestroy() {
        mStopSwap = true;
        super.onDestroy();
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

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        if (getIntent() != null && getIntent().getBooleanExtra("reject", false)) {
            LinearLayout root = new LinearLayout(this);
            root.setOrientation(LinearLayout.VERTICAL);
            TextView label = new TextView(this);
            label.setId(R.id.status);
            label.setText("reject armed");
            root.addView(label, new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, 200));
            Button trigger = new Button(this);
            trigger.setId(R.id.reject);
            trigger.setText("run rejected setter");
            root.addView(trigger, new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, 120));
            WebView bad = new WebView(this);
            bad.setId(R.id.webview);
            root.addView(bad, new LinearLayout.LayoutParams(900, 560));
            setContentView(root);
            final boolean rejectZoom = getIntent().getBooleanExtra("reject_zoom", false);
            final boolean rejectZoomBuiltin =
                    getIntent().getBooleanExtra("reject_zoom_builtin", false);
            trigger.setOnClickListener(v -> {
                if (rejectZoomBuiltin) {
                    WebSettings s = bad.getSettings();
                    s.setBuiltInZoomControls(true);
                    bad.loadUrl("data:text/html,<h1>refused</h1>");
                } else if (rejectZoom) {
                    WebSettings s = bad.getSettings();
                    s.setDisplayZoomControls(false);
                    s.setBuiltInZoomControls(true);
                    s.setDisplayZoomControls(true);
                    bad.loadUrl("data:text/html,<h1>refused</h1>");
                } else {
                    bad.getSettings().setLayoutAlgorithm(null);
                }
            });
            return;
        }
        String arm = getIntent() != null ? getIntent().getStringExtra("arm") : null;
        if (arm != null) {
            if ("windows".equals(arm)) {
                runWindows(getIntent().getBooleanExtra("support", true),
                        getIntent().getBooleanExtra("rejectFirst", false));
            } else if ("autopopup".equals(arm)) {
                runAutoPopup(getIntent().getBooleanExtra("auto", true));
            } else if ("download".equals(arm)) {
                runDownload(getIntent().getBooleanExtra("listener", true));
            } else if ("cookies".equals(arm)) {
                runCookies();
            } else if ("cookiesoff".equals(arm)) {
                runCookiesOff();
            } else if ("files".equals(arm)) {
                runFiles(getIntent().getBooleanExtra("allow", true),
                        getIntent().getBooleanExtra("fromFileUrls", true));
            } else if ("closedpopup".equals(arm)) {
                runClosedPopup();
            } else if ("adoptready".equals(arm)) {
                runAdoptReady();
            } else if ("fileswap".equals(arm)) {
                runFileSwap();
            } else if ("statics".equals(arm)) {
                runStatics();
            } else if ("history".equals(arm)) {
                runHistory();
            } else if ("early".equals(arm)) {
                runEarlyLoad();
            } else if ("late".equals(arm)) {
                runLateLoad();
            } else if ("autoplay".equals(arm)) {
                runAutoplay();
            } else if ("encoding".equals(arm)) {
                runEncoding();
            } else if ("universal".equals(arm)) {
                runUniversal();
            } else if ("cacheonly".equals(arm)) {
                runCacheOnly();
            }
            return;
        }
        if (getIntent() != null && getIntent().getBooleanExtra("zoom", false)) {
            LinearLayout root = new LinearLayout(this);
            root.setOrientation(LinearLayout.VERTICAL);
            status = new TextView(this);
            status.setId(R.id.status);
            status.setTextSize(11f);
            root.addView(status, new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, 400));
            WebView wv = new WebView(this);
            wv.setId(R.id.webview);
            root.addView(wv, new LinearLayout.LayoutParams(900, 560));
            setContentView(root);
            try {
                WebSettings s = wv.getSettings();
                append("zoom defaults: builtIn=" + s.getBuiltInZoomControls()
                        + " display=" + s.getDisplayZoomControls());
                s.setDisplayZoomControls(true);
                append("zoom accepted displayWithBuiltInOff: builtIn="
                        + s.getBuiltInZoomControls()
                        + " display=" + s.getDisplayZoomControls());
                s.setBuiltInZoomControls(true);
                append("zoom both: builtIn=" + s.getBuiltInZoomControls()
                        + " display=" + s.getDisplayZoomControls());
                wv.measure(
                        android.view.View.MeasureSpec.makeMeasureSpec(900, android.view.View.MeasureSpec.EXACTLY),
                        android.view.View.MeasureSpec.makeMeasureSpec(560, android.view.View.MeasureSpec.EXACTLY));
                wv.layout(0, 0, 900, 560);
                append("zoom layout between setters=ok");
                wv.loadUrl("data:text/html,<h1>both ok</h1>");
                append("zoom both load=ok");
                s.setSupportZoom(true);
                s.setDisplayZoomControls(false);
                s.setBuiltInZoomControls(true);
                append("zoom= supportZoom=" + s.supportZoom()
                        + " builtInZoomControls=" + s.getBuiltInZoomControls()
                        + " displayZoomControls=" + s.getDisplayZoomControls());
                wv.loadUrl("data:text/html,<h1>zoom ok</h1>");
                append("zoom load=ok");
                s.setDisplayZoomControls(true);
                s.setBuiltInZoomControls(false);
                append("zoom reverse= builtInZoomControls=" + s.getBuiltInZoomControls()
                        + " displayZoomControls=" + s.getDisplayZoomControls());
            } catch (Throwable t) {
                append("zoom error=" + t.getClass().getName() + ": " + t.getMessage());
            }
            return;
        }
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        status = new TextView(this);
        status.setId(R.id.status);
        status.setTextSize(11f);
        status.setGravity(Gravity.START);
        root.addView(status, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 520));
        setContentView(root);

        try {
            SettingsWebView wv = new SettingsWebView(this);
            wv.setId(R.id.webview);
            WebSettings s = wv.getSettings();
            append("defaults: fixed=" + s.getDefaultFixedFontSize()
                    + " encoding=" + s.getDefaultTextEncodingName()
                    + " minFont=" + s.getMinimumFontSize()
                    + " minLogical=" + s.getMinimumLogicalFontSize()
                    + " layout=" + s.getLayoutAlgorithm()
                    + " domStorage=" + s.getDomStorageEnabled());
            s.setJavaScriptEnabled(true);
            s.setAllowFileAccess(false);
            s.setAllowContentAccess(false);
            s.setAllowFileAccessFromFileURLs(false);
            s.setAllowUniversalAccessFromFileURLs(false);
            s.setDomStorageEnabled(false);
            s.setSupportMultipleWindows(false);
            s.setJavaScriptCanOpenWindowsAutomatically(false);
            s.setGeolocationEnabled(false);
            s.setSafeBrowsingEnabled(false);
            s.setDisplayZoomControls(false);
            s.setSupportZoom(false);
            s.setBuiltInZoomControls(false);
            s.setDatabaseEnabled(false);
            s.setMediaPlaybackRequiresUserGesture(true);
            s.setMixedContentMode(WebSettings.MIXED_CONTENT_COMPATIBILITY_MODE);
            s.setBlockNetworkLoads(true);
            s.setTextZoom(120);
            s.setDefaultFontSize(24);
            s.setDefaultFixedFontSize(14);
            s.setStandardFontFamily("DejaVu Sans");
            s.setFixedFontFamily("DejaVu Sans Mono");
            s.setSansSerifFontFamily("DejaVu Sans");
            s.setSerifFontFamily("DejaVu Serif");
            s.setCursiveFontFamily("DejaVu Sans");
            s.setFantasyFontFamily("DejaVu Sans");
            s.setUserAgentString("AcosSettingsProbe/1.0");
            s.setCacheMode(WebSettings.LOAD_NO_CACHE);
            s.setLoadsImagesAutomatically(false);
            s.setBlockNetworkImage(true);
            s.setUseWideViewPort(true);
            s.setLoadWithOverviewMode(false);
            s.setSavePassword(false);
            s.setSaveFormData(false);
            s.setLightTouchEnabled(false);
            s.setEnableSmoothTransition(false);
            s.setRenderPriority(WebSettings.RenderPriority.NORMAL);
            s.setPluginState(WebSettings.PluginState.OFF);
            s.setDatabasePath("/data/local/tmp/db");
            s.setGeolocationDatabasePath("/data/local/tmp/geo");
            s.setDefaultZoom(WebSettings.ZoomDensity.MEDIUM);
            s.setNeedInitialFocus(true);
            s.setLayoutAlgorithm(WebSettings.LayoutAlgorithm.NORMAL);
            s.setDisabledActionModeMenuItems(WebSettings.MENU_ITEM_SHARE);
            s.setOffscreenPreRaster(false);
            try {
                s.setMixedContentMode(WebSettings.MIXED_CONTENT_ALWAYS_ALLOW);
                append("mixed always=0");
            } catch (UnsupportedOperationException e) {
                append("mixed always=" + e.getMessage());
            }
            s.setLayoutAlgorithm(WebSettings.LayoutAlgorithm.SINGLE_COLUMN);
            append("accept layout=" + s.getLayoutAlgorithm());
            s.setLayoutAlgorithm(WebSettings.LayoutAlgorithm.NORMAL);
            s.setNeedInitialFocus(false);
            append("accept focus=ok");
            s.setOffscreenPreRaster(true);
            append("accept preraster=" + s.getOffscreenPreRaster());
            s.setOffscreenPreRaster(false);
            append("settings applied");
            append("getters:"
                    + " allowFileAccess=" + s.getAllowFileAccess()
                    + " allowContentAccess=" + s.getAllowContentAccess()
                    + " allowFileAccessFromFileURLs=" + s.getAllowFileAccessFromFileURLs()
                    + " allowUniversalAccessFromFileURLs=" + s.getAllowUniversalAccessFromFileURLs()
                    + " domStorage=" + s.getDomStorageEnabled()
                    + " multipleWindows=" + s.supportMultipleWindows()
                    + " jsCanOpenWindows=" + s.getJavaScriptCanOpenWindowsAutomatically()
                    + " safeBrowsing=" + s.getSafeBrowsingEnabled()
                    + " displayZoomControls=" + s.getDisplayZoomControls()
                    + " supportZoom=" + s.supportZoom()
                    + " builtInZoomControls=" + s.getBuiltInZoomControls()
                    + " databaseEnabled=" + s.getDatabaseEnabled()
                    + " mediaPlaybackGesture=" + s.getMediaPlaybackRequiresUserGesture()
                    + " mixedContent=" + s.getMixedContentMode()
                    + " layout=" + s.getLayoutAlgorithm()
                    + " textZoom=" + s.getTextZoom()
                    + " defaultFontSize=" + s.getDefaultFontSize()
                    + " defaultFixedFontSize=" + s.getDefaultFixedFontSize()
                    + " standardFontFamily=" + s.getStandardFontFamily()
                    + " fixedFontFamily=" + s.getFixedFontFamily()
                    + " serifFontFamily=" + s.getSerifFontFamily()
                    + " cacheMode=" + s.getCacheMode()
                    + " loadsImages=" + s.getLoadsImagesAutomatically()
                    + " blockNetworkImage=" + s.getBlockNetworkImage()
                    + " blockNetworkLoads=" + s.getBlockNetworkLoads()
                    + " useWideViewPort=" + s.getUseWideViewPort()
                    + " loadWithOverviewMode=" + s.getLoadWithOverviewMode()
                    + " userAgent=" + s.getUserAgentString()
                    + " savePassword=" + s.getSavePassword()
                    + " saveFormData=" + s.getSaveFormData()
                    + " lightTouch=" + s.getLightTouchEnabled()
                    + " smoothTransition=" + s.enableSmoothTransition()
                    + " pluginState=" + s.getPluginState()
                    + " databasePath=" + s.getDatabasePath()
                    + " defaultZoom=" + s.getDefaultZoom()
                    + " disabledActionModeMenuItems=" + s.getDisabledActionModeMenuItems()
                    + " offscreenPreRaster=" + s.getOffscreenPreRaster()
                    + " defaultTextEncodingName=" + s.getDefaultTextEncodingName());
            wv.setWebChromeClient(new WebChromeClient());
            wv.setWebViewClient(new WebViewClient() {
                @Override
                public void onPageFinished(WebView view, String url) {
                    append("page finished progress=" + view.getProgress());
                    view.evaluateJavascript(
                            "(function(){var h=document.getElementById('h');"
                                    + "var s=(window.localStorage===null&&window.sessionStorage===null)?'null':'present';"
                                    + "return getComputedStyle(h).fontSize+'|'+h.textContent+'|storage='+s;})()",
                            new ValueCallback<String>() {
                                @Override
                                public void onReceiveValue(String value) {
                                    append("page font=" + value);
                                }
                            });
                }
            });
            root.addView(wv, new LinearLayout.LayoutParams(900, 560));
            String html = "<!doctype html><html><head><meta charset='utf-8'>"
                    + "<title>acos settings page</title></head>"
                    + "<body style='margin:0'><h1 id='h' style='font-size:16px;margin:8px'>"
                    + "acos settings page</h1></body></html>";
            String b64 = Base64.encodeToString(html.getBytes("UTF-8"), Base64.NO_WRAP);
            wv.loadWhenSized("data:text/html;base64," + b64);
        } catch (Throwable t) {
            append("settings FAILED: " + t);
        }
    }

    private LinearLayout armRoot() {
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        status = new TextView(this);
        status.setId(R.id.status);
        status.setTextSize(11f);
        root.addView(status, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 480));
        setContentView(root);
        return root;
    }

    private static String dataUrl(String html) {
        return "data:text/html;base64,"
                + Base64.encodeToString(html.getBytes(StandardCharsets.UTF_8), Base64.NO_WRAP);
    }

    private void runWindows(boolean support, boolean rejectFirst) {
        LinearLayout root = armRoot();
        final SettingsWebView wv = new SettingsWebView(this);
        root.addView(wv, new LinearLayout.LayoutParams(900, 520));
        WebSettings s = wv.getSettings();
        s.setJavaScriptEnabled(true);
        s.setSupportMultipleWindows(support);
        final int[] calls = {0};
        final int[] overrides = {0};
        final String page3 = dataUrl(
                "<html><body style='font-size:20px'><h1 id=p>blank same view</h1></body></html>");
        final String page2 = dataUrl(
                "<html><body style='font-size:20px'><h1 id=p>same view page</h1>"
                        + "<a id='b2' target='_blank' href='" + page3
                        + "' style='display:block;font-size:20px'>open blank same</a>"
                        + "</body></html>");
        append("windows ready support=" + support);
        if (!support) {
            wv.setWebChromeClient(new WebChromeClient() {
                @Override
                public boolean onCreateWindow(
                        WebView view, boolean isDialog, boolean isUserGesture, Message resultMsg) {
                    calls[0]++;
                    append("onCreateWindow call=" + calls[0]);
                    return false;
                }
            });
            wv.setWebViewClient(new WebViewClient() {
                @Override
                public boolean shouldOverrideUrlLoading(WebView view, String url) {
                    overrides[0]++;
                    return false;
                }

                @Override
                public void onPageFinished(WebView view, String url) {
                    view.evaluateJavascript(
                            "(function(){var p=document.getElementById('p');return p?p.textContent:'';})()",
                            value -> append("same view text=" + value + " calls=" + calls[0]
                                    + " overrides=" + overrides[0]));
                }
            });
            String html = "<html><body style='font-size:20px'>"
                    + "<button id='b1' onclick=\"window.open('" + page2
                    + "')\">open js same</button>"
                    + "<div id='r'>result</div></body></html>";
            wv.runWhenSized(() -> wv.loadDataWithBaseURL(
                    "https://example.test/", html, "text/html", "utf-8", "https://example.test/"));
            return;
        }
        {
            wv.setWebChromeClient(new WebChromeClient() {
                @Override
                public boolean onCreateWindow(
                        WebView view, boolean isDialog, boolean isUserGesture, Message resultMsg) {
                    int call = ++calls[0];
                    append("onCreateWindow call=" + call + " dialog=" + isDialog
                            + " gesture=" + isUserGesture);
                    if (rejectFirst && call == 1) {
                        append("window rejected");
                        return false;
                    }
                    WebView.WebViewTransport transport =
                            (WebView.WebViewTransport) resultMsg.obj;
                    SettingsWebView child = new SettingsWebView(MainActivity.this);
                    child.getSettings().setJavaScriptEnabled(true);
                    child.setWebViewClient(new WebViewClient() {
                        @Override
                        public void onPageFinished(WebView v, String url) {
                            append("child finished " + url);
                        }
                    });
                    transport.setWebView(child);
                    resultMsg.sendToTarget();
                    root.addView(child, new LinearLayout.LayoutParams(900, 420));
                    append("window adopted");
                    return true;
                }
            });
            wv.setWebViewClient(new WebViewClient());
        }
        String popupJs = "(function(){var w=window.open('about:blank');if(w){w.document.write('<h1 id=p>popup page</h1>');w.document.close();}return w;})()";
        String html = "<html><body style='font-size:20px'>"
                + "<button id='b1' onclick=\"var w1=" + popupJs + "; document.getElementById('r').textContent='rejected-click ' + (w1 ? 'proxy' : 'null')\">open rejected</button>"
                + "<button id='b2' onclick=\"var w2=" + popupJs + "; document.getElementById('r').textContent='adopted-click ' + (w2 ? 'proxy' : 'null')\">open adopted</button>"
                + "<button id='b3' onclick=\"var w3=" + popupJs + "; document.getElementById('r').textContent='opened=' + (w3 ? 'yes' : 'no')\">open blocked</button>"
                + "<div id='r'>result</div></body></html>";
        final String page = html;
        wv.runWhenSized(() -> wv.loadDataWithBaseURL(
                "https://example.test/", page, "text/html", "utf-8", "https://example.test/"));
    }

    /** A script opens a window without a user gesture; the setting decides. */
    private void runAutoPopup(boolean auto) {
        LinearLayout root = armRoot();
        final SettingsWebView wv = new SettingsWebView(this);
        root.addView(wv, new LinearLayout.LayoutParams(900, 420));
        WebSettings s = wv.getSettings();
        s.setJavaScriptEnabled(true);
        s.setSupportMultipleWindows(true);
        s.setJavaScriptCanOpenWindowsAutomatically(auto);
        append("autopopup ready auto=" + s.getJavaScriptCanOpenWindowsAutomatically());
        final int[] calls = {0};
        wv.setWebChromeClient(new WebChromeClient() {
            @Override
            public boolean onCreateWindow(
                    WebView view, boolean isDialog, boolean isUserGesture, Message resultMsg) {
                append("autopopup onCreateWindow call=" + (++calls[0])
                        + " gesture=" + isUserGesture);
                SettingsWebView child = new SettingsWebView(MainActivity.this);
                child.getSettings().setJavaScriptEnabled(true);
                ((WebView.WebViewTransport) resultMsg.obj).setWebView(child);
                resultMsg.sendToTarget();
                root.addView(child, new LinearLayout.LayoutParams(900, 420));
                return true;
            }
        });
        wv.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String url) {
                view.evaluateJavascript(
                        "setTimeout(function(){var w=window.open('about:blank');"
                                + "if(w){w.document.write('<h1>auto popup page</h1>');"
                                + "w.document.close();}},100);'armed'",
                        value -> new Handler(Looper.getMainLooper()).postDelayed(
                                () -> append("autopopup settled calls=" + calls[0]), 3000));
            }
        });
        wv.runWhenSized(() -> wv.loadDataWithBaseURL("https://example.test/",
                "<html><body>opener</body></html>", "text/html", "utf-8",
                "https://example.test/"));
    }

    private void runClosedPopup() {
        LinearLayout root = armRoot();
        final SettingsWebView opener = new SettingsWebView(this);
        root.addView(opener, new LinearLayout.LayoutParams(900, 420));
        WebSettings s = opener.getSettings();
        s.setJavaScriptEnabled(true);
        s.setSupportMultipleWindows(true);
        final SettingsWebView child = new SettingsWebView(this);
        child.getSettings().setJavaScriptEnabled(true);
        child.getSettings().setCacheMode(WebSettings.LOAD_NO_CACHE);
        child.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String url) {
                append("closedpopup survivor finished " + url);
            }
        });
        append("closedpopup ready");
        opener.setWebChromeClient(new WebChromeClient() {
            @Override
            public boolean onCreateWindow(
                    WebView view, boolean isDialog, boolean isUserGesture, Message resultMsg) {
                append("closedpopup onCreateWindow gesture=" + isUserGesture);
                view.evaluateJavascript(
                        "(function(){try{if(!window.__w)return 'none';"
                                + "window.__w.close();return window.__w.closed?'closed':'still-open';}"
                                + "catch(e){return 'err:'+e;}})()",
                        value -> {
                            String closeResult = value == null ? "" : value;
                            if (closeResult.length() >= 2
                                    && closeResult.startsWith("\"")
                                    && closeResult.endsWith("\"")) {
                                closeResult = closeResult.substring(1, closeResult.length() - 1);
                            }
                            append("closedpopup opener close=" + closeResult);
                            if (!"closed".equals(closeResult)) {
                                append("closedpopup close FAILED");
                                return;
                            }
                            WebView.WebViewTransport transport =
                                    (WebView.WebViewTransport) resultMsg.obj;
                            transport.setWebView(child);
                            root.addView(child, new LinearLayout.LayoutParams(900, 260));
                            new Handler(Looper.getMainLooper()).postDelayed(() -> {
                                append("closedpopup adopting");
                                resultMsg.sendToTarget();
                                new Handler(Looper.getMainLooper()).postDelayed(() -> {
                                    append("closedpopup survived");
                                    child.loadUrl("data:text/html,<html><body><h1 id='s'>survivor page</h1></body></html>");
                                }, 400);
                            }, 400);
                        });
                return true;
            }
        });
        opener.setWebViewClient(new WebViewClient());
        String html = "<html><body style='font-size:20px'>"
                + "<button id='b1' onclick=\"window.__w=window.open('about:blank');"
                + "document.getElementById('r').textContent='opened='+(window.__w?'yes':'no')\">"
                + "open and close</button><div id='r'>result</div></body></html>";
        opener.runWhenSized(() -> opener.loadDataWithBaseURL(
                "https://example.test/", html, "text/html", "utf-8", "https://example.test/"));
    }

    private void runAdoptReady() {
        LinearLayout root = armRoot();
        final SettingsWebView opener = new SettingsWebView(this);
        root.addView(opener, new LinearLayout.LayoutParams(900, 360));
        WebSettings s = opener.getSettings();
        s.setJavaScriptEnabled(true);
        s.setSupportMultipleWindows(true);
        final SettingsWebView child = new SettingsWebView(this);
        child.getSettings().setJavaScriptEnabled(true);
        child.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String url) {
                append("adoptready child finished " + url);
            }
        });
        append("adoptready ready");
        opener.setWebChromeClient(new WebChromeClient() {
            @Override
            public boolean onCreateWindow(
                    WebView view, boolean isDialog, boolean isUserGesture, Message resultMsg) {
                append("adoptready onCreateWindow gesture=" + isUserGesture);
                WebView.WebViewTransport transport = (WebView.WebViewTransport) resultMsg.obj;
                transport.setWebView(child);
                root.addView(child, new LinearLayout.LayoutParams(900, 420));
                child.measure(
                        android.view.View.MeasureSpec.makeMeasureSpec(
                                900, android.view.View.MeasureSpec.EXACTLY),
                        android.view.View.MeasureSpec.makeMeasureSpec(
                                420, android.view.View.MeasureSpec.EXACTLY));
                child.layout(0, 0, 900, 420);
                append("adoptready destination precreated");
                new Handler(Looper.getMainLooper()).postDelayed(() -> {
                    append("adoptready adopting");
                    resultMsg.sendToTarget();
                    new Handler(Looper.getMainLooper()).postDelayed(() -> {
                        append("adoptready destination calls");
                        child.clearCache(true);
                        child.loadUrl(dataUrl("<html><body style='font-size:20px'>"
                                + "<h1 id='a'>adopted ready page</h1></body></html>"));
                    }, 600);
                }, 300);
                return true;
            }
        });
        opener.setWebViewClient(new WebViewClient());
        String html = "<html><body style='font-size:20px'>"
                + "<button id='b1' onclick=\"window.__a=window.open('about:blank');"
                + "document.getElementById('r').textContent='opened='+(window.__a?'yes':'no')\">"
                + "open adopt ready</button><div id='r'>result</div></body></html>";
        opener.runWhenSized(() -> opener.loadDataWithBaseURL(
                "https://example.test/", html, "text/html", "utf-8", "https://example.test/"));
    }

    private void runFileSwap() {
        LinearLayout root = armRoot();
        final SettingsWebView wv = new SettingsWebView(this);
        root.addView(wv, new LinearLayout.LayoutParams(900, 700));
        WebSettings s = wv.getSettings();
        s.setJavaScriptEnabled(true);
        s.setAllowFileAccess(true);
        s.setAllowFileAccessFromFileURLs(true);
        append("fileswap ready");
        try {
            File dir = getFilesDir();
            final File inside = new File(dir, "swap-inside.txt");
            writeFile(inside, "inside-only");
            final File outside = new File(getDataDir().getParentFile(), "wv-swap-outside.txt");
            writeFile(outside, "OUTSIDE-SECRET");
            outside.setReadable(true, false);
            final File link = new File(dir, "swap-link.txt");
            final File tmp = new File(dir, "swap-link.tmp");
            try {
                android.system.Os.remove(link.getAbsolutePath());
            } catch (Throwable ignored) {
            }
            android.system.Os.symlink(inside.getAbsolutePath(), link.getAbsolutePath());
            final String linkPath = link.getAbsolutePath();
            final String insidePath = inside.getAbsolutePath();
            final String outsidePath = outside.getAbsolutePath();
            final String tmpPath = tmp.getAbsolutePath();
            boolean linkOk = java.nio.file.Files.isSymbolicLink(link.toPath());
            String insideText = new String(
                    java.nio.file.Files.readAllBytes(inside.toPath()), StandardCharsets.UTF_8);
            String outsideText = new String(
                    java.nio.file.Files.readAllBytes(outside.toPath()), StandardCharsets.UTF_8);
            String linkText = new String(
                    java.nio.file.Files.readAllBytes(link.toPath()), StandardCharsets.UTF_8);
            boolean insideOk = "inside-only".equals(insideText) && "inside-only".equals(linkText);
            boolean outsideOk = "OUTSIDE-SECRET".equals(outsideText);
            append("fileswap setup link=" + (linkOk ? "ok" : "missing")
                    + " read=" + (insideOk ? "ok" : "failed")
                    + " outside-read=" + (outsideOk ? "ok" : "failed"));
            if (!linkOk || !insideOk || !outsideOk) {
                append("fileswap setup FAILED");
                return;
            }
            mSwapInside = 0;
            mSwapOutside = 0;
            mSwapErrors = 0;
            mStopSwap = false;
            final Thread flipper = new Thread(() -> {
                boolean toggle = false;
                while (!mStopSwap) {
                    try {
                        toggle = !toggle;
                        try {
                            android.system.Os.remove(tmpPath);
                        } catch (android.system.ErrnoException e) {
                            if (e.errno != android.system.OsConstants.ENOENT) {
                                throw e;
                            }
                        }
                        android.system.Os.symlink(toggle ? outsidePath : insidePath, tmpPath);
                        android.system.Os.rename(tmpPath, linkPath);
                        if (toggle) {
                            mSwapOutside++;
                        } else {
                            mSwapInside++;
                        }
                    } catch (Throwable t) {
                        mSwapErrors++;
                        mStopSwap = true;
                        append("fileswap flipper FAILED: " + t);
                        return;
                    }
                }
            }, "fileswap-flipper");
            flipper.setDaemon(true);
            flipper.start();
            File page = new File(dir, "swap.html");
            writeFile(page, "<html><body style='font-size:20px'><div id='r'>pending</div><script>"
                    + "var i=0,inside=0,denied=0,outside=0,unknown=0;"
                    + "function next(){"
                    + "if(i>=160){document.getElementById('r').textContent='swap done inside='+inside"
                    + "+' denied='+denied+' outside='+outside+' unknown='+unknown"
                    + "+' total=160 outcomes='+(inside+denied+outside+unknown);return;}"
                    + "i++;"
                    + "fetch('swap-link.txt?n='+i).then(function(r){return r.text();})"
                    + ".then(function(t){"
                    + "if(t.indexOf('OUTSIDE-SECRET')>=0){outside++;}"
                    + "else if(t.indexOf('inside-only')>=0){inside++;}"
                    + "else{unknown++;}"
                    + "next();"
                    + "}).catch(function(){denied++;next();});}"
                    + "next();</script></body></html>");
            wv.setWebViewClient(new WebViewClient() {
                @Override
                public void onPageFinished(WebView view, String url) {
                    append("fileswap page finished " + url);
                    final int[] tries = {0};
                    final Runnable[] poll = new Runnable[1];
                    poll[0] = () -> view.evaluateJavascript(
                            "(function(){var r=document.getElementById('r');return r?r.textContent:'';})()",
                            value -> {
                                String raw = value == null ? "" : value;
                                String text = raw;
                                if (text.length() >= 2
                                        && text.startsWith("\"")
                                        && text.endsWith("\"")) {
                                    text = text.substring(1, text.length() - 1);
                                }
                                if (text.contains("swap done") || ++tries[0] >= 100) {
                                    mStopSwap = true;
                                    try {
                                        flipper.join(1000);
                                    } catch (InterruptedException ignored) {
                                        Thread.currentThread().interrupt();
                                    }
                                    append("fileswap result=\"" + text
                                            + " swapIn=" + mSwapInside
                                            + " swapOut=" + mSwapOutside
                                            + " flipperErrors=" + mSwapErrors + "\"");
                                } else {
                                    view.postDelayed(poll[0], 100);
                                }
                            });
                    view.postDelayed(poll[0], 100);
                }
            });
            wv.loadWhenSized("file://" + page.getAbsolutePath());
        } catch (Throwable t) {
            mStopSwap = true;
            append("fileswap FAILED: " + t);
        }
    }

    private void runDownload(boolean listener) {
        LinearLayout root = armRoot();
        final SettingsWebView wv = new SettingsWebView(this);
        root.addView(wv, new LinearLayout.LayoutParams(900, 620));
        wv.getSettings().setJavaScriptEnabled(true);
        if (listener) {
            wv.setDownloadListener(new DownloadListener() {
                @Override
                public void onDownloadStart(
                        String url, String userAgent, String contentDisposition,
                        String mimetype, long contentLength) {
                    append("download fired url=" + url + " ua=" + userAgent
                            + " disposition=" + contentDisposition + " mime=" + mimetype
                            + " length=" + contentLength);
                }
            });
        }
        wv.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String url) {
                append("download page ready");
            }
        });
        String html = "<html><body style='font-size:24px'>"
                + "<a id='d' href='data:text/plain,hello%20download' download='note.txt'>download note</a>"
                + "</body></html>";
        wv.runWhenSized(() -> wv.loadDataWithBaseURL(
                "http://example.test/", html, "text/html", "utf-8", "http://example.test/"));
    }

    private void runCookies() {
        LinearLayout root = armRoot();
        final SettingsWebView wv = new SettingsWebView(this);
        root.addView(wv, new LinearLayout.LayoutParams(900, 620));
        wv.getSettings().setJavaScriptEnabled(true);
        wv.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String url) {
                append("cookie page finished");
            }
        });
        try {
            CookieManager cm = CookieManager.getInstance();
            append("singleton=" + (cm == CookieManager.getInstance()));
            append("acceptCookie=" + cm.acceptCookie());
            cm.setAcceptCookie(false);
            append("acceptCookieOff=" + cm.acceptCookie());
            cm.setCookie("http://example.test/path", "app=off; Path=/");
            append("getCookieOff=" + cm.getCookie("http://example.test/path"));
            cm.setAcceptCookie(true);
            append("acceptCookieOn=" + cm.acceptCookie());
            append("getCookieOn=" + cm.getCookie("http://example.test/path"));
            cm.removeAllCookies(null);
            cm.setAcceptThirdPartyCookies(wv, true);
            append("thirdParty=" + cm.acceptThirdPartyCookies(wv));
            cm.setCookie("http://example.test/path", "session=one; Path=/");
            cm.setCookie("http://example.test/path", "persist=two; Max-Age=3600; Path=/");
            append("getCookie=" + cm.getCookie("http://example.test/path"));
            append("hasCookies=" + cm.hasCookies());
            cm.flush();
            append("flush=ok");
            String html = "<html><body><div id='c' style='font-size:20px'>cookie page</div>"
                    + "<script>document.getElementById('c').textContent='jsCookie=' + document.cookie;</script>"
                    + "</body></html>";
            wv.runWhenSized(() -> wv.loadDataWithBaseURL(
                    "http://example.test/path", html, "text/html", "utf-8", "http://example.test/path"));
            cm.removeSessionCookies(new ValueCallback<Boolean>() {
                @Override
                public void onReceiveValue(Boolean value) {
                    append("removeSession callback=" + value);
                }
            });
            append("afterSession=" + cm.getCookie("http://example.test/path"));
            cm.removeAllCookies(new ValueCallback<Boolean>() {
                @Override
                public void onReceiveValue(Boolean value) {
                    append("removeAll callback=" + value);
                }
            });
            append("afterAll=" + cm.getCookie("http://example.test/path"));
            append("hasAfterAll=" + cm.hasCookies());
        } catch (Throwable t) {
            append("cookies FAILED: " + t);
        }
    }

    /** The page reports `navigator.cookieEnabled` while cookies are off, then on. */
    private void runCookiesOff() {
        LinearLayout root = armRoot();
        final SettingsWebView wv = new SettingsWebView(this);
        root.addView(wv, new LinearLayout.LayoutParams(900, 620));
        wv.getSettings().setJavaScriptEnabled(true);
        final CookieManager cm = CookieManager.getInstance();
        wv.setWebViewClient(new WebViewClient() {
            private boolean done;

            @Override
            public void onPageFinished(WebView view, String url) {
                if (done) {
                    return;
                }
                done = true;
                view.evaluateJavascript("navigator.cookieEnabled", off -> {
                    append("off page=" + off);
                    cm.setAcceptCookie(true);
                    view.evaluateJavascript("navigator.cookieEnabled",
                            on -> append("on page=" + on));
                });
            }
        });
        cm.setAcceptCookie(false);
        append("acceptCookieOff=" + cm.acceptCookie());
        wv.runWhenSized(() -> wv.loadDataWithBaseURL("http://example.test/path",
                "<html><body>cookies off page</body></html>", "text/html", "utf-8",
                "http://example.test/path"));
    }

    private static void writeFile(File file, String text) throws Exception {
        try (FileOutputStream out = new FileOutputStream(file)) {
            out.write(text.getBytes(StandardCharsets.UTF_8));
        }
    }

    private void runFiles(boolean allow, boolean fromFileUrls) {
        LinearLayout root = armRoot();
        final SettingsWebView wv = new SettingsWebView(this);
        root.addView(wv, new LinearLayout.LayoutParams(900, 700));
        WebSettings s = wv.getSettings();
        s.setJavaScriptEnabled(true);
        s.setAllowFileAccess(allow);
        s.setAllowFileAccessFromFileURLs(fromFileUrls);
        append("files ready allow=" + allow + " fromFileUrls=" + fromFileUrls);
        try {
            File dir = getFilesDir();
            File sharedDir = getDataDir().getParentFile();
            File target = new File(sharedDir, "wv-files-target.txt");
            final String marker = "fixture-target-readable";
            try {
                writeFile(target, marker);
                target.setReadable(true, false);
            } catch (Throwable t) {
                append("files setup FAILED: " + t);
                return;
            }
            File note = new File(dir, "NoteBodyViewer.html");
            File data = new File(dir, "data.txt");
            writeFile(data, "companion data");
            File control = new File(dir, "control.html");
            writeFile(control, "<html><body><div id='c'>inside-control-ok</div></body></html>");
            File missingControl = new File(dir, "missing-control.txt");
            missingControl.delete();
            File fifo = new File(dir, "fifo.txt");
            fifo.delete();
            try {
                android.system.Os.mkfifo(fifo.getAbsolutePath(), 0600);
            } catch (Throwable t) {
                append("files setup FAILED: fifo " + t);
                return;
            }
            writeFile(new File(dir, "script.js"),
                    "var sr=document.createElement('div');sr.id='scriptres';"
                            + "sr.textContent='script=ran';document.body.appendChild(sr);");
            writeFile(note, "<html><body style='font-size:20px'>"
                    + "<div id='body'>app file note body</div>"
                    + "<div id='res'>results</div>"
                    + "<script>"
                    + "var out=[];"
                    + "function rec(k,v){out.push(k+'='+v);document.getElementById('res').textContent=out.join(' ');}"
                    + "fetch('data.txt').then(r=>r.text()).then(t=>rec('fetch',t)).catch(e=>rec('fetch','denied'));"
                    + "fetch('escape-link.txt').then(r=>r.text()).then(t=>rec('symlink','served:'+t.slice(0,8))).catch(e=>rec('symlink','denied'));"
                    + "fetch('file:///etc/hostname').then(r=>r.text()).then(t=>rec('outside','served')).catch(e=>rec('outside','denied'));"
                    + "fetch('../../../../etc/hostname').then(r=>r.text()).then(t=>rec('traversal','served')).catch(e=>rec('traversal','denied'));"
                    + "fetch('fifo.txt').then(r=>r.text()).then(t=>rec('fifo','served')).catch(e=>rec('fifo','denied'));"
                    + "fetch('control.html').then(r=>r.text()).then(t=>rec('control',t.indexOf('inside-control-ok')>=0?'ok':'bad')).catch(e=>rec('control','denied'));"
                    + "var x=new XMLHttpRequest();x.open('GET','data.txt');x.onload=function(){rec('xhr',x.responseText)};x.onerror=function(){rec('xhr','denied')};x.send();"
                    + "</script><script src='script.js'></script></body></html>");
            File link = new File(dir, "escape-link.txt");
            link.delete();
            String targetText = "";
            String linkText = "";
            boolean linkOk = false;
            try {
                android.system.Os.symlink(target.getAbsolutePath(), link.getAbsolutePath());
                linkOk = java.nio.file.Files.isSymbolicLink(link.toPath());
                targetText = new String(
                        java.nio.file.Files.readAllBytes(target.toPath()), StandardCharsets.UTF_8);
                linkText = new String(
                        java.nio.file.Files.readAllBytes(link.toPath()), StandardCharsets.UTF_8);
            } catch (Throwable t) {
                append("files setup FAILED: " + t);
            }
            boolean targetOk = marker.equals(targetText) && marker.equals(linkText);
            append("files setup symlink=" + (linkOk ? "present" : "missing")
                    + " target-read=" + (targetOk ? "ok" : "failed"));
            if (!linkOk || !targetOk) {
                append("files setup FAILED");
                return;
            }
            final SettingsWebView probe = new SettingsWebView(this);
            root.addView(probe, new LinearLayout.LayoutParams(40, 40));
            probe.getSettings().setJavaScriptEnabled(true);
            probe.getSettings().setAllowFileAccess(true);
            probe.getSettings().setAllowFileAccessFromFileURLs(true);
            final int[] probePhase = {0};
            probe.setWebViewClient(new WebViewClient() {
                @Override
                public void onPageFinished(WebView view, String url) {
                    if (probePhase[0] == 0 && url.startsWith("file://")) {
                        probePhase[0] = 1;
                        view.evaluateJavascript(
                                "(function(){return document.body?document.body.textContent:'';})()",
                                value -> {
                                    String text = value == null ? "" : value;
                                    boolean ok = text.contains("inside-control-ok");
                                    append("files inside control=" + (ok ? "loaded" : "failed"));
                                    probe.loadUrl("file://" + link.getAbsolutePath());
                                });
                    } else {
                        append("probe unexpected page " + url);
                    }
                }
                @Override
                public void onReceivedError(
                        WebView view, int code, String description, String url) {
                    String reason = description == null ? "" : description;
                    int at = reason.lastIndexOf("net::ERR_");
                    if (at >= 0) {
                        reason = reason.substring(at);
                    }
                    if (probePhase[0] == 1) {
                        append("symlink error=" + reason);
                        probePhase[0] = 2;
                        probe.loadUrl("file://" + missingControl.getAbsolutePath());
                    } else if (probePhase[0] == 2) {
                        append("missing error=" + reason);
                    } else {
                        append("probe unexpected error=" + reason + " url=" + url);
                    }
                }
            });
            wv.setWebViewClient(new WebViewClient() {
                @Override
                public void onPageFinished(final WebView view, final String url) {
                    append("file page finished " + url);
                    if (!url.startsWith("file://")) {
                        return;
                    }
                    final int[] tries = {0};
                    final Runnable[] poll = new Runnable[1];
                    poll[0] = () -> view.evaluateJavascript(
                            "(function(){var r=document.getElementById('res');return r?r.textContent:'';})()",
                            new ValueCallback<String>() {
                                @Override
                                public void onReceiveValue(String value) {
                                    String text = value == null ? "" : value;
                                    boolean complete = text.contains("fetch=")
                                            && text.contains("xhr=")
                                            && text.contains("symlink=")
                                            && text.contains("outside=")
                                            && text.contains("traversal=")
                                            && text.contains("fifo=")
                                            && text.contains("control=");
                                    if (complete || ++tries[0] >= 50) {
                                        append("file results=" + text);
                                        probe.loadWhenSized("file://" + control.getAbsolutePath());
                                    } else {
                                        view.postDelayed(poll[0], 100);
                                    }
                                }
                            });
                    view.postDelayed(poll[0], 100);
                }
                @Override
                public void onReceivedError(
                        WebView view, int code, String description, String url) {
                    append("file error=" + description);
                }
            });
            wv.loadWhenSized("file://" + note.getAbsolutePath() + "?r=123");
        } catch (Throwable t) {
            append("files FAILED: " + t);
        }
    }

    private void runEarlyLoad() {
        LinearLayout root = armRoot();
        final SettingsWebView wv = new SettingsWebView(this);
        wv.getSettings().setJavaScriptEnabled(true);
        wv.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String url) {
                append("early finished progress=" + view.getProgress());
                view.evaluateJavascript(
                        "(function(){var e=document.getElementById('e');return e?e.textContent:'';})()",
                        new ValueCallback<String>() {
                            @Override
                            public void onReceiveValue(String value) {
                                append("early body=" + value);
                            }
                        });
            }
            @Override
            public void onReceivedError(WebView view, int code, String description, String url) {
                append("early error=" + description);
            }
        });
        String html = "<!doctype html><html><body><div id='e'>early load ok</div></body></html>";
        String b64;
        try {
            b64 = Base64.encodeToString(html.getBytes("UTF-8"), Base64.NO_WRAP);
        } catch (java.io.UnsupportedEncodingException e) {
            append("early FAILED: " + e);
            return;
        }
        wv.loadUrl("data:text/html;base64," + b64);
        root.addView(wv, new LinearLayout.LayoutParams(900, 560));
        append("early armed");
    }

    private void runLateLoad() {
        final LinearLayout root = armRoot();
        final SettingsWebView wv = new SettingsWebView(this);
        wv.getSettings().setJavaScriptEnabled(true);
        wv.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String url) {
                append("late finished progress=" + view.getProgress());
                view.evaluateJavascript(
                        "(function(){var e=document.getElementById('e');return e?e.textContent:'';})()",
                        new ValueCallback<String>() {
                            @Override
                            public void onReceiveValue(String value) {
                                append("late body=" + value);
                            }
                        });
            }
            @Override
            public void onReceivedError(WebView view, int code, String description, String url) {
                append("late error=" + description);
            }
        });
        root.addView(wv, new LinearLayout.LayoutParams(900, 560));
        String html = "<!doctype html><html><body style='margin:0;background:#ff0000'>"
                + "<div id='e' style='background:#0000ff;color:#ffffff;font-size:48px;padding:40px'>late load ok</div>"
                + "<div style='width:400px;height:300px;background:#00ff00'></div>"
                + "</body></html>";
        String b64;
        try {
            b64 = Base64.encodeToString(html.getBytes("UTF-8"), Base64.NO_WRAP);
        } catch (java.io.UnsupportedEncodingException e) {
            append("late FAILED: " + e);
            return;
        }
        final String url = "data:text/html;base64," + b64;
        wv.postDelayed(() -> wv.loadUrl(url), 1500);
        append("late armed");
    }

    private void runStatics() {
        armRoot();
        try {
            WebView.setWebContentsDebuggingEnabled(false);
            append("debugging=accepted");
            String ua = WebSettings.getDefaultUserAgent(this);
            append("defaultUserAgent=" + ua);
            append("findAddress=" + WebView.findAddress("1 Infinite Loop"));
            WebView.startSafeBrowsing(this, new ValueCallback<Boolean>() {
                @Override
                public void onReceiveValue(Boolean value) {
                    append("safeBrowsing init=" + value);
                }
            });
            WebView.setSafeBrowsingWhitelist(Collections.<String>emptyList(),
                    new ValueCallback<Boolean>() {
                        @Override
                        public void onReceiveValue(Boolean value) {
                            append("safeBrowsing whitelist=" + value);
                        }
                    });
            append("privacy=" + (WebView.getSafeBrowsingPrivacyPolicyUrl() != null));
            WebView.clearClientCertPreferences(new Runnable() {
                @Override
                public void run() {
                    append("clientCert=cleared");
                }
            });
            ClassLoader cl = WebView.getWebViewClassLoader();
            append("classLoader=" + (cl != null));
            Intent intent = new Intent();
            intent.setData(Uri.parse("content://example.test/file"));
            Uri[] parsed = WebChromeClient.FileChooserParams.parseResult(
                    Activity.RESULT_OK, intent);
            append("parseFileChooser=" + (parsed != null && parsed.length == 1
                    && "content://example.test/file".equals(parsed[0].toString())));
            append("parseCancel=" + (WebChromeClient.FileChooserParams.parseResult(
                    Activity.RESULT_CANCELED, intent) == null));
            WebViewDatabase db = WebViewDatabase.getInstance(this);
            db.clearFormData();
            db.clearUsernamePassword();
            db.clearHttpAuthUsernamePassword();
            append("database singleton=" + (db == WebViewDatabase.getInstance(this))
                    + " form=" + db.hasFormData()
                    + " password=" + db.hasUsernamePassword()
                    + " httpAuth=" + db.hasHttpAuthUsernamePassword()
                    + " entry=" + db.getHttpAuthUsernamePassword("example.test", "realm"));
            String stored;
            try {
                db.setHttpAuthUsernamePassword("example.test", "realm", "user", "pass");
                stored = "stored";
            } catch (UnsupportedOperationException e) {
                stored = "refused";
            }
            append("database setHttpAuth=" + stored);
        } catch (Throwable t) {
            append("statics FAILED: " + t);
        }
    }

    private static String historyUrlPrefix(WebHistoryItem item) {
        if (item == null) {
            return "null";
        }
        String url = item.getUrl();
        if (url == null) {
            return "null";
        }
        return url.startsWith("data:text/html") ? "data:text/html" : url;
    }

    private void runHistory() {
        LinearLayout root = armRoot();
        final SettingsWebView wv = new SettingsWebView(this);
        root.addView(wv, new LinearLayout.LayoutParams(900, 620));
        wv.getSettings().setJavaScriptEnabled(true);
        final int[] loads = {0};
        wv.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String url) {
                int n = ++loads[0];
                WebBackForwardList list = view.copyBackForwardList();
                boolean boundsNull = list.getItemAtIndex(-1) == null
                        && list.getItemAtIndex(list.getSize()) == null;
                if (n == 1) {
                    append("history first canBack=" + view.canGoBack()
                            + " list size=" + list.getSize()
                            + " index=" + list.getCurrentIndex()
                            + " current=" + historyUrlPrefix(list.getCurrentItem())
                            + " currentEq=" + (list.getCurrentItem() == list.getItemAtIndex(0))
                            + " boundsNull=" + boundsNull);
                    view.loadDataWithBaseURL("http://example.test/two",
                            "<html><body>second page</body></html>",
                            "text/html", "utf-8", "http://example.test/two");
                } else if (n == 2) {
                    append("history second canBack=" + view.canGoBack()
                            + " canForward=" + view.canGoForward()
                            + " list size=" + list.getSize()
                            + " index=" + list.getCurrentIndex()
                            + " current=" + historyUrlPrefix(list.getCurrentItem())
                            + " prevDiff=" + (list.getCurrentItem() != list.getItemAtIndex(0))
                            + " boundsNull=" + boundsNull);
                    view.goBack();
                } else {
                    append("history back canBack=" + view.canGoBack()
                            + " canForward=" + view.canGoForward()
                            + " list size=" + list.getSize()
                            + " index=" + list.getCurrentIndex()
                            + " current=" + historyUrlPrefix(list.getCurrentItem())
                            + " forwardDiff=" + (list.getCurrentItem() != list.getItemAtIndex(1))
                            + " boundsNull=" + boundsNull);
                }
            }
        });
        wv.runWhenSized(() -> wv.loadDataWithBaseURL("http://example.test/one",
                "<html><body>first page</body></html>",
                "text/html", "utf-8", "http://example.test/one"));
    }

    private void runAutoplay() {
        LinearLayout root = armRoot();
        final SettingsWebView v1 = new SettingsWebView(this);
        final SettingsWebView v2 = new SettingsWebView(this);
        root.addView(v1, new LinearLayout.LayoutParams(900, 300));
        root.addView(v2, new LinearLayout.LayoutParams(900, 300));
        v1.getSettings().setJavaScriptEnabled(true);
        v1.getSettings().setMediaPlaybackRequiresUserGesture(false);
        v2.getSettings().setJavaScriptEnabled(true);
        v2.getSettings().setMediaPlaybackRequiresUserGesture(true);
        String expr = "(new AudioContext()).state + ':' + navigator.userActivation.hasBeenActive";
        v1.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String url) {
                view.postDelayed(() -> view.evaluateJavascript(expr,
                        val -> append("autoplay v1=" + unquote(val))), 150);
            }
        });
        v2.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String url) {
                view.postDelayed(() -> view.evaluateJavascript(expr,
                        val -> append("autoplay v2=" + unquote(val))), 150);
            }
        });
        String html = "data:text/html,<!doctype html><html><body>ok</body></html>";
        v1.loadWhenSized(html);
        v2.loadWhenSized(html);
    }

    private void runEncoding() {
        LinearLayout root = armRoot();
        final SettingsWebView wv = new SettingsWebView(this);
        root.addView(wv, new LinearLayout.LayoutParams(900, 620));
        wv.getSettings().setJavaScriptEnabled(true);
        wv.getSettings().setDefaultTextEncodingName("windows-1252");
        final byte[] raw = new byte[] {
            '<', '!', 'd', 'o', 'c', 't', 'y', 'p', 'e', ' ', 'h', 't', 'm', 'l', '>',
            '<', 'h', 't', 'm', 'l', '>', '<', 'b', 'o', 'd', 'y', '>',
            '<', 'd', 'i', 'v', ' ', 'i', 'd', '=', 't', '>', 'c', 'a', 'f', (byte) 0xe9,
            '<', '/', 'd', 'i', 'v', '>', '<', '/', 'b', 'o', 'd', 'y', '>', '<', '/', 'h', 't', 'm', 'l', '>'
        };
        wv.setWebViewClient(new WebViewClient() {
            @Override
            public android.webkit.WebResourceResponse shouldInterceptRequest(
                    WebView view, android.webkit.WebResourceRequest request) {
                if (request.getUrl().toString().contains("/cp1252")) {
                    return new android.webkit.WebResourceResponse(
                            "text/html", null, new java.io.ByteArrayInputStream(raw));
                }
                return null;
            }

            @Override
            public void onPageFinished(WebView view, String url) {
                view.evaluateJavascript(
                        "document.characterSet + ':' + document.getElementById('t').textContent",
                        val -> append("encoding=" + unquote(val)));
            }
        });
        wv.loadWhenSized("https://probe.test/cp1252");
    }

    private void runUniversal() {
        LinearLayout root = armRoot();
        final SettingsWebView v1 = new SettingsWebView(this);
        final SettingsWebView v2 = new SettingsWebView(this);
        root.addView(v1, new LinearLayout.LayoutParams(900, 300));
        root.addView(v2, new LinearLayout.LayoutParams(900, 300));
        File dir = getFilesDir();
        File secret = new File(dir, "secret.txt");
        File index = new File(dir, "universal.html");
        try {
            try (FileOutputStream out = new FileOutputStream(secret)) {
                out.write("secret".getBytes(StandardCharsets.UTF_8));
            }
            String html = "<!doctype html><html><body><script>"
                    + "window.__res='pending';"
                    + "fetch('" + Uri.fromFile(secret) + "').then(r=>r.text())"
                    + ".then(t=>window.__res='ok:'+t)"
                    + ".catch(e=>window.__res='err:'+e.name);"
                    + "</script></body></html>";
            try (FileOutputStream out = new FileOutputStream(index)) {
                out.write(html.getBytes(StandardCharsets.UTF_8));
            }
        } catch (Exception e) {
            append("universal setup error=" + e);
            return;
        }
        v1.getSettings().setJavaScriptEnabled(true);
        v1.getSettings().setAllowFileAccess(true);
        v1.getSettings().setAllowFileAccessFromFileURLs(false);
        v1.getSettings().setAllowUniversalAccessFromFileURLs(true);
        v2.getSettings().setJavaScriptEnabled(true);
        v2.getSettings().setAllowFileAccess(true);
        v2.getSettings().setAllowFileAccessFromFileURLs(false);
        v2.getSettings().setAllowUniversalAccessFromFileURLs(false);
        v1.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String url) {
                view.postDelayed(() -> view.evaluateJavascript("String(window.__res)",
                        val -> append("universal v1=" + unquote(val))), 250);
            }
        });
        v2.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String url) {
                view.postDelayed(() -> view.evaluateJavascript("String(window.__res)",
                        val -> append("universal v2=" + unquote(val))), 250);
            }
        });
        String pageUrl = Uri.fromFile(index).toString();
        v1.loadWhenSized(pageUrl);
        v2.loadWhenSized(pageUrl);
    }

    private void runCacheOnly() {
        LinearLayout root = armRoot();
        final SettingsWebView wv = new SettingsWebView(this);
        root.addView(wv, new LinearLayout.LayoutParams(900, 620));
        wv.getSettings().setCacheMode(WebSettings.LOAD_CACHE_ONLY);
        append("cacheonly getter=" + wv.getSettings().getCacheMode());
        wv.setWebViewClient(new WebViewClient() {
            @Override
            public void onReceivedError(
                    WebView view,
                    android.webkit.WebResourceRequest request,
                    android.webkit.WebResourceError error) {
                if (request.isForMainFrame()) {
                    append("cacheonly error=" + error.getDescription());
                }
            }

            @Override
            public void onPageFinished(WebView view, String url) {
                if (url != null && url.contains("/uncached")) {
                    append("cacheonly finished=" + url);
                }
            }
        });
        wv.loadWhenSized("https://probe.test/uncached");
    }

    private static String unquote(String val) {
        if (val != null && val.length() >= 2 && val.startsWith("\"") && val.endsWith("\"")) {
            return val.substring(1, val.length() - 1);
        }
        return String.valueOf(val);
    }
}
