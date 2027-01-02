package com.android.webview.chromium;

import android.net.Uri;
import android.net.http.SslCertificate;
import android.net.http.SslError;
import android.util.Base64;
import android.util.Log;
import android.webkit.SslErrorHandler;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import java.io.ByteArrayInputStream;
import java.security.cert.CertificateFactory;
import java.security.cert.X509Certificate;
import java.util.Date;
import java.util.concurrent.atomic.AtomicBoolean;
import org.json.JSONObject;

/** Dispatches paused TLS certificate errors to `WebViewClient.onReceivedSslError`. */
final class AcosSslError {
    private AcosSslError() {}

    /** Runs on the UI thread. */
    static void show(WebViewChromiumCore core, JSONObject event) {
        long eventId = event.optLong("eventId", 0L);
        if (eventId <= 0L) {
            return;
        }
        String errorType = event.optString("errorType", "ERR_CERT_INVALID");
        String url = event.optString("url", "");
        String certB64 = event.isNull("certB64") ? null : event.optString("certB64", null);

        HandlerImpl handler = new HandlerImpl(core, eventId);
        WebView view = core.webView();
        WebViewClient client = core.client();
        if (view == null || client == null) {
            handler.cancel();
            return;
        }
        X509Certificate x509 = parseX509(certB64);
        int primary = mapError(errorType, x509);
        SslError error;
        if (x509 != null) {
            error = new SslError(primary, x509, url);
        } else {
            String host = hostOf(url);
            error = new SslError(primary, new SslCertificate(host, host, "", ""), url);
        }
        client.onReceivedSslError(view, handler, error);
    }

    private static X509Certificate parseX509(String certB64) {
        if (certB64 == null || certB64.isEmpty()) {
            return null;
        }
        try {
            byte[] der = Base64.decode(certB64, Base64.DEFAULT);
            return (X509Certificate) CertificateFactory.getInstance("X.509")
                    .generateCertificate(new ByteArrayInputStream(der));
        } catch (Exception e) {
            Log.w(WebViewChromiumCore.TAG, "ssl.error cert decode failed: " + e);
            return null;
        }
    }

    private static int mapError(String errorType, X509Certificate cert) {
        if (errorType == null) {
            return SslError.SSL_INVALID;
        }
        switch (errorType) {
            case "ERR_CERT_COMMON_NAME_INVALID":
                return SslError.SSL_IDMISMATCH;
            case "ERR_CERT_AUTHORITY_INVALID":
                return SslError.SSL_UNTRUSTED;
            case "ERR_CERT_DATE_INVALID":
                if (cert != null) {
                    Date now = new Date();
                    if (cert.getNotBefore() != null && now.before(cert.getNotBefore())) {
                        return SslError.SSL_NOTYETVALID;
                    }
                    if (cert.getNotAfter() != null && now.after(cert.getNotAfter())) {
                        return SslError.SSL_EXPIRED;
                    }
                }
                return SslError.SSL_DATE_INVALID;
            default:
                return SslError.SSL_INVALID;
        }
    }

    private static String hostOf(String url) {
        try {
            String host = Uri.parse(url).getHost();
            return host == null ? "" : host;
        } catch (Exception ignored) {
            return "";
        }
    }

    private static final class HandlerImpl extends SslErrorHandler {
        private final WebViewChromiumCore mCore;
        private final long mEventId;
        private final AtomicBoolean mAnswered = new AtomicBoolean(false);

        HandlerImpl(WebViewChromiumCore core, long eventId) {
            mCore = core;
            mEventId = eventId;
        }

        @Override
        public void proceed() {
            if (!mAnswered.compareAndSet(false, true)) {
                return;
            }
            mCore.answerSslError(mEventId, "proceed");
        }

        @Override
        public void cancel() {
            if (!mAnswered.compareAndSet(false, true)) {
                return;
            }
            mCore.answerSslError(mEventId, "cancel");
        }
    }
}
