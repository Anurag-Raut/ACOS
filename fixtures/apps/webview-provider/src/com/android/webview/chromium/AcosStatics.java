package com.android.webview.chromium;

import android.app.Activity;
import android.content.ClipData;
import android.content.Context;
import android.content.Intent;
import android.net.Uri;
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
        if (callback != null) {
            callback.onReceiveValue(Boolean.FALSE);
        }
    }

    @Override
    public void setSafeBrowsingWhitelist(List hosts, ValueCallback callback) {
        if (callback != null) {
            callback.onReceiveValue(Boolean.FALSE);
        }
    }

    @Override
    public Uri getSafeBrowsingPrivacyPolicyUrl() {
        return Uri.parse("https://www.google.com/chrome/privacy/");
    }
}
