package com.android.webview.chromium;

import android.content.ContentResolver;
import android.content.Context;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.provider.OpenableColumns;
import android.util.Base64;
import android.util.Log;
import android.webkit.MimeTypeMap;
import android.webkit.ValueCallback;
import android.webkit.WebChromeClient;
import android.webkit.WebView;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.InputStream;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;
import java.util.concurrent.atomic.AtomicBoolean;
import org.json.JSONArray;
import org.json.JSONObject;

/** Dispatches `<input type=file>` requests to `WebChromeClient.onShowFileChooser`. */
final class AcosFileChooser {
    private AcosFileChooser() {}

    /** Runs on the UI thread. Hands the app's chosen URIs back to the broker asynchronously. */
    static void show(WebViewChromiumCore core, JSONObject event) {
        String requestId = event.optString("requestId", "");
        if (requestId.isEmpty()) {
            return;
        }
        int mode = "multiple".equals(event.optString("mode", "single"))
                ? WebChromeClient.FileChooserParams.MODE_OPEN_MULTIPLE
                : WebChromeClient.FileChooserParams.MODE_OPEN;
        JSONArray rawAccept = event.optJSONArray("accept");
        String[] acceptTypes;
        if (rawAccept == null) {
            acceptTypes = new String[0];
        } else {
            acceptTypes = new String[rawAccept.length()];
            for (int i = 0; i < rawAccept.length(); i++) {
                acceptTypes[i] = rawAccept.optString(i, "");
            }
        }
        boolean capture = event.optBoolean("capture", false);
        String title = event.isNull("title") ? null : event.optString("title", null);
        String filenameHint = event.isNull("filenameHint") ? null : event.optString("filenameHint", null);

        WebView view = core.webView();
        WebChromeClient client = core.chromeClient();
        if (view == null || client == null) {
            core.answerFileChooser(requestId, null);
            return;
        }
        Params params = new Params(mode, acceptTypes, capture, title, filenameHint);
        AtomicBoolean replied = new AtomicBoolean(false);
        ValueCallback<Uri[]> callback = uris -> {
            if (!replied.compareAndSet(false, true)) {
                throw new IllegalStateException("showFileChooser result was already called");
            }
            core.answerFileChooser(requestId, uris);
        };
        boolean handled = client.onShowFileChooser(view, callback, params);
        if (!handled && replied.compareAndSet(false, true)) {
            core.answerFileChooser(requestId, null);
        }
    }

    /** Reads the selected `content://` and `file://` URIs on a background thread. */
    static JSONArray encodeUris(Context context, Uri[] uris) {
        JSONArray out = new JSONArray();
        if (uris == null || uris.length == 0 || context == null) {
            return out;
        }
        ContentResolver resolver = context.getContentResolver();
        for (Uri uri : uris) {
            if (uri == null) {
                continue;
            }
            try {
                JSONObject item = readUri(resolver, uri);
                if (item != null) {
                    out.put(item);
                }
            } catch (Exception e) {
                Log.w(WebViewChromiumCore.TAG, "fileChooser: unreadable uri " + uri + ": " + e);
            }
        }
        return out;
    }

    private static JSONObject readUri(ContentResolver resolver, Uri uri) throws Exception {
        String scheme = uri.getScheme();
        if ("content".equalsIgnoreCase(scheme)) {
            String name = queryDisplayName(resolver, uri);
            if (name == null || name.isEmpty()) {
                name = uri.getLastPathSegment();
            }
            if (name == null || name.isEmpty()) {
                name = "file";
            }
            String mime = resolver.getType(uri);
            if (mime == null || mime.isEmpty()) {
                mime = mimeFromName(name);
            }
            byte[] bytes;
            try (InputStream in = resolver.openInputStream(uri)) {
                if (in == null) {
                    return null;
                }
                bytes = readAll(in);
            }
            return new JSONObject()
                    .put("name", name)
                    .put("mime", mime == null ? "" : mime)
                    .put("dataB64", Base64.encodeToString(bytes, Base64.NO_WRAP));
        }
        if ("file".equalsIgnoreCase(scheme)) {
            String path = uri.getPath();
            if (path == null || path.isEmpty()) {
                return null;
            }
            File file = new File(path);
            String name = file.getName();
            if (name.isEmpty()) {
                name = "file";
            }
            String mime = mimeFromName(name);
            byte[] bytes;
            try (InputStream in = new FileInputStream(file)) {
                bytes = readAll(in);
            }
            return new JSONObject()
                    .put("name", name)
                    .put("mime", mime == null ? "" : mime)
                    .put("dataB64", Base64.encodeToString(bytes, Base64.NO_WRAP));
        }
        return null;
    }

