package android.webkit;

public class JsDialogHelper {
    public static final int ALERT = 1;
    public static final int CONFIRM = 2;
    public static final int PROMPT = 3;
    public static final int UNLOAD = 4;
    public JsDialogHelper(JsPromptResult result, int type, String value, String message, String url) {}
    public boolean invokeCallback(WebChromeClient client, WebView view) { return false; }
    public void showDialog(android.content.Context context) {}
}
