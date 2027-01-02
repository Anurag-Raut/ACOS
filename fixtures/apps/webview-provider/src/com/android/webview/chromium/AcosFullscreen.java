package com.android.webview.chromium;

import android.content.Context;
import android.graphics.Canvas;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.view.accessibility.AccessibilityNodeProvider;
import android.webkit.WebChromeClient;
import android.webkit.WebView;
import java.lang.reflect.Method;

/** Bridges HTML fullscreen (`element.requestFullscreen`) to `WebChromeClient.onShowCustomView` / `onHideCustomView`. */
final class AcosFullscreen {
    private final WebViewChromiumCore mCore;
    private boolean mActive;
    private View mCustomView;

    AcosFullscreen(WebViewChromiumCore core) {
        mCore = core;
    }

    static boolean isSupported(WebChromeClient client) {
        if (client == null) {
            return false;
        }
        try {
            Method m = client.getClass().getMethod(
                    "onShowCustomView", View.class, WebChromeClient.CustomViewCallback.class);
            return m.getDeclaringClass() != WebChromeClient.class;
        } catch (NoSuchMethodException e) {
            return false;
        }
    }

    boolean isActive() {
        return mActive;
    }

    View customView() {
        return mCustomView;
    }

    /** Runs on the UI thread when `fullscreen.enter` arrives. */
    void onEnter() {
        if (mActive) {
            return;
        }
        WebChromeClient client = mCore.chromeClient();
        WebView webView = mCore.webView();
        if (webView == null || !isSupported(client)) {
            mCore.exitFullscreen();
            return;
        }
        mActive = true;
        mCustomView = new FullscreenView(webView.getContext());
        WebChromeClient.CustomViewCallback callback = () -> mCore.runOnUi(() -> {
            if (!mActive) {
                return;
            }
            mCore.exitFullscreen();
            hide();
        });
        client.onShowCustomView(mCustomView, callback);
    }

    /** Runs on the UI thread when `fullscreen.exit` arrives, or on navigation/teardown. */
    void hide() {
        if (!mActive) {
            return;
        }
        mActive = false;
        mCustomView = null;
        WebChromeClient client = mCore.chromeClient();
        if (client != null) {
            client.onHideCustomView();
        }
    }

    private final class FullscreenView extends View {
        FullscreenView(Context context) {
            super(context);
            setFocusable(true);
            setFocusableInTouchMode(true);
        }

        @Override
        protected void onDraw(Canvas canvas) {
            mCore.drawFullscreenFrame(canvas, getWidth(), getHeight());
        }

        @Override
        public boolean onTouchEvent(MotionEvent event) {
            return mCore.onTouchEvent(event);
        }

        @Override
        public boolean dispatchKeyEvent(KeyEvent event) {
            return mCore.dispatchKeyEvent(event) || super.dispatchKeyEvent(event);
        }

        @Override
        public AccessibilityNodeProvider getAccessibilityNodeProvider() {
            return mCore.getAccessibilityNodeProvider();
        }
    }
}
