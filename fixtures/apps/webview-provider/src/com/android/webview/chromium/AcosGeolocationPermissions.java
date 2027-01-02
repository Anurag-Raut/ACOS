package com.android.webview.chromium;

import android.net.Uri;
import android.webkit.GeolocationPermissions;
import android.webkit.ValueCallback;
import java.util.HashMap;
import java.util.HashSet;
import java.util.Locale;
import java.util.Map;
import java.util.Set;

/** Per-origin geolocation permission store shared across all WebViews of the process. */
final class AcosGeolocationPermissions extends GeolocationPermissions {
    private final Map<String, Boolean> mStates = new HashMap<>();

    static String normalizeOrigin(String origin) {
        if (origin == null) {
            return "";
        }
        String trimmed = origin.trim();
        if (trimmed.isEmpty() || "null".equals(trimmed)) {
            return "";
        }
        Uri uri = Uri.parse(trimmed);
        String scheme = uri.getScheme();
        String host = uri.getHost();
        if (scheme == null || host == null) {
            while (trimmed.endsWith("/")) {
                trimmed = trimmed.substring(0, trimmed.length() - 1);
            }
            return trimmed;
        }
        String lowerScheme = scheme.toLowerCase(Locale.US);
        String lowerHost = host.toLowerCase(Locale.US);
        int port = uri.getPort();
        boolean defaultPort = ("http".equals(lowerScheme) && port == 80)
                || ("https".equals(lowerScheme) && port == 443);
        if (port < 0 || defaultPort) {
            return lowerScheme + "://" + lowerHost;
        }
        return lowerScheme + "://" + lowerHost + ":" + port;
    }

    @Override
    public void getOrigins(ValueCallback<Set<String>> callback) {
        if (callback == null) {
            return;
        }
        Set<String> snapshot;
        synchronized (this) {
            snapshot = new HashSet<>(mStates.keySet());
        }
        callback.onReceiveValue(snapshot);
    }

    @Override
    public void getAllowed(String origin, ValueCallback<Boolean> callback) {
        if (callback == null) {
            return;
        }
        String key = normalizeOrigin(origin);
        boolean allowed;
        synchronized (this) {
            allowed = Boolean.TRUE.equals(mStates.get(key));
        }
        callback.onReceiveValue(allowed);
    }

    @Override
    public synchronized void clear(String origin) {
        String key = normalizeOrigin(origin);
        if (!key.isEmpty()) {
            mStates.remove(key);
        }
    }

    @Override
    public synchronized void allow(String origin) {
        String key = normalizeOrigin(origin);
        if (!key.isEmpty()) {
            mStates.put(key, Boolean.TRUE);
        }
    }

    synchronized void deny(String origin) {
        String key = normalizeOrigin(origin);
        if (!key.isEmpty()) {
            mStates.put(key, Boolean.FALSE);
        }
    }

    synchronized Boolean stateOf(String origin) {
        String key = normalizeOrigin(origin);
        return key.isEmpty() ? null : mStates.get(key);
    }

    @Override
    public synchronized void clearAll() {
        mStates.clear();
    }
}
