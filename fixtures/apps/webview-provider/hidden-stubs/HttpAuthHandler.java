package android.webkit;

public class HttpAuthHandler extends android.os.Handler {
    public HttpAuthHandler() {}
    public boolean useHttpAuthUsernamePassword() { return false; }
    public void cancel() {}
    public void proceed(String username, String password) {}
}
