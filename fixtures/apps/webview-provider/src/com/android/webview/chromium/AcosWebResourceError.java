package com.android.webview.chromium;

import android.webkit.WebResourceError;
import android.webkit.WebViewClient;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/** A load error with Android's error code for Chromium's `net::ERR_*` name. */
final class AcosWebResourceError extends WebResourceError {
    private static final Pattern NET_ERROR = Pattern.compile("(?:net::)?(ERR_[A-Z0-9_]+)");

    private final int mCode;
    private final String mDescription;

    AcosWebResourceError(String message) {
        Matcher matcher = NET_ERROR.matcher(message == null ? "" : message);
        if (matcher.find()) {
            mCode = codeOf(matcher.group(1));
            mDescription = "net::" + matcher.group(1);
        } else {
            mCode = WebViewClient.ERROR_UNKNOWN;
            mDescription = message == null ? "" : message;
        }
    }

    private static int codeOf(String name) {
        switch (name) {
            case "ERR_UNSUPPORTED_AUTH_SCHEME":
                return WebViewClient.ERROR_UNSUPPORTED_AUTH_SCHEME;
            case "ERR_INVALID_AUTH_CREDENTIALS":
            case "ERR_MISSING_AUTH_CREDENTIALS":
            case "ERR_MISCONFIGURED_AUTH_ENVIRONMENT":
                return WebViewClient.ERROR_AUTHENTICATION;
            case "ERR_TOO_MANY_REDIRECTS":
                return WebViewClient.ERROR_REDIRECT_LOOP;
            case "ERR_UPLOAD_FILE_CHANGED":
                return WebViewClient.ERROR_FILE_NOT_FOUND;
            case "ERR_INVALID_URL":
                return WebViewClient.ERROR_BAD_URL;
            case "ERR_DISALLOWED_URL_SCHEME":
            case "ERR_UNKNOWN_URL_SCHEME":
                return WebViewClient.ERROR_UNSUPPORTED_SCHEME;
            case "ERR_IO_PENDING":
            case "ERR_NETWORK_IO_SUSPENDED":
                return WebViewClient.ERROR_IO;
            case "ERR_CONNECTION_TIMED_OUT":
            case "ERR_TIMED_OUT":
                return WebViewClient.ERROR_TIMEOUT;
            case "ERR_FILE_TOO_BIG":
                return WebViewClient.ERROR_FILE;
            case "ERR_NAME_NOT_RESOLVED":
            case "ERR_NAME_RESOLUTION_FAILED":
            case "ERR_INTERNET_DISCONNECTED":
            case "ERR_ADDRESS_INVALID":
            case "ERR_ADDRESS_UNREACHABLE":
                return WebViewClient.ERROR_HOST_LOOKUP;
            case "ERR_CONNECTION_CLOSED":
            case "ERR_CONNECTION_RESET":
            case "ERR_CONNECTION_REFUSED":
            case "ERR_CONNECTION_ABORTED":
            case "ERR_CONNECTION_FAILED":
            case "ERR_SOCKET_NOT_CONNECTED":
                return WebViewClient.ERROR_CONNECT;
            default:
                return name.startsWith("ERR_SSL_") || name.startsWith("ERR_CERT_")
                        ? WebViewClient.ERROR_FAILED_SSL_HANDSHAKE
                        : WebViewClient.ERROR_UNKNOWN;
        }
    }

    @Override
    public int getErrorCode() {
        return mCode;
    }

    @Override
    public CharSequence getDescription() {
        return mDescription;
    }
}
