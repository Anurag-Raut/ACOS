package android.webkit;

public class JsPromptResult extends JsResult {
    public JsPromptResult(ResultReceiver receiver) { super(receiver); }
    public void confirm(String result) {}
    public String getStringResult() { return null; }
}
