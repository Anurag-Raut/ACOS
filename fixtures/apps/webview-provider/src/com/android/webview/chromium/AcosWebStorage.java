package com.android.webview.chromium;

import android.webkit.ValueCallback;
import android.webkit.WebStorage;
import java.util.Map;

/** Page storage of this Session (local storage, IndexedDB, caches). */
@SuppressWarnings("deprecation")
final class AcosWebStorage extends WebStorage {
    @Override
    public void getOrigins(ValueCallback<Map> callback) {
        throw new UnsupportedOperationException(
                "Raydo WebView provider: unsupported method WebStorage.getOrigins: the engine does not list the origins that store data");
    }

    @Override
    public void getUsageForOrigin(String origin, ValueCallback<Long> callback) {
        WebViewChromiumCore.storageUsage(origin, "usage", callback);
    }

    @Override
    public void getQuotaForOrigin(String origin, ValueCallback<Long> callback) {
        WebViewChromiumCore.storageUsage(origin, "quota", callback);
    }

    @Override
    public void setQuotaForOrigin(String origin, long quota) {}

    @Override
    public void deleteOrigin(String origin) {
        WebViewChromiumCore.clearStorage(origin);
    }

    @Override
    public void deleteAllData() {
        WebViewChromiumCore.clearStorage("*");
    }
}
