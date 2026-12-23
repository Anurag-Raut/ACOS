package com.android.webview.chromium;

import android.webkit.ServiceWorkerWebSettings;
import android.webkit.WebSettings;

public class AcosServiceWorkerWebSettings extends ServiceWorkerWebSettings {
    private volatile int mCacheMode = WebSettings.LOAD_DEFAULT;
    private volatile boolean mAllowContentAccess = true;
    private volatile boolean mAllowFileAccess = true;
    private volatile boolean mBlockNetworkLoads = false;

    AcosServiceWorkerWebSettings() {}

    @Override
    public void setCacheMode(int mode) {
        mCacheMode = mode;
    }

    @Override
    public int getCacheMode() {
        return mCacheMode;
    }

    @Override
    public void setAllowContentAccess(boolean allow) {
        mAllowContentAccess = allow;
    }

    @Override
    public boolean getAllowContentAccess() {
        return mAllowContentAccess;
    }

    @Override
    public void setAllowFileAccess(boolean allow) {
        mAllowFileAccess = allow;
    }

    @Override
    public boolean getAllowFileAccess() {
        return mAllowFileAccess;
    }

    @Override
    public void setBlockNetworkLoads(boolean flag) {
        mBlockNetworkLoads = flag;
    }

    @Override
    public boolean getBlockNetworkLoads() {
        return mBlockNetworkLoads;
    }
}
