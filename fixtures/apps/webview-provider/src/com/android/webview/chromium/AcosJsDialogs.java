package com.android.webview.chromium;

import android.webkit.JsDialogHelper;
import android.webkit.JsPromptResult;
import android.webkit.WebChromeClient;
import android.webkit.WebView;
import org.json.JSONObject;

/** Page dialogs: the app's `WebChromeClient` answers, or Android's own dialog asks the user. */
final class AcosJsDialogs {
    private AcosJsDialogs() {}

    /** Runs on the UI thread. The page waits until {@code core} sends an answer. */
    static void show(WebViewChromiumCore core, JSONObject event) {
        JsPromptResult result = new JsPromptResult(done -> core.answerDialog(
                done.getResult(), ((JsPromptResult) done).getStringResult()));
        WebView view = core.webView();
        WebChromeClient client = core.chromeClient();
        if (view == null || client == null) {
            result.cancel();
            return;
        }
        JsDialogHelper dialog = new JsDialogHelper(
                result,
                typeOf(event.optString("kind", "alert")),
                event.optString("defaultPrompt", ""),
                event.optString("message", ""),
                event.optString("url", ""));
        if (!dialog.invokeCallback(client, view)) {
            dialog.showDialog(view.getContext());
        }
    }

    private static int typeOf(String kind) {
        switch (kind) {
            case "confirm":
                return JsDialogHelper.CONFIRM;
            case "prompt":
                return JsDialogHelper.PROMPT;
            case "beforeunload":
                return JsDialogHelper.UNLOAD;
            default:
                return JsDialogHelper.ALERT;
        }
    }
}
