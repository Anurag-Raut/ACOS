package com.android.webview.chromium;

import android.webkit.*;

public class WebSettingsChromium extends android.webkit.WebSettings {
    private final WebViewChromiumCore mCore;

    WebSettingsChromium(WebViewChromiumCore core) {
        mCore = core;
    }
    @Override
    public void setSupportZoom(boolean p0) {
        mCore.setSupportZoom(p0);
    }
    @Override
    public boolean supportZoom() {
        return mCore.supportZoom();
    }
    @Override
    public void setMediaPlaybackRequiresUserGesture(boolean p0) {
        mCore.setMediaPlaybackRequiresUserGesture(p0);
    }
    @Override
    public boolean getMediaPlaybackRequiresUserGesture() {
        return mCore.getMediaPlaybackRequiresUserGesture();
    }
    @Override
    public void setBuiltInZoomControls(boolean p0) {
        mCore.setBuiltInZoomControls(p0);
    }
    @Override
    public boolean getBuiltInZoomControls() {
        return mCore.getBuiltInZoomControls();
    }
    @Override
    public void setDisplayZoomControls(boolean p0) {
        mCore.setDisplayZoomControls(p0);
    }
    @Override
    public boolean getDisplayZoomControls() {
        return mCore.getDisplayZoomControls();
    }
    @Override
    public void setAllowFileAccess(boolean p0) {
        mCore.setAllowFileAccess(p0);
    }
    @Override
    public boolean getAllowFileAccess() {
        return mCore.getAllowFileAccess();
    }
    @Override
    public void setAllowContentAccess(boolean p0) {
        mCore.setAllowContentAccess(p0);
    }
    @Override
    public boolean getAllowContentAccess() {
        return mCore.getAllowContentAccess();
    }
    @Override
    public void setLoadWithOverviewMode(boolean p0) {
        mCore.setLoadWithOverviewMode(p0);
    }
    @Override
    public boolean getLoadWithOverviewMode() {
        return mCore.getLoadWithOverviewMode();
    }
    @Override
    public void setEnableSmoothTransition(boolean p0) {
        mCore.setEnableSmoothTransition(p0);
    }
    @Override
    public boolean enableSmoothTransition() {
        return mCore.enableSmoothTransition();
    }
    @Override
    public void setSaveFormData(boolean p0) {
        mCore.setSaveFormData(p0);
    }
    @Override
    public boolean getSaveFormData() {
        return mCore.getSaveFormData();
    }
    @Override
    public void setSavePassword(boolean p0) {
        mCore.setSavePassword(p0);
    }
    @Override
    public boolean getSavePassword() {
        return mCore.getSavePassword();
    }
    @Override
    public void setTextZoom(int p0) {
        mCore.setTextZoom(p0);
    }
    @Override
    public int getTextZoom() {
        return mCore.getTextZoom();
    }
    @Override
    public void setDefaultZoom(android.webkit.WebSettings.ZoomDensity p0) {
        mCore.setDefaultZoom(p0);
    }
    @Override
    public android.webkit.WebSettings.ZoomDensity getDefaultZoom() {
        return mCore.getDefaultZoom();
    }
    @Override
    public void setLightTouchEnabled(boolean p0) {
        mCore.setLightTouchEnabled(p0);
    }
    @Override
    public boolean getLightTouchEnabled() {
        return mCore.getLightTouchEnabled();
    }
    @Override
    public void setUseWideViewPort(boolean p0) {
        mCore.setUseWideViewPort(p0);
    }
    @Override
    public boolean getUseWideViewPort() {
        return mCore.getUseWideViewPort();
    }
    @Override
    public void setSupportMultipleWindows(boolean p0) {
        mCore.setSupportMultipleWindows(p0);
    }
    @Override
    public boolean supportMultipleWindows() {
        return mCore.supportMultipleWindows();
    }
    @Override
    public void setLayoutAlgorithm(android.webkit.WebSettings.LayoutAlgorithm p0) {
        mCore.setLayoutAlgorithm(p0);
    }
    @Override
    public android.webkit.WebSettings.LayoutAlgorithm getLayoutAlgorithm() {
        return mCore.getLayoutAlgorithm();
    }
    @Override
    public void setStandardFontFamily(java.lang.String p0) {
        mCore.setStandardFontFamily(p0);
    }
    @Override
    public java.lang.String getStandardFontFamily() {
        return mCore.getStandardFontFamily();
    }
    @Override
    public void setFixedFontFamily(java.lang.String p0) {
        mCore.setFixedFontFamily(p0);
    }
    @Override
    public java.lang.String getFixedFontFamily() {
        return mCore.getFixedFontFamily();
    }
    @Override
    public void setSansSerifFontFamily(java.lang.String p0) {
        mCore.setSansSerifFontFamily(p0);
    }
    @Override
    public java.lang.String getSansSerifFontFamily() {
        return mCore.getSansSerifFontFamily();
    }
    @Override
    public void setSerifFontFamily(java.lang.String p0) {
        mCore.setSerifFontFamily(p0);
    }
    @Override
    public java.lang.String getSerifFontFamily() {
        return mCore.getSerifFontFamily();
    }
    @Override
    public void setCursiveFontFamily(java.lang.String p0) {
        mCore.setCursiveFontFamily(p0);
    }
    @Override
    public java.lang.String getCursiveFontFamily() {
        return mCore.getCursiveFontFamily();
    }
    @Override
    public void setFantasyFontFamily(java.lang.String p0) {
        mCore.setFantasyFontFamily(p0);
    }
    @Override
    public java.lang.String getFantasyFontFamily() {
        return mCore.getFantasyFontFamily();
    }
    @Override
    public void setMinimumFontSize(int p0) {
        mCore.setMinimumFontSize(p0);
    }
    @Override
    public int getMinimumFontSize() {
        return mCore.getMinimumFontSize();
    }
    @Override
    public void setMinimumLogicalFontSize(int p0) {
        mCore.setMinimumLogicalFontSize(p0);
    }
    @Override
    public int getMinimumLogicalFontSize() {
        return mCore.getMinimumLogicalFontSize();
    }
    @Override
    public void setDefaultFontSize(int p0) {
        mCore.setDefaultFontSize(p0);
    }
    @Override
    public int getDefaultFontSize() {
        return mCore.getDefaultFontSize();
    }
    @Override
    public void setDefaultFixedFontSize(int p0) {
        mCore.setDefaultFixedFontSize(p0);
    }
    @Override
    public int getDefaultFixedFontSize() {
        return mCore.getDefaultFixedFontSize();
    }
    @Override
    public void setLoadsImagesAutomatically(boolean p0) {
        mCore.setLoadsImagesAutomatically(p0);
    }
    @Override
    public boolean getLoadsImagesAutomatically() {
        return mCore.getLoadsImagesAutomatically();
    }
    @Override
    public void setBlockNetworkImage(boolean p0) {
        mCore.setBlockNetworkImage(p0);
    }
    @Override
    public boolean getBlockNetworkImage() {
        return mCore.getBlockNetworkImage();
    }
    @Override
    public void setBlockNetworkLoads(boolean p0) {
        mCore.setBlockNetworkLoads(p0);
    }
    @Override
    public boolean getBlockNetworkLoads() {
        return mCore.getBlockNetworkLoads();
    }
    @Override
    public void setJavaScriptEnabled(boolean p0) {
        mCore.setJavaScriptEnabled(p0);
    }
    @Override
    public void setAllowUniversalAccessFromFileURLs(boolean p0) {
        mCore.setAllowUniversalAccessFromFileURLs(p0);
    }
    @Override
    public void setAllowFileAccessFromFileURLs(boolean p0) {
        mCore.setAllowFileAccessFromFileURLs(p0);
    }
    @Override
    public void setPluginState(android.webkit.WebSettings.PluginState p0) {
        mCore.setPluginState(p0);
    }
    @Override
    public void setDatabasePath(java.lang.String p0) {
        mCore.setDatabasePath(p0);
    }
    @Override
    public void setGeolocationDatabasePath(java.lang.String p0) {
        mCore.setGeolocationDatabasePath(p0);
    }
    @Override
    public void setDatabaseEnabled(boolean p0) {
        mCore.setDatabaseEnabled(p0);
    }
    @Override
    public void setDomStorageEnabled(boolean p0) {
        mCore.setDomStorageEnabled(p0);
    }
    @Override
    public boolean getDomStorageEnabled() {
        return mCore.getDomStorageEnabled();
    }
    @Override
    public java.lang.String getDatabasePath() {
        return mCore.getDatabasePath();
    }
    @Override
    public boolean getDatabaseEnabled() {
        return mCore.getDatabaseEnabled();
    }
    @Override
    public void setGeolocationEnabled(boolean p0) {
        mCore.setGeolocationEnabled(p0);
    }
    @Override
    public boolean getJavaScriptEnabled() {
        return mCore.getJavaScriptEnabled();
    }
    @Override
    public boolean getAllowUniversalAccessFromFileURLs() {
        return mCore.getAllowUniversalAccessFromFileURLs();
    }
    @Override
    public boolean getAllowFileAccessFromFileURLs() {
        return mCore.getAllowFileAccessFromFileURLs();
    }
    @Override
    public android.webkit.WebSettings.PluginState getPluginState() {
        return mCore.getPluginState();
    }
    @Override
    public void setJavaScriptCanOpenWindowsAutomatically(boolean p0) {
        mCore.setJavaScriptCanOpenWindowsAutomatically(p0);
    }
    @Override
    public boolean getJavaScriptCanOpenWindowsAutomatically() {
        return mCore.getJavaScriptCanOpenWindowsAutomatically();
    }
    @Override
    public void setDefaultTextEncodingName(java.lang.String p0) {
        mCore.setDefaultTextEncodingName(p0);
    }
    @Override
    public java.lang.String getDefaultTextEncodingName() {
        return mCore.getDefaultTextEncodingName();
    }
    @Override
    public void setUserAgentString(java.lang.String p0) {
        mCore.setUserAgentString(p0);
    }
    @Override
    public java.lang.String getUserAgentString() {
        return mCore.getUserAgentString();
    }
    @Override
    public void setNeedInitialFocus(boolean p0) {
        mCore.setNeedInitialFocus(p0);
    }
    @Override
    public void setRenderPriority(android.webkit.WebSettings.RenderPriority p0) {
        mCore.setRenderPriority(p0);
    }
    @Override
    public void setCacheMode(int p0) {
        mCore.setCacheMode(p0);
    }
    @Override
    public int getCacheMode() {
        return mCore.getCacheMode();
    }
    @Override
    public void setMixedContentMode(int p0) {
        mCore.setMixedContentMode(p0);
    }
    @Override
    public int getMixedContentMode() {
        return mCore.getMixedContentMode();
    }
    @Override
    public void setOffscreenPreRaster(boolean p0) {
        mCore.setOffscreenPreRaster(p0);
    }
    @Override
    public boolean getOffscreenPreRaster() {
        return mCore.getOffscreenPreRaster();
    }
    @Override
    public void setSafeBrowsingEnabled(boolean p0) {
        mCore.setSafeBrowsingEnabled(p0);
    }
    @Override
    public boolean getSafeBrowsingEnabled() {
        return mCore.getSafeBrowsingEnabled();
    }
    @Override
    public void setDisabledActionModeMenuItems(int p0) {
        mCore.setDisabledActionModeMenuItems(p0);
    }
    @Override
    public int getDisabledActionModeMenuItems() {
        return mCore.getDisabledActionModeMenuItems();
    }
    public void setPluginsEnabled(boolean p0) {
        mCore.setPluginsEnabled(p0);
    }
    public boolean getPluginsEnabled() {
        return mCore.getPluginsEnabled();
    }
    public void setForceDark(int p0) {
        mCore.setForceDark(p0);
    }
    public int getForceDark() {
        return mCore.getForceDark();
    }
    public void setAlgorithmicDarkeningAllowed(boolean p0) {
        mCore.setAlgorithmicDarkeningAllowed(p0);
    }
    public boolean isAlgorithmicDarkeningAllowed() {
        return mCore.isAlgorithmicDarkeningAllowed();
    }
}
