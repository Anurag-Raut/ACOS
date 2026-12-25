package com.android.webview.chromium;

import android.webkit.GeolocationPermissions;
import android.webkit.ValueCallback;
import java.util.HashSet;
import java.util.Set;

/** The app's own allow list. The engine offers no geolocation to a page. */
final class AcosGeolocationPermissions extends GeolocationPermissions {
    private final Set<String> mAllowed = new HashSet<>();

    @Override
    public synchronized void getOrigins(ValueCallback<Set<String>> callback) {
        callback.onReceiveValue(new HashSet<>(mAllowed));
    }

    @Override
    public synchronized void getAllowed(String origin, ValueCallback<Boolean> callback) {
        callback.onReceiveValue(mAllowed.contains(origin));
    }

    @Override
    public synchronized void clear(String origin) {
        mAllowed.remove(origin);
    }

    @Override
    public synchronized void allow(String origin) {
        mAllowed.add(origin);
    }

    @Override
    public synchronized void clearAll() {
        mAllowed.clear();
    }
}
