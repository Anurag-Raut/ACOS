package com.android.webview.chromium;

import android.content.Context;
import android.net.http.SslCertificate;
import android.os.Bundle;
import android.os.Message;
import android.util.Base64;
import android.util.Log;
import android.webkit.WebView;
import android.widget.OverScroller;
import java.io.ByteArrayInputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.OutputStreamWriter;
import java.io.Writer;
import java.nio.charset.StandardCharsets;
import java.security.cert.CertificateFactory;
import java.security.cert.X509Certificate;
import org.json.JSONArray;
import org.json.JSONObject;

/** The WebView calls that Android answers from the page itself: find, hit test, scroll, archive. */
@SuppressWarnings("deprecation")
final class AcosPageTools {
    /**
     * `(query, step) => [active, count]`. A query starts a new search; null moves
     * the active match by `step`. A match lies inside one text node.
     */
    private static final String FIND = "((query, step) => {"
            + "const key = '__acos_find';"
            + "if (query !== null) {"
            + "  const ranges = [], wanted = query.toLowerCase();"
            + "  const walker = document.createTreeWalker(document.body || document, NodeFilter.SHOW_TEXT, {"
            + "    acceptNode: (n) => { const p = n.parentElement;"
            + "      return p && !/^(SCRIPT|STYLE|NOSCRIPT|TEMPLATE)$/.test(p.tagName)"
            + "        && p.checkVisibility({visibilityProperty: true})"
            + "        ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_REJECT; }});"
            + "  while (wanted && walker.nextNode()) {"
            + "    const node = walker.currentNode, text = node.data.toLowerCase();"
            + "    if (text.length !== node.data.length) continue;"
            + "    for (let i = text.indexOf(wanted); i >= 0; i = text.indexOf(wanted, i + wanted.length)) {"
            + "      const range = document.createRange();"
            + "      range.setStart(node, i); range.setEnd(node, i + wanted.length); ranges.push(range);"
            + "    }"
            + "  }"
            + "  Object.defineProperty(window, key, {configurable: true, value: {ranges, active: 0}});"
            + "}"
            + "const state = window[key];"
            + "CSS.highlights.delete('acos-find'); CSS.highlights.delete('acos-find-active');"
            + "if (!state || !state.ranges.length) return [0, 0];"
            + "const count = state.ranges.length;"
            + "state.active = (state.active + step + count) % count;"
            + "if (!document.adoptedStyleSheets.some((s) => s.acosFind)) {"
            + "  const sheet = new CSSStyleSheet(); sheet.acosFind = true;"
            + "  sheet.replaceSync('::highlight(acos-find){background:#ff0;color:#000}"
            + "::highlight(acos-find-active){background:#ff9632;color:#000}');"
            + "  document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];"
            + "}"
            + "CSS.highlights.set('acos-find', new Highlight(...state.ranges));"
            + "const active = new Highlight(state.ranges[state.active]); active.priority = 1;"
            + "CSS.highlights.set('acos-find-active', active);"
            + "state.ranges[state.active].startContainer.parentElement.scrollIntoView({block: 'nearest'});"
            + "return [state.active, count];"
            + "})";

    private static final String CLEAR_FIND = "(() => { delete window.__acos_find;"
            + "CSS.highlights.delete('acos-find'); CSS.highlights.delete('acos-find-active'); })()";

    private static final String HIT = "((x, y) => {"
            + "const active = document.activeElement;"
            + "const interactive = active && (active.isContentEditable"
            + " || active.matches('a[href],img,textarea,input,[contenteditable]'));"
            + "const e = interactive ? active : document.elementFromPoint(x, y);"
            + "if (!e) return {};"
            + "const link = e.closest('a[href]'), image = e.closest('img');"
            + "const field = e.closest('textarea,input,[contenteditable]');"
            + "const typed = field && (field.isContentEditable || field.tagName === 'TEXTAREA'"
            + " || !/^(button|submit|reset|checkbox|radio|range|file|color|image|hidden)$/.test(field.type));"
            + "return {link: link ? link.href : null, title: link ? link.textContent.trim() : null,"
            + " image: image ? image.currentSrc || image.src : null, editable: !!typed}; })";

