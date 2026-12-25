package com.android.webview.chromium;

import android.net.Uri;
import android.webkit.WebResourceRequest;
import java.util.Collections;
import java.util.Map;

/** The page request that a `WebViewClient` callback is about. */
final class AcosWebResourceRequest implements WebResourceRequest {
    private final String mUrl;
    private final String mMethod;
    private final Map<String, String> mHeaders;
    private final boolean mMainFrame;
    private final boolean mGesture;
    private final boolean mRedirect;

    AcosWebResourceRequest(String url, String method, Map<String, String> headers,
            boolean mainFrame, boolean gesture, boolean redirect) {
        mUrl = url;
        mMethod = method;
        mHeaders = headers;
        mMainFrame = mainFrame;
        mGesture = gesture;
        mRedirect = redirect;
    }

    static AcosWebResourceRequest get(String url, boolean mainFrame) {
        return new AcosWebResourceRequest(
                url, "GET", Collections.emptyMap(), mainFrame, false, false);
    }

    @Override
    public Uri getUrl() {
        return Uri.parse(mUrl);
    }

    @Override
    public boolean isForMainFrame() {
        return mMainFrame;
    }

    @Override
    public boolean isRedirect() {
        return mRedirect;
    }

    @Override
    public boolean hasGesture() {
        return mGesture;
    }

    @Override
    public String getMethod() {
        return mMethod;
    }

    @Override
    public Map<String, String> getRequestHeaders() {
        return mHeaders;
    }
}
