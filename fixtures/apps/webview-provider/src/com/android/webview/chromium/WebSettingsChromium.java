package com.android.webview.chromium;

import android.webkit.*;

public class WebSettingsChromium extends android.webkit.WebSettings {
    private final WebViewChromiumCore mCore;

    WebSettingsChromium(WebViewChromiumCore core) {
        mCore = core;
    }
    private volatile boolean mSupportZoom = false;
    private volatile boolean mMediaPlaybackRequiresUserGesture = true;
    private volatile boolean mBuiltInZoomControls = false;
    private volatile boolean mDisplayZoomControls = false;
    private volatile boolean mAllowFileAccess = false;
    private volatile boolean mAllowContentAccess = false;
    private volatile boolean mSupportMultipleWindows = false;
    private volatile boolean mAllowUniversalAccessFromFileURLs = false;
    private volatile boolean mAllowFileAccessFromFileURLs = false;
    private volatile boolean mDatabaseEnabled = false;
    private volatile boolean mJavaScriptCanOpenWindowsAutomatically = false;
    private volatile boolean mSafeBrowsingEnabled = false;
    private volatile boolean mEnableSmoothTransition = false;
    private volatile boolean mSaveFormData = false;
    private volatile boolean mSavePassword = true;
    private volatile boolean mLightTouchEnabled = false;
    private volatile android.webkit.WebSettings.LayoutAlgorithm mLayoutAlgorithm =
            android.webkit.WebSettings.LayoutAlgorithm.NORMAL;
    private volatile int mMinimumFontSize = 0;
    private volatile int mMinimumLogicalFontSize = 0;
    private volatile android.webkit.WebSettings.PluginState mPluginState =
            android.webkit.WebSettings.PluginState.OFF;
    private volatile String mDatabasePath = "";
    private volatile String mGeolocationDatabasePath = "";
    private volatile String mDefaultTextEncodingName = "windows-1252";
    private volatile android.webkit.WebSettings.RenderPriority mRenderPriority =
            android.webkit.WebSettings.RenderPriority.NORMAL;
    private volatile int mMixedContentMode =
            android.webkit.WebSettings.MIXED_CONTENT_COMPATIBILITY_MODE;
    private volatile int mDisabledActionModeMenuItems = 0;
    private volatile android.webkit.WebSettings.ZoomDensity mDefaultZoom =
            android.webkit.WebSettings.ZoomDensity.MEDIUM;
    private volatile boolean mOffscreenPreRaster = false;
    @Override
    public void setSupportZoom(boolean p0) {
        if (p0) {
            throw new UnsupportedOperationException(
                    "ACOS WebView provider: WebSettings.setSupportZoom(" + p0 + ") cannot be honoured: the engine has no WebView pinch/zoom controls");
        }
        this.mSupportZoom = p0;
    }
    @Override
    public boolean supportZoom() {
        return this.mSupportZoom;
    }
    @Override
    public void setMediaPlaybackRequiresUserGesture(boolean p0) {
        if (!p0) {
            throw new UnsupportedOperationException(
                    "ACOS WebView provider: WebSettings.setMediaPlaybackRequiresUserGesture(" + p0 + ") cannot be honoured: the pinned engine has no per-view autoplay policy and always requires a user gesture");
        }
        this.mMediaPlaybackRequiresUserGesture = p0;
    }
    @Override
    public boolean getMediaPlaybackRequiresUserGesture() {
        return this.mMediaPlaybackRequiresUserGesture;
    }
    @Override
    public void setBuiltInZoomControls(boolean p0) {
        if (p0) {
            throw new UnsupportedOperationException(
                    "ACOS WebView provider: WebSettings.setBuiltInZoomControls(" + p0 + ") cannot be honoured: the engine has no built-in zoom controls");
        }
        this.mBuiltInZoomControls = p0;
    }
    @Override
    public boolean getBuiltInZoomControls() {
        return this.mBuiltInZoomControls;
    }
    @Override
    public void setDisplayZoomControls(boolean p0) {
        if (p0) {
            throw new UnsupportedOperationException(
                    "ACOS WebView provider: WebSettings.setDisplayZoomControls(" + p0 + ") cannot be honoured: the engine has no on-screen zoom controls");
        }
        this.mDisplayZoomControls = p0;
    }
    @Override
    public boolean getDisplayZoomControls() {
        return this.mDisplayZoomControls;
    }
    @Override
    public void setAllowFileAccess(boolean p0) {
        if (p0) {
            throw new UnsupportedOperationException(
                    "ACOS WebView provider: WebSettings.setAllowFileAccess(" + p0 + ") cannot be honoured: only file:///android_asset is served");
        }
        this.mAllowFileAccess = p0;
    }
    @Override
    public boolean getAllowFileAccess() {
        return this.mAllowFileAccess;
    }
    @Override
    public void setAllowContentAccess(boolean p0) {
        if (p0) {
            throw new UnsupportedOperationException(
                    "ACOS WebView provider: WebSettings.setAllowContentAccess(" + p0 + ") cannot be honoured: content:// URLs are not served");
        }
        this.mAllowContentAccess = p0;
    }
    @Override
    public boolean getAllowContentAccess() {
        return this.mAllowContentAccess;
    }
    @Override
    public void setLoadWithOverviewMode(boolean p0) {
        mCore.setLoadWithOverviewMode(p0);
    }
    @Override
    public boolean getLoadWithOverviewMode() {
        return mCore.loadWithOverviewMode();
    }
    @Override
    public void setEnableSmoothTransition(boolean p0) {
        this.mEnableSmoothTransition = p0;
    }
    @Override
    public boolean enableSmoothTransition() {
        return this.mEnableSmoothTransition;
    }
    @Override
    public void setSaveFormData(boolean p0) {
        this.mSaveFormData = p0;
    }
    @Override
    public boolean getSaveFormData() {
        return this.mSaveFormData;
    }
    @Override
    public void setSavePassword(boolean p0) {
        this.mSavePassword = p0;
    }
    @Override
    public boolean getSavePassword() {
        return this.mSavePassword;
    }
    @Override
    public void setTextZoom(int p0) {
        if (p0 <= 0) {
            throw new UnsupportedOperationException(
                    "ACOS WebView provider: WebSettings.setTextZoom(" + p0 + ") cannot be honoured: text zoom must be a positive percentage");
        }
        mCore.setTextZoom(p0);
    }
    @Override
    public int getTextZoom() {
        return mCore.textZoom();
    }
    @Override
    public void setDefaultZoom(android.webkit.WebSettings.ZoomDensity p0) {
        this.mDefaultZoom = p0;
    }
    @Override
    public android.webkit.WebSettings.ZoomDensity getDefaultZoom() {
        return this.mDefaultZoom;
    }
    @Override
    public void setLightTouchEnabled(boolean p0) {
        this.mLightTouchEnabled = p0;
    }
    @Override
    public boolean getLightTouchEnabled() {
        return this.mLightTouchEnabled;
    }
    @Override
    public void setUseWideViewPort(boolean p0) {
        mCore.setUseWideViewPort(p0);
    }
    @Override
    public boolean getUseWideViewPort() {
        return mCore.useWideViewPort();
    }
    @Override
    public void setSupportMultipleWindows(boolean p0) {
        if (p0) {
            throw new UnsupportedOperationException(
                    "ACOS WebView provider: WebSettings.setSupportMultipleWindows(" + p0 + ") cannot be honoured: ACOS has one engine view per WebView and no WebView multi-window support");
        }
        this.mSupportMultipleWindows = p0;
    }
    @Override
    public boolean supportMultipleWindows() {
        return this.mSupportMultipleWindows;
    }
    @Override
    public void setLayoutAlgorithm(android.webkit.WebSettings.LayoutAlgorithm p0) {
        if (p0 != android.webkit.WebSettings.LayoutAlgorithm.NORMAL) {
            throw new UnsupportedOperationException(
                    "ACOS WebView provider: WebSettings.setLayoutAlgorithm(" + p0 + ") cannot be honoured: modern Blink has no equivalent layout algorithm; only NORMAL is accepted");
        }
        this.mLayoutAlgorithm = p0;
    }
    @Override
    public android.webkit.WebSettings.LayoutAlgorithm getLayoutAlgorithm() {
        return this.mLayoutAlgorithm;
    }
    @Override
    public void setStandardFontFamily(java.lang.String p0) {
        mCore.setStandardFontFamily(p0);
    }
    @Override
    public java.lang.String getStandardFontFamily() {
        return mCore.standardFontFamily();
    }
    @Override
    public void setFixedFontFamily(java.lang.String p0) {
        mCore.setFixedFontFamily(p0);
    }
    @Override
    public java.lang.String getFixedFontFamily() {
        return mCore.fixedFontFamily();
    }
    @Override
    public void setSansSerifFontFamily(java.lang.String p0) {
        mCore.setSansSerifFontFamily(p0);
    }
    @Override
    public java.lang.String getSansSerifFontFamily() {
        return mCore.sansSerifFontFamily();
    }
    @Override
    public void setSerifFontFamily(java.lang.String p0) {
        mCore.setSerifFontFamily(p0);
    }
    @Override
    public java.lang.String getSerifFontFamily() {
        return mCore.serifFontFamily();
    }
    @Override
    public void setCursiveFontFamily(java.lang.String p0) {
        mCore.setCursiveFontFamily(p0);
    }
    @Override
    public java.lang.String getCursiveFontFamily() {
        return mCore.cursiveFontFamily();
    }
    @Override
    public void setFantasyFontFamily(java.lang.String p0) {
        mCore.setFantasyFontFamily(p0);
    }
    @Override
    public java.lang.String getFantasyFontFamily() {
        return mCore.fantasyFontFamily();
    }
    @Override
    public void setMinimumFontSize(int p0) {
        throw new UnsupportedOperationException(
                "ACOS WebView provider: WebSettings.setMinimumFontSize(" + p0 + ") cannot be honoured: the pinned engine has no per-view minimum font size control");
    }
    @Override
    public int getMinimumFontSize() {
        return this.mMinimumFontSize;
    }
    @Override
    public void setMinimumLogicalFontSize(int p0) {
        throw new UnsupportedOperationException(
                "ACOS WebView provider: WebSettings.setMinimumLogicalFontSize(" + p0 + ") cannot be honoured: the pinned engine has no per-view minimum logical font size control");
    }
    @Override
    public int getMinimumLogicalFontSize() {
        return this.mMinimumLogicalFontSize;
    }
    @Override
    public void setDefaultFontSize(int p0) {
        mCore.setDefaultFontSize(p0);
    }
    @Override
    public int getDefaultFontSize() {
        return mCore.defaultFontSize();
    }
    @Override
    public void setDefaultFixedFontSize(int p0) {
        mCore.setDefaultFixedFontSize(p0);
    }
    @Override
    public int getDefaultFixedFontSize() {
        return mCore.defaultFixedFontSize();
    }
    @Override
    public void setLoadsImagesAutomatically(boolean p0) {
        mCore.setLoadsImagesAutomatically(p0);
    }
    @Override
    public boolean getLoadsImagesAutomatically() {
        return mCore.loadsImagesAutomatically();
    }
    @Override
    public void setBlockNetworkImage(boolean p0) {
        mCore.setBlockNetworkImage(p0);
    }
    @Override
    public boolean getBlockNetworkImage() {
        return mCore.blockNetworkImage();
    }
    @Override
    public void setBlockNetworkLoads(boolean p0) {
        mCore.setBlockNetworkLoads(p0);
    }
    @Override
    public boolean getBlockNetworkLoads() {
        return mCore.blockNetworkLoads();
    }
    @Override
    public void setJavaScriptEnabled(boolean p0) {
        mCore.setJavascriptEnabled(p0);
    }
    @Override
    public void setAllowUniversalAccessFromFileURLs(boolean p0) {
        if (p0) {
            throw new UnsupportedOperationException(
                    "ACOS WebView provider: WebSettings.setAllowUniversalAccessFromFileURLs(" + p0 + ") cannot be honoured: file-URL universal access is not served");
        }
        this.mAllowUniversalAccessFromFileURLs = p0;
    }
    @Override
    public void setAllowFileAccessFromFileURLs(boolean p0) {
        if (p0) {
            throw new UnsupportedOperationException(
                    "ACOS WebView provider: WebSettings.setAllowFileAccessFromFileURLs(" + p0 + ") cannot be honoured: file-URL access is not served");
        }
        this.mAllowFileAccessFromFileURLs = p0;
    }
    @Override
    public void setPluginState(android.webkit.WebSettings.PluginState p0) {
        this.mPluginState = p0;
    }
    @Override
    public void setDatabasePath(java.lang.String p0) {
        this.mDatabasePath = p0;
    }
    @Override
    public void setGeolocationDatabasePath(java.lang.String p0) {
        this.mGeolocationDatabasePath = p0;
    }
    @Override
    public void setDatabaseEnabled(boolean p0) {
        if (p0) {
            throw new UnsupportedOperationException(
                    "ACOS WebView provider: WebSettings.setDatabaseEnabled(" + p0 + ") cannot be honoured: the pinned engine has no WebSQL database storage");
        }
        this.mDatabaseEnabled = p0;
    }
    @Override
    public void setDomStorageEnabled(boolean p0) {
        mCore.setDomStorageEnabled(p0);
    }
    @Override
    public boolean getDomStorageEnabled() {
        return mCore.domStorageEnabled();
    }
    @Override
    public java.lang.String getDatabasePath() {
        return this.mDatabasePath;
    }
    @Override
    public boolean getDatabaseEnabled() {
        return this.mDatabaseEnabled;
    }
    @Override
    public void setGeolocationEnabled(boolean p0) {
        if (p0) {
            throw new UnsupportedOperationException(
                    "ACOS WebView provider: WebSettings.setGeolocationEnabled(" + p0 + ") cannot be honoured: WebView geolocation is not implemented");
        }
    }
    @Override
    public boolean getJavaScriptEnabled() {
        return mCore.javascriptEnabled();
    }
    @Override
    public boolean getAllowUniversalAccessFromFileURLs() {
        return this.mAllowUniversalAccessFromFileURLs;
    }
    @Override
    public boolean getAllowFileAccessFromFileURLs() {
        return this.mAllowFileAccessFromFileURLs;
    }
    @Override
    public android.webkit.WebSettings.PluginState getPluginState() {
        return this.mPluginState;
    }
    @Override
    public void setJavaScriptCanOpenWindowsAutomatically(boolean p0) {
        if (p0) {
            throw new UnsupportedOperationException(
                    "ACOS WebView provider: WebSettings.setJavaScriptCanOpenWindowsAutomatically(" + p0 + ") cannot be honoured: automatic JS popup windows are not supported");
        }
        this.mJavaScriptCanOpenWindowsAutomatically = p0;
    }
    @Override
    public boolean getJavaScriptCanOpenWindowsAutomatically() {
        return this.mJavaScriptCanOpenWindowsAutomatically;
    }
    @Override
    public void setDefaultTextEncodingName(java.lang.String p0) {
        throw new UnsupportedOperationException(
                "ACOS WebView provider: WebSettings.setDefaultTextEncodingName(" + p0 + ") cannot be honoured: the pinned engine has no per-view default charset control");
    }
    @Override
    public java.lang.String getDefaultTextEncodingName() {
        return this.mDefaultTextEncodingName;
    }
    @Override
    public void setUserAgentString(java.lang.String p0) {
        mCore.setUserAgent(p0);
    }
    @Override
    public java.lang.String getUserAgentString() {
        return mCore.userAgent();
    }
    @Override
    public void setNeedInitialFocus(boolean p0) {
        if (!p0) {
            throw new UnsupportedOperationException(
                    "ACOS WebView provider: WebSettings.setNeedInitialFocus(" + p0 + ") cannot be honoured: the provider always focuses the page node on requestFocus");
        }
    }
    @Override
    public void setRenderPriority(android.webkit.WebSettings.RenderPriority p0) {
        this.mRenderPriority = p0;
    }
    @Override
    public void setCacheMode(int p0) {
        if (p0 != -1 && p0 != 2) {
            throw new UnsupportedOperationException(
                    "ACOS WebView provider: WebSettings.setCacheMode(" + p0 + ") cannot be honoured: only LOAD_DEFAULT (-1) and LOAD_NO_CACHE (2) map to the engine");
        }
        mCore.setCacheMode(p0);
    }
    @Override
    public int getCacheMode() {
        return mCore.cacheMode();
    }
    @Override
    public void setMixedContentMode(int p0) {
        if (p0 != android.webkit.WebSettings.MIXED_CONTENT_COMPATIBILITY_MODE) {
            throw new UnsupportedOperationException(
                    "ACOS WebView provider: WebSettings.setMixedContentMode(" + p0 + ") cannot be honoured: only MIXED_CONTENT_COMPATIBILITY_MODE (the pinned engine's policy) is supported");
        }
        this.mMixedContentMode = p0;
    }
    @Override
    public int getMixedContentMode() {
        return this.mMixedContentMode;
    }
    @Override
    public void setOffscreenPreRaster(boolean p0) {
        if (p0) {
            throw new UnsupportedOperationException(
                    "ACOS WebView provider: WebSettings.setOffscreenPreRaster(" + p0 + ") cannot be honoured: offscreen pre-raster is not implemented; only false is accepted");
        }
        this.mOffscreenPreRaster = p0;
    }
    @Override
    public boolean getOffscreenPreRaster() {
        return this.mOffscreenPreRaster;
    }
    @Override
    public void setSafeBrowsingEnabled(boolean p0) {
        if (p0) {
            throw new UnsupportedOperationException(
                    "ACOS WebView provider: WebSettings.setSafeBrowsingEnabled(" + p0 + ") cannot be honoured: the pinned engine has no Safe Browsing integration");
        }
        this.mSafeBrowsingEnabled = p0;
    }
    @Override
    public boolean getSafeBrowsingEnabled() {
        return this.mSafeBrowsingEnabled;
    }
    @Override
    public void setDisabledActionModeMenuItems(int p0) {
        this.mDisabledActionModeMenuItems = p0;
    }
    @Override
    public int getDisabledActionModeMenuItems() {
        return this.mDisabledActionModeMenuItems;
    }
}