    private final WebViewChromiumCore mCore;
    private WebView.FindListener mFindListener;
    private SslCertificate mCertificate;
    private String mCertificateOrigin;

    AcosPageTools(WebViewChromiumCore core) {
        mCore = core;
    }

    void setFindListener(WebView.FindListener listener) {
        mFindListener = listener;
    }

    void findAll(String text) {
        find(JSONObject.quote(text == null ? "" : text), 0);
    }

    void findNext(boolean forward) {
        find("null", forward ? 1 : -1);
    }

    private void find(String query, int step) {
        mCore.evaluateJavascript(FIND + "(" + query + "," + step + ")", value -> {
            WebView.FindListener listener = mFindListener;
            if (listener == null) {
                return;
            }
            try {
                JSONArray found = new JSONArray(value);
                listener.onFindResultReceived(found.getInt(0), found.getInt(1), true);
            } catch (Exception e) {
                Log.w(WebViewChromiumCore.TAG, "find in page failed: " + value);
                listener.onFindResultReceived(0, 0, true);
            }
        });
    }

    void clearMatches() {
        mCore.evaluateJavascript(CLEAR_FIND, null);
    }

    /** The page content under the last touch. */
    private JSONObject hit() {
        String value = mCore.evaluateNow(HIT + "(" + mCore.touchCssX() + "," + mCore.touchCssY() + ")");
        try {
            return new JSONObject(value);
        } catch (Exception e) {
            return new JSONObject();
        }
    }

    WebView.HitTestResult hitTestResult() {
        WebView.HitTestResult result = new WebView.HitTestResult();
        JSONObject hit = hit();
        String link = hit.isNull("link") ? null : hit.optString("link", null);
        String image = hit.isNull("image") ? null : hit.optString("image", null);
        if (link != null) {
            if (link.startsWith("tel:")) {
                result.setType(WebView.HitTestResult.PHONE_TYPE);
                result.setExtra(link.substring("tel:".length()));
            } else if (link.startsWith("mailto:")) {
                result.setType(WebView.HitTestResult.EMAIL_TYPE);
                result.setExtra(link.substring("mailto:".length()));
            } else if (link.startsWith("geo:0,0?q=")) {
                result.setType(WebView.HitTestResult.GEO_TYPE);
                result.setExtra(android.net.Uri.decode(link.substring("geo:0,0?q=".length())));
            } else if (image != null) {
                result.setType(WebView.HitTestResult.SRC_IMAGE_ANCHOR_TYPE);
                result.setExtra(image);
            } else {
                result.setType(WebView.HitTestResult.SRC_ANCHOR_TYPE);
                result.setExtra(link);
            }
        } else if (image != null) {
            result.setType(WebView.HitTestResult.IMAGE_TYPE);
            result.setExtra(image);
        } else if (hit.optBoolean("editable", false)) {
            result.setType(WebView.HitTestResult.EDIT_TEXT_TYPE);
        }
        return result;
    }

    void requestFocusNodeHref(Message message) {
        if (message == null) {
            return;
        }
        JSONObject hit = hit();
        Bundle data = message.getData();
        data.putString("url", hit.isNull("link") ? null : hit.optString("link", null));
        data.putString("title", hit.isNull("title") ? null : hit.optString("title", null));
        data.putString("src", hit.isNull("image") ? null : hit.optString("image", null));
        message.setData(data);
        message.sendToTarget();
    }

    void requestImageRef(Message message) {
        if (message == null) {
            return;
        }
        JSONObject hit = hit();
        Bundle data = message.getData();
        data.putString("url", hit.isNull("image") ? null : hit.optString("image", null));
        message.setData(data);
        message.sendToTarget();
    }

    void documentHasImages(Message message) {
        mCore.evaluateJavascript("document.images.length > 0", value -> {
            message.arg1 = "true".equals(value) ? 1 : 0;
            message.sendToTarget();
        });
    }

