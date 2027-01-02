package com.android.webview.chromium;

import android.content.Context;
import android.location.Location;
import android.location.LocationListener;
import android.location.LocationManager;
import android.net.Uri;
import android.os.Looper;
import android.webkit.GeolocationPermissions;
import android.webkit.WebChromeClient;
import android.webkit.WebView;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.Iterator;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.concurrent.atomic.AtomicBoolean;
import org.json.JSONObject;

/**
 * Bridges `navigator.geolocation` requests to `WebChromeClient.onGeolocationPermissionsShowPrompt`,
 * `GeolocationPermissions`, and the Session's `LocationManager`.
 */
final class AcosGeolocation {
    private static final int ERR_PERMISSION_DENIED = 1;
    private static final int ERR_POSITION_UNAVAILABLE = 2;

    private static final class Pending {
        final int id;
        final String origin;
        final boolean watch;
        final boolean highAccuracy;

        Pending(int id, String origin, boolean watch, boolean highAccuracy) {
            this.id = id;
            this.origin = origin;
            this.watch = watch;
            this.highAccuracy = highAccuracy;
        }
    }

    private final WebViewChromiumCore mCore;
    private AcosGeolocationPermissions mPermissions;
    private volatile boolean mEnabled = true;
    private final Map<String, Boolean> mPageAllowed = new HashMap<>();
    private final List<Pending> mWaitingPrompt = new ArrayList<>();
    private String mPromptOrigin;
    private final Map<Integer, LocationListener> mListeners = new HashMap<>();

    AcosGeolocation(WebViewChromiumCore core) {
        mCore = core;
    }

    void setPermissions(AcosGeolocationPermissions permissions) {
        mPermissions = permissions;
    }

    void setEnabled(boolean enabled) {
        mEnabled = enabled;
    }

    /** Runs on the UI thread when the page calls `getCurrentPosition` or `watchPosition`. */
    void onRequest(JSONObject event) {
        int id = event.optInt("requestId", 0);
        if (id <= 0) {
            return;
        }
        boolean watch = event.optBoolean("watch", false);
        boolean highAccuracy = event.optBoolean("highAccuracy", false);
        boolean secure = event.optBoolean("secure", false);
        String rawOrigin = event.optString("origin", "");
        String origin = AcosGeolocationPermissions.normalizeOrigin(rawOrigin);

        if (!mEnabled) {
            mCore.answerGeolocationError(id, ERR_PERMISSION_DENIED, "Geolocation is disabled");
            return;
        }
        if (!secure && !isSecureOrigin(origin)) {
            mCore.answerGeolocationError(
                    id, ERR_PERMISSION_DENIED, "Only secure origins are allowed");
            return;
        }
        if (origin.isEmpty()) {
            mCore.answerGeolocationError(
                    id, ERR_PERMISSION_DENIED, "Geolocation origin is opaque");
            return;
        }

        Boolean stored = mPermissions == null ? null : mPermissions.stateOf(origin);
        if (stored == null) {
            stored = mPageAllowed.get(origin);
        }
        Pending req = new Pending(id, origin, watch, highAccuracy);
        if (Boolean.TRUE.equals(stored)) {
            acquire(req);
            return;
        }
        if (Boolean.FALSE.equals(stored)) {
            mCore.answerGeolocationError(id, ERR_PERMISSION_DENIED, "User denied Geolocation");
            return;
        }

        WebChromeClient client = mCore.chromeClient();
        if (client == null) {
            mCore.answerGeolocationError(id, ERR_PERMISSION_DENIED, "User denied Geolocation");
            return;
        }
        mWaitingPrompt.add(req);
        if (mPromptOrigin != null) {
            return;
        }
        showNextPrompt();
    }

    private void showNextPrompt() {
        if (mPromptOrigin != null || mWaitingPrompt.isEmpty()) {
            return;
        }
        WebChromeClient client = mCore.chromeClient();
        if (client == null) {
            List<Pending> remaining = new ArrayList<>(mWaitingPrompt);
            mWaitingPrompt.clear();
            for (Pending req : remaining) {
                mCore.answerGeolocationError(
                        req.id, ERR_PERMISSION_DENIED, "User denied Geolocation");
            }
            return;
        }
        final String origin = mWaitingPrompt.get(0).origin;
        mPromptOrigin = origin;
        final AtomicBoolean answered = new AtomicBoolean(false);
        GeolocationPermissions.Callback cb = (cbOrigin, allow, retain) -> {
            if (!answered.compareAndSet(false, true)) {
                return;
            }
            mCore.runOnUi(() -> handlePromptResult(origin, cbOrigin, allow, retain));
        };
        client.onGeolocationPermissionsShowPrompt(origin, cb);
    }

    private void handlePromptResult(String promptOrigin, String cbOrigin, boolean allow, boolean retain) {
        if (promptOrigin.equals(mPromptOrigin)) {
            mPromptOrigin = null;
        }
        String key = AcosGeolocationPermissions.normalizeOrigin(
                cbOrigin == null || cbOrigin.isEmpty() ? promptOrigin : cbOrigin);
        if (retain && mPermissions != null && !key.isEmpty()) {
            if (allow) {
                mPermissions.allow(key);
            } else {
                mPermissions.deny(key);
            }
        } else if (allow && !key.isEmpty()) {
            mPageAllowed.put(key, Boolean.TRUE);
        }
        List<Pending> matched = new ArrayList<>();
        Iterator<Pending> it = mWaitingPrompt.iterator();
        while (it.hasNext()) {
            Pending req = it.next();
            if (req.origin.equals(promptOrigin) || req.origin.equals(key)) {
                matched.add(req);
                it.remove();
            }
        }
        for (Pending req : matched) {
            if (allow) {
                acquire(req);
            } else {
                mCore.answerGeolocationError(
                        req.id, ERR_PERMISSION_DENIED, "User denied Geolocation");
            }
        }
        showNextPrompt();
    }

