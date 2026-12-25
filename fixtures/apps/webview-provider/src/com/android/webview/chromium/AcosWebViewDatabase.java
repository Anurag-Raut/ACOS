package com.android.webview.chromium;

import android.webkit.WebViewDatabase;

/**
 * HTTP-auth credentials that the app stores, in memory. The provider saves no
 * passwords and no form data, so those queries answer empty.
 */
@SuppressWarnings("deprecation")
final class AcosWebViewDatabase extends WebViewDatabase {
    private final java.util.Map<java.util.List<String>, String[]> mHttpAuth =
            new java.util.concurrent.ConcurrentHashMap<>();

    @Override
    public boolean hasUsernamePassword() {
        return false;
    }

    @Override
    public void clearUsernamePassword() {}

    @Override
    public boolean hasHttpAuthUsernamePassword() {
        return !mHttpAuth.isEmpty();
    }

    @Override
    public void clearHttpAuthUsernamePassword() {
        mHttpAuth.clear();
    }

    @Override
    public void setHttpAuthUsernamePassword(
            String host, String realm, String username, String password) {
        mHttpAuth.put(java.util.List.of(String.valueOf(host), String.valueOf(realm)),
                new String[] {username, password});
    }

    @Override
    public String[] getHttpAuthUsernamePassword(String host, String realm) {
        return mHttpAuth.get(java.util.List.of(String.valueOf(host), String.valueOf(realm)));
    }

    @Override
    public boolean hasFormData() {
        return false;
    }

    @Override
    public void clearFormData() {}
}