    /** `pageUp` / `pageDown`: one screen, or to the end. Answers whether the page moved. */
    boolean page(int direction, boolean toEnd) {
        return "true".equals(mCore.evaluateNow("((dir, end) => {"
                + "const page = document.scrollingElement; if (!page) return false;"
                + "const max = page.scrollHeight - innerHeight, from = page.scrollTop;"
                + "const to = Math.max(0, Math.min(max, end ? (dir > 0 ? max : 0)"
                + " : from + dir * Math.max(innerHeight - 24, innerHeight / 2)));"
                + "if (Math.abs(to - from) < 1) return false;"
                + "scrollTo(scrollX, to); return true; })(" + direction + "," + toEnd + ")"));
    }

    void flingScroll(Context context, int velocityX, int velocityY) {
        OverScroller scroller = new OverScroller(context);
        scroller.fling(0, 0, velocityX, velocityY,
                Integer.MIN_VALUE, Integer.MAX_VALUE, Integer.MIN_VALUE, Integer.MAX_VALUE);
        float unit = mCore.density() * mCore.pageScale();
        mCore.evaluateJavascript("window.scrollBy(" + scroller.getFinalX() / unit
                + "," + scroller.getFinalY() / unit + ")", value -> mCore.refreshScrollMetrics());
    }

    /** The certificate of an https page, or null, as Android answers for other pages. */
    SslCertificate certificate(String url) {
        if (url == null || !url.startsWith("https://")) {
            return null;
        }
        SslCertificate loopback = mCore.cachedCertificate(url);
        if (loopback != null) {
            return loopback;
        }
        int end = url.indexOf('/', "https://".length());
        String origin = end < 0 ? url : url.substring(0, end);
        if (origin.equals(mCertificateOrigin)) {
            return mCertificate;
        }
        try {
            JSONArray chain = mCore.request(
                    "view.certificate", new JSONObject().put("origin", origin)).optJSONArray("chain");
            if (chain == null || chain.length() == 0) {
                return null;
            }
            byte[] der = Base64.decode(chain.getString(0), Base64.DEFAULT);
            mCertificate = new SslCertificate((X509Certificate) CertificateFactory
                    .getInstance("X.509").generateCertificate(new ByteArrayInputStream(der)));
            mCertificateOrigin = origin;
            return mCertificate;
        } catch (Exception e) {
            Log.w(WebViewChromiumCore.TAG, "view.certificate failed: " + e);
            return null;
        }
    }

    /** Write the page as MHTML. Answers the file path, or null after a failure. */
    String saveArchive(String basename, boolean autoname, String url) {
        try {
            File file = new File(basename);
            if (autoname) {
                String name = "";
                if (url != null && !url.regionMatches(true, 0, "data:", 0, 5)
                        && !url.regionMatches(true, 0, "about:", 0, 6)
                        && !url.regionMatches(true, 0, "chrome:", 0, 7)) {
                    String path = url.replaceAll("[?#].*$", "");
                    int scheme = path.indexOf("://");
                    if (scheme >= 0) {
                        path = path.substring(scheme + 3);
                        int slash = path.indexOf('/');
                        path = slash < 0 ? "" : path.substring(slash + 1);
                    }
                    int slash = path.lastIndexOf('/');
                    name = slash >= 0 ? path.substring(slash + 1) : path;
                    name = name.replaceAll("[^A-Za-z0-9.-]+", "_")
                            .replaceAll("^_+|_+$", "");
                }
                if (name.isEmpty()) {
                    name = "index";
                }
                File folder = file;
                file = new File(folder, name + ".mht");
                for (int i = 1; file.exists() && i < 1000; i++) {
                    file = new File(folder, name + "-" + i + ".mht");
                }
            }
            String data = mCore.request("view.archive", new JSONObject()).getString("data");
            try (Writer out = new OutputStreamWriter(
                    new FileOutputStream(file), StandardCharsets.UTF_8)) {
                out.write(data);
            }
            return file.getAbsolutePath();
        } catch (Exception e) {
            Log.w(WebViewChromiumCore.TAG, "saveWebArchive failed: " + e);
            return null;
        }
    }
}
