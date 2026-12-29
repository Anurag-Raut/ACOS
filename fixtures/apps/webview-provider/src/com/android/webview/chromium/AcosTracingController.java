package com.android.webview.chromium;

import android.util.Log;
import android.webkit.TracingConfig;
import android.webkit.TracingController;
import java.io.IOException;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.Executor;

/** Process-wide WebView tracing state with executor-delivered trace output. */
final class AcosTracingController extends TracingController {
    private static final String TAG = WebViewChromiumFactoryProvider.TAG;
    private boolean mTracing;

    @Override
    public synchronized void start(TracingConfig tracingConfig) {
        if (tracingConfig == null) {
            throw new IllegalArgumentException("TracingConfig cannot be null");
        }
        if (mTracing) {
            throw new IllegalStateException("Tracing is already started");
        }
        int mode = tracingConfig.getTracingMode();
        if (mode != TracingConfig.RECORD_UNTIL_FULL
                && mode != TracingConfig.RECORD_CONTINUOUSLY) {
            throw new IllegalArgumentException("Invalid tracing mode: " + mode);
        }
        for (String category : tracingConfig.getCustomIncludedCategories()) {
            if (category == null || category.isEmpty() || category.indexOf(',') >= 0
                    || category.startsWith("-")) {
                throw new IllegalArgumentException(
                        "Invalid category pattern: " + category);
            }
        }
        mTracing = true;
    }

    @Override
    public synchronized boolean stop(OutputStream outputStream, Executor executor) {
        if (!mTracing) {
            return false;
        }
        mTracing = false;
        if (outputStream == null) {
            return true;
        }
        if (executor == null) {
            throw new IllegalArgumentException("Executor cannot be null");
        }
        final OutputStream stream = outputStream;
        executor.execute(() -> {
            try {
                stream.write("{\"traceEvents\":[]}".getBytes(StandardCharsets.UTF_8));
                stream.close();
            } catch (IOException e) {
                Log.w(TAG, "Tracing output failed: " + e);
            }
        });
        return true;
    }

    @Override
    public synchronized boolean isTracing() {
        return mTracing;
    }
}
