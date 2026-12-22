package com.android.webview.chromium;

import android.webkit.WebViewDatabase;

/**
 * The provider saves no passwords, form data or HTTP-auth credentials, so every
 * query answers empty and every clear has nothing to remove. Storing
 * credentials is refused, as `WebView.setHttpAuthUsernamePassword` is.
 */
@SuppressWarnings("deprecation")
final class AcosWebViewDatabase extends WebViewDatabase {
    @Override
    public boolean hasUsernamePassword() {
        return false;
    }

    @Override
    public void clearUsernamePassword() {}

    @Override
    public boolean hasHttpAuthUsernamePassword() {
        return false;
    }

    @Override
    public void clearHttpAuthUsernamePassword() {}

    @Override
    public void setHttpAuthUsernamePassword(
            String host, String realm, String username, String password) {
        throw new UnsupportedOperationException(
                "ACOS WebView provider: unsupported method WebViewDatabase.setHttpAuthUsernamePassword: HTTP-auth credentials are not stored");
    }

    @Override
    public String[] getHttpAuthUsernamePassword(String host, String realm) {
        return null;
    }

    @Override
    public boolean hasFormData() {
        return false;
    }

    @Override
    public void clearFormData() {}
}
