package com.android.webview.chromium;

import android.net.Uri;
import android.webkit.PermissionRequest;
import android.webkit.WebChromeClient;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import org.json.JSONArray;
import org.json.JSONObject;

/** Dispatches `getUserMedia` requests to `WebChromeClient.onPermissionRequest` and cancel callbacks. */
final class AcosPermissions {
    private final WebViewChromiumCore mCore;
    private final Map<Integer, Request> mPending = new HashMap<>();

    AcosPermissions(WebViewChromiumCore core) {
        mCore = core;
    }

    /** Runs on the UI thread. */
    void onRequest(JSONObject event) {
        int id = event.optInt("requestId", 0);
        if (id <= 0) {
            return;
        }
        String origin = event.optString("origin", "");
        JSONArray raw = event.optJSONArray("resources");
        String[] resources;
        if (raw == null) {
            resources = new String[0];
        } else {
            resources = new String[raw.length()];
            for (int i = 0; i < raw.length(); i++) {
                resources[i] = raw.optString(i, "");
            }
        }
        WebChromeClient client = mCore.chromeClient();
        if (client == null) {
            mCore.answerPermission(id, false);
            return;
        }
        Request request = new Request(id, origin, resources);
        mPending.put(id, request);
        client.onPermissionRequest(request);
    }

    /** Runs on the UI thread when the page navigates away or the WebView is destroyed. */
    void cancelAll() {
        if (mPending.isEmpty()) {
            return;
        }
        List<Request> items = new ArrayList<>(mPending.values());
        mPending.clear();
        WebChromeClient client = mCore.chromeClient();
        for (Request req : items) {
            req.markCancelled();
            if (client != null) {
                client.onPermissionRequestCanceled(req);
            }
        }
    }

    private final class Request extends PermissionRequest {
        private final int mId;
        private final Uri mOrigin;
        private final String[] mResources;
        private boolean mProcessed;
        private boolean mCancelled;

        Request(int id, String origin, String[] resources) {
            mId = id;
            mOrigin = Uri.parse(origin == null ? "" : origin);
            mResources = resources;
        }

        void markCancelled() {
            mCancelled = true;
        }

        @Override
        public Uri getOrigin() {
            return mOrigin;
        }

        @Override
        public String[] getResources() {
            return mResources.clone();
        }

        @Override
        public void grant(String[] resources) {
            if (mCancelled) {
                return;
            }
            if (mProcessed) {
                throw new IllegalStateException(
                        "Either grant() or deny() has been already called.");
            }
            mProcessed = true;
            mPending.remove(mId);
            Set<String> allowed = new HashSet<>();
            if (resources != null) {
                for (String res : resources) {
                    if (res != null) {
                        allowed.add(res);
                    }
                }
            }
            boolean allGranted = mResources.length > 0;
            for (String needed : mResources) {
                if (!allowed.contains(needed)) {
                    allGranted = false;
                    break;
                }
            }
            mCore.answerPermission(mId, allGranted);
        }

        @Override
        public void deny() {
            if (mCancelled) {
                return;
            }
            if (mProcessed) {
                throw new IllegalStateException(
                        "Either grant() or deny() has been already called.");
            }
            mProcessed = true;
            mPending.remove(mId);
            mCore.answerPermission(mId, false);
        }
    }
}
