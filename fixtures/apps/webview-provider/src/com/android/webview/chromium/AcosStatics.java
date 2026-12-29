package com.android.webview.chromium;

import android.app.Activity;
import android.content.ClipData;
import android.content.Context;
import android.content.Intent;
import android.net.Uri;
import android.os.Handler;
import android.os.Looper;
import android.webkit.ValueCallback;
import java.util.ArrayList;
import java.util.List;

public final class AcosStatics implements android.webkit.WebViewFactoryProvider.Statics {
    private final WebViewChromiumFactoryProvider mProvider;

    AcosStatics(WebViewChromiumFactoryProvider provider) {
        mProvider = provider;
    }

    @Override
    public String findAddress(String addr) {
        return null;
    }

    @Override
    public String getDefaultUserAgent(Context context) {
        return WebViewChromiumCore.defaultUserAgent(mProvider.transport(null));
    }

    @Override
    public void freeMemoryForTests() {}

    @Override
    public void setWebContentsDebuggingEnabled(boolean enable) {}

    @Override
    public void clearClientCertPreferences(Runnable onCleared) {
        WebViewChromiumCore.clearClientCertChoices();
        if (onCleared != null) {
            onCleared.run();
        }
    }

    @Override
    public void enableSlowWholeDocumentDraw() {}

    @Override
    public Uri[] parseFileChooserResult(int resultCode, Intent intent) {
        if (resultCode != Activity.RESULT_OK || intent == null) {
            return null;
        }
        ClipData clip = intent.getClipData();
        if (clip != null && clip.getItemCount() > 0) {
            List<Uri> results = new ArrayList<>();
            for (int i = 0; i < clip.getItemCount(); i++) {
                Uri uri = clip.getItemAt(i).getUri();
                if (uri != null) {
                    results.add(uri);
                }
            }
            if (!results.isEmpty()) {
                return results.toArray(new Uri[0]);
            }
        }
        Uri data = intent.getData();
        if (data != null) {
            return new Uri[] {data};
        }
        String dataString = intent.getDataString();
        if (dataString != null) {
            return new Uri[] {Uri.parse(dataString)};
        }
        return null;
    }

    @Override
    public void initSafeBrowsing(Context context, ValueCallback callback) {
        if (context != null) {
            context.getApplicationContext();
        }
        if (callback != null) {
            final ValueCallback done = callback;
            new Handler(Looper.getMainLooper()).post(() -> done.onReceiveValue(Boolean.FALSE));
        }
    }

    private static boolean validSafeBrowsingHost(Object value) {
        if (!(value instanceof String)) {
            return false;
        }
        String host = (String) value;
        if (host.isEmpty() || host.length() > 255) {
            return false;
        }
        if ("safe-browsing".equals(host)) {
            return true;
        }
        if (host.startsWith("[")) {
            if (!host.endsWith("]")) {
                return false;
            }
            String inner = host.substring(1, host.length() - 1);
            return inner.matches("[0-9A-Fa-f:.]+") && inner.indexOf(':') >= 0;
        }
        String name = host.startsWith(".") ? host.substring(1) : host;
        if (name.isEmpty() || name.startsWith(".") || name.endsWith(".")) {
            return false;
        }
        for (String label : name.split("\\.", -1)) {
            if (label.isEmpty() || label.length() > 63
                    || !label.matches("[A-Za-z0-9]([A-Za-z0-9-]*[A-Za-z0-9])?")) {
                return false;
            }
        }
        return true;
    }

    @Override
    public void setSafeBrowsingWhitelist(List hosts, ValueCallback callback) {
        boolean ok = hosts != null;
        if (ok) {
            for (Object host : hosts) {
                if (!validSafeBrowsingHost(host)) {
                    ok = false;
                    break;
                }
            }
        }
        if (callback != null) {
            final boolean result = ok;
            final ValueCallback done = callback;
            new Handler(Looper.getMainLooper()).post(() -> done.onReceiveValue(result));
        }
    }

    @Override
    public Uri getSafeBrowsingPrivacyPolicyUrl() {
        return Uri.parse("https://www.google.com/chrome/privacy/");
    }
}