    private static String queryDisplayName(ContentResolver resolver, Uri uri) {
        try (Cursor cursor = resolver.query(
                uri, new String[] {OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (cursor != null && cursor.moveToFirst()) {
                int idx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME);
                if (idx >= 0) {
                    return cursor.getString(idx);
                }
            }
        } catch (Exception ignored) {
            return null;
        }
        return null;
    }

    private static String mimeFromName(String name) {
        int dot = name.lastIndexOf('.');
        if (dot <= 0 || dot + 1 >= name.length()) {
            return "";
        }
        String ext = name.substring(dot + 1).toLowerCase(Locale.US);
        String mime = mimeFromExtension(ext);
        return mime == null ? "" : mime;
    }

    private static String mimeFromExtension(String ext) {
        String mime = MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext);
        if (mime != null && !mime.isEmpty()) {
            return mime;
        }
        switch (ext) {
            case "json":
                return "application/json";
            case "svg":
                return "image/svg+xml";
            case "webp":
                return "image/webp";
            case "csv":
                return "text/csv";
            case "md":
                return "text/markdown";
            case "wasm":
                return "application/wasm";
            default:
                return null;
        }
    }

    private static byte[] readAll(InputStream in) throws Exception {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        byte[] buf = new byte[8192];
        int n;
        while ((n = in.read(buf)) >= 0) {
            if (n > 0) {
                out.write(buf, 0, n);
            }
        }
        return out.toByteArray();
    }

    private static final class Params extends WebChromeClient.FileChooserParams {
        private final int mMode;
        private final String[] mAcceptTypes;
        private final boolean mCapture;
        private final String mTitle;
        private final String mFilenameHint;

        Params(int mode, String[] acceptTypes, boolean capture, String title, String filenameHint) {
            mMode = mode;
            mAcceptTypes = acceptTypes;
            mCapture = capture;
            mTitle = title;
            mFilenameHint = filenameHint;
        }

        @Override
        public int getMode() {
            return mMode;
        }

        @Override
        public String[] getAcceptTypes() {
            return mAcceptTypes.clone();
        }

        @Override
        public boolean isCaptureEnabled() {
            return mCapture;
        }

        @Override
        public CharSequence getTitle() {
            return mTitle;
        }

        @Override
        public String getFilenameHint() {
            return mFilenameHint;
        }

        @Override
        public Intent createIntent() {
            Intent intent = new Intent(Intent.ACTION_GET_CONTENT);
            intent.addCategory(Intent.CATEGORY_OPENABLE);
            if (mMode == MODE_OPEN_MULTIPLE) {
                intent.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true);
            }
            List<String> mimes = new ArrayList<>();
            for (String raw : mAcceptTypes) {
                if (raw == null) {
                    continue;
                }
                String trimmed = raw.trim();
                if (trimmed.isEmpty()) {
                    continue;
                }
                if (trimmed.startsWith(".")) {
                    String resolved = mimeFromExtension(trimmed.substring(1).toLowerCase(Locale.US));
                    if (resolved != null && !resolved.isEmpty()) {
                        mimes.add(resolved);
                    }
                } else if (trimmed.contains("/")) {
                    mimes.add(trimmed);
                }
            }
            if (mimes.size() == 1) {
                intent.setType(mimes.get(0));
            } else {
                intent.setType("*/*");
                if (mimes.size() > 1) {
                    intent.putExtra(Intent.EXTRA_MIME_TYPES, mimes.toArray(new String[0]));
                }
            }
            return intent;
        }
    }
}