    /** Runs on the UI thread when a request times out or `clearWatch` is called. */
    void onCancel(int id) {
        Iterator<Pending> it = mWaitingPrompt.iterator();
        while (it.hasNext()) {
            if (it.next().id == id) {
                it.remove();
            }
        }
        removeListener(id);
    }

    /** Runs on the UI thread on page navigation or WebView teardown. */
    void reset(boolean notifyHide) {
        mPageAllowed.clear();
        boolean hadPrompt = mPromptOrigin != null;
        mPromptOrigin = null;
        mWaitingPrompt.clear();
        clearAllListeners();
        if (hadPrompt && notifyHide) {
            WebChromeClient client = mCore.chromeClient();
            if (client != null) {
                client.onGeolocationPermissionsHidePrompt();
            }
        }
    }

    private void acquire(Pending req) {
        WebView view = mCore.webView();
        Context ctx = view == null ? null : view.getContext();
        LocationManager lm = ctx == null
                ? null
                : (LocationManager) ctx.getSystemService(Context.LOCATION_SERVICE);
        if (lm == null) {
            mCore.answerGeolocationError(
                    req.id, ERR_POSITION_UNAVAILABLE, "LocationManager unavailable");
            return;
        }
        try {
            if (!lm.isLocationEnabled()) {
                mCore.answerGeolocationError(
                        req.id, ERR_POSITION_UNAVAILABLE, "Location services disabled");
                return;
            }
            String[] order = req.highAccuracy
                    ? new String[] {
                        LocationManager.GPS_PROVIDER,
                        LocationManager.FUSED_PROVIDER,
                        LocationManager.NETWORK_PROVIDER
                    }
                    : new String[] {
                        LocationManager.FUSED_PROVIDER,
                        LocationManager.GPS_PROVIDER,
                        LocationManager.NETWORK_PROVIDER
                    };
            String chosen = null;
            Location best = null;
            for (String provider : order) {
                if (!lm.isProviderEnabled(provider)) {
                    continue;
                }
                if (chosen == null) {
                    chosen = provider;
                }
                if (best == null) {
                    Location candidate = lm.getLastKnownLocation(provider);
                    if (candidate != null) {
                        best = candidate;
                    }
                }
            }
            if (chosen == null) {
                mCore.answerGeolocationError(
                        req.id, ERR_POSITION_UNAVAILABLE, "No location provider enabled");
                return;
            }
            if (best != null) {
                mCore.answerGeolocationPosition(req.id, best, req.watch);
                if (!req.watch) {
                    return;
                }
            }
            LocationListener listener = new LocationListener() {
                @Override
                public void onLocationChanged(Location location) {
                    if (location == null) {
                        return;
                    }
                    mCore.answerGeolocationPosition(req.id, location, req.watch);
                    if (!req.watch) {
                        removeListener(req.id);
                    }
                }

                @Override
                public void onProviderDisabled(String provider) {
                    if (!req.watch) {
                        removeListener(req.id);
                        mCore.answerGeolocationError(
                                req.id, ERR_POSITION_UNAVAILABLE, "Location provider disabled");
                    }
                }
            };
            mListeners.put(req.id, listener);
            lm.requestLocationUpdates(chosen, 200L, 0f, listener, Looper.getMainLooper());
        } catch (SecurityException denied) {
            mCore.answerGeolocationError(
                    req.id,
                    ERR_PERMISSION_DENIED,
                    denied.getMessage() == null ? "Location permission denied" : denied.getMessage());
        } catch (RuntimeException unavailable) {
            mCore.answerGeolocationError(
                    req.id,
                    ERR_POSITION_UNAVAILABLE,
                    unavailable.getMessage() == null
                            ? "Location service unavailable"
                            : unavailable.getMessage());
        }
    }

    private void removeListener(int id) {
        LocationListener listener = mListeners.remove(id);
        if (listener == null) {
            return;
        }
        WebView view = mCore.webView();
        Context ctx = view == null ? null : view.getContext();
        LocationManager lm = ctx == null
                ? null
                : (LocationManager) ctx.getSystemService(Context.LOCATION_SERVICE);
        if (lm != null) {
            try {
                lm.removeUpdates(listener);
            } catch (RuntimeException ignored) {
            }
        }
    }

    private void clearAllListeners() {
        if (mListeners.isEmpty()) {
            return;
        }
        List<Integer> ids = new ArrayList<>(mListeners.keySet());
        for (Integer id : ids) {
            removeListener(id);
        }
    }

    private static boolean isSecureOrigin(String origin) {
        if (origin.isEmpty()) {
            return false;
        }
        Uri uri = Uri.parse(origin);
        String scheme = uri.getScheme();
        if ("https".equalsIgnoreCase(scheme)) {
            return true;
        }
        if ("http".equalsIgnoreCase(scheme)) {
            String host = uri.getHost();
            if (host == null) {
                return false;
            }
            String lower = host.toLowerCase(Locale.US);
            return "localhost".equals(lower) || "127.0.0.1".equals(lower) || "::1".equals(lower);
        }
        return false;
    }
}
