package com.android.webview.chromium;

// v091/A-probe: minimal CookieManager stand-in to find downstream gaps.
import android.webkit.CookieManager;
import android.webkit.ValueCallback;
import android.webkit.WebView;

public class AcosCookieManager extends CookieManager {
    private volatile boolean mAccept = true;
    private volatile boolean mThirdParty = true;

    @Override public void setAcceptCookie(boolean accept) { mAccept = accept; }
    @Override public boolean acceptCookie() { return mAccept; }
    @Override public void setAcceptThirdPartyCookies(WebView webview, boolean accept) { mThirdParty = accept; }
    @Override public boolean acceptThirdPartyCookies(WebView webview) { return mThirdParty; }
    @Override public void setCookie(String url, String value) {}
    @Override public void setCookie(String url, String value, ValueCallback<Boolean> callback) {
        if (callback != null) callback.onReceiveValue(Boolean.TRUE);
    }
    @Override public String getCookie(String url) { return null; }
    public String getCookie(String url, boolean privateBrowsing) { return null; }
    @Override public void removeSessionCookie() {}
    @Override public void removeSessionCookies(ValueCallback<Boolean> callback) {
        if (callback != null) callback.onReceiveValue(Boolean.TRUE);
    }
    @Override public void removeAllCookie() {}
    @Override public void removeAllCookies(ValueCallback<Boolean> callback) {
        if (callback != null) callback.onReceiveValue(Boolean.TRUE);
    }
    @Override public boolean hasCookies() { return false; }
    public boolean hasCookies(boolean privateBrowsing) { return false; }
    @Override public void removeExpiredCookie() {}
    @Override public void flush() {}
}
