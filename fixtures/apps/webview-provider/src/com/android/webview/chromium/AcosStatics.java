package com.android.webview.chromium;

// v091/A-probe: minimal Statics implementation to find downstream gaps.
import android.content.Context;
import android.content.Intent;
import android.net.Uri;
import android.webkit.ValueCallback;
import android.webkit.WebViewFactoryProvider;
import android.webkit.WebView;

import java.util.List;

public class AcosStatics implements WebViewFactoryProvider.Statics {
    public String findAddress(String addr) {
        return null;
    }

    public String getDefaultUserAgent(Context context) {
        return "Mozilla/5.0 (Linux; Android 14; Mobile) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/157.0.8103.78 Mobile Safari/537.36";
    }

    public void freeMemoryForTests() {}

    public void setWebContentsDebuggingEnabled(boolean enable) {
        android.util.Log.i("ACOSWvProvider", "setWebContentsDebuggingEnabled(" + enable + ")");
    }

    public void clearClientCertPreferences(Runnable onCleared) {
        if (onCleared != null) {
            onCleared.run();
        }
    }

    public void enableSlowWholeDocumentDraw() {}

    public Uri[] parseFileChooserResult(int resultCode, Intent intent) {
        return null;
    }

    public void initSafeBrowsing(Context context, ValueCallback<Boolean> callback) {
        if (callback != null) {
            callback.onReceiveValue(Boolean.FALSE);
        }
    }

    public void setSafeBrowsingWhitelist(List<String> hosts, ValueCallback<Boolean> callback) {
        if (callback != null) {
            callback.onReceiveValue(Boolean.FALSE);
        }
    }

    public Uri getSafeBrowsingPrivacyPolicyUrl() {
        return Uri.parse("about:blank");
    }
}
