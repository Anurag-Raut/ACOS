package com.android.webview.chromium;

import android.webkit.WebIconDatabase;

/** Deprecated since API 18; Android's own provider does nothing here either. */
@SuppressWarnings("deprecation")
final class AcosWebIconDatabase extends WebIconDatabase {
    @Override
    public void open(String path) {}

    @Override
    public void close() {}

    @Override
    public void removeAllIcons() {}

    @Override
    public void requestIconForPageUrl(String url, IconListener listener) {}

    @Override
    public void bulkRequestIconForPageUrl(
            android.content.ContentResolver resolver, String where, IconListener listener) {}

    @Override
    public void retainIconForPageUrl(String url) {}

    @Override
    public void releaseIconForPageUrl(String url) {}
}
