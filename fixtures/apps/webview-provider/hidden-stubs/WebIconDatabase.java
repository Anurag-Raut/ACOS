package android.webkit;

public abstract class WebIconDatabase {
    public interface IconListener { void onReceivedIcon(String url, android.graphics.Bitmap icon); }
    public abstract void open(String path);
    public abstract void close();
    public abstract void removeAllIcons();
    public abstract void requestIconForPageUrl(String url, IconListener listener);
    public abstract void bulkRequestIconForPageUrl(android.content.ContentResolver resolver, String where, IconListener listener);
    public abstract void retainIconForPageUrl(String url);
    public abstract void releaseIconForPageUrl(String url);
}
