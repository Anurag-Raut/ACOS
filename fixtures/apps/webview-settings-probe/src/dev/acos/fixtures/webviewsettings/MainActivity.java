package dev.acos.fixtures.webviewsettings;

import android.app.Activity;
import android.content.Context;
import android.os.Bundle;
import android.util.Base64;
import android.util.Log;
import android.view.Gravity;
import android.view.ViewGroup;
import android.webkit.ValueCallback;
import android.webkit.WebChromeClient;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.TextView;

public class MainActivity extends Activity {
    private static final String TAG = "WVSettings";

    private static final class SettingsWebView extends WebView {
        private String pendingUrl;
        private boolean loaded;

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

        @Override
        protected void onSizeChanged(int w, int h, int oldw, int oldh) {
            super.onSizeChanged(w, h, oldw, oldh);
            if (!loaded && pendingUrl != null && w > 0 && h > 0) {
                loaded = true;
                post(() -> loadUrl(pendingUrl));
            }
        }
    }

    private TextView status;
    private final StringBuilder log = new StringBuilder();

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
                    bad.getSettings().setBuiltInZoomControls(true);
                } else if (rejectZoom) {
                    WebSettings s = bad.getSettings();
                    s.setDisplayZoomControls(false);
                    s.setBuiltInZoomControls(true);
                    s.setDisplayZoomControls(true);
                } else {
                    bad.getSettings().setMixedContentMode(
                            WebSettings.MIXED_CONTENT_ALWAYS_ALLOW);
                }
            });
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
                try {
                    s.setDisplayZoomControls(true);
                    append("zoom accepted displayWithBuiltInOff: builtIn="
                            + s.getBuiltInZoomControls()
                            + " display=" + s.getDisplayZoomControls());
                } catch (Throwable t) {
                    append("zoom accept FAILED=" + t);
                }
                try {
                    s.setBuiltInZoomControls(true);
                    append("reject zoom builtin FAILED");
                } catch (UnsupportedOperationException e) {
                    append("reject zoom builtin=" + e.getMessage());
                }
                try {
                    s.setDisplayZoomControls(false);
                    s.setBuiltInZoomControls(true);
                    s.setDisplayZoomControls(true);
                    append("reject zoom display FAILED");
                } catch (UnsupportedOperationException e) {
                    append("reject zoom display=" + e.getMessage());
                }
                s.setSupportZoom(true);
                s.setDisplayZoomControls(false);
                s.setBuiltInZoomControls(true);
                append("zoom= supportZoom=" + s.supportZoom()
                        + " builtInZoomControls=" + s.getBuiltInZoomControls()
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
                append("reject mixed FAILED");
            } catch (UnsupportedOperationException e) {
                append("reject mixed=" + e.getMessage());
            }
            try {
                s.setLayoutAlgorithm(WebSettings.LayoutAlgorithm.SINGLE_COLUMN);
                append("reject layout FAILED");
            } catch (UnsupportedOperationException e) {
                append("reject layout=" + e.getMessage());
            }
            try {
                s.setNeedInitialFocus(false);
                append("reject focus FAILED");
            } catch (UnsupportedOperationException e) {
                append("reject focus=" + e.getMessage());
            }
            try {
                s.setOffscreenPreRaster(true);
                append("reject preraster FAILED");
            } catch (UnsupportedOperationException e) {
                append("reject preraster=" + e.getMessage());
            }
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
                    append("page finished");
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
}
