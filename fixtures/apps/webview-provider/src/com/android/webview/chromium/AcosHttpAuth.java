package com.android.webview.chromium;

import android.webkit.HttpAuthHandler;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import java.util.concurrent.atomic.AtomicBoolean;
import org.json.JSONObject;

/** Dispatches paused HTTP authentication challenges to `WebViewClient.onReceivedHttpAuthRequest`. */
final class AcosHttpAuth {
    private AcosHttpAuth() {}

    /** Runs on the UI thread. */
    static void show(WebViewChromiumCore core, JSONObject event) {
        String requestId = event.optString("requestId", "");
        if (requestId.isEmpty()) {
            return;
        }
        String host = event.optString("host", "");
        String realm = event.optString("realm", "");
        boolean firstAttempt = event.optBoolean("firstAttempt", true);
        HandlerImpl handler = new HandlerImpl(core, requestId, firstAttempt);
        WebView view = core.webView();
        WebViewClient client = core.client();
        if (view == null || client == null) {
            handler.cancel();
            return;
        }
        client.onReceivedHttpAuthRequest(view, handler, host, realm);
    }

    private static final class HandlerImpl extends HttpAuthHandler {
        private final WebViewChromiumCore mCore;
        private final String mRequestId;
        private final boolean mFirstAttempt;
        private final AtomicBoolean mAnswered = new AtomicBoolean(false);

        HandlerImpl(WebViewChromiumCore core, String requestId, boolean firstAttempt) {
            mCore = core;
            mRequestId = requestId;
            mFirstAttempt = firstAttempt;
        }

        @Override
        public boolean useHttpAuthUsernamePassword() {
            return mFirstAttempt;
        }

        @Override
        public void proceed(String username, String password) {
            if (!mAnswered.compareAndSet(false, true)) {
                return;
            }
            mCore.answerHttpAuth(mRequestId, "proceed", username, password);
        }

        @Override
        public void cancel() {
            if (!mAnswered.compareAndSet(false, true)) {
                return;
            }
            mCore.answerHttpAuth(mRequestId, "cancel", null, null);
        }
    }
}
