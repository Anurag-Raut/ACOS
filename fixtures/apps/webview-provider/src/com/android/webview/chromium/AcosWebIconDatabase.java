package com.android.webview.chromium;

import android.webkit.WebIconDatabase;

/** Deprecated since API 18; `open` enables favicon downloads like Chromium's adapter. */
@SuppressWarnings("deprecation")
final class AcosWebIconDatabase extends WebIconDatabase {
    private static volatile boolean sOpen;

    static boolean isOpen() {
        return sOpen;
    }

    @Override
    public void open(String path) {
        if (!sOpen) {
            sOpen = true;
            WebViewChromiumCore.onIconDatabaseOpened();
        }
    }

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
