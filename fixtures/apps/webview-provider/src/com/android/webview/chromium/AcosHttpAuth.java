package com.android.webview.chromium;

import android.webkit.HttpAuthHandler;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import java.util.concurrent.atomic.AtomicBoolean;
import org.json.JSONObject;

/** Dispatches paused HTTP authentication challenges to `WebViewClient.onReceivedHttpAuthRequest`. */
final class AcosHttpAuth {
    private AcosHttpAuth() {}

    static final class Decision {
        final boolean proceed;
        final String username;
        final String password;

        Decision(boolean proceed, String username, String password) {
            this.proceed = proceed;
            this.username = username;
            this.password = password;
        }
    }

    static String basicRealm(String challenge) {
        if (challenge == null) {
            return null;
        }
        String lower = challenge.toLowerCase(java.util.Locale.ROOT);
        int basic = lower.indexOf("basic");
        if (basic < 0) {
            return null;
        }
        int marker = lower.indexOf("realm=", basic);
        if (marker < 0) {
            return "";
        }
        int start = marker + "realm=".length();
        if (start < challenge.length() && challenge.charAt(start) == '"') {
            int end = challenge.indexOf('"', start + 1);
            return end < 0 ? "" : challenge.substring(start + 1, end);
        }
        int end = challenge.indexOf(',', start);
        return (end < 0 ? challenge.substring(start) : challenge.substring(start, end)).trim();
    }

    static Decision askLoopback(final WebViewChromiumCore core, final String host,
            final String realm, final boolean firstAttempt) {
        final java.util.concurrent.CountDownLatch answered =
                new java.util.concurrent.CountDownLatch(1);
        final java.util.concurrent.atomic.AtomicReference<Decision> answer =
                new java.util.concurrent.atomic.AtomicReference<>();
        final AtomicBoolean done = new AtomicBoolean(false);
        core.uiHandler().post(() -> {
            HandlerImpl handler = new HandlerImpl(firstAttempt) {
                @Override
                public void proceed(String username, String password) {
                    if (done.compareAndSet(false, true)) {
                        answer.set(new Decision(true, username, password));
                        answered.countDown();
                    }
                }

                @Override
                public void cancel() {
                    if (done.compareAndSet(false, true)) {
                        answer.set(new Decision(false, null, null));
                        answered.countDown();
                    }
                }
            };
            WebView view = core.webView();
            WebViewClient client = core.client();
            if (view == null || client == null) {
                handler.cancel();
                return;
            }
            client.onReceivedHttpAuthRequest(view, handler, host, realm);
        });
        try {
            if (!answered.await(10, java.util.concurrent.TimeUnit.SECONDS)) {
                return null;
            }
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            return null;
        }
        return answer.get();
    }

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

    private static class HandlerImpl extends HttpAuthHandler {
        private final WebViewChromiumCore mCore;
        private final String mRequestId;
        protected final boolean mFirstAttempt;
        private final AtomicBoolean mAnswered = new AtomicBoolean(false);

        HandlerImpl(WebViewChromiumCore core, String requestId, boolean firstAttempt) {
            mCore = core;
            mRequestId = requestId;
            mFirstAttempt = firstAttempt;
        }

        HandlerImpl(boolean firstAttempt) {
            mCore = null;
            mRequestId = null;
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
