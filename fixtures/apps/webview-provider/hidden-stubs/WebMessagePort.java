package android.webkit;

public abstract class WebMessagePort {
    public WebMessagePort() {}
    public abstract void postMessage(WebMessage message);
    public abstract void close();
    public abstract void setWebMessageCallback(WebMessageCallback callback);
    public abstract void setWebMessageCallback(WebMessageCallback callback, android.os.Handler handler);
    public static abstract class WebMessageCallback {
        public WebMessageCallback() {}
        public void onMessage(WebMessagePort port, WebMessage message) {}
    }
}
