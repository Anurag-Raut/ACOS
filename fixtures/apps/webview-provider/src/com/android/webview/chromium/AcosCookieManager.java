package com.android.webview.chromium;

import android.util.Log;
import android.webkit.CookieManager;
import android.webkit.ValueCallback;
import android.webkit.WebView;
import org.json.JSONObject;

public final class AcosCookieManager extends CookieManager {
    private static final String TAG = "ACOSWvCookie";
    private final WebViewChromiumFactoryProvider mProvider;
    private volatile boolean mAcceptCookie = true;
    private volatile boolean mAcceptFileSchemeCookies;

    AcosCookieManager(WebViewChromiumFactoryProvider provider) {
        mProvider = provider;
    }

    private static JSONObject params(String key, Object value) {
        JSONObject p = new JSONObject();
        try {
            p.put(key, value);
        } catch (org.json.JSONException e) {
            throw new IllegalStateException(e);
        }
        return p;
    }

    private static JSONObject params(String k1, Object v1, String k2, Object v2) {
        JSONObject p = params(k1, v1);
        try {
            p.put(k2, v2);
        } catch (org.json.JSONException e) {
            throw new IllegalStateException(e);
        }
        return p;
    }

    private JSONObject call(String op, JSONObject params) {
        try {
            return mProvider.transport(null).call(op, params).result();
        } catch (Exception e) {
            throw new IllegalStateException(
                    "Raydo WebView provider: CookieManager." + op + " failed: " + e, e);
        }
    }

    private static void postCallback(ValueCallback<Boolean> callback, boolean value) {
        if (callback == null) {
            return;
        }
        callback.onReceiveValue(Boolean.valueOf(value));
    }

    /**
     * Applies to every WebView of the Session, now and later. The app's own calls
     * on this class keep working while cookies are off, as on Android. Throws when
     * the engine cannot guarantee the new state; the old state then stays active.
     */
    @Override
    public synchronized void setAcceptCookie(boolean accept) {
        if (accept == mAcceptCookie) {
            return;
        }
        call("cookie.setAccept", params("accept", Boolean.valueOf(accept)));
        mAcceptCookie = accept;
    }

    @Override
    public boolean acceptCookie() {
        return mAcceptCookie;
    }

    @Override
    public void setAcceptThirdPartyCookies(WebView webview, boolean accept) {
        WebViewChromiumCore core = WebViewChromiumCore.forWebView(webview);
        if (core == null) {
            throw new IllegalArgumentException(
                    "Raydo WebView provider: setAcceptThirdPartyCookies on a WebView without a provider");
        }
        core.setAcceptThirdPartyCookies(accept);
    }

    @Override
    public boolean acceptThirdPartyCookies(WebView webview) {
        WebViewChromiumCore core = WebViewChromiumCore.forWebView(webview);
        return core != null && core.acceptThirdPartyCookies();
    }

    @Override
    public void setCookie(String url, String value) {
        try {
            call("cookie.set", params("url", url, "value", value));
        } catch (RuntimeException e) {
            Log.w(TAG, "setCookie failed: " + e);
        }
    }

    @Override
    public void setCookie(String url, String value, ValueCallback<Boolean> callback) {
        boolean ok = true;
        try {
            call("cookie.set", params("url", url, "value", value));
        } catch (RuntimeException e) {
            Log.w(TAG, "setCookie failed: " + e);
            ok = false;
        }
        postCallback(callback, ok);
    }

    @Override
    public String getCookie(String url) {
        JSONObject result = call("cookie.get", params("url", url));
        if (!result.has("value") || result.isNull("value")) {
            return null;
        }
        return result.optString("value", null);
    }

    public String getCookie(String url, boolean privateBrowsing) {
        return getCookie(url);
    }

    @Override
    public void removeSessionCookie() {
        try {
            call("cookie.removeSession", new JSONObject());
        } catch (RuntimeException e) {
            Log.w(TAG, "removeSessionCookie failed: " + e);
        }
    }

    @Override
    public void removeSessionCookies(ValueCallback<Boolean> callback) {
        boolean removed = false;
        try {
            JSONObject result = call("cookie.removeSession", new JSONObject());
            removed = result.optInt("removed", 0) > 0;
        } catch (RuntimeException e) {
            Log.w(TAG, "removeSessionCookies failed: " + e);
        }
        postCallback(callback, removed);
    }

    @Override
    public void removeAllCookie() {
        try {
            call("cookie.removeAll", new JSONObject());
        } catch (RuntimeException e) {
            Log.w(TAG, "removeAllCookie failed: " + e);
        }
    }

    @Override
    public void removeAllCookies(ValueCallback<Boolean> callback) {
        boolean removed = false;
        try {
            JSONObject result = call("cookie.removeAll", new JSONObject());
            removed = result.optInt("removed", 0) > 0;
        } catch (RuntimeException e) {
            Log.w(TAG, "removeAllCookies failed: " + e);
        }
        postCallback(callback, removed);
    }

    @Override
    public boolean hasCookies() {
        JSONObject result = call("cookie.has", new JSONObject());
        return result.optBoolean("has", false);
    }

    @Override
    public void removeExpiredCookie() {
        try {
            call("cookie.removeExpired", new JSONObject());
        } catch (RuntimeException e) {
            Log.w(TAG, "removeExpiredCookie failed: " + e);
        }
    }

    public boolean hasCookies(boolean privateBrowsing) {
        return hasCookies();
    }

    protected boolean allowFileSchemeCookiesImpl() {
        return mAcceptFileSchemeCookies;
    }

    protected void setAcceptFileSchemeCookiesImpl(boolean accept) {
        mAcceptFileSchemeCookies = accept;
    }

    @Override
    public void flush() {
        call("cookie.flush", new JSONObject());
    }
}
