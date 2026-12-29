package com.android.webview.chromium;

// WV2: the provider's real code. The generated `WebViewChromium` /
// `WebViewChromiumViewDelegate` / `WebViewChromiumScrollDelegate` /
// `WebSettingsChromium` classes only forward their framework-interface methods
// here, so the framework surface and the behaviour stay apart: the generator
// owns the interface contracts, this class owns what a WebView actually does.
//
// Everything the engine owns is a wire call (results/handoff/WVB/WIRE.md, §4):
// there is no in-process engine, no DevTools, no second process — the host
// broker owns Chromium and this class is a client of it.
//
// WV5a (wall 9): the framework's `new WebView(context)` reaches the provider
// through `View.<init>` -> `WebView.setOverScrollMode` ->
// `ViewDelegate.setOverScrollMode`, and then through the first measure, layout
// and draw. That walk is split by one rule:
//
//   * **guest-only state stays in the guest.** `overScrollMode`, the layer
//     type, the background colour, the scrollbar style, the layout params, the
//     scroll offsets and the `.getSettings()` object are the View's own state;
//     Chromium's `AwContents` keeps the same values in `AwContents` and never
//     sends them anywhere. Keeping them here is the same split, not a bypass.
//   * **anything the engine owns is a WIRE v1 request**: the viewport
//     (`view.create` on the first real measurement, `view.setViewport` on every
//     layout change), navigation (`view.loadUrl`), focus (`input.setFocus`),
//     frames (`render`, pulled once per invalidation from `onDraw`).
//   * **anything still unsupported throws** a structured
//     `UnsupportedOperationException` naming the method — never a silent no-op
//     that reports success. The gaps that would need a new wire message are
//     written up in results/handoff/WV5a/WIRE-ADDITIONS.md.

import android.content.Context;
import android.content.res.Configuration;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.Rect;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.Message;
import android.os.ParcelFileDescriptor;
import android.system.ErrnoException;
import android.system.Os;
import android.system.OsConstants;
import android.system.StructStat;
import android.text.Editable;
import android.util.Base64;
import android.util.Log;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityNodeProvider;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewGroup;
import android.webkit.DownloadListener;
import android.webkit.JavascriptInterface;
import android.webkit.ServiceWorkerClient;
import android.webkit.ValueCallback;
import android.webkit.WebChromeClient;
import android.webkit.WebMessage;
import android.webkit.WebMessagePort;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.webkit.WebViewRenderProcess;
import android.webkit.WebViewRenderProcessClient;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;

import java.io.BufferedInputStream;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileDescriptor;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.lang.reflect.InvocationHandler;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.net.URL;
import java.security.KeyStore;
import java.security.Principal;
import java.security.PrivateKey;
import java.security.cert.CertificateException;
import java.security.cert.X509Certificate;
import javax.net.ssl.KeyManager;
import javax.net.ssl.SSLContext;
import javax.net.ssl.SSLEngine;
import javax.net.ssl.SSLSocket;
import javax.net.ssl.TrustManager;
import javax.net.ssl.X509ExtendedKeyManager;
import javax.net.ssl.X509ExtendedTrustManager;
import java.nio.charset.StandardCharsets;
import java.lang.reflect.Method;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.WeakHashMap;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicLong;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/** The behaviour behind one framework `WebView` instance. */
public final class WebViewChromiumCore {
    static final String TAG = "ACOSWvProvider";

    private static final AtomicInteger NEXT_VIEW = new AtomicInteger();
    private static final AtomicInteger NEXT_LOCAL_CHANNEL = new AtomicInteger();
    private static final long DETACHED_LOAD_DELAY_MS = 250;
    private static final int MAX_INTERCEPT_BODY = 8 * 1024 * 1024;

    private final AcosWebViewTransport.Transport mTransport;
    /** The framework's provider seam (`WebView.PrivateAccess`), as AwContents. */
    private volatile WebView.PrivateAccess mWebViewPrivate;
    private final int mView = NEXT_VIEW.incrementAndGet();
    private final Handler mUi = new Handler(Looper.getMainLooper());
    private final Paint mPaint = new Paint(Paint.FILTER_BITMAP_FLAG);
    private final Paint mBackgroundPaint = new Paint();
    private final java.util.concurrent.atomic.AtomicInteger mFrameDraws =
            new java.util.concurrent.atomic.AtomicInteger();
    private final java.util.concurrent.atomic.AtomicInteger mFrameDrawLogs =
            new java.util.concurrent.atomic.AtomicInteger();
    private final Map<String, JavascriptInterfaceBridge> mInterfaces = new ConcurrentHashMap<>();
    private final Map<String, JavascriptInterfaceBridge> mRemovedInterfaces =
            new ConcurrentHashMap<>();
    private final Map<String, MessagePort> mPorts = new ConcurrentHashMap<>();
    private final Map<String, Listener> mListeners = new ConcurrentHashMap<>();
    private final Map<Long, ScriptRecord> mScripts = new ConcurrentHashMap<>();
    private final AtomicLong mScriptSeq = new AtomicLong();

    private volatile WebView mWebView;
    private volatile WebViewClient mClient;
    private final WebViewClient mDefaultClient = new WebViewClient();
    private volatile boolean mInterceptAll;
    private volatile WebChromeClient mChromeClient;
    private volatile DownloadListener mDownloadListener;
    private final Map<String, String[]> mDownloadMeta = new ConcurrentHashMap<>();
    private volatile WebSettingsChromium mSettings;
    private volatile boolean mAllowFileAccess;
    private volatile boolean mAllowContentAccess = true;
    private volatile boolean mAllowFileAccessFromFileURLs;
    private volatile boolean mAllowUniversalAccessFromFileURLs;
    private volatile boolean mSupportMultipleWindows;
    private volatile boolean mJavaScriptCanOpenWindowsAutomatically;
    private volatile int mMixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW;
    private volatile boolean mMediaPlaybackRequiresUserGesture = true;
    private volatile int mMinimumFontSize = 8;
    private volatile int mMinimumLogicalFontSize = 8;
    private volatile String mDefaultTextEncodingName = "UTF-8";
    private volatile boolean mDefaultTextEncodingSet;
    private volatile WebSettings.LayoutAlgorithm mLayoutAlgorithm =
            WebSettings.LayoutAlgorithm.NARROW_COLUMNS;
    private volatile boolean mNeedInitialFocus = true;
    private volatile boolean mOffscreenPreRaster;
    private volatile Boolean mSafeBrowsingEnabled;
    private volatile Boolean mSafeBrowsingManifestDefault;
    private volatile int mDisabledActionModeMenuItems;
    private volatile WebSettings.PluginState mPluginState = WebSettings.PluginState.OFF;
    private volatile boolean mPluginsEnabled;
    private volatile boolean mHasInternetPermission = true;
    private volatile AcosServiceWorkerController mServiceWorkerController;
    private volatile boolean mServerCreated;
    private final java.util.Set<String> mLimitations =
            java.util.Collections.synchronizedSet(new java.util.HashSet<>());
    private volatile WebViewRenderProcessClient mRenderProcessClient;
    private volatile java.util.concurrent.Executor mRenderProcessExecutor;
    private final RenderProcess mRenderProcess = new RenderProcess();
    private volatile boolean mRendererStarted;
    private volatile boolean mRendererTerminated;
    private final AtomicInteger mBridgeInFlight = new AtomicInteger();
    private final AtomicBoolean mUnresponsiveReported = new AtomicBoolean();
    private final Runnable mUnresponsiveCheck = () -> {
        if (mBridgeInFlight.get() > 0
                && mUnresponsiveReported.compareAndSet(false, true)) {
            notifyRenderProcessClient(true);
        }
    };
    private final class RenderProcess extends WebViewRenderProcess {
        @Override
        public boolean terminate() {
            if (!mRendererStarted || mRendererTerminated) {
                return false;
            }
            mRendererTerminated = true;
            mRendererStarted = false;
            mUi.post(() -> {
                WebViewClient client = mClient;
                if (client != null && mWebView != null) {
                    client.onRenderProcessGone(mWebView, new RenderGoneDetail(false));
                }
            });
            return true;
        }
    }

    WebViewRenderProcess renderProcess() {
        return mRenderProcess;
    }

    void setRenderProcessClient(java.util.concurrent.Executor executor,
            WebViewRenderProcessClient client) {
        mRenderProcessExecutor = executor;
        mRenderProcessClient = client;
    }

    WebViewRenderProcessClient renderProcessClient() {
        return mRenderProcessClient;
    }

    private void notifyRenderProcessClient(final boolean unresponsive) {
        final WebViewRenderProcessClient client = mRenderProcessClient;
        final WebView view = mWebView;
        if (client == null || view == null) {
            return;
        }
        Runnable notify = () -> {
            if (unresponsive) {
                client.onRenderProcessUnresponsive(view, mRenderProcess);
            } else {
                client.onRenderProcessResponsive(view, mRenderProcess);
            }
        };
        java.util.concurrent.Executor executor = mRenderProcessExecutor;
        if (executor != null) {
            executor.execute(notify);
        } else {
            mUi.post(notify);
        }
    }
    private final List<JSONObject> mPendingLimitations = new ArrayList<>();
    private volatile Boolean mAcceptThirdPartyCookies;
    private volatile boolean mAlgorithmicDarkeningAllowed;
    private volatile int mForceDark = WebSettings.FORCE_DARK_AUTO;
    private volatile String mAdoptTargetId;
    private static volatile String sDefaultUserAgent;
    private volatile Bitmap mFrame;
    private volatile long mFrameSeq;
    private volatile int mWidth;
    private volatile int mHeight;
    private volatile float mDensity = 1f;
    private volatile String mUrl;
    private volatile String mTitle;
    private volatile boolean mCreated;
    private volatile int mProgress = 100;
    private volatile boolean mPageStarted;
    private volatile WebViewClient mPageStartedClient;
    /** What `getUrl()` says for the documents of `loadDataWithBaseURL`, by base URL. */
    private final Map<String, String> mHistoryUrls = new java.util.concurrent.ConcurrentHashMap<>();
    /** The document a `loadDataWithBaseURL` visit loaded, by its history URL. */
    private final Map<String, String[]> mSavedDocuments = new java.util.concurrent.ConcurrentHashMap<>();
    /** The same for a document without a base URL, which the engine shows as `data:`. */
    private volatile String mBlankHistoryUrl;
    /** The URL shown for a `loadDataWithBaseURL` document whose base URL is `data:`. */
    private volatile String mDataBaseShownUrl;
    /** Why this provider refused a request. The engine reports only a general failure. */
    private final Map<String, String> mRefusals = new java.util.concurrent.ConcurrentHashMap<>();
    private final Map<String, android.net.http.SslCertificate> mLoopbackCertificates =
            new java.util.concurrent.ConcurrentHashMap<>();
    private final java.util.Set<String> mAllowedSslHosts =
            java.util.Collections.synchronizedSet(new java.util.HashSet<>());
    private static final Map<String, ClientCertChoice> sClientCertChoices =
            new java.util.concurrent.ConcurrentHashMap<>();
    /** Calls made before the engine view exists, in invocation order. */
    private final java.util.ArrayDeque<Runnable> mPendingCalls = new java.util.ArrayDeque<>();
    private final AtomicInteger mLoadSeq = new AtomicInteger();
    /**
     * One ordered worker for every engine navigation/cache call. The single
     * thread keeps `clearCache` before later loads (real completion, not just
     * request queuing) and never blocks the UI thread, which must answer
     * `nav.shouldOverride` and intercept callbacks.
     */
    private static java.util.concurrent.ExecutorService newViewExecutor() {
        return java.util.concurrent.Executors.newSingleThreadExecutor(r -> {
            Thread thread = new Thread(r, "acos-webview-call");
            thread.setDaemon(true);
            return thread;
        });
    }

    private static java.util.concurrent.ExecutorService newJsExecutor() {
        return java.util.concurrent.Executors.newSingleThreadExecutor(r -> {
            Thread thread = new Thread(r, "acos-webview-js");
            thread.setDaemon(true);
            return thread;
        });
    }

    private final Object mExecutorLock = new Object();
    private long mViewExecutorGeneration;
    private volatile java.util.concurrent.ExecutorService mViewExecutor = newViewExecutor();
    private final Object mJsLock = new Object();
    private volatile java.util.concurrent.ExecutorService mJsExecutor = newJsExecutor();
    private volatile boolean mPaused;
    private volatile int mScrollX;
    private volatile int mScrollY;
    /** v1.1: the engine's own content size / scroll offset, in device pixels. */
    private volatile int mContentWidth;
    private volatile int mContentHeight;
    private volatile int mContentCssWidth;
    private volatile int mContentCssHeight;
    /** The page's own height, for a View that takes its height from the page. */
    private volatile int mPreferredCssHeight;
    private volatile float mPageScale = 1f;
    private volatile boolean mFitContent;
    private int mFitSteps;
    private static final int MAX_FIT_STEPS = 20;
    private final java.util.concurrent.atomic.AtomicBoolean mMetricsInFlight =
            new java.util.concurrent.atomic.AtomicBoolean();
    private volatile boolean mDestroyed;
    private volatile boolean mResourceEvents;
    private volatile boolean mHttpAuthEnabled;
    private volatile boolean mSslErrorEnabled;
    private volatile Bitmap mFavicon;
    private final Map<String, Bitmap> mFavicons = new ConcurrentHashMap<>();
    private volatile String mTouchIconUrl;
    private volatile int mInitialScale;
    private volatile float mTouchX;
    private volatile float mTouchY;
    private float mTouchDownX;
    private float mTouchDownY;
    private volatile WebView.PictureListener mPictureListener;
    /** Callbacks that wait for a frame drawn after they were registered. */
    private final ArrayList<Runnable> mVisualCallbacks = new ArrayList<>();
    /** History that `restoreState` brought back, around the engine's own entries. */
    private List<String[]> mRestoredBack = Collections.emptyList();
    private List<String[]> mRestoredForward = Collections.emptyList();
    /** The restored page while the engine has not loaded its entry yet. */
    private String[] mRestoredCurrent;
    private volatile boolean mHistoryJump;
    private final AcosPageTools mTools = new AcosPageTools(this);
    private final AcosGeolocation mGeolocation = new AcosGeolocation(this);
    private final AcosPermissions mPermissions = new AcosPermissions(this);
    private final AcosFullscreen mFullscreen = new AcosFullscreen(this);
    /** Keys and wheel moves, in order. A key can open a page dialog that waits for the UI thread. */
    private static final java.util.concurrent.ExecutorService sInput =
            java.util.concurrent.Executors.newSingleThreadExecutor(r -> {
                Thread thread = new Thread(r, "acos-webview-input");
                thread.setDaemon(true);
                return thread;
            });
    private static final java.util.concurrent.ExecutorService sTimers =
            java.util.concurrent.Executors.newSingleThreadExecutor(r -> {
                Thread thread = new Thread(r, "acos-webview-timers");
                thread.setDaemon(true);
                return thread;
            });
    private static volatile boolean sClearStorage;
    private final Runnable mLongPress = () -> {
        WebView view = mWebView;
        if (view != null && mCreated) {
            view.performLongClick();
        }
    };
    private volatile int mEngineScrollX;
    private volatile int mEngineScrollY;
    private volatile boolean mEngineScrollSync;
    private volatile boolean mHasEngineMetrics;
    private volatile boolean mNetworkAvailable = true;
    private volatile boolean mAttached = true;
    /** The layout-confirmed size, i.e. what `view.setViewport` last reported. */
    private volatile int mLayoutWidth;
    private volatile int mLayoutHeight;
    /** The measured size, i.e. what `view.create` was opened with. */
    private volatile int mMeasuredWidth;
    private volatile int mMeasuredHeight;

    // -- guest-only View state (Chromium keeps the same values in AwContents) --
    private volatile int mOverScrollMode = View.OVER_SCROLL_IF_CONTENT_SCROLLS;
    private volatile int mLayerType = View.LAYER_TYPE_NONE;
    private volatile Paint mLayerPaint;
    // A WebView paints white before its first page frame, like Android's.
    private volatile int mBackgroundColor = 0xFFFFFFFF;
    {
        // `Paint`'s default colour is opaque black, so the field's white default
        // has to be pushed into the paint: without this the View painted a black
        // rectangle over everything it drew (the "black WebView region" bug).
        mBackgroundPaint.setColor(mBackgroundColor);
    }
    private volatile int mScrollBarStyle;
    private volatile ViewGroup.LayoutParams mLayoutParams;
    private volatile int mVisibility = View.VISIBLE;
    private volatile int mWindowVisibility = View.VISIBLE;
    // v1.1: the page's focused editable field (view.focusChanged).
    private final VisibilityDispatcher mVisibilityUpdates;
    private volatile boolean mTextEditorFocused;
    private volatile String mFocusedFieldType = "";
    // v1.1: the ax snapshot behind the AccessibilityNodeProvider. One snapshot
    // serves a whole tree traversal; any engine invalidation drops it.
    private final Object mAxLock = new Object();
    private JSONObject mAxSnapshot;
    private boolean mAxStale = true;
    private boolean mAxInFlight;
    /** Set by an input: the next tree read must fetch the post-input tree. */
    private boolean mAxForceSync;
    /** WVFAIR: read sequence, so a *later* read always wins the snapshot.
     * A bounded read can be abandoned by the UI thread (the page is too slow)
     * and finish after a later one; without the sequence the older answer
     * overwrites the newer tree and a node the step just observed disappears. */
    private long mAxReadSeq;
    private long mAxSnapshotSeq;
    private AxProvider mAxProvider;

    private volatile boolean mHasWindowFocus;
    private volatile boolean mViewFocused;
    private final Object mFocusLock = new Object();
    private Boolean mFocusSent;

    // -- frame pull state (coalesced, `render` per invalidation) -------------
    private final Object mFrameLock = new Object();
    // Start clean: the first `render` is asked for by the engine's first
    // invalidation (navigation.finished/input), when the page has content. A
    // pull before the first navigation produces no compositor frame at all.
    private boolean mFrameDirty;
    private boolean mFrameInFlight;
    /** An invalidation arrived while the one allowed `render` was in flight. */
    private volatile boolean mFrameDirtyDuringFlight;
    private int mFrameRequests;
    private int mFrameRetries;
    private long mPumpStart;
    private int mPumpFrames;
    private int mPumpStable;
    private static final int PUMP_MAX_FRAMES = 40;
    private static final int PUMP_MAX_STABLE = 2;
    private static final long PUMP_MAX_MS = 600;
    private final AtomicInteger mDraws = new AtomicInteger();

    // -- settings -----------------------------------------------------------
    private volatile boolean mJavascriptEnabled;
    private volatile String mUserAgent;
    private volatile boolean mPrivateBrowsing;
    private volatile int mCacheMode = -1;
    private volatile boolean mLastMainRequestWasPost;
    private volatile String mLastPostUrl;
    private volatile String mLastPostData;
    private volatile JSONObject mLastPostHeaders;
    private static final int MSG_FORM_DONT_RESEND = 1;
    private static final int MSG_FORM_RESEND = 2;
    private static final class RenderGoneDetail extends android.webkit.RenderProcessGoneDetail {
        private final boolean mCrashed;

        RenderGoneDetail(boolean crashed) {
            mCrashed = crashed;
        }

        @Override
        public boolean didCrash() {
            return mCrashed;
        }

        @Override
        public int rendererPriorityAtExit() {
            return WebView.RENDERER_PRIORITY_IMPORTANT;
        }
    }

    private static final class LoopbackCacheEntry {
        int status;
        String reason;
        String mime;
        String encoding;
        JSONObject headers;
        byte[] body;
        long expiresAtMillis;
    }
    private final Map<String, LoopbackCacheEntry> mLoopbackCache =
            new LinkedHashMap<String, LoopbackCacheEntry>(16, 0.75f, true) {
                @Override
                protected boolean removeEldestEntry(
                        Map.Entry<String, LoopbackCacheEntry> eldest) {
                    return size() > 128;
                }
            };
    private volatile boolean mLoadsImages = true;
    private volatile boolean mBlockNetworkImage;
    // WV8: the two viewport switches. Android's defaults are `false`: the layout
    // viewport is the View's width in CSS px and `<meta viewport>` is ignored
    // until the app asks for the wide arm.
    private volatile boolean mUseWideViewPort;
    private volatile boolean mLoadWithOverviewMode;
    private volatile boolean mBlockNetworkLoads;
    private volatile boolean mDomStorageEnabled;
    private volatile boolean mDomStorageSet;
    private volatile boolean mSupportZoom = true;
    private volatile boolean mBuiltInZoomControls;
    private volatile boolean mDisplayZoomControls = true;
    private volatile int mTextZoom = 100;
    private volatile String mStandardFontFamily;
    private volatile String mFixedFontFamily;
    private volatile String mSansSerifFontFamily;
    private volatile String mSerifFontFamily;
    private volatile String mCursiveFontFamily;
    private volatile String mFantasyFontFamily;
    private volatile Integer mDefaultFontSize;
    private volatile Integer mDefaultFixedFontSize;

    /**
     * One transport per session, one core per View: events and host requests
     * carry a `view` id (`WIRE.md` §5), so a single router dispatches them to
     * the core that owns that id. Installing the handler per core would leave
     * only the last WebView receiving every event (measured with two WebViews:
     * page A's load callbacks arrived on B).
     */
    private static final Map<Integer, WebViewChromiumCore> sCores = new ConcurrentHashMap<>();
    private static final Map<WebView, WebViewChromiumCore> sByWebView =
            Collections.synchronizedMap(new WeakHashMap<WebView, WebViewChromiumCore>());

    static WebViewChromiumCore forWebView(WebView view) {
        return view == null ? null : sByWebView.get(view);
    }

    static void clearClientCertChoices() {
        sClientCertChoices.clear();
    }

    static void onIconDatabaseOpened() {
        for (WebViewChromiumCore core : sCores.values()) {
            core.sendIconDownloads(AcosWebIconDatabase.isOpen());
        }
    }

    static String defaultUserAgent(AcosWebViewTransport.Transport transport) {
        String cached = sDefaultUserAgent;
        if (cached != null) {
            return cached;
        }
        JSONObject info = transport == null ? null : transport.engineInfo();
        String engineUa = info == null ? null : info.optString("userAgent", null);
        if (engineUa == null || engineUa.isEmpty()) {
            throw new IllegalStateException(
                    "ACOS WebView provider: engine user agent unavailable");
        }
        String chrome = "157.0.0.0";
        int chromeAt = engineUa.indexOf("Chrome/");
        if (chromeAt >= 0) {
            int end = chromeAt + "Chrome/".length();
            while (end < engineUa.length()
                    && (Character.isDigit(engineUa.charAt(end)) || engineUa.charAt(end) == '.')) {
                end++;
            }
            if (end > chromeAt + "Chrome/".length()) {
                chrome = engineUa.substring(chromeAt + "Chrome/".length(), end);
            }
        }
        String model = android.os.Build.MODEL;
        String buildId = android.os.Build.ID;
        StringBuilder ua = new StringBuilder("Mozilla/5.0 (Linux; Android ")
                .append(android.os.Build.VERSION.RELEASE).append(';');
        if (model != null && !model.isEmpty()) {
            ua.append(' ').append(model);
        }
        if (buildId != null && !buildId.isEmpty()) {
            ua.append(" Build/").append(buildId);
        }
        ua.append("; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/")
                .append(chrome).append(" Mobile Safari/537.36");
        sDefaultUserAgent = ua.toString();
        return sDefaultUserAgent;
    }

    private static final class ClientCertChoice {
        final PrivateKey key;
        final X509Certificate[] chain;
        final boolean cachedCancel;

        ClientCertChoice(PrivateKey key, X509Certificate[] chain, boolean cachedCancel) {
            this.key = key;
            this.chain = chain;
            this.cachedCancel = cachedCancel;
        }
    }

    static String originKey(String url) {
        try {
            URL parsed = new URL(url);
            int port = parsed.getPort();
            if (port < 0) {
                port = parsed.getDefaultPort();
            }
            return parsed.getProtocol() + "://" + parsed.getHost() + ":" + port;
        } catch (Exception e) {
            return null;
        }
    }

    android.net.http.SslCertificate cachedCertificate(String url) {
        String key = originKey(url);
        return key == null ? null : mLoopbackCertificates.get(key);
    }

    private static final class Router implements AcosWebViewTransport.EventHandler {
        @Override
        public void onEvent(JSONObject event) {
            WebViewChromiumCore core = sCores.get(event.optInt("view", -1));
            if (core != null) {
                core.mEvents.onEvent(event);
            }
        }

        @Override
        public JSONObject onRequest(String op, JSONObject params)
                throws AcosWebViewTransport.TransportException {
            WebViewChromiumCore core = sCores.get(params.optInt("view", -1));
            if (core == null) {
                throw new AcosWebViewTransport.TransportException(
                        "NO_VIEW", "no WebView registered for " + params.optInt("view", -1));
            }
            return core.mEvents.onRequest(op, params);
        }
    }

    private final Events mEvents = new Events();

    public WebViewChromiumCore(AcosWebViewTransport.Transport transport) {
        mTransport = transport;
        mVisibilityUpdates = new VisibilityDispatcher((visible, windowVisible) -> {
            try {
                JSONObject params = visibilityParams(visible, windowVisible);
                mTransport.call("view.setVisibility", params);
                Log.i(TAG, "view.setVisibility view=" + mView + " visible="
                        + visible + " windowVisible=" + windowVisible);
            } catch (Exception e) {
                Log.w(TAG, "view.setVisibility failed: " + e);
            }
        });
        sCores.put(mView, this);
        transport.setEventHandler(new Router());
    }

    /** `WebViewFactoryProvider.createWebView(WebView, PrivateAccess)`. */
    void attach(WebView webView, WebView.PrivateAccess privateAccess) {
        if (webView != null && webView.getContext() != null
                && webView.getContext().isDeviceProtectedStorage()) {
            throw new IllegalArgumentException(
                    "WebView cannot be created with a device-protected storage context");
        }
        mWebView = webView;
        mWebViewPrivate = privateAccess;
        if (webView != null) {
            sByWebView.put(webView, this);
        }
        // `WebView` is a `ViewGroup`, so `ViewGroup`'s default `WILL_NOT_DRAW`
        // would skip `onDraw` entirely and the page frame would never be
        // painted. Chromium's provider draws in `onDraw` for the same reason.
        webView.setWillNotDraw(false);
        mHasInternetPermission =
                webView.getContext().checkPermission(
                        android.Manifest.permission.INTERNET,
                        android.os.Process.myPid(),
                        android.os.Process.myUid())
                        == android.content.pm.PackageManager.PERMISSION_GRANTED;
        if (!mHasInternetPermission) {
            mBlockNetworkLoads = true;
        }
        mDensity = webView.getResources().getDisplayMetrics().density;
        mWidth = webView.getWidth();
        mHeight = webView.getHeight();
        if (mWidth > 0) {
            ensureCreated();
        }
    }

    WebView webView() {
        return mWebView;
    }

    void setWebViewClient(WebViewClient client) {
        mClient = client;
        boolean resources = overrides(client, "onLoadResource", WebView.class, String.class)
                || overrides(client, "onReceivedHttpError", WebView.class,
                        WebResourceRequest.class, WebResourceResponse.class)
                || overrides(client, "onReceivedError", WebView.class,
                        WebResourceRequest.class, android.webkit.WebResourceError.class);
        if (resources != mResourceEvents) {
            mResourceEvents = resources;
            if (mCreated) {
                sendResourceEvents(resources);
            }
        }
        boolean httpAuth = overrides(client, "onReceivedHttpAuthRequest",
                WebView.class, android.webkit.HttpAuthHandler.class, String.class, String.class);
        if (httpAuth != mHttpAuthEnabled) {
            mHttpAuthEnabled = httpAuth;
            if (mCreated) {
                sendHttpAuthEnabled(httpAuth);
            }
        }
        boolean sslError = overrides(client, "onReceivedSslError",
                WebView.class, android.webkit.SslErrorHandler.class, android.net.http.SslError.class);
        if (sslError != mSslErrorEnabled) {
            mSslErrorEnabled = sslError;
            if (mCreated) {
                sendSslErrorEnabled(sslError);
            }
        }
        boolean intercept = overrides(client, "shouldInterceptRequest",
                        WebView.class, WebResourceRequest.class)
                || overrides(client, "shouldInterceptRequest", WebView.class, String.class);
        if (intercept == mInterceptAll) {
            return;
        }
        mInterceptAll = intercept;
        if (mCreated) {
            sendInterceptAll(intercept);
        }
    }

    private static boolean overrides(WebViewClient client, String method, Class<?>... types) {
        if (client == null) {
            return false;
        }
        try {
            return client.getClass().getMethod(method, types).getDeclaringClass()
                    != WebViewClient.class;
        } catch (NoSuchMethodException e) {
            return false;
        }
    }

    private void sendResourceEvents(boolean enabled) {
        try {
            request("view.setResourceEvents", params().put("enabled", enabled));
        } catch (Exception e) {
            throw failure("view.setResourceEvents", e);
        }
    }

    private void sendInterceptAll(boolean enabled) {
        JSONObject params = params();
        try {
            params.put("view", mView);
            params.put("enabled", enabled);
            mTransport.call("view.setInterceptAll", params);
            Log.i(TAG, "view.setInterceptAll view=" + mView + " enabled=" + enabled);
        } catch (Exception e) {
            throw failure("view.setInterceptAll", e);
        }
    }

    WebViewClient client() {
        return mClient;
    }

    WebViewClient visibleClient() {
        WebViewClient client = mClient;
        return client != null ? client : mDefaultClient;
    }

    Handler uiHandler() {
        return mUi;
    }

    boolean httpAuthEnabled() {
        return mHttpAuthEnabled;
    }

    void setWebChromeClient(WebChromeClient client) {
        mChromeClient = client;
        if (mCreated) {
            boolean supported = AcosFullscreen.isSupported(client);
            inBackground("view.setFullscreenSupported", () -> sendFullscreenSupported(supported));
        }
    }

    private void sendFullscreenSupported(boolean supported) {
        try {
            request("view.setFullscreenSupported", params().put("supported", supported));
        } catch (Exception e) {
            Log.w(TAG, "view.setFullscreenSupported failed: " + e);
        }
    }

    private void sendHttpAuthEnabled(boolean enabled) {
        try {
            request("view.setHttpAuthEnabled", params().put("enabled", enabled));
        } catch (Exception e) {
            Log.w(TAG, "view.setHttpAuthEnabled failed: " + e);
        }
    }

    private void sendSslErrorEnabled(boolean enabled) {
        try {
            request("view.setSslErrorEnabled", params().put("enabled", enabled));
        } catch (Exception e) {
            Log.w(TAG, "view.setSslErrorEnabled failed: " + e);
        }
    }

    private void sendIconDownloads(boolean enabled) {
        if (!mCreated) {
            return;
        }
        try {
            request("view.setIconDownloads", params().put("enabled", enabled));
        } catch (Exception e) {
            Log.w(TAG, "view.setIconDownloads failed: " + e);
        }
    }

    void clearSslPreferences() {
        mAllowedSslHosts.clear();
        if (!mCreated) {
            return;
        }
        try {
            request("view.clearSslPreferences", params());
        } catch (Exception e) {
            Log.w(TAG, "view.clearSslPreferences failed: " + e);
        }
    }

    void answerSslError(long eventId, String action) {
        inBackground("view.answerSslError", () -> request("view.answerSslError", params()
                .put("eventId", eventId)
                .put("action", action)));
    }

    void answerHttpAuth(String requestId, String action, String username, String password) {
        inBackground("view.answerHttpAuth", () -> {
            JSONObject body = params()
                    .put("requestId", requestId)
                    .put("action", action);
            if ("proceed".equals(action)) {
                body.put("username", username == null ? "" : username);
                body.put("password", password == null ? "" : password);
            }
            request("view.answerHttpAuth", body);
        });
    }

    void exitFullscreen() {
        inBackground("view.exitFullscreen", () -> request("view.exitFullscreen", params()));
    }

    void setDownloadListener(DownloadListener listener) {
        mDownloadListener = listener;
    }

    WebChromeClient chromeClient() {
        return mChromeClient;
    }

    /** `WebViewProvider.getSettings`: one `WebSettings` per WebView. */
    WebSettings settings() {
        WebSettingsChromium settings = mSettings;
        if (settings == null) {
            synchronized (this) {
                if (mSettings == null) {
                    mSettings = new WebSettingsChromium(this);
                }
                settings = mSettings;
            }
        }
        return settings;
    }

    /**
     * `WebViewProvider.init(Map, boolean)`: the framework hands the JS
     * interfaces from the hidden constructor over before any other provider
     * call. Private browsing has no wire message (`WIRE-ADDITIONS.md` §3), so
     * asking for it is an honest refusal instead of a shared-cache WebView that
     * silently is not private.
     */
    void init(Map<String, Object> javaScriptInterfaces, boolean privateBrowsing) {
        if (privateBrowsing) {
            throw new UnsupportedOperationException(
                    "ACOS WebView provider: unsupported feature privateBrowsing "
                            + "(WebViewProvider.init(Ljava/util/Map;Z)V with privateBrowsing=true; "
                            + "WIRE v1 has no per-view profile, see results/handoff/WV5a/WIRE-ADDITIONS.md)");
        }
        mPrivateBrowsing = false;
        // `WebView` is a `ViewGroup`, and `ViewGroup`'s constructor sets
        // `WILL_NOT_DRAW`, which makes `View.draw` skip `onDraw` — the page frame
        // would never be painted and `onDraw` would never ask for one. This is
        // the last provider call of the framework constructor (`ensureProviderCreated`
        // -> `init`), i.e. after `ViewGroup`'s constructor has run, so the flag
        // is cleared here for good. Chromium's provider does the same in `init`.
        WebView view = mWebView;
        if (view != null) {
            view.setWillNotDraw(false);
            // The engine paints its own scrollbars; the guest has none to offer
            // (`WIRE-ADDITIONS.md` §4 — WIRE v1 has no content size).
            view.setVerticalScrollBarEnabled(false);
            view.setHorizontalScrollBarEnabled(false);
        }
        if (javaScriptInterfaces != null) {
            for (Map.Entry<String, Object> entry : javaScriptInterfaces.entrySet()) {
                addJavascriptInterface(entry.getValue(), entry.getKey());
            }
        }
    }

    // -- guest-only View state ----------------------------------------------

    /**
     * `ViewDelegate.setOverScrollMode`: the overscroll glow is the View's, not
     * the page's. Chromium keeps `AwContents.mOverScrollMode` for the same
     * reason; there is no engine op and none is needed.
     */
    void setOverScrollMode(int mode) {
        mOverScrollMode = mode;
    }

    int overScrollMode() {
        return mOverScrollMode;
    }

    /** `ViewDelegate.setLayerType`: which layer the *guest* Canvas renders into. */
    void setLayerType(int layerType, Paint paint) {
        mLayerType = layerType;
        mLayerPaint = paint;
    }

    int layerType() {
        return mLayerType;
    }

    Paint layerPaint() {
        return mLayerPaint;
    }

    void setBackgroundColor(int color) {
        mBackgroundColor = color;
        mBackgroundPaint.setColor(color);
        invalidate();
    }

    int backgroundColor() {
        return mBackgroundColor;
    }

    void setScrollBarStyle(int style) {
        mScrollBarStyle = style;
    }

    int scrollBarStyle() {
        return mScrollBarStyle;
    }

    /**
     * `ViewDelegate.setLayoutParams`. `WebView.setLayoutParams` is a **pure
     * delegate** in this image (the image dex has no `super` call, the same as
     * `setFrame`), so the View-side bookkeeping that `View.setLayoutParams`
     * normally performs — storing `mLayoutParams`, resolving margins and
     * requesting a layout — never happens unless the provider does it. Without
     * it a parent reads `getLayoutParams() == null` and dies in
     * `LinearLayout.measureVertical` (measured: `LOOPER_THREW`,
     * `NPE ... LinearLayout$LayoutParams.weight on a null object reference`).
     *
     * <p>The provider is the View's own setter here, so it must run the super
     * implementation itself. `WebView.PrivateAccess.super_setLayoutParams` is
     * the seam AOSP gives providers for exactly this — Chromium's
     * `WebViewChromium` calls it through `mWebViewPrivate`, no reflection.
     */
    void setLayoutParams(ViewGroup.LayoutParams params) {
        mLayoutParams = params;
        WebView view = mWebView;
        if (view == null) {
            return;
        }
        WebView.PrivateAccess access = mWebViewPrivate;
        if (access == null) {
            // Never silent: a WebView whose parent cannot see its layout params
            // is broken, and the app must hear about it.
            throw new IllegalStateException(
                    "ACOS WebView provider: no WebView.PrivateAccess for setLayoutParams");
        }
        access.super_setLayoutParams(params);
        view.requestLayout();
    }

    ViewGroup.LayoutParams layoutParams() {
        return mLayoutParams;
    }

    /**
     * Ask the View for a draw. An app may override these View methods and read
     * the WebView in them, so they run on the UI thread only.
     */
    private void invalidate() {
        mUi.post(() -> {
            WebView view = mWebView;
            if (view != null) {
                view.invalidate();
                view.postInvalidateOnAnimation();
            }
            View custom = mFullscreen.customView();
            if (custom != null) {
                custom.invalidate();
                custom.postInvalidateOnAnimation();
            }
        });
    }

    // -- view lifecycle -----------------------------------------------------

    private void putWindowSettings(JSONObject settings) throws org.json.JSONException {
        settings.put("supportMultipleWindows", Boolean.TRUE);
        settings.put("javaScriptCanOpenWindowsAutomatically",
                Boolean.valueOf(mJavaScriptCanOpenWindowsAutomatically));
    }

    private JSONObject pendingSettings() {
        JSONObject settings = params();
        try {
            putWindowSettings(settings);
            settings.put("mixedContentMode", Integer.valueOf(mMixedContentMode));
            settings.put("allowFileAccess", Boolean.valueOf(mAllowFileAccess));
            settings.put("allowContentAccess", Boolean.valueOf(mAllowContentAccess));
            settings.put("allowFileAccessFromFileURLs", Boolean.valueOf(mAllowFileAccessFromFileURLs));
            settings.put("allowUniversalAccessFromFileURLs", Boolean.valueOf(mAllowUniversalAccessFromFileURLs));
            settings.put("useWideViewPort", Boolean.valueOf(mUseWideViewPort));
            settings.put("loadWithOverviewMode", Boolean.valueOf(mLoadWithOverviewMode));
            settings.put("acceptThirdPartyCookies", Boolean.valueOf(acceptThirdPartyCookies()));
            settings.put("mediaPlaybackRequiresUserGesture", Boolean.valueOf(mMediaPlaybackRequiresUserGesture));
            settings.put("minimumFontSize", Integer.valueOf(mMinimumFontSize));
            settings.put("minimumLogicalFontSize", Integer.valueOf(mMinimumLogicalFontSize));
            if (mDefaultTextEncodingSet) {
                settings.put("defaultTextEncodingName", mDefaultTextEncodingName);
            }
            settings.put("layoutAlgorithm", Integer.valueOf(mLayoutAlgorithm.ordinal()));
            settings.put("needInitialFocus", Boolean.valueOf(mNeedInitialFocus));
            settings.put("offscreenPreRaster", Boolean.valueOf(mOffscreenPreRaster));
            settings.put("safeBrowsingEnabled", Boolean.valueOf(getSafeBrowsingEnabled()));
            settings.put("disabledActionModeMenuItems", Integer.valueOf(mDisabledActionModeMenuItems));
            settings.put("cacheMode", Integer.valueOf(mCacheMode));
            settings.put("loadsImagesAutomatically", Boolean.valueOf(mLoadsImages));
            settings.put("blockNetworkImage", Boolean.valueOf(mBlockNetworkImage));
            settings.put("blockNetworkLoads", Boolean.valueOf(mBlockNetworkLoads));
            settings.put("domStorageEnabled", Boolean.valueOf(mDomStorageEnabled));
            settings.put("supportZoom", Boolean.valueOf(mSupportZoom));
            settings.put("builtInZoomControls", Boolean.valueOf(mBuiltInZoomControls));
            settings.put("displayZoomControls", Boolean.valueOf(mDisplayZoomControls));
            settings.put("textZoom", Integer.valueOf(mTextZoom));
            settings.put("prefersColorSchemeDark",
                    Boolean.valueOf(!contextIsLightTheme()));
            settings.put("algorithmicDarkeningAllowed",
                    Boolean.valueOf(mAlgorithmicDarkeningAllowed));
            settings.put("forceDark", Integer.valueOf(mForceDark));
            if (mStandardFontFamily != null) {
                settings.put("standardFontFamily", mStandardFontFamily);
            }
            if (mFixedFontFamily != null) {
                settings.put("fixedFontFamily", mFixedFontFamily);
            }
            if (mSansSerifFontFamily != null) {
                settings.put("sansSerifFontFamily", mSansSerifFontFamily);
            }
            if (mSerifFontFamily != null) {
                settings.put("serifFontFamily", mSerifFontFamily);
            }
            if (mCursiveFontFamily != null) {
                settings.put("cursiveFontFamily", mCursiveFontFamily);
            }
            if (mFantasyFontFamily != null) {
                settings.put("fantasyFontFamily", mFantasyFontFamily);
            }
            if (mDefaultFontSize != null) {
                settings.put("defaultFontSize", mDefaultFontSize);
            }
            if (mDefaultFixedFontSize != null) {
                settings.put("defaultFixedFontSize", mDefaultFixedFontSize);
            }
        } catch (Exception e) {
            throw failure("view.create", e);
        }
        return settings;
    }

    private static boolean isWebViewScheme(String scheme) {
        switch (scheme.toLowerCase(java.util.Locale.ROOT)) {
            case "http":
            case "https":
            case "file":
            case "content":
            case "data":
            case "about":
            case "blob":
                return true;
            default:
                return false;
        }
    }

    private static boolean isCancelledAdoption(Exception e) {
        return e instanceof AcosWebViewTransport.TransportException
                && "NO_VIEW".equals(((AcosWebViewTransport.TransportException) e).code);
    }

    private static boolean isNavigationAborted(Exception e) {
        return e instanceof AcosWebViewTransport.TransportException
                && "NAVIGATION_ABORTED".equals(((AcosWebViewTransport.TransportException) e).code);
    }

    private void queuePendingCall(Runnable call) {
        synchronized (mPendingCalls) {
            mPendingCalls.addLast(call);
        }
        // A WebView that is never laid out still loads its page on Android.
        mUi.postDelayed(() -> {
            if (!mCreated && !mDestroyed) {
                mWidth = Math.max(mWidth, (int) Math.ceil(mDensity));
                ensureCreated();
            }
        }, DETACHED_LOAD_DELAY_MS);
    }

    private void runPendingCalls() {
        while (true) {
            Runnable next;
            synchronized (mPendingCalls) {
                next = mPendingCalls.pollFirst();
            }
            if (next == null) {
                return;
            }
            next.run();
        }
    }

    private void resetCancelledAdoption() {
        mCreated = false;
        mServerCreated = false;
        mAdoptTargetId = null;
        mFrame = null;
        mFrameSeq++;
        mFrameDirty = false;
        mFrameInFlight = false;
        mFrameDirtyDuringFlight = false;
        mUrl = null;
        mTitle = null;
        mProgress = 100;
        mHasEngineMetrics = false;
        mContentWidth = 0;
        mContentHeight = 0;
        mContentCssWidth = 0;
        mContentCssHeight = 0;
        mPreferredCssHeight = 0;
        mEngineScrollX = 0;
        mEngineScrollY = 0;
        mLayoutWidth = 0;
        mLayoutHeight = 0;
        mLoadSeq.incrementAndGet();
        invalidateAxSnapshot();
        resetViewExecutor();
        Log.i(TAG, "view.create cancelled adoption view=" + mView);
    }

    private void ensureCreated() {
        if (mCreated || mDestroyed || mWidth <= 0) {
            return;
        }
        mCreated = true;
        boolean adopted = mAdoptTargetId != null;
        JSONObject params = params();
        sCores.put(mView, this);
        boolean serverCreated = false;
        try {
            params.put("view", mView);
            params.put("width", mWidth);
            params.put("height", engineHeight(mHeight));
            params.put("density", (double) mDensity);
            params.put("javascriptEnabled", mJavascriptEnabled);
            params.put("loopbackIntercepts", Boolean.TRUE);
            params.put("userAgent", getUserAgentString());
            if (mResourceEvents) {
                params.put("resourceEvents", true);
            }
            if (mInterceptAll) {
                params.put("interceptAll", true);
            }
            if (mHttpAuthEnabled) {
                params.put("httpAuthEnabled", true);
            }
            if (mSslErrorEnabled) {
                params.put("sslErrorEnabled", true);
            }
            if (adopted) {
                params.put("targetId", mAdoptTargetId);
                mAdoptTargetId = null;
                params.put("settings", pendingSettings());
            }
            JSONObject interfaces = new JSONObject();
            for (Map.Entry<String, JavascriptInterfaceBridge> entry : mInterfaces.entrySet()) {
                interfaces.put(entry.getKey(), new JSONArray(entry.getValue().names()));
            }
            if (interfaces.length() > 0) {
                params.put("javascriptInterfaces", interfaces);
            }
            mTransport.call("view.create", params);
            serverCreated = true;
            mServerCreated = true;
            Log.i(TAG, "view.create view=" + mView + " " + mWidth + "x" + mHeight
                    + " density=" + mDensity + " js=" + mJavascriptEnabled);
            if (sClearStorage) {
                sClearStorage = false;
                request("view.clearStorage", params().put("origin", "*"));
            }
            if (AcosWebIconDatabase.isOpen()) {
                sendIconDownloads(true);
            }
            replayBridgeState();
            if (adopted) {
                sendVisibilityOrThrow();
                requestAxRefresh();
                flushLimitations();
                runPendingCalls();
                return;
            }
        } catch (Exception e) {
            if (adopted && isCancelledAdoption(e)) {
                if (serverCreated) {
                    try {
                        mTransport.call("view.destroy", params().put("view", mView));
                    } catch (Exception ignored) {
                    }
                }
                sCores.remove(mView, this);
                resetCancelledAdoption();
                return;
            }
            if (!serverCreated) {
                sCores.remove(mView, this);
            }
            throw failure("view.create", e);
        }
        // v1.1: the engine must know a View that was already hidden when its
        // view was created (`view.setVisibility`, WIRE.md §4.2).
        sendVisibility();
        applySettings(pendingSettings());
        flushLimitations();
        sendFullscreenSupported(AcosFullscreen.isSupported(mChromeClient));
        if (mHttpAuthEnabled) {
            sendHttpAuthEnabled(true);
        }
        if (mSslErrorEnabled) {
            sendSslErrorEnabled(true);
        }
        // Warm the accessibility cache off the UI thread.
        requestAxRefresh();
        runPendingCalls();
    }

    /**
     * `ViewDelegate.onMeasure`: the framework has told us the size the View will
     * have (`View.onMeasure` runs its own default measurement *before*
     * forwarding here, so `getMeasuredWidth/Height` are already correct). That
     * is the first moment a real geometry exists, so it is where the engine view
     * is created (`view.create`, `WIRE.md` §4.2).
     */
    void onMeasure(int widthMeasureSpec, int heightMeasureSpec) {
        int heightMode = View.MeasureSpec.getMode(heightMeasureSpec);
        int w = View.MeasureSpec.getMode(widthMeasureSpec) == View.MeasureSpec.UNSPECIFIED
                ? toPixels(mContentCssWidth)
                : View.MeasureSpec.getSize(widthMeasureSpec);
        int h = View.MeasureSpec.getSize(heightMeasureSpec);
        mFitContent = heightMode != View.MeasureSpec.EXACTLY;
        if (mFitContent) {
            int content = toPixels(mPreferredCssHeight);
            h = heightMode == View.MeasureSpec.AT_MOST ? Math.min(content, h) : content;
        }
        WebView.PrivateAccess access = mWebViewPrivate;
        if (access != null) {
            // The same seam AwContents uses: the provider decides the measured
            // dimension, not a guessed call into the View's own fields.
            access.setMeasuredDimension(w, h);
        }
        if (!mCreated && w > 0) {
            mWidth = w;
            mHeight = h;
            ensureCreated();
        }
    }

    /** CSS pixels of the page as pixels of the View. */
    private int toPixels(int css) {
        return (int) Math.ceil(css * mPageScale * mDensity);
    }

    /** The engine needs a viewport, also for a View that has no height yet. */
    private int engineHeight(int height) {
        return Math.max(height, (int) Math.ceil(mDensity));
    }

    /**
     * `ViewDelegate.setFrame`. `WebView.setFrame` is a full override (the
     * framework does not call `View.setFrame` for a WebView), so the provider
     * owns the frame bookkeeping via `WebView.PrivateAccess.super_setFrame`
     * (which also sets the View's bound flags so later invalidations are not
     * dropped), and the size change goes to the engine as `view.setViewport`
     * (`WIRE.md` §4.2).
     *
     * <p>Layout is authoritative: `view.create` was opened with the *measured*
     * size, and the layout size is then pushed as a real resize, so the engine
     * viewport is never a guess. A repeated layout at the same size sends
     * nothing.
     */
    boolean setFrame(int left, int top, int right, int bottom) {
        WebView view = mWebView;
        int w = right - left;
        int h = bottom - top;
        boolean changed = w != mWidth || h != mHeight;
        if (mWebViewPrivate != null) {
            mWebViewPrivate.super_setFrame(left, top, right, bottom);
        }
        mWidth = w;
        mHeight = h;
        if (w <= 0) {
            return changed;
        }
        if (!mCreated) {
            ensureCreated();
            return changed;
        }
        if (w != mLayoutWidth || h != mLayoutHeight) {
            mLayoutWidth = w;
            mLayoutHeight = h;
            sendViewport(w, h);
        }
        return changed;
    }

    /** `ViewDelegate.onSizeChanged` -> the guest's viewport (`WIRE.md` §4.2). */
    void onSizeChanged(int w, int h, int oldWidth, int oldHeight) {
        if (w <= 0) {
            return;
        }
        mWidth = w;
        mHeight = h;
        if (!mCreated) {
            ensureCreated();
            return;
        }
        if (w == mLayoutWidth && h == mLayoutHeight) {
            return;
        }
        mLayoutWidth = w;
        mLayoutHeight = h;
        sendViewport(w, h);
    }

    private void sendViewport(int w, int h) {
        inBackground("view.setViewport", () -> {
            JSONObject params = params();
            try {
                params.put("view", mView);
                params.put("width", w);
                params.put("height", engineHeight(h));
                params.put("density", (double) mDensity);
                mTransport.call("view.setViewport", params);
                Log.i(TAG, "view.setViewport view=" + mView + " " + w + "x" + h
                        + " density=" + mDensity);
                mFrameDirty = true;
                invalidate();
            } catch (Exception e) {
                Log.w(TAG, "view.setViewport failed: " + e);
            }
        });
    }

    /**
     * Retire the current ordered worker and install a fresh one. The generation
     * bump invalidates every task queued on the old worker before shutdownNow
     * drops its queue, so stale work cannot overlap a reused destination view.
     */
    private void resetViewExecutor() {
        java.util.concurrent.ExecutorService previous;
        synchronized (mExecutorLock) {
            mViewExecutorGeneration++;
            previous = mViewExecutor;
            mViewExecutor = newViewExecutor();
        }
        previous.shutdownNow();
        java.util.concurrent.ExecutorService oldJs;
        synchronized (mJsLock) {
            oldJs = mJsExecutor;
            mJsExecutor = newJsExecutor();
        }
        oldJs.shutdownNow();
        mVisibilityUpdates.reset();
    }

    /** Terminal shutdown: invalidate and close the worker without a replacement. */
    private void closeViewExecutor() {
        java.util.concurrent.ExecutorService previous;
        synchronized (mExecutorLock) {
            mViewExecutorGeneration++;
            previous = mViewExecutor;
        }
        previous.shutdownNow();
        java.util.concurrent.ExecutorService oldJs;
        synchronized (mJsLock) {
            oldJs = mJsExecutor;
        }
        oldJs.shutdownNow();
    }

    /**
     * Run a task on the ordered view worker unless the view is destroyed, the
     * worker is shut down, or the task belongs to a retired executor generation.
     * Late framework callbacks after destroy() must not crash the guest with
     * RejectedExecutionException, and stale queued work must not run against a
     * replacement view. The task receives its worker generation: a call already
     * in flight outlives the retirement, so its result must pass
     * {@link #isRetired} before it reaches the app.
     */
    private void runOnViewExecutor(java.util.function.LongConsumer task) {
        final long generation;
        final java.util.concurrent.ExecutorService executor;
        synchronized (mExecutorLock) {
            if (!mCreated) {
                Log.i(TAG, "view executor closed, dropping task view=" + mView);
                return;
            }
            if (mViewExecutor.isShutdown()) {
                Log.i(TAG, "view executor closed, dropping task view=" + mView);
                return;
            }
            generation = mViewExecutorGeneration;
            executor = mViewExecutor;
        }
        try {
            executor.execute(() -> {
                if (isRetired(generation)) {
                    Log.i(TAG, "view executor stale task dropped view=" + mView);
                    return;
                }
                task.accept(generation);
            });
        } catch (java.util.concurrent.RejectedExecutionException e) {
            Log.i(TAG, "view executor rejected task view=" + mView + ": " + e);
        }
    }

    /** Whether the view was destroyed or its worker replaced since `generation`. */
    private boolean isRetired(long generation) {
        synchronized (mExecutorLock) {
            return !mCreated || generation != mViewExecutorGeneration;
        }
    }

    void destroy() {
        mDestroyed = true;
        mServerCreated = false;
        mVisibilityUpdates.close();
        mUi.post(() -> {
            mGeolocation.reset(true);
            mPermissions.cancelAll();
            mFullscreen.hide();
        });
        retire();
    }

    private void retire() {
        mCreated = false;
        mUi.removeCallbacks(mLongPress);
        synchronized (mVisualCallbacks) {
            mVisualCallbacks.clear();
        }
        sCores.remove(mView);
        mFrame = null;
        mPorts.clear();
        mListeners.clear();
        mScripts.clear();
        synchronized (mPendingCalls) {
            mPendingCalls.clear();
        }
        closeViewExecutor();
        try {
            mTransport.call("view.destroy", params().put("view", mView));
        } catch (Exception e) {
            Log.w(TAG, "view.destroy failed: " + e);
        }
    }

    // -- visibility and focus (both engine state, both on the wire) ---------

    /**
     * `ViewDelegate.onVisibilityChanged`. The View's visibility is guest state;
     * what it *means* for the engine (renderer scheduling, `Page.setLifecycle
     * Events`) has no WIRE v1 message yet, so the guest only stops asking for
     * frames while it is not visible and the gap is written up in
     * `WIRE-ADDITIONS.md` §1 — nothing claims the engine was told.
     */
    void onVisibilityChanged(View changedView, int visibility) {
        mVisibility = visibility;
        if (visibility == View.VISIBLE) {
            mFrameDirty = true;
            invalidate();
        }
        sendVisibility();
    }

    void onWindowVisibilityChanged(int visibility) {
        mWindowVisibility = visibility;
        if (visibility == View.VISIBLE) {
            mFrameDirty = true;
            invalidate();
        }
        sendVisibility();
    }

    private JSONObject visibilityParams(boolean visible, boolean windowVisible)
            throws org.json.JSONException {
        JSONObject params = params();
        params.put("view", mView);
        params.put("visible", visible);
        params.put("windowVisible", windowVisible);
        return params;
    }

    /**
     * v1.1 `view.setVisibility`: reports the View's visibility to the broker
     * (WIRE.md §4.2); the engine records it without stopping rendering.
     */
    private void sendVisibility() {
        if (!mCreated) {
            return;
        }
        mVisibilityUpdates.update(mVisibility == View.VISIBLE, mWindowVisibility == View.VISIBLE);
    }

    private void sendVisibilityOrThrow() throws Exception {
        if (!mCreated) {
            return;
        }
        boolean visible = mVisibility == View.VISIBLE;
        boolean windowVisible = mWindowVisibility == View.VISIBLE;
        if (!mVisibilityUpdates.claim(visible, windowVisible)) {
            return;
        }
        JSONObject params = visibilityParams(visible, windowVisible);
        mTransport.call("view.setVisibility", params);
        Log.i(TAG, "view.setVisibility view=" + mView + " visible="
                + visible + " windowVisible=" + windowVisible);
    }

    /** The frame pull is pointless while the View cannot be seen. */
    private boolean renderable() {
        if (!mCreated) {
            return false;
        }
        if (mFullscreen.isActive()) {
            return true;
        }
        return mAttached && mVisibility == View.VISIBLE
                && mWindowVisibility == View.VISIBLE;
    }

    /**
     * `ViewDelegate.onWindowFocusChanged`: window focus is engine state — it is
     * what turns the page's `document.hasFocus()` on and starts the renderer's
     * focus scheduling — so it goes over the wire as `input.setFocus`
     * (`WIRE.md` §4.2), combined with the View's own focus.
     */
    void onWindowFocusChanged(boolean hasWindowFocus) {
        mHasWindowFocus = hasWindowFocus;
        sendFocus();
    }

    /** `ViewDelegate.onFocusChanged`: the same op, from the View's focus. */
    void onFocusChanged(boolean focused, int direction, Rect previouslyFocusedRect) {
        mViewFocused = focused;
        sendFocus();
    }

    /** `ViewDelegate.requestFocus`: the framework decides, and tells `onFocusChanged`. */
    boolean requestFocus(int direction, Rect previouslyFocusedRect) {
        WebView.PrivateAccess access = mWebViewPrivate;
        boolean took = access != null
                && access.super_requestFocus(direction, previouslyFocusedRect);
        if (took && mNeedInitialFocus && mCreated) {
            inBackground("input.setFocus", () -> request("input.setFocus",
                    params().put("focused", true).put("initialFocus", true)));
        }
        return took;
    }

    /** Off the UI thread: a busy page answers late, and the app must not wait for it. */
    private void sendFocus() {
        if (mCreated) {
            inBackground("input.setFocus", this::syncFocus);
        }
    }

    /** Give the page the focus that the View has now. Input for the page waits for it. */
    private void syncFocus() throws Exception {
        synchronized (mFocusLock) {
            boolean focused = mViewFocused && mHasWindowFocus;
            if (mFocusSent != null && mFocusSent == focused) {
                return;
            }
            request("input.setFocus", params().put("focused", focused));
            mFocusSent = focused;
            Log.i(TAG, "input.setFocus view=" + mView + " focused=" + focused);
        }
    }

    void attachToWindow() {
        mAttached = true;
        ensureCreated();
    }

    void detachFromWindow() {
        mAttached = false;
    }

    // -- navigation ---------------------------------------------------------

    /**
     * `WebView.loadUrl` is asynchronous on Android: the framework returns
     * immediately and the load happens in the engine. It must be asynchronous
     * here too, because a navigation makes the broker ask this provider
     * `nav.shouldOverride` on the transport thread, and that answer needs the
     * UI thread (`shouldOverrideUrlLoading`). Blocking the UI thread on
     * `view.loadUrl` would deadlock against that question (measured: the asset
     * page's load waited out both timeouts and no frame ever reached C1).
     */
    void loadUrl(String url) {
        loadUrl(url, null, null, false);
    }

    /**
     * {@code headers} and {@code post} belong to the page request only.
     * {@code replaceHistory} makes the page the engine's only history entry.
     */
    void loadUrl(String url, Map<String, String> headers, byte[] post, boolean replaceHistory) {
        if (url == null) {
            return;
        }
        if (url.regionMatches(true, 0, "javascript:", 0, "javascript:".length())) {
            evaluateJavascript(Uri.decode(url.substring("javascript:".length())), null);
            return;
        }
        if ("chrome://kill".equals(url) || "chrome://crash".equals(url)) {
            mUrl = url;
            final boolean crashed = "chrome://crash".equals(url);
            mUi.post(() -> {
                WebViewClient client = mClient;
                if (client != null && mWebView != null) {
                    client.onRenderProcessGone(mWebView, new RenderGoneDetail(crashed));
                }
            });
            return;
        }
        int schemeEnd = url.indexOf(':');
        if (schemeEnd > 0 && !isWebViewScheme(url.substring(0, schemeEnd))) {
            mUrl = url;
            mUi.post(() -> {
                if (!mCreated) {
                    ensureCreated();
                }
                mEvents.failed(url, "ERR_UNKNOWN_URL_SCHEME", false);
            });
            return;
        }
        if (!mCreated) {
            ensureCreated();
            if (!mCreated) {
                queuePendingCall(() -> loadUrl(url, headers, post, replaceHistory));
                mUrl = url;
                return;
            }
        }
        mUrl = url;
        mBlankHistoryUrl = null;
        mDataBaseShownUrl = null;
        mHistoryUrls.remove(documentUrl(url));
        mSavedDocuments.remove(url);
        JSONObject params = params();
        try {
            params.put("view", mView);
            params.put("url", url);
            if (headers != null && !headers.isEmpty()) {
                params.put("headers", new JSONObject(headers));
            }
            if (post != null) {
                params.put("postB64", Base64.encodeToString(post, Base64.NO_WRAP));
            }
            if (replaceHistory) {
                params.put("replaceHistory", true);
            }
        } catch (org.json.JSONException e) {
            throw failure("view.loadUrl", e);
        }
        if (!replaceHistory) {
            mRestoredForward = Collections.emptyList();
        }
        final int seq = mLoadSeq.incrementAndGet();
        Log.i(TAG, "view.loadUrl view=" + mView + " url=" + url);
        runOnViewExecutor(generation -> {
            if (seq != mLoadSeq.get()) {
                Log.i(TAG, "view.loadUrl superseded view=" + mView);
                return;
            }
            try {
                mTransport.call("view.loadUrl", params);
                Log.i(TAG, "view.loadUrl done view=" + mView);
            } catch (Exception e) {
                if (isRetired(generation)) {
                    Log.i(TAG, "view.loadUrl dropped with its view=" + mView + ": " + e);
                } else if (isNavigationAborted(e)) {
                    Log.i(TAG, "view.loadUrl aborted view=" + mView + ": " + e);
                } else {
                    Log.w(TAG, "view.loadUrl failed: " + e);
                    if (seq == mLoadSeq.get()) {
                        final String message = e.toString();
                        mUi.post(() -> {
                            if (!isRetired(generation)) {
                                mEvents.failed(url, message, false);
                            }
                        });
                    }
                }
            }
        });
    }

    /**
     * `WebView.clearCache(boolean)` (WebView.java:1436): forward both boolean
     * values to the scoped W1 `view.clearCache` operation. Calls made before
     * the engine view exists stay queued with pending loads in invocation
     * order. The ordered worker sends a later load only after the broker
     * replies that the clear really happened; failures are surfaced, never
     * reported as success.
     */
    void clearCache(final boolean includeDiskFiles) {
        synchronized (mLoopbackCache) {
            mLoopbackCache.clear();
        }
        if (!mCreated) {
            ensureCreated();
            if (!mCreated) {
                queuePendingCall(() -> clearCache(includeDiskFiles));
                return;
            }
        }
        JSONObject params = params();
        try {
            params.put("view", mView);
            params.put("includeDiskFiles", Boolean.valueOf(includeDiskFiles));
        } catch (org.json.JSONException e) {
            throw failure("view.clearCache", e);
        }
        runOnViewExecutor(generation -> {
            try {
                long started = System.nanoTime();
                JSONObject result = mTransport.call("view.clearCache", params).result();
                long latencyMs = (System.nanoTime() - started) / 1_000_000L;
                Object echoed = result == null ? null : result.opt("includeDiskFiles");
                if (result == null
                        || !result.optBoolean("cleared", false)
                        || result.optInt("view", -1) != mView
                        || !(echoed instanceof Boolean)
                        || ((Boolean) echoed).booleanValue() != includeDiskFiles) {
                    throw new IllegalStateException(
                            "view.clearCache returned an invalid result: " + result);
                }
                Log.i(TAG, "view.clearCache done view=" + mView
                        + " includeDiskFiles=" + includeDiskFiles);
                Log.i(TAG, "view.clearCache timing view=" + mView
                        + " includeDiskFiles=" + includeDiskFiles
                        + " latency_ms=" + latencyMs);
            } catch (Exception e) {
                if (isRetired(generation)) {
                    Log.i(TAG, "view.clearCache dropped with its view=" + mView + ": " + e);
                    return;
                }
                Log.w(TAG, "view.clearCache failed: " + e);
                final RuntimeException error = failure("view.clearCache", e);
                mUi.post(() -> {
                    if (isRetired(generation)) {
                        return;
                    }
                    throw error;
                });
            }
        });
    }

    void loadData(String data, String mime, String encoding) {
        if (!mCreated) {
            ensureCreated();
            if (!mCreated) {
                queuePendingCall(() -> loadData(data, mime, encoding));
                return;
            }
        }
        JSONObject params = params();
        try {
            mBlankHistoryUrl = null;
            mDataBaseShownUrl = null;
            boolean base64 = "base64".equalsIgnoreCase(encoding);
            params.put("view", mView);
            params.put("data", data == null ? "" : data);
            params.put("mime", mime == null ? "text/html" : mime);
            params.put("encoding", base64 ? "base64" : "dataurl");
            final JSONObject sent = params;
            final int seq = mLoadSeq.incrementAndGet();
            runOnViewExecutor(generation -> {
                if (seq != mLoadSeq.get()) {
                    return;
                }
                try {
                    JSONObject result = mTransport.call("view.loadData", sent).result();
                    if (result != null && !isRetired(generation)) {
                        mUrl = result.optString("url", mUrl);
                    }
                } catch (Exception e) {
                    if (isRetired(generation)) {
                        Log.i(TAG, "view.loadData dropped with its view=" + mView + ": " + e);
                    } else if (isNavigationAborted(e)) {
                        Log.i(TAG, "view.loadData aborted view=" + mView);
                    } else {
                        Log.w(TAG, "view.loadData failed: " + e);
                    }
                }
            });
        } catch (Exception e) {
            if (mClient != null) {
                mUi.post(() -> reportError(mClient, mUrl, e.toString(), "GET", true));
            }
        }
    }

    void loadDataWithBaseUrl(String baseUrl, String data, String mime, String encoding, String historyUrl) {
        if (!mCreated) {
            ensureCreated();
            if (!mCreated) {
                queuePendingCall(() -> loadDataWithBaseUrl(baseUrl, data, mime, encoding, historyUrl));
                return;
            }
        }
        JSONObject params = params();
        try {
            boolean dataBase = baseUrl != null
                    && baseUrl.regionMatches(true, 0, "data:", 0, "data:".length());
            String payload = data == null ? "" : data;
            boolean base64 = "base64".equalsIgnoreCase(encoding);
            if (dataBase && !base64) {
                payload = Uri.decode(payload);
            }
            params.put("view", mView);
            params.put("data", payload);
            params.put("mime", mime == null ? "text/html" : mime);
            params.put("encoding", base64 ? "base64" : "utf8");
            if (baseUrl != null) {
                params.put("baseUrl", baseUrl);
            }
            String history = historyUrl == null || historyUrl.isEmpty() ? "about:blank" : historyUrl;
            mSavedDocuments.put(history, new String[] {
                    baseUrl == null ? "" : baseUrl,
                    mime == null ? "text/html" : mime,
                    base64 ? "base64" : "utf8",
                    payload});
            if (baseUrl == null || baseUrl.isEmpty()) {
                mBlankHistoryUrl = history;
                mDataBaseShownUrl = null;
            } else if (dataBase) {
                mBlankHistoryUrl = null;
                mDataBaseShownUrl = "data:" + params.optString("mime", "text/html")
                        + ";charset=" + params.optString("encoding", "utf8") + ","
                        + payload;
            } else {
                mBlankHistoryUrl = null;
                mDataBaseShownUrl = null;
                mHistoryUrls.put(documentUrl(baseUrl), history);
            }
            final JSONObject sent = params;
            final int seq = mLoadSeq.incrementAndGet();
            runOnViewExecutor(generation -> {
                if (seq != mLoadSeq.get()) {
                    return;
                }
                try {
                    JSONObject result = mTransport.call("view.loadData", sent).result();
                    if (result != null && !isRetired(generation)) {
                        mUrl = result.optString("url", mUrl);
                    }
                } catch (Exception e) {
                    if (isRetired(generation)) {
                        Log.i(TAG, "view.loadData dropped with its view=" + mView + ": " + e);
                    } else if (isNavigationAborted(e)) {
                        Log.i(TAG, "view.loadData aborted view=" + mView);
                    } else {
                        Log.w(TAG, "view.loadData failed: " + e);
                    }
                }
            });
        } catch (Exception e) {
            if (mClient != null) {
                mUi.post(() -> reportError(mClient, mUrl, e.toString(), "GET", true));
            }
        }
    }

    private static String documentUrl(String url) {
        int fragment = url.indexOf('#');
        return fragment < 0 ? url : url.substring(0, fragment);
    }

    private boolean isBlankDocument(String url) {
        return mBlankHistoryUrl != null && url != null && url.startsWith("data:");
    }

    /** The URL that `getUrl()` and the history show for an engine URL. */
    private String shownUrl(String url) {
        if (url == null) {
            return null;
        }
        if (mDataBaseShownUrl != null && url.startsWith("data:")) {
            return mDataBaseShownUrl;
        }
        return isBlankDocument(url) ? mBlankHistoryUrl : mHistoryUrls.getOrDefault(url, url);
    }

    /** The URL that the page callbacks get: the base URL of a `loadDataWithBaseURL` document. */
    private String callbackUrl(String url) {
        return isBlankDocument(url) ? "about:blank" : url;
    }

    void setNetworkAvailable(boolean available) {
        mNetworkAvailable = available;
        JSONObject params = params();
        try {
            params.put("view", mView);
            params.put("available", available);
            params.put("offline", !available);
            mTransport.call("view.setNetworkAvailable", params);
        } catch (Exception e) {
            Log.w(TAG, "view.setNetworkAvailable failed: " + e);
        }
    }

    void reload() {
        if (mLastMainRequestWasPost) {
            final WebViewClient client = mClient;
            if (client != null && mWebView != null) {
                final String url = mLastPostUrl;
                final String postData = mLastPostData;
                final JSONObject headers = mLastPostHeaders;
                Handler handler = new Handler(Looper.getMainLooper(), message -> {
                    if (message.what == MSG_FORM_RESEND && url != null) {
                        Map<String, String> map = new HashMap<>();
                        if (headers != null) {
                            java.util.Iterator<String> keys = headers.keys();
                            while (keys.hasNext()) {
                                String key = keys.next();
                                map.put(key, headers.optString(key, ""));
                            }
                        }
                        byte[] body = postData == null
                                ? new byte[0] : postData.getBytes(java.nio.charset.StandardCharsets.UTF_8);
                        loadUrl(url, map.isEmpty() ? null : map, body, false);
                    }
                    return true;
                });
                final WebViewClient target = client;
                final WebView view = mWebView;
                final Message dontResend = Message.obtain(handler, MSG_FORM_DONT_RESEND);
                final Message resend = Message.obtain(handler, MSG_FORM_RESEND);
                mUi.post(() -> {
                    if (mClient == target && mWebView == view) {
                        target.onFormResubmission(view, dontResend, resend);
                    }
                });
                return;
            }
        }
        call("view.reload");
    }

    void stopLoading() {
        mLoadSeq.incrementAndGet();
        call("view.stop");
    }

    // -- settings -----------------------------------------------------------

    private void reportLimitation(String key, String method, String message) {
        if (!mLimitations.add(key)) {
            return;
        }
        Log.w(TAG, "WebSettings limitation view=" + mView + " " + method + ": " + message);
        if (mServerCreated) {
            sendLimitation(method, message);
        } else {
            synchronized (mPendingLimitations) {
                try {
                    mPendingLimitations.add(new JSONObject()
                            .put("method", method)
                            .put("message", message));
                } catch (JSONException e) {
                    Log.w(TAG, "WebSettings limitation queue failed: " + e);
                }
            }
        }
    }

    private void sendLimitation(String method, String message) {
        try {
            JSONObject params = params();
            params.put("view", mView);
            params.put("method", method);
            params.put("message", message);
            mTransport.call("view.limitation", params);
        } catch (Exception e) {
            Log.w(TAG, "view.limitation failed: " + e);
        }
    }

    private void flushLimitations() {
        List<JSONObject> pending;
        synchronized (mPendingLimitations) {
            if (mPendingLimitations.isEmpty()) {
                return;
            }
            pending = new ArrayList<>(mPendingLimitations);
            mPendingLimitations.clear();
        }
        for (JSONObject entry : pending) {
            sendLimitation(entry.optString("method", ""), entry.optString("message", ""));
        }
    }

    private void checkZoomControlsLimitation() {
        if (mBuiltInZoomControls && mDisplayZoomControls) {
            reportLimitation("onScreenZoomControls", "WebSettings.onScreenZoomControls",
                    "setBuiltInZoomControls(true) with setDisplayZoomControls(true) requests on-screen zoom controls that the engine does not render; the stored values are returned by the getters");
        }
    }

    private void applySetting(String key, Object value) {
        JSONObject setting = params();
        try {
            setting.put(key, value);
        } catch (Exception e) {
            throw failure("view.settings", e);
        }
        applySettings(setting);
    }

    private void applySettings(JSONObject setting) {
        JSONObject params = params();
        try {
            params.put("view", mView);
            params.put("settings", setting);
            JSONObject result = mTransport.call("view.settings", params).result();
            JSONArray rejected = result == null ? null : result.optJSONArray("rejected");
            if (rejected != null && rejected.length() > 0) {
                for (int i = 0; i < rejected.length(); i++) {
                    String key = rejected.optString(i, "");
                    if (key.endsWith("FontFamily")) {
                        String setter = "set" + Character.toUpperCase(key.charAt(0)) + key.substring(1);
                        reportLimitation("fontFamilyChangeAfterApply", "WebSettings." + setter,
                                "the engine only applies font family changes once per view; the new value is stored and returned by the getter");
                        continue;
                    }
                    Object value = setting.opt(key);
                    String setter = key.isEmpty() ? key
                            : "set" + Character.toUpperCase(key.charAt(0)) + key.substring(1);
                    if ("javascriptEnabled".equals(key)) {
                        setter = "setJavaScriptEnabled";
                    } else if ("userAgent".equals(key)) {
                        setter = "setUserAgentString";
                    }
                    throw new UnsupportedOperationException(
                            "ACOS WebView provider: WebSettings." + setter + "(" + value
                                    + ") is not implemented by the engine (view.settings rejected it)");
                }
            }
            Log.i(TAG, "view.settings applied " + setting);
        } catch (UnsupportedOperationException e) {
            throw e;
        } catch (Exception e) {
            throw failure("view.settings", e);
        }
    }

    void setJavaScriptEnabled(boolean enabled) {
        if (mCreated && enabled != mJavascriptEnabled) {
            applySetting("javascriptEnabled", Boolean.valueOf(enabled));
        }
        mJavascriptEnabled = enabled;
    }

    boolean getJavaScriptEnabled() {
        return mJavascriptEnabled;
    }

    void setUserAgentString(String userAgent) {
        if (userAgent == null || userAgent.isEmpty()) {
            mUserAgent = null;
            if (mCreated) {
                setUserAgent(defaultUserAgent(mTransport));
            }
            return;
        }
        setUserAgent(userAgent);
    }

    String getUserAgentString() {
        return mUserAgent != null ? mUserAgent : defaultUserAgent(mTransport);
    }

    void setUserAgent(String userAgent) {
        mUserAgent = userAgent;
        if (!mCreated) {
            return;
        }
        JSONObject params = params();
        try {
            params.put("view", mView);
            params.put("userAgent", userAgent);
            mTransport.call("view.setUserAgent", params);
        } catch (Exception e) {
            throw failure("view.setUserAgent", e);
        }
    }

    boolean getPluginsEnabled() {
        return mPluginsEnabled;
    }

    void setPluginsEnabled(boolean enabled) {
        mPluginsEnabled = enabled;
    }

    void setPluginsPath(String path) {
    }

    String getPluginsPath() {
        return "";
    }

    void setCacheMode(int mode) {
        if (mCreated) {
            applySetting("cacheMode", Integer.valueOf(mode));
        }
        mCacheMode = mode;
    }

    int getCacheMode() {
        return mCacheMode;
    }

    private JSONObject lookupLoopbackCache(String url, int mode) throws Exception {
        LoopbackCacheEntry entry;
        synchronized (mLoopbackCache) {
            entry = mLoopbackCache.get(url);
        }
        if (entry == null) {
            return null;
        }
        if ((mode == WebSettings.LOAD_DEFAULT || mode == WebSettings.LOAD_NORMAL)
                && (entry.expiresAtMillis <= 0
                        || System.currentTimeMillis() >= entry.expiresAtMillis)) {
            return null;
        }
        JSONObject result = new JSONObject();
        result.put("action", "fulfill");
        result.put("status", entry.status);
        if (entry.reason != null && !entry.reason.isEmpty()) {
            result.put("reason", entry.reason);
        }
        if (entry.mime != null && !entry.mime.isEmpty()) {
            result.put("mime", entry.mime);
        }
        if (entry.encoding != null && !entry.encoding.isEmpty()) {
            result.put("encoding", entry.encoding);
        }
        result.put("headers", entry.headers == null ? new JSONObject() : entry.headers);
        result.put("bodyB64", Base64.encodeToString(entry.body, Base64.NO_WRAP));
        return result;
    }

    private void putLoopbackCache(String url, LoopbackCacheEntry entry) {
        synchronized (mLoopbackCache) {
            mLoopbackCache.put(url, entry);
        }
    }

    private static boolean loopbackRequestHasHeader(JSONObject headers, String lowerName) {
        if (headers == null) {
            return false;
        }
        java.util.Iterator<String> keys = headers.keys();
        while (keys.hasNext()) {
            if (lowerName.equals(keys.next().toLowerCase(java.util.Locale.ROOT))) {
                return true;
            }
        }
        return false;
    }

    private static boolean loopbackResponseCacheable(Map<String, List<String>> grouped) {
        for (Map.Entry<String, List<String>> entry : grouped.entrySet()) {
            String lower = entry.getKey();
            if ("set-cookie".equals(lower) || "set-cookie2".equals(lower)) {
                return false;
            }
            List<String> values = entry.getValue();
            if (values == null) {
                continue;
            }
            if ("vary".equals(lower)) {
                for (String value : values) {
                    if (value != null && value.trim().equals("*")) {
                        return false;
                    }
                }
            }
            if ("cache-control".equals(lower)) {
                for (String value : values) {
                    if (value == null) {
                        continue;
                    }
                    for (String part : value.split(",")) {
                        if ("no-store".equals(part.trim().toLowerCase(java.util.Locale.ROOT))) {
                            return false;
                        }
                    }
                }
            }
        }
        return true;
    }

    private static Long firstLoopbackHttpDate(Map<String, List<String>> grouped, String name) {
        List<String> values = grouped.get(name);
        if (values == null) {
            return null;
        }
        for (String value : values) {
            if (value == null || value.trim().isEmpty()) {
                continue;
            }
            try {
                java.text.SimpleDateFormat format = new java.text.SimpleDateFormat(
                        "EEE, dd MMM yyyy HH:mm:ss zzz", java.util.Locale.US);
                format.setTimeZone(java.util.TimeZone.getTimeZone("GMT"));
                java.util.Date date = format.parse(value.trim());
                if (date != null) {
                    return date.getTime();
                }
            } catch (java.text.ParseException ignored) {
            }
        }
        return null;
    }

    private static long loopbackExpiresAt(Map<String, List<String>> grouped) {
        long now = System.currentTimeMillis();
        List<String> cacheControl = grouped.get("cache-control");
        if (cacheControl != null) {
            long maxAge = -1;
            for (String value : cacheControl) {
                if (value == null) {
                    continue;
                }
                for (String part : value.split(",")) {
                    String token = part.trim().toLowerCase(java.util.Locale.ROOT);
                    if ("no-store".equals(token) || "no-cache".equals(token)) {
                        return 0;
                    }
                    if (token.startsWith("max-age=")) {
                        try {
                            maxAge = Long.parseLong(token.substring("max-age=".length()).trim());
                        } catch (NumberFormatException ignored) {
                        }
                    }
                }
            }
            if (maxAge >= 0) {
                return now + maxAge * 1000L;
            }
        }
        Long expires = firstLoopbackHttpDate(grouped, "expires");
        if (expires != null) {
            return expires;
        }
        return 0;
    }

    void setLoadsImagesAutomatically(boolean enabled) {
        if (mCreated) {
            applySetting("loadsImagesAutomatically", Boolean.valueOf(enabled));
        }
        mLoadsImages = enabled;
    }

    boolean getLoadsImagesAutomatically() {
        return mLoadsImages;
    }

    void setBlockNetworkImage(boolean block) {
        if (mCreated) {
            applySetting("blockNetworkImage", Boolean.valueOf(block));
        }
        mBlockNetworkImage = block;
    }

    boolean getBlockNetworkImage() {
        return mBlockNetworkImage;
    }

    void setUseWideViewPort(boolean enable) {
        mUseWideViewPort = enable;
        if (mCreated) {
            applySetting("useWideViewPort", Boolean.valueOf(enable));
        }
    }

    boolean getUseWideViewPort() {
        return mUseWideViewPort;
    }

    void setLoadWithOverviewMode(boolean enable) {
        mLoadWithOverviewMode = enable;
        if (mCreated) {
            applySetting("loadWithOverviewMode", Boolean.valueOf(enable));
        }
    }

    boolean getLoadWithOverviewMode() {
        return mLoadWithOverviewMode;
    }

    void setBlockNetworkLoads(boolean block) {
        if (!block && !mHasInternetPermission) {
            throw new SecurityException(
                    "Permission denied - application missing INTERNET permission");
        }
        if (mCreated) {
            applySetting("blockNetworkLoads", Boolean.valueOf(block));
        }
        mBlockNetworkLoads = block;
    }

    boolean getBlockNetworkLoads() {
        return mBlockNetworkLoads;
    }

    void setGeolocationPermissions(AcosGeolocationPermissions permissions) {
        mGeolocation.setPermissions(permissions);
    }

    void setServiceWorkerController(AcosServiceWorkerController controller) {
        mServiceWorkerController = controller;
    }

    void setGeolocationEnabled(boolean enabled) {
        mGeolocation.setEnabled(enabled);
    }

    void runOnUi(Runnable action) {
        if (Looper.myLooper() == Looper.getMainLooper()) {
            action.run();
        } else {
            mUi.post(action);
        }
    }

    void answerGeolocationPosition(int id, android.location.Location loc, boolean keep) {
        inBackground("view.answerGeolocation", () -> {
            JSONObject body = params()
                    .put("requestId", id)
                    .put("ok", true)
                    .put("keep", keep)
                    .put("latitude", loc.getLatitude())
                    .put("longitude", loc.getLongitude())
                    .put("accuracy", (double) loc.getAccuracy())
                    .put("timestamp", loc.getTime() > 0 ? loc.getTime() : System.currentTimeMillis());
            if (loc.hasAltitude()) {
                body.put("altitude", loc.getAltitude());
            }
            if (loc.hasBearing()) {
                body.put("heading", (double) loc.getBearing());
            }
            if (loc.hasSpeed()) {
                body.put("speed", (double) loc.getSpeed());
            }
            request("view.answerGeolocation", body);
        });
    }

    void answerGeolocationError(int id, int code, String message) {
        inBackground("view.answerGeolocation", () -> request("view.answerGeolocation", params()
                .put("requestId", id)
                .put("ok", false)
                .put("code", code)
                .put("message", message == null ? "Position unavailable" : message)));
    }

    void answerPermission(int id, boolean granted) {
        inBackground("view.answerPermission", () -> request("view.answerPermission", params()
                .put("requestId", id)
                .put("granted", granted)));
    }

    void setDomStorageEnabled(boolean enabled) {
        if (mCreated) {
            applySetting("domStorageEnabled", Boolean.valueOf(enabled));
        }
        mDomStorageEnabled = enabled;
        mDomStorageSet = true;
    }

    boolean getDomStorageEnabled() {
        return mDomStorageEnabled;
    }

    void setSupportZoom(boolean support) {
        mSupportZoom = support;
        if (mCreated) {
            applySetting("supportZoom", Boolean.valueOf(support));
        }
    }

    boolean supportZoom() {
        return mSupportZoom;
    }

    private boolean contextIsLightTheme() {
        WebView view = mWebView;
        if (view == null || view.getContext() == null) {
            return true;
        }
        android.content.res.TypedArray a = view.getContext().getTheme()
                .obtainStyledAttributes(new int[] {android.R.attr.isLightTheme});
        try {
            return a.getBoolean(0, true);
        } finally {
            a.recycle();
        }
    }

    void setForceDark(int mode) {
        mForceDark = mode;
        if (mCreated) {
            applySetting("forceDark", Integer.valueOf(mode));
        }
    }

    int getForceDark() {
        return mForceDark;
    }

    void setAlgorithmicDarkeningAllowed(boolean allow) {
        mAlgorithmicDarkeningAllowed = allow;
        if (mCreated) {
            applySetting("algorithmicDarkeningAllowed", Boolean.valueOf(allow));
        }
    }

    boolean isAlgorithmicDarkeningAllowed() {
        return mAlgorithmicDarkeningAllowed;
    }

    void setBuiltInZoomControls(boolean enable) {
        mBuiltInZoomControls = enable;
        applyZoomSettings();
        checkZoomControlsLimitation();
    }

    boolean getBuiltInZoomControls() {
        return mBuiltInZoomControls;
    }

    void setDisplayZoomControls(boolean display) {
        mDisplayZoomControls = display;
        applyZoomSettings();
        checkZoomControlsLimitation();
    }

    boolean getDisplayZoomControls() {
        return mDisplayZoomControls;
    }

    private void applyZoomSettings() {
        if (!mCreated) {
            return;
        }
        JSONObject zoom = params();
        try {
            zoom.put("displayZoomControls", Boolean.valueOf(mDisplayZoomControls));
            zoom.put("builtInZoomControls", Boolean.valueOf(mBuiltInZoomControls));
        } catch (Exception e) {
            throw failure("view.settings", e);
        }
        applySettings(zoom);
    }

    void setTextZoom(int zoom) {
        if (mCreated) {
            applySetting("textZoom", Integer.valueOf(zoom));
        }
        mTextZoom = zoom;
        if (zoom <= 0) {
            reportLimitation("textZoomNonPositive", "WebSettings.setTextZoom",
                    "the engine does not apply a non-positive text zoom; the stored value is returned by the getter");
        }
    }

    int getTextZoom() {
        return mTextZoom;
    }

    void setStandardFontFamily(String font) {
        if (font == null) {
            return;
        }
        if (mCreated) {
            applySetting("standardFontFamily", font);
        }
        mStandardFontFamily = font;
    }

    String getStandardFontFamily() {
        return mStandardFontFamily != null ? mStandardFontFamily : "sans-serif";
    }

    void setFixedFontFamily(String font) {
        if (font == null) {
            return;
        }
        if (mCreated) {
            applySetting("fixedFontFamily", font);
        }
        mFixedFontFamily = font;
    }

    String getFixedFontFamily() {
        return mFixedFontFamily != null ? mFixedFontFamily : "monospace";
    }

    void setSansSerifFontFamily(String font) {
        if (font == null) {
            return;
        }
        if (mCreated) {
            applySetting("sansSerifFontFamily", font);
        }
        mSansSerifFontFamily = font;
    }

    String getSansSerifFontFamily() {
        return mSansSerifFontFamily != null ? mSansSerifFontFamily : "sans-serif";
    }

    void setSerifFontFamily(String font) {
        if (font == null) {
            return;
        }
        if (mCreated) {
            applySetting("serifFontFamily", font);
        }
        mSerifFontFamily = font;
    }

    String getSerifFontFamily() {
        return mSerifFontFamily != null ? mSerifFontFamily : "serif";
    }

    void setCursiveFontFamily(String font) {
        if (font == null) {
            return;
        }
        if (mCreated) {
            applySetting("cursiveFontFamily", font);
        }
        mCursiveFontFamily = font;
    }

    String getCursiveFontFamily() {
        return mCursiveFontFamily != null ? mCursiveFontFamily : "cursive";
    }

    void setFantasyFontFamily(String font) {
        if (font == null) {
            return;
        }
        if (mCreated) {
            applySetting("fantasyFontFamily", font);
        }
        mFantasyFontFamily = font;
    }

    String getFantasyFontFamily() {
        return mFantasyFontFamily != null ? mFantasyFontFamily : "fantasy";
    }

    void setMinimumFontSize(int size) {
        int clamped = Math.max(1, Math.min(72, size));
        if (mCreated) {
            applySetting("minimumFontSize", Integer.valueOf(clamped));
        }
        mMinimumFontSize = clamped;
        reportLimitation("minimumFontSize", "WebSettings.setMinimumFontSize",
                "the engine does not enforce a minimum font size; the value is stored and returned by the getter");
    }

    int getMinimumFontSize() {
        return mMinimumFontSize;
    }

    void setMinimumLogicalFontSize(int size) {
        int clamped = Math.max(1, Math.min(72, size));
        if (mCreated) {
            applySetting("minimumLogicalFontSize", Integer.valueOf(clamped));
        }
        mMinimumLogicalFontSize = clamped;
        reportLimitation("minimumLogicalFontSize", "WebSettings.setMinimumLogicalFontSize",
                "the engine does not enforce a minimum logical font size; the value is stored and returned by the getter");
    }

    int getMinimumLogicalFontSize() {
        return mMinimumLogicalFontSize;
    }

    void setDefaultFontSize(int size) {
        int clamped = Math.max(1, Math.min(72, size));
        if (mCreated) {
            applySetting("defaultFontSize", Integer.valueOf(clamped));
        }
        mDefaultFontSize = Integer.valueOf(clamped);
    }

    int getDefaultFontSize() {
        return mDefaultFontSize != null ? mDefaultFontSize.intValue() : 16;
    }

    void setDefaultFixedFontSize(int size) {
        int clamped = Math.max(1, Math.min(72, size));
        if (mCreated) {
            applySetting("defaultFixedFontSize", Integer.valueOf(clamped));
        }
        mDefaultFixedFontSize = Integer.valueOf(clamped);
    }

    int getDefaultFixedFontSize() {
        return mDefaultFixedFontSize != null ? mDefaultFixedFontSize.intValue() : 13;
    }

    void setSupportMultipleWindows(boolean enable) {
        mSupportMultipleWindows = enable;
    }

    boolean supportMultipleWindows() {
        return mSupportMultipleWindows;
    }

    void setJavaScriptCanOpenWindowsAutomatically(boolean enable) {
        if (mCreated && enable != mJavaScriptCanOpenWindowsAutomatically) {
            applySetting("javaScriptCanOpenWindowsAutomatically", Boolean.valueOf(enable));
        }
        mJavaScriptCanOpenWindowsAutomatically = enable;
    }

    boolean getJavaScriptCanOpenWindowsAutomatically() {
        return mJavaScriptCanOpenWindowsAutomatically;
    }

    void setMixedContentMode(int mode) {
        mMixedContentMode = mode;
        if (mCreated) {
            applySetting("mixedContentMode", Integer.valueOf(mode));
        }
    }

    int getMixedContentMode() {
        return mMixedContentMode;
    }

    void setAllowFileAccess(boolean allow) {
        mAllowFileAccess = allow;
        if (mCreated) {
            applySetting("allowFileAccess", Boolean.valueOf(allow));
        }
    }

    boolean getAllowFileAccess() {
        return mAllowFileAccess;
    }

    void setAllowContentAccess(boolean allow) {
        mAllowContentAccess = allow;
        if (mCreated) {
            applySetting("allowContentAccess", Boolean.valueOf(allow));
        }
    }

    boolean getAllowContentAccess() {
        return mAllowContentAccess;
    }

    void setAllowFileAccessFromFileURLs(boolean allow) {
        mAllowFileAccessFromFileURLs = allow;
        if (mCreated) {
            applySetting("allowFileAccessFromFileURLs", Boolean.valueOf(allow));
        }
    }

    boolean getAllowFileAccessFromFileURLs() {
        return mAllowFileAccessFromFileURLs;
    }

    void setAllowUniversalAccessFromFileURLs(boolean allow) {
        mAllowUniversalAccessFromFileURLs = allow;
        if (mCreated) {
            applySetting("allowUniversalAccessFromFileURLs", Boolean.valueOf(allow));
        }
    }

    boolean getAllowUniversalAccessFromFileURLs() {
        return mAllowUniversalAccessFromFileURLs;
    }

    void setMediaPlaybackRequiresUserGesture(boolean require) {
        mMediaPlaybackRequiresUserGesture = require;
        if (mCreated) {
            applySetting("mediaPlaybackRequiresUserGesture", Boolean.valueOf(require));
        }
    }

    boolean getMediaPlaybackRequiresUserGesture() {
        return mMediaPlaybackRequiresUserGesture;
    }

    void setDefaultTextEncodingName(String encoding) {
        if (encoding == null) {
            return;
        }
        mDefaultTextEncodingName = encoding;
        mDefaultTextEncodingSet = true;
        if (mCreated) {
            applySetting("defaultTextEncodingName", encoding);
        }
    }

    String getDefaultTextEncodingName() {
        return mDefaultTextEncodingName;
    }

    void setLayoutAlgorithm(WebSettings.LayoutAlgorithm algorithm) {
        if (algorithm != WebSettings.LayoutAlgorithm.NORMAL
                && algorithm != WebSettings.LayoutAlgorithm.SINGLE_COLUMN
                && algorithm != WebSettings.LayoutAlgorithm.NARROW_COLUMNS
                && algorithm != WebSettings.LayoutAlgorithm.TEXT_AUTOSIZING) {
            throw new IllegalArgumentException("Unsupported value: " + algorithm);
        }
        mLayoutAlgorithm = algorithm;
        if (mCreated) {
            applySetting("layoutAlgorithm", Integer.valueOf(algorithm.ordinal()));
        }
        if (algorithm == WebSettings.LayoutAlgorithm.TEXT_AUTOSIZING) {
            reportLimitation("layoutAlgorithmTextAutosizing", "WebSettings.setLayoutAlgorithm",
                    "the engine does not enable text autosizing; the value is stored");
        }
    }

    WebSettings.LayoutAlgorithm getLayoutAlgorithm() {
        return mLayoutAlgorithm;
    }

    void setNeedInitialFocus(boolean flag) {
        mNeedInitialFocus = flag;
        if (mCreated) {
            applySetting("needInitialFocus", Boolean.valueOf(flag));
        }

    }

    void setOffscreenPreRaster(boolean enabled) {
        mOffscreenPreRaster = enabled;
        if (mCreated) {
            applySetting("offscreenPreRaster", Boolean.valueOf(enabled));
        }
    }

    boolean getOffscreenPreRaster() {
        return mOffscreenPreRaster;
    }

    private boolean safeBrowsingDefault() {
        if (mSafeBrowsingManifestDefault == null) {
            boolean enabled = true;
            try {
                android.content.pm.ApplicationInfo info =
                        mWebView.getContext().getApplicationInfo();
                Bundle metadata = info.metaData;
                if (metadata != null
                        && metadata.containsKey("android.webkit.WebView.EnableSafeBrowsing")) {
                    enabled = metadata.getBoolean("android.webkit.WebView.EnableSafeBrowsing", true);
                }
            } catch (Exception e) {
                Log.w(TAG, "Safe Browsing manifest lookup failed: " + e);
            }
            mSafeBrowsingManifestDefault = Boolean.valueOf(enabled);
        }
        return mSafeBrowsingManifestDefault.booleanValue();
    }

    void setSafeBrowsingEnabled(boolean enabled) {
        mSafeBrowsingEnabled = Boolean.valueOf(enabled);
        if (mCreated) {
            applySetting("safeBrowsingEnabled", Boolean.valueOf(enabled));
        }
    }

    boolean getSafeBrowsingEnabled() {
        return mSafeBrowsingEnabled != null
                ? mSafeBrowsingEnabled.booleanValue()
                : safeBrowsingDefault();
    }

    void setDisabledActionModeMenuItems(int menuItems) {
        mDisabledActionModeMenuItems = menuItems;
        if (mCreated) {
            applySetting("disabledActionModeMenuItems", Integer.valueOf(menuItems));
        }
        if (menuItems != 0) {
            reportLimitation("disabledActionModeMenuItems",
                    "WebSettings.setDisabledActionModeMenuItems",
                    "the engine has no action-mode menu whose items could be disabled; the value is stored");
        }
    }

    int getDisabledActionModeMenuItems() {
        return mDisabledActionModeMenuItems;
    }

    void setDatabaseEnabled(boolean enabled) {
    }

    boolean getDatabaseEnabled() {
        return false;
    }

    void setDatabasePath(String path) {
    }

    String getDatabasePath() {
        return "";
    }

    void setGeolocationDatabasePath(String path) {
    }

    void setPluginState(WebSettings.PluginState state) {
        mPluginState = state;
    }

    WebSettings.PluginState getPluginState() {
        return mPluginState;
    }

    void setEnableSmoothTransition(boolean enable) {
    }

    boolean enableSmoothTransition() {
        return false;
    }

    void setSaveFormData(boolean save) {
    }

    boolean getSaveFormData() {
        return false;
    }

    void setSavePassword(boolean save) {
    }

    boolean getSavePassword() {
        return false;
    }

    void setLightTouchEnabled(boolean enabled) {
    }

    boolean getLightTouchEnabled() {
        return false;
    }

    void setDefaultZoom(WebSettings.ZoomDensity zoom) {
    }

    WebSettings.ZoomDensity getDefaultZoom() {
        return WebSettings.ZoomDensity.MEDIUM;
    }

    void setRenderPriority(WebSettings.RenderPriority priority) {
    }

    void setAcceptThirdPartyCookies(boolean accept) {
        mAcceptThirdPartyCookies = Boolean.valueOf(accept);
        if (mCreated) {
            applySetting("acceptThirdPartyCookies", Boolean.valueOf(accept));
        }
    }

    boolean acceptThirdPartyCookies() {
        return mAcceptThirdPartyCookies != null && mAcceptThirdPartyCookies.booleanValue();
    }

    boolean canGoBack() {
        return canGoBackOrForward(-1);
    }

    boolean canGoForward() {
        return canGoBackOrForward(1);
    }

    boolean canGoBackOrForward(int steps) {
        History history = mCreated ? history() : null;
        if (history == null) {
            return false;
        }
        int target = history.index + steps;
        return target >= 0 && target < history.entries.size();
    }

    /** One page visit, with the entries that `restoreState` brought back. */
    private static final class History {
        /** Each entry is URL, title and the URL that was asked for. */
        final List<String[]> entries = new ArrayList<>();
        int index = -1;
        int engineStart;
        int engineEnd;
    }

    private History history() {
        JSONObject state = mCreated ? historyState() : null;
        JSONArray engine = state == null ? null : state.optJSONArray("entries");
        History history = new History();
        history.entries.addAll(mRestoredBack);
        history.engineStart = history.entries.size();
        if (engine != null && engine.length() > 0) {
            for (int i = 0; i < engine.length(); i++) {
                JSONObject entry = engine.optJSONObject(i);
                String url = entry == null ? "" : entry.optString("url", "");
                String typed = entry == null ? "" : entry.optString("userTypedURL", "");
                history.entries.add(new String[] {
                        shownUrl(url), entry == null ? "" : entry.optString("title", ""),
                        callbackUrl(typed.isEmpty() ? url : typed)});
            }
            history.engineEnd = history.entries.size();
            history.entries.addAll(mRestoredForward);
            int index = state.optInt("index", engine.length() - 1);
            history.index = history.engineStart
                    + Math.max(-1, Math.min(index, engine.length() - 1));
        } else if (mRestoredCurrent != null) {
            history.entries.add(mRestoredCurrent);
            history.engineEnd = history.entries.size();
            history.entries.addAll(mRestoredForward);
            history.index = history.engineStart;
        } else {
            history.index = history.engineStart - 1;
        }
        return history;
    }

    private JSONObject historyState() {
        JSONObject params = params();
        try {
            params.put("view", mView);
            params.put("action", "state");
        } catch (org.json.JSONException e) {
            return null;
        }
        JSONObject state = null;
        for (int attempt = 0; attempt < 60; attempt++) {
            try {
                state = mTransport.call("view.history", params).result();
            } catch (Exception e) {
                if (attempt == 0) {
                    Log.w(TAG, "view.history state failed: " + e);
                }
                state = null;
            }
            String expected = mUrl;
            if (state != null && (expected == null || expected.isEmpty()
                    || historyHasUrl(state, expected))) {
                return state;
            }
            try {
                Thread.sleep(20);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                return state;
            }
        }
        return state;
    }

    /** Whether the finished page has reached the engine history yet. */
    private boolean historyHasUrl(JSONObject state, String url) {
        JSONArray entries = state.optJSONArray("entries");
        if (entries == null) {
            return false;
        }
        String shown = shownUrl(url);
        for (int i = 0; i < entries.length(); i++) {
            JSONObject entry = entries.optJSONObject(i);
            String entryUrl = entry == null ? null : entry.optString("url", "");
            if (entryUrl == null) {
                continue;
            }
            if (entryUrl.equals(url) || entryUrl.equals(shown)
                    || shownUrl(entryUrl).equals(shown)) {
                return true;
            }
        }
        return false;
    }

    private void historyMove(String action) {
        if (!mCreated) {
            return;
        }
        JSONObject params = params();
        try {
            params.put("view", mView);
            params.put("action", action);
            mTransport.call("view.history", params);
        } catch (Exception e) {
            Log.w(TAG, "view.history " + action + " failed: " + e);
        }
    }

    void goBack() {
        goBackOrForward(-1);
    }

    void goForward() {
        goBackOrForward(1);
    }

    void goBackOrForward(int steps) {
        History history = mCreated ? history() : null;
        int target = history == null ? -1 : history.index + steps;
        if (steps == 0 || target < 0 || target >= history.entries.size()) {
            return;
        }
        if (target < history.engineStart || target >= history.engineEnd) {
            openRestored(history.entries, target, true);
            return;
        }
        try {
            request("view.history", params().put("action", "go").put("delta", steps));
        } catch (Exception e) {
            Log.w(TAG, "view.history " + steps + " failed: " + e);
        }
    }

    /** The data URL that a saved `loadDataWithBaseURL` document decodes to. */
    private static String savedDataUrl(JSONObject doc) {
        String base = doc.optString("base", "");
        String mime = doc.optString("mime", "text/html");
        String encoding = doc.optString("encoding", "utf8");
        String payload = doc.optString("data", "");
        if ("base64".equalsIgnoreCase(encoding)) {
            return "data:" + mime + ";base64," + payload;
        }
        String html = payload;
        if (!base.isEmpty() && mime.toLowerCase(java.util.Locale.ROOT).contains("html")
                && !html.toLowerCase(java.util.Locale.ROOT).contains("<base")) {
            String escaped = base.replace("&", "&amp;").replace("\"", "&quot;")
                    .replace("<", "&lt;").replace(">", "&gt;");
            html = "<base href=\"" + escaped + "\">" + html;
        }
        return "data:" + mime + ";base64," + Base64.encodeToString(
                html.getBytes(java.nio.charset.StandardCharsets.UTF_8), Base64.NO_WRAP);
    }

    private void openRestored(List<String[]> entries, int index, boolean useSavedDocument) {
        mRestoredBack = new ArrayList<>(entries.subList(0, index));
        mRestoredForward = new ArrayList<>(entries.subList(index + 1, entries.size()));
        String[] current = entries.get(index);
        mRestoredCurrent = current;
        mHistoryJump = true;
        mTitle = current[1];
        if (useSavedDocument && current.length > 3) {
            try {
                String dataUrl = savedDataUrl(new JSONObject(current[3]));
                loadUrl(dataUrl, null, null, true);
                mHistoryUrls.put(documentUrl(dataUrl), current[2]);
                return;
            } catch (org.json.JSONException ignored) {
            }
        }
        loadUrl(current[0], null, null, true);
    }

    void clearHistory() {
        mRestoredBack = Collections.emptyList();
        mRestoredForward = Collections.emptyList();
        mRestoredCurrent = null;
        if (!mCreated) {
            return;
        }
        try {
            request("view.history", params().put("action", "clear"));
        } catch (Exception e) {
            throw failure("clearHistory", e);
        }
    }

    android.webkit.WebBackForwardList copyBackForwardList() {
        History history = history();
        return listOf(history.entries, history.index);
    }

    private android.webkit.WebBackForwardList listOf(List<String[]> entries, int index) {
        List<android.webkit.WebHistoryItem> items = new ArrayList<>();
        for (int i = 0; i < entries.size(); i++) {
            String[] entry = entries.get(i);
            items.add(new AcosWebBackForwardList.AcosWebHistoryItem(
                    i, entry[0], entry[1], entry[2],
                    entry[0] == null ? null : mFavicons.get(entry[0])));
        }
        return new AcosWebBackForwardList(items, index);
    }

    String originalUrl() {
        History history = mCreated ? history() : null;
        return history == null || history.index < 0 ? null : history.entries.get(history.index)[2];
    }

    private static final String STATE_KEY = "WEBVIEW_CHROMIUM_STATE";

    android.webkit.WebBackForwardList saveState(android.os.Bundle out) {
        History history = mCreated ? history() : null;
        if (out == null || history == null || history.index < 0
                || (history.entries.size() == 1 && "about:blank".equals(history.entries.get(0)[0]))) {
            return null;
        }
        JSONArray entries = new JSONArray();
        for (String[] entry : history.entries) {
            JSONArray item = new JSONArray(java.util.Arrays.asList(entry));
            String[] doc = mSavedDocuments.get(entry[2]);
            if (doc == null) {
                doc = mSavedDocuments.get(entry[0]);
            }
            if (doc != null) {
                try {
                    item.put(new JSONObject().put("base", doc[0]).put("mime", doc[1])
                            .put("encoding", doc[2]).put("data", doc[3]).toString());
                } catch (org.json.JSONException e) {
                    throw failure("saveState", e);
                }
            }
            entries.put(item);
        }
        try {
            out.putByteArray(STATE_KEY, new JSONObject().put("index", history.index)
                    .put("entries", entries).toString()
                    .getBytes(java.nio.charset.StandardCharsets.UTF_8));
        } catch (org.json.JSONException e) {
            throw failure("saveState", e);
        }
        return listOf(history.entries, history.index);
    }

    /** The restored page loads again. The other entries load when the app goes to them. */
    android.webkit.WebBackForwardList restoreState(android.os.Bundle in) {
        byte[] saved = in == null ? null : in.getByteArray(STATE_KEY);
        if (saved == null) {
            return null;
        }
        try {
            JSONObject state = new JSONObject(
                    new String(saved, java.nio.charset.StandardCharsets.UTF_8));
            JSONArray raw = state.getJSONArray("entries");
            List<String[]> entries = new ArrayList<>();
            for (int i = 0; i < raw.length(); i++) {
                JSONArray entry = raw.getJSONArray(i);
                if (entry.length() > 3) {
                    entries.add(new String[] {
                            entry.getString(0), entry.getString(1), entry.getString(2),
                            entry.getString(3)});
                } else {
                    entries.add(new String[] {
                            entry.getString(0), entry.getString(1), entry.getString(2)});
                }
            }
            int index = state.getInt("index");
            openRestored(entries, index, true);
            return listOf(entries, index);
        } catch (Exception e) {
            Log.w(TAG, "restoreState failed: " + e);
            return null;
        }
    }

    private void handleNewWindow(
            String targetId, String url, boolean isDialog, boolean isUserGesture) {
        WebView source = mWebView;
        if (targetId == null || targetId.isEmpty()) {
            closeWindow(targetId);
            return;
        }
        if (!mSupportMultipleWindows) {
            closeWindow(targetId);
            if (url == null || url.isEmpty() || "about:blank".equals(url)) {
                return;
            }
            WebViewClient webClient = mClient;
            if (source != null && webClient != null
                    && webClient.shouldOverrideUrlLoading(source, new AcosWebResourceRequest(
                            url, "GET", Collections.emptyMap(), true, isUserGesture, false))) {
                return;
            }
            loadUrl(url);
            return;
        }
        WebChromeClient client = mChromeClient;
        if (source == null || client == null) {
            closeWindow(targetId);
            return;
        }
        final WebView.WebViewTransport transport = source.new WebViewTransport();
        final Handler handler = new Handler(Looper.getMainLooper()) {
            @Override
            public void handleMessage(android.os.Message message) {
                Object obj = message.obj;
                WebView.WebViewTransport tr =
                        obj instanceof WebView.WebViewTransport
                                ? (WebView.WebViewTransport) obj
                                : null;
                WebView child = tr == null ? null : tr.getWebView();
                WebViewChromiumCore dest = child == null ? null : forWebView(child);
                if (dest == null) {
                    closeWindow(targetId);
                    return;
                }
                dest.adoptTarget(targetId);
            }
        };
        android.os.Message resultMsg = android.os.Message.obtain(handler);
        resultMsg.obj = transport;
        boolean created;
        try {
            created = client.onCreateWindow(source, isDialog, isUserGesture, resultMsg);
        } catch (Throwable t) {
            Log.w(TAG, "onCreateWindow failed: " + t);
            created = false;
        }
        if (!created) {
            closeWindow(targetId);
        }
    }

    private void closeWindow(String targetId) {
        if (targetId == null || targetId.isEmpty()) {
            return;
        }
        JSONObject params = params();
        try {
            params.put("view", mView);
            params.put("targetId", targetId);
            mTransport.call("view.closeWindow", params);
        } catch (Exception e) {
            Log.w(TAG, "view.closeWindow failed: " + e);
        }
    }

    private void adoptTarget(String targetId) {
        if (targetId == null || targetId.isEmpty()) {
            return;
        }
        if (mCreated) {
            retire();
        }
        resetViewExecutor();
        mAdoptTargetId = targetId;
        if (mWidth > 0) {
            ensureCreated();
        }
    }

    // -- JavaScript ---------------------------------------------------------

    /**
     * `WebView.evaluateJavascript`: Android's contract is **asynchronous** — the
     * call returns and the `ValueCallback` arrives later. This provider used to
     * answer it synchronously over the wire, which meant an app calling it from
     * `onPageFinished` (as almost every app does) blocked the guest's UI thread
     * for as long as that page's script took. WVFAIR measured what that costs: a
     * busy page held the whole guest for ~2 s, the live probe stopped sampling
     * (`NO_FRESH_TREE`) and every other view's input waited with it. The engine
     * round trip now runs on its own thread and the callback is posted back.
     */
    void evaluateJavascript(String script, ValueCallback<String> callback) {
        if (!mCreated && !mDestroyed) {
            queuePendingCall(() -> evaluateJavascript(script, callback));
            return;
        }
        final JSONObject params = params();
        try {
            params.put("view", mView);
            params.put("script", script);
        } catch (Exception e) {
            if (callback != null) {
                mUi.post(() -> callback.onReceiveValue(null));
            }
            return;
        }
        java.util.concurrent.ExecutorService js;
        synchronized (mJsLock) {
            js = mJsExecutor;
        }
        try {
            js.execute(() -> {
                String value = null;
                try {
                    JSONObject result = mTransport.call("view.evaluateJavascript", params).result();
                    value = result == null ? null : result.optString("valueJson", null);
                } catch (Exception e) {
                    Log.w(TAG, "evaluateJavascript failed: " + e);
                }
                final String v = value;
                if (callback != null) {
                    mUi.post(() -> callback.onReceiveValue(v));
                }
            });
        } catch (java.util.concurrent.RejectedExecutionException e) {
            if (callback != null) {
                mUi.post(() -> callback.onReceiveValue(null));
            }
        }
    }

    /** A short read of the page for a WebView call that must answer at once. */
    String evaluateNow(String script) {
        try {
            return mCreated ? request("view.evaluateJavascript",
                    params().put("script", script).put("timeoutMs", 2000))
                    .optString("valueJson", "null") : "null";
        } catch (Exception e) {
            Log.w(TAG, "page read failed: " + e);
            return "null";
        }
    }

    void addJavascriptInterface(Object object, String name) {
        if (object == null) {
            return;
        }
        if (name == null) {
            throw new NullPointerException("name must not be null");
        }
        // Android exposes **only** `@JavascriptInterface`-annotated methods; the
        // broker enforces the same list (WIRE.md §5.3), so the security rule is
        // decided here, from this process's own reflection, not by the host.
        JavascriptInterfaceBridge bridge = new JavascriptInterfaceBridge(object);
        mInterfaces.put(name, bridge);
        mRemovedInterfaces.remove(name);
        // A real app calls this right after `new WebView(...)`, before the first
        // measure created the engine view. The interface is guest state until
        // then; `ensureCreated` installs every pending one (WIRE v1.1 §4.2).
        if (!mCreated) {
            return;
        }
        sendJavascriptInterface(name, bridge);
    }

    private void sendJavascriptInterface(String name, JavascriptInterfaceBridge bridge) {
        JSONObject params = params();
        try {
            params.put("view", mView);
            params.put("name", name);
            params.put("methods", new JSONArray(bridge.names()));
            mTransport.call("view.addJavascriptInterface", params);
            Log.i(TAG, "view.addJavascriptInterface " + name + " " + bridge.names());
        } catch (Exception e) {
            throw failure("view.addJavascriptInterface", e);
        }
    }

    void removeJavascriptInterface(String name) {
        JavascriptInterfaceBridge removed = mInterfaces.remove(name);
        if (removed != null) {
            mRemovedInterfaces.put(name, removed);
        }
        if (!mCreated) {
            return;
        }
        JSONObject params = params();
        try {
            params.put("view", mView);
            params.put("name", name);
            mTransport.call("view.removeJavascriptInterface", params);
        } catch (Exception e) {
            Log.w(TAG, "removeJavascriptInterface: " + e);
        }
    }

    private static JSONArray rulesArray(String[] rules) {
        JSONArray out = new JSONArray();
        if (rules != null) {
            for (String rule : rules) {
                if (rule != null) {
                    out.put(rule);
                }
            }
        }
        return out;
    }

    WebMessagePort[] createWebMessageChannel() {
        String idA;
        String idB;
        try {
            if (mCreated) {
                JSONObject params = params();
                params.put("view", mView);
                JSONObject result = mTransport.call("webmessage.createChannel", params).result();
                JSONArray ports = result.optJSONArray("ports");
                if (ports == null || ports.length() != 2) {
                    throw new IllegalStateException("webmessage.createChannel returned no ports");
                }
                idA = ports.getString(0);
                idB = ports.getString(1);
            } else {
                int n = NEXT_LOCAL_CHANNEL.incrementAndGet();
                idA = "j" + n + "a";
                idB = "j" + n + "b";
            }
        } catch (Exception e) {
            throw failure("createWebMessageChannel", e);
        }
        MessagePort first = new MessagePort(idA);
        MessagePort second = new MessagePort(idB);
        mPorts.put(idA, first);
        mPorts.put(idB, second);
        return new WebMessagePort[] { first, second };
    }

    void postMessageToMainFrame(WebMessage message, Uri targetOrigin) {
        if (message == null) {
            throw new NullPointerException("message must not be null");
        }
        String data = message.getData();
        if (data == null) {
            data = "";
        }
        WebMessagePort[] ports = message.getPorts();
        List<String> moved = new ArrayList<>();
        List<MessagePort> movedPorts = new ArrayList<>();
        if (ports != null) {
            for (WebMessagePort port : ports) {
                MessagePort owned = ownedPort(port, "postMessage");
                if (!owned.isUsable()) {
                    throw new IllegalStateException("transferred port is closed or transferred");
                }
                moved.add(owned.portId());
                movedPorts.add(owned);
            }
        }
        String target = targetOrigin == null ? "*" : targetOrigin.toString();
        if (target.isEmpty()) {
            target = "*";
        }
        JSONObject params = params();
        try {
            params.put("view", mView);
            params.put("data", data);
            params.put("targetOrigin", target);
            params.put("ports", new JSONArray(moved));
        } catch (Exception e) {
            throw failure("postMessageToMainFrame", e);
        }
        boolean delivered = callMessageOp("webmessage.postToMainFrame", params, "postMessageToMainFrame");
        if (delivered) {
            for (MessagePort port : movedPorts) {
                port.markTransferred();
            }
        }
    }

    private boolean callMessageOp(String op, JSONObject params, String label) {
        if (!mCreated) {
            queuePendingCall(() -> {
                if (!mCreated) {
                    return;
                }
                try {
                    mTransport.call(op, params);
                } catch (Exception e) {
                    Log.w(TAG, label + " failed: " + e);
                }
            });
            return true;
        }
        try {
            JSONObject result = mTransport.call(op, params).result();
            return result.optBoolean("delivered", false);
        } catch (Exception e) {
            throw failure(label, e);
        }
    }

    void addWebMessageListener(String name, String[] rules, InvocationHandler listener) {
        if (name == null || name.isEmpty()) {
            throw new NullPointerException("name must not be null or empty");
        }
        if (listener == null) {
            throw new NullPointerException("listener must not be null");
        }
        Listener record = new Listener(listener, rules == null ? new String[0] : rules.clone());
        mListeners.put(name, record);
        if (mCreated) {
            try {
                sendAddListener(name, record);
            } catch (Exception e) {
                mListeners.remove(name, record);
                throw failure("addWebMessageListener", e);
            }
        }
    }

    private void sendAddListener(String name, Listener record) throws Exception {
        JSONObject params = params();
        params.put("view", mView);
        params.put("name", name);
        params.put("allowedOriginRules", rulesArray(record.rules));
        mTransport.call("view.addWebMessageListener", params);
    }

    void removeWebMessageListener(String name) {
        if (name == null || name.isEmpty()) {
            return;
        }
        Listener removed = mListeners.remove(name);
        if (removed == null || !mCreated) {
            return;
        }
        try {
            JSONObject params = params();
            params.put("view", mView);
            params.put("name", name);
            mTransport.call("view.removeWebMessageListener", params);
        } catch (Exception e) {
            throw failure("removeWebMessageListener", e);
        }
    }

    long addDocumentStartScript(String script, String[] rules) {
        if (script == null) {
            throw new NullPointerException("script must not be null");
        }
        long id = mScriptSeq.incrementAndGet();
        ScriptRecord record = new ScriptRecord(id, script, rules == null ? new String[0] : rules.clone());
        mScripts.put(id, record);
        if (mCreated) {
            try {
                sendStartScript(record);
            } catch (Exception e) {
                mScripts.remove(id, record);
                throw failure("addDocumentStartJavaScript", e);
            }
        }
        return id;
    }

    private void sendStartScript(ScriptRecord record) throws Exception {
        JSONObject params = params();
        params.put("view", mView);
        params.put("script", record.script);
        params.put("allowedOriginRules", rulesArray(record.rules));
        JSONObject result = mTransport.call("view.addDocumentStartScript", params).result();
        long hostId = result.optLong("identifier", -1);
        if (hostId < 0) {
            throw new IllegalStateException("view.addDocumentStartScript returned no identifier");
        }
        record.hostId = hostId;
    }

    void removeDocumentStartScript(long id) {
        ScriptRecord record = mScripts.remove(id);
        if (record == null) {
            return;
        }
        Long hostId = record.hostId;
        if (hostId == null || !mCreated) {
            return;
        }
        try {
            JSONObject params = params();
            params.put("view", mView);
            params.put("identifier", hostId);
            mTransport.call("view.removeDocumentStartScript", params);
        } catch (Exception e) {
            Log.w(TAG, "removeDocumentStartScript failed: " + e);
        }
    }

    private void replayBridgeState() {
        for (Map.Entry<String, Listener> entry : mListeners.entrySet()) {
            try {
                sendAddListener(entry.getKey(), entry.getValue());
            } catch (Exception e) {
                throw failure("view.addWebMessageListener", e);
            }
        }
        for (ScriptRecord record : mScripts.values()) {
            if (record.hostId != null) {
                continue;
            }
            try {
                sendStartScript(record);
            } catch (Exception e) {
                throw failure("view.addDocumentStartScript", e);
            }
        }
    }

    boolean replyToListener(String name, long contextId, String data) {
        if (!mCreated) {
            return false;
        }
        JSONObject params = params();
        try {
            params.put("view", mView);
            params.put("name", name);
            params.put("contextId", contextId);
            params.put("data", data == null ? "" : data);
            JSONObject result = mTransport.call("view.replyToListener", params).result();
            return result.optBoolean("delivered", false);
        } catch (Exception e) {
            throw failure("view.replyToListener", e);
        }
    }

    private MessagePort ownedPort(WebMessagePort port, String label) {
        if (!(port instanceof WebViewChromiumCore.MessagePort)) {
            throw new IllegalArgumentException(label + ": port is not from this WebView");
        }
        MessagePort owned = (MessagePort) port;
        if (owned.owner() != this) {
            throw new IllegalArgumentException(label + ": port belongs to another WebView");
        }
        return owned;
    }

    private List<MessagePort> inboundPorts(JSONArray ids) {
        List<MessagePort> out = new ArrayList<>();
        if (ids == null) {
            return out;
        }
        for (int i = 0; i < ids.length(); i++) {
            String id = ids.optString(i, "");
            if (id.isEmpty()) {
                continue;
            }
            MessagePort port = mPorts.get(id);
            if (port == null) {
                port = new MessagePort(id);
                mPorts.put(id, port);
            }
            out.add(port);
        }
        return out;
    }

    private void callPortOp(String op, JSONObject params, String label) {
        if (mCreated) {
            callPortOpNow(op, params, label, false);
            return;
        }
        queuePendingCall(() -> callPortOpNow(op, params, label, true));
    }

    private void callPortOpNow(String op, JSONObject params, String label, boolean quiet) {
        if (!mCreated) {
            return;
        }
        try {
            mTransport.call(op, params);
        } catch (Exception e) {
            if (quiet) {
                Log.w(TAG, label + " failed: " + e);
            } else {
                throw failure(label, e);
            }
        }
    }

    private static final class Listener {
        final InvocationHandler handler;
        final String[] rules;

        Listener(InvocationHandler handler, String[] rules) {
            this.handler = handler;
            this.rules = rules;
        }
    }

    private static final class ScriptRecord {
        final long id;
        final String script;
        final String[] rules;
        volatile Long hostId;

        ScriptRecord(long id, String script, String[] rules) {
            this.id = id;
            this.script = script;
            this.rules = rules;
        }
    }

    final class MessagePort extends WebMessagePort {
        private final String mPortId;
        private volatile boolean mClosed;
        private volatile boolean mTransferred;
        private volatile boolean mStarted;
        private volatile WebMessageCallback mCallback;
        private volatile Handler mCallbackHandler;

        MessagePort(String id) {
            mPortId = id;
        }

        String portId() {
            return mPortId;
        }

        WebViewChromiumCore owner() {
            return WebViewChromiumCore.this;
        }

        boolean isUsable() {
            return !mClosed && !mTransferred;
        }

        void markTransferred() {
            mTransferred = true;
        }

        private JSONObject portParams(String port, String data, List<String> ports) {
            JSONObject params = params();
            try {
                params.put("view", mView);
                params.put("port", port);
                if (data != null) {
                    params.put("data", data);
                }
                if (ports != null) {
                    params.put("ports", new JSONArray(ports));
                }
            } catch (Exception e) {
                throw failure("WebMessagePort", e);
            }
            return params;
        }

        @Override
        public void postMessage(WebMessage message) {
            if (message == null) {
                throw new NullPointerException("message must not be null");
            }
            if (mClosed) {
                throw new IllegalStateException("WebMessagePort is closed");
            }
            if (mTransferred) {
                throw new IllegalStateException("WebMessagePort is transferred");
            }
            String data = message.getData();
            if (data == null) {
                data = "";
            }
            WebMessagePort[] ports = message.getPorts();
            List<String> moved = new ArrayList<>();
            List<MessagePort> movedPorts = new ArrayList<>();
            if (ports != null) {
                for (WebMessagePort port : ports) {
                    MessagePort owned = ownedPort(port, "postMessage");
                    if (!owned.isUsable()) {
                        throw new IllegalStateException(
                                "transferred port is closed or transferred");
                    }
                    moved.add(owned.portId());
                    movedPorts.add(owned);
                }
            }
            callPortOp(
                    "webmessage.portPost",
                    portParams(mPortId, data, moved),
                    "postMessage");
            for (MessagePort port : movedPorts) {
                port.markTransferred();
            }
        }

        @Override
        public void close() {
            if (mClosed) {
                return;
            }
            mClosed = true;
            mCallback = null;
            if (mTransferred) {
                return;
            }
            callPortOp(
                    "webmessage.portClose",
                    portParams(mPortId, null, null),
                    "close");
        }

        @Override
        public void setWebMessageCallback(WebMessageCallback callback) {
            setWebMessageCallback(callback, null);
        }

        @Override
        public void setWebMessageCallback(WebMessageCallback callback, Handler handler) {
            if (mClosed) {
                throw new IllegalStateException("WebMessagePort is closed");
            }
            if (mTransferred) {
                throw new IllegalStateException("WebMessagePort is transferred");
            }
            mCallback = callback;
            mCallbackHandler = handler;
            if (callback == null || mStarted) {
                return;
            }
            mStarted = true;
            callPortOp(
                    "webmessage.portStart",
                    portParams(mPortId, null, null),
                    "setWebMessageCallback");
        }

        void deliver(String data, List<MessagePort> inbound) {
            WebMessagePort[] ports = inbound.toArray(new WebMessagePort[0]);
            WebMessage message = ports.length == 0
                    ? new WebMessage(data)
                    : new WebMessage(data, ports);
            Handler handler = mCallbackHandler;
            Runnable run = () -> {
                WebMessageCallback callback = mCallback;
                if (callback != null) {
                    callback.onMessage(this, message);
                }
            };
            if (handler != null) {
                handler.post(run);
            } else {
                mUi.post(run);
            }
        }
    }

    /** The page-side call table, resolved on this side at call time. */
    private final class JavascriptInterfaceBridge {
        private final Object target;
        private final Map<String, List<java.lang.reflect.Method>> methods =
                new ConcurrentHashMap<>();

        JavascriptInterfaceBridge(Object target) {
            this.target = target;
            for (java.lang.reflect.Method m : target.getClass().getMethods()) {
                if (m.getAnnotation(JavascriptInterface.class) != null) {
                    m.setAccessible(true);
                    methods.computeIfAbsent(m.getName(), name -> new ArrayList<>()).add(m);
                }
            }
        }

        java.util.List<String> names() {
            return new java.util.ArrayList<>(methods.keySet());
        }

        /** The JSON of the returned value, or null for `undefined`. */
        String invoke(String method, String argsJson) throws Exception {
            List<java.lang.reflect.Method> named = methods.get(method);
            if (named == null) {
                throw new NoSuchMethodException(
                        "not exposed to JavaScript (no @JavascriptInterface): " + method);
            }
            JSONArray args = argsJson == null ? new JSONArray() : new JSONArray(argsJson);
            java.lang.reflect.Method chosen = named.get(0);
            for (java.lang.reflect.Method m : named) {
                if (m.getParameterCount() == args.length()) {
                    chosen = m;
                }
            }
            Class<?>[] types = chosen.getParameterTypes();
            Object[] values = new Object[types.length];
            for (int i = 0; i < types.length; i++) {
                values[i] = coerce(types[i], args.opt(i));
            }
            Object result = chosen.invoke(target, values);
            if (result == null) {
                return null;
            }
            if (result instanceof Boolean || result instanceof Integer || result instanceof Long
                    || result instanceof Short || result instanceof Byte) {
                return String.valueOf(result);
            }
            if (result instanceof Float || result instanceof Double) {
                double number = ((Number) result).doubleValue();
                return Double.isFinite(number) ? JSONObject.numberToString(number) : null;
            }
            if (result instanceof Character) {
                return String.valueOf((int) (Character) result);
            }
            if (result instanceof CharSequence) {
                return JSONObject.quote(result.toString());
            }
            throw new UnsupportedOperationException("ACOS UNSUPPORTED: " + method
                    + " returned a " + result.getClass().getName() + " to JavaScript");
        }

        /** Chromium's conversion of a JavaScript argument to a Java parameter. */
        private Object coerce(Class<?> type, Object raw) {
            if (raw == JSONObject.NULL) {
                raw = null;
            }
            if (type == String.class) {
                return raw == null ? null : raw instanceof Double
                        && (Double) raw == Math.rint((Double) raw) && Math.abs((Double) raw) < 1e15
                        ? String.valueOf(((Double) raw).longValue()) : String.valueOf(raw);
            }
            if (type == boolean.class) {
                return raw instanceof Boolean && (Boolean) raw;
            }
            if (type.isPrimitive()) {
                Number number = raw instanceof Number ? (Number) raw : Integer.valueOf(0);
                if (type == int.class) {
                    return number.intValue();
                }
                if (type == long.class) {
                    return number.longValue();
                }
                if (type == float.class) {
                    return number.floatValue();
                }
                if (type == double.class) {
                    return number.doubleValue();
                }
                if (type == short.class) {
                    return number.shortValue();
                }
                if (type == byte.class) {
                    return number.byteValue();
                }
                return (char) number.intValue();
            }
            if (type.isArray() && raw instanceof JSONArray) {
                Class<?> element = type.getComponentType();
                if (element.isPrimitive() || element == String.class) {
                    JSONArray from = (JSONArray) raw;
                    Object array = java.lang.reflect.Array.newInstance(element, from.length());
                    for (int i = 0; i < from.length(); i++) {
                        java.lang.reflect.Array.set(array, i, coerce(element, from.opt(i)));
                    }
                    return array;
                }
            }
            return null;
        }
    }

    // -- painting -----------------------------------------------------------

    boolean setFrame(byte[] png, long seq) {
        mFrameDraws.incrementAndGet();
        Bitmap decoded = BitmapFactory.decodeByteArray(png, 0, png.length);
        if (decoded == null) {
            Log.w(TAG, "frame did not decode as an image (" + png.length + " bytes)");
            return false;
        }
        Bitmap previous = mFrame;
        boolean changed = previous == null || !previous.sameAs(decoded);
        synchronized (mFrameLock) {
            mFrame = decoded;
            mFrameSeq = seq;
            mFrameDirty = false;
            if (mFrameDirtyDuringFlight) {
                // The page changed while this frame was being produced: pull again
                // instead of painting the pre-change pixels forever (a tap's down
                // and up invalidations can straddle one render).
                mFrameDirtyDuringFlight = false;
                mFrameDirty = true;
            }
            mFrameLock.notifyAll();
        }
        WebView target = mWebView;
        Log.i(TAG, "frame decoded view=" + mView + " " + decoded.getWidth() + "x"
                + decoded.getHeight() + " seq=" + seq + " bytes=" + png.length
                + " attached=" + (target != null && target.isAttachedToWindow())
                + " handler=" + (target == null ? "null" : String.valueOf(target.getHandler())));
        invalidate();
        return changed;
    }

    /** Copy the engine's content size, scroll offset and page scale into the guest. */
    private void updateEngineMetrics(JSONObject result) {
        if (result == null || !result.has("contentHeight")) {
            return;
        }
        mContentWidth = result.optInt("contentWidth", mContentWidth);
        mContentHeight = result.optInt("contentHeight", mContentHeight);
        final int oldScrollX = mScrollX;
        final int oldScrollY = mScrollY;
        final int scrollX = result.optInt("scrollX", mEngineScrollX);
        final int scrollY = result.optInt("scrollY", mEngineScrollY);
        mEngineScrollX = scrollX;
        mEngineScrollY = scrollY;
        mHasEngineMetrics = true;
        if (scrollX != oldScrollX || scrollY != oldScrollY) {
            mScrollX = scrollX;
            mScrollY = scrollY;
            mUi.post(() -> {
                WebView view = mWebView;
                WebView.PrivateAccess access = mWebViewPrivate;
                if (view == null || access == null || !mCreated) {
                    return;
                }
                mEngineScrollSync = true;
                try {
                    access.setScrollXRaw(scrollX);
                    access.setScrollYRaw(scrollY);
                    access.onScrollChanged(scrollX, scrollY, oldScrollX, oldScrollY);
                } finally {
                    mEngineScrollSync = false;
                }
            });
        }
        int width = (int) Math.ceil(result.optDouble("contentCssWidth", mContentCssWidth));
        int height = (int) Math.ceil(result.optDouble("contentCssHeight", mContentCssHeight));
        int preferred = (int) Math.ceil(
                result.optDouble("preferredCssHeight", mPreferredCssHeight));
        boolean resized = width != mContentCssWidth || height != mContentCssHeight;
        boolean refit = preferred != mPreferredCssHeight;
        mContentCssWidth = width;
        mContentCssHeight = height;
        mPreferredCssHeight = preferred;
        if (resized || refit) {
            mUi.post(() -> {
                WebView view = mWebView;
                if (view == null || !mCreated) {
                    return;
                }
                if (refit && mFitContent && mFitSteps++ < MAX_FIT_STEPS) {
                    view.requestLayout();
                }
                view.invalidate();
            });
        }
        setPageScale((float) result.optDouble("scale", mPageScale));
    }

    private void setPageScale(float scale) {
        float old = mPageScale;
        if (Math.abs(old - scale) < 0.0001f) {
            return;
        }
        mPageScale = scale;
        mUi.post(() -> {
            WebViewClient client = mClient;
            if (client != null && mCreated) {
                client.onScaleChanged(mWebView, old * mDensity, scale * mDensity);
            }
        });
    }

    void refreshScrollMetrics() {
        if (!mCreated || mDestroyed) {
            return;
        }
        inBackground("view.metrics", () -> updateEngineMetrics(request("view.metrics", params())));
    }

    /** A View without a height draws no frame, so its content size is read here. */
    private void refreshMetrics() {
        if (!mCreated || !(mFitContent || mHeight <= 0)
                || !mMetricsInFlight.compareAndSet(false, true)) {
            return;
        }
        inBackground("view.metrics", () -> {
            try {
                updateEngineMetrics(request("view.metrics", params()));
            } finally {
                mMetricsInFlight.set(false);
            }
        });
    }

    private interface Work {
        void run() throws Exception;
    }

    private void inBackground(String name, Work work) {
        Thread thread = new Thread(() -> {
            try {
                work.run();
            } catch (Exception e) {
                Log.w(TAG, name + " failed: " + e);
            }
        }, "acos-webview-work");
        thread.setDaemon(true);
        thread.start();
    }

    /** One request about this view, on the calling thread. */
    JSONObject request(String op, JSONObject params) throws Exception {
        JSONObject result = mTransport.call(op, params.put("view", mView)).result();
        return result == null ? params() : result;
    }

    int contentHeight() {
        return mContentCssHeight;
    }

    int contentWidth() {
        return mContentCssWidth;
    }

    float pageScale() {
        return mPageScale;
    }

    float touchCssX() {
        return mTouchX / (mDensity * mPageScale);
    }

    float touchCssY() {
        return mTouchY / (mDensity * mPageScale);
    }

    AcosPageTools tools() {
        return mTools;
    }

    // -- zoom ---------------------------------------------------------------

    View zoomControls() {
        WebView view = mWebView;
        return mSupportZoom && view != null ? new View(view.getContext()) : null;
    }

    /** Scroll the page so that `rect`, in View coordinates, is on screen. */
    boolean requestChildRectangleOnScreen(View child, Rect rect, boolean immediate) {
        if (!mCreated || rect == null || mWidth <= 0 || mHeight <= 0) {
            return false;
        }
        int maxX = Math.max(0, mContentWidth - mWidth);
        int maxY = Math.max(0, mContentHeight - mHeight);
        int targetX = Math.max(0, Math.min(maxX,
                mEngineScrollX + rect.centerX() - mWidth / 2));
        int targetY = Math.max(0, Math.min(maxY,
                mEngineScrollY + rect.centerY() - mHeight / 2));
        if (targetX == mEngineScrollX && targetY == mEngineScrollY) {
            return false;
        }
        try {
            JSONObject result = request("view.scrollTo",
                    params().put("x", targetX).put("y", targetY));
            updateEngineMetrics(result);
            return true;
        } catch (Exception e) {
            Log.w(TAG, "view.scrollTo failed: " + e);
            return false;
        }
    }

    /** Zoom by a factor. A factor of 1 only reads the limits. */
    private JSONObject zoom(String key, double value) {
        try {
            JSONObject result = request("view.zoom", params().put(key, value));
            setPageScale((float) result.optDouble("scale", mPageScale));
            return result;
        } catch (Exception e) {
            Log.w(TAG, "view.zoom failed: " + e);
            return params();
        }
    }

    boolean canZoomIn() {
        JSONObject limits = mCreated ? zoom("factor", 1) : params();
        return limits.optBoolean("scalable", false)
                && limits.optDouble("max", 0) - limits.optDouble("scale", 0) > 0.007;
    }

    boolean canZoomOut() {
        JSONObject limits = mCreated ? zoom("factor", 1) : params();
        return limits.optBoolean("scalable", false)
                && limits.optDouble("scale", 0) - limits.optDouble("min", 0) > 0.007;
    }

    boolean zoomBy(float factor) {
        JSONObject result = mCreated ? zoom("factor", factor) : params();
        return result.optDouble("scale", 1) != result.optDouble("previous", 1);
    }

    void setInitialScale(int percent) {
        mInitialScale = percent;
        if (mCreated) {
            inBackground("view.zoom", this::applyInitialScale);
        }
    }

    private void applyInitialScale() {
        if (mInitialScale > 0) {
            zoom("scale", mInitialScale / 100.0 / mDensity);
        }
    }

    // -- frames the app waits for ---------------------------------------------

    void insertVisualStateCallback(long id, WebView.VisualStateCallback callback) {
        afterNextFrame(() -> callback.onComplete(id));
    }

    /** Run {@code done} on the UI thread once a frame holds the page as it is now. */
    private void afterNextFrame(Runnable done) {
        if (!mCreated) {
            if (!mDestroyed) {
                queuePendingCall(() -> afterNextFrame(done));
            }
            return;
        }
        if (!renderable() || mHeight <= 0) {
            inBackground("view.metrics", () -> {
                updateEngineMetrics(request("view.metrics", params()));
                postIfCreated(done);
            });
            return;
        }
        synchronized (mVisualCallbacks) {
            mVisualCallbacks.add(done);
        }
        synchronized (mFrameLock) {
            if (mFrameInFlight) {
                mFrameDirtyDuringFlight = true;
            }
            mFrameDirty = true;
        }
        requestFrame();
        invalidate();
    }

    /** Post a page callback that a destroy() in between must silence. */
    private void postIfCreated(Runnable callback) {
        mUi.post(() -> {
            if (mCreated) {
                callback.run();
            }
        });
    }

    void setPictureListener(WebView.PictureListener listener) {
        mPictureListener = listener;
    }

    /** Flush queued page scripts and wait for a compositor frame that follows them. */
    private void awaitFreshFrame() {
        java.util.concurrent.ExecutorService js = mJsExecutor;
        try {
            js.submit(() -> {}).get(1500, java.util.concurrent.TimeUnit.MILLISECONDS);
        } catch (Exception ignored) {
        }
        long deadline = android.os.SystemClock.uptimeMillis() + 1500;
        synchronized (mFrameLock) {
            while (mFrameInFlight) {
                long left = deadline - android.os.SystemClock.uptimeMillis();
                if (left <= 0) {
                    break;
                }
                try {
                    mFrameLock.wait(Math.min(left, 25));
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                    return;
                }
            }
        }
        long startSeq = mFrameSeq;
        while (android.os.SystemClock.uptimeMillis() < deadline) {
            synchronized (mFrameLock) {
                if (mFrameSeq != startSeq && !mFrameDirty && !mFrameInFlight) {
                    return;
                }
                if (!mFrameInFlight) {
                    mFrameDirty = true;
                }
            }
            requestFrame();
            synchronized (mFrameLock) {
                if (mFrameSeq != startSeq && !mFrameDirty && !mFrameInFlight) {
                    return;
                }
                long left = deadline - android.os.SystemClock.uptimeMillis();
                if (left <= 0) {
                    return;
                }
                try {
                    mFrameLock.wait(Math.min(left, 25));
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                    return;
                }
            }
        }
    }

    android.graphics.Picture capturePicture() {
        awaitFreshFrame();
        android.graphics.Picture picture = new android.graphics.Picture();
        Canvas canvas = picture.beginRecording(Math.max(mWidth, 1), Math.max(mHeight, 1));
        canvas.drawColor(mBackgroundColor);
        Bitmap frame = mFrame;
        if (frame != null) {
            canvas.drawBitmap(frame, null, new Rect(0, 0, mWidth, mHeight), mPaint);
        }
        picture.endRecording();
        return picture;
    }

    android.print.PrintDocumentAdapter createPrintDocumentAdapter(String documentName) {
        return new AcosPrintDocumentAdapter(this, documentName);
    }

    String printToPdf(JSONObject options) throws Exception {
        return request("view.printToPdf", params().put("options", options)).getString("data");
    }

    void saveWebArchive(String basename, boolean autoname, ValueCallback<String> callback) {
        inBackground("view.archive", () -> {
            String saved = mTools.saveArchive(basename, autoname, mUrl);
            if (callback != null) {
                mUi.post(() -> callback.onReceiveValue(saved));
            }
        });
    }

    // -- page dialogs, errors and storage --------------------------------------

    void answerDialog(boolean accept, String text) {
        inBackground("view.answerDialog", () -> request("view.answerDialog",
                params().put("accept", accept).put("text", text == null ? "" : text)));
    }

    void answerFileChooser(String requestId, android.net.Uri[] uris) {
        inBackground("view.answerFileChooser", () -> {
            android.content.Context ctx = mWebView == null ? null : mWebView.getContext();
            org.json.JSONArray files = AcosFileChooser.encodeUris(ctx, uris);
            request("view.answerFileChooser", params()
                    .put("requestId", requestId)
                    .put("files", files));
        });
    }

    /** Android calls the newer callback, and its default calls the older one for the page. */
    private void reportError(WebViewClient client, String url, String message,
            String method, boolean mainFrame) {
        String refusal = mRefusals.remove(url);
        client.onReceivedError(mWebView,
                new AcosWebResourceRequest(
                        url, method, Collections.emptyMap(), mainFrame, false, false),
                new AcosWebResourceError(refusal == null ? message : refusal));
    }

    /** `*` clears every origin. Without a live page it happens before the next one loads. */
    static void clearStorage(String origin) {
        java.util.List<WebViewChromiumCore> live = new ArrayList<>();
        java.util.List<String> snapshots = new ArrayList<>();
        for (WebViewChromiumCore core : sCores.values()) {
            if (core.mCreated) {
                live.add(core);
                String quoted = JSONObject.quote(origin == null ? "" : origin);
                snapshots.add(core.evaluateNow(
                        "(" + quoted + " === '*' || location.origin === " + quoted
                                + ") ? JSON.stringify(Object.entries(localStorage)) : null"));
            }
        }
        boolean cleared = false;
        for (WebViewChromiumCore core : live) {
            if (cleared) {
                break;
            }
            try {
                core.request("view.clearStorage", core.params().put("origin", origin));
                cleared = true;
            } catch (Exception e) {
                throw failure("WebStorage.delete", e);
            }
        }
        if (live.isEmpty() && "*".equals(origin)) {
            sClearStorage = true;
        }
        for (int i = 0; i < live.size(); i++) {
            String raw = snapshots.get(i);
            if (raw == null || "null".equals(raw)) {
                continue;
            }
            try {
                Object parsed = new org.json.JSONTokener(raw).nextValue();
                JSONArray pairs = new JSONArray(String.valueOf(parsed));
                for (int j = 0; j < pairs.length(); j++) {
                    JSONArray pair = pairs.getJSONArray(j);
                    live.get(i).evaluateNow("localStorage.setItem("
                            + JSONObject.quote(pair.getString(0)) + ","
                            + JSONObject.quote(pair.getString(1)) + ")");
                }
            } catch (Exception ignored) {
            }
        }
    }

    static void storageUsage(String origin, String field, ValueCallback<Long> callback) {
        for (WebViewChromiumCore core : sCores.values()) {
            if (core.mCreated) {
                core.inBackground("view.storageUsage", () -> {
                    long value = core.request("view.storageUsage",
                            core.params().put("origin", origin)).optLong(field, 0);
                    core.mUi.post(() -> callback.onReceiveValue(value));
                });
                return;
            }
        }
        callback.onReceiveValue(0L);
    }

    /**
     * The ax snapshot behind the accessibility provider is stale. The refresh
     * runs on a transport thread: the ACOS UI-tree probe walks View
     * accessibility nodes on the UI thread, and a synchronous `ax` round trip
     * there stalls every frame (measured: the launch live-frame probe timed out
     * with "Skipped 1800 frames"). The provider therefore serves the last known
     * snapshot and refreshes it off the UI thread.
     */
    private void invalidateAxSnapshot() {
        invalidateAxSnapshot(false);
    }

    private void invalidateAxSnapshot(boolean forceSync) {
        synchronized (mAxLock) {
            mAxStale = true;
            if (forceSync) {
                mAxForceSync = true;
            }
        }
        requestAxRefresh();
    }

    private void requestAxRefresh() {
        synchronized (mAxLock) {
            if (mAxInFlight || !mCreated) {
                return;
            }
            mAxInFlight = true;
        }
        final long seq;
        synchronized (mAxLock) {
            seq = ++mAxReadSeq;
        }
        Thread refresh = new Thread(() -> {
            try {
                JSONObject params = params();
                params.put("view", mView);
                JSONObject result = mTransport.call("ax", params).result();
                synchronized (mAxLock) {
                    if (seq >= mAxSnapshotSeq) {
                        mAxSnapshot = result;
                        mAxSnapshotSeq = seq;
                        mAxStale = false;
                    }
                    mAxLock.notifyAll();
                }
            } catch (Exception e) {
                Log.w(TAG, "ax refresh failed: " + e);
            } finally {
                synchronized (mAxLock) {
                    mAxInFlight = false;
                    mAxLock.notifyAll();
                }
            }
        }, "acos-webview-ax");
        refresh.setDaemon(true);
        refresh.start();
    }

    /**
     * `ViewDelegate.onDraw`: paint the last frame at the View's own size
     * (letterboxed into it, `FILTER_BITMAP`) and, per `WIRE.md` §4.2, ask the
     * engine for the next one when something invalidated it. The pull is
     * coalesced — at most one `render` in flight, never one per pixel.
     */
    void onDraw(Canvas canvas) {
        WebView view = mWebView;
        int w = view == null ? mWidth : view.getWidth();
        int h = view == null ? mHeight : view.getHeight();
        if (w <= 0 || h <= 0) {
            return;
        }
        if (mDraws.getAndIncrement() < 3) {
            Log.i(TAG, "onDraw view=" + mView + " " + w + "x" + h + " dirty=" + mFrameDirty
                    + " frame=" + (mFrame == null ? "none" : "present")
                    + " renderable=" + renderable()
                    + " attached=" + (view != null && view.isAttachedToWindow()));
        }
        if (mBackgroundColor != 0) {
            canvas.drawRect(0, 0, w, h, mBackgroundPaint);
        }
        if (mFrameDraws.get() < 3) {
            android.graphics.Rect clip = new android.graphics.Rect();
            canvas.getClipBounds(clip);
            Log.i(TAG, "onDraw canvas=" + canvas.getClass().getName() + " clip=" + clip
                    + " bg=" + Integer.toHexString(mBackgroundColor));
        }
        Bitmap frame = mFrame;
        if (frame != null) {
            Rect src = new Rect(0, 0, frame.getWidth(), frame.getHeight());
            Rect dst = new Rect(0, 0, w, h);
            try {
                canvas.drawBitmap(frame, src, dst, mPaint);
                if (mFrameDrawLogs.getAndIncrement() < 5) {
                    Log.i(TAG, "drawBitmap " + frame.getWidth() + "x" + frame.getHeight()
                            + " -> " + w + "x" + h + " config=" + frame.getConfig()
                            + " hw=" + canvas.isHardwareAccelerated()
                            + " recycled=" + frame.isRecycled());
                }
            } catch (Throwable t) {
                Log.w(TAG, "drawBitmap failed: " + t, t);
            }
        }
        requestFrame();
    }

    void drawFullscreenFrame(Canvas canvas, int w, int h) {
        if (w <= 0 || h <= 0) {
            return;
        }
        if (mBackgroundColor != 0) {
            canvas.drawRect(0, 0, w, h, mBackgroundPaint);
        }
        Bitmap frame = mFrame;
        if (frame != null) {
            Rect src = new Rect(0, 0, frame.getWidth(), frame.getHeight());
            Rect dst = new Rect(0, 0, w, h);
            canvas.drawBitmap(frame, src, dst, mPaint);
        }
        requestFrame();
    }

    private boolean pumpFrame(boolean changed) {
        long now = android.os.SystemClock.uptimeMillis();
        synchronized (mFrameLock) {
            if (mPumpFrames == 0) {
                mPumpStart = now;
            }
            if (changed) {
                mPumpStable = 0;
            } else {
                mPumpStable++;
            }
            if (mPumpStable >= PUMP_MAX_STABLE
                    || now - mPumpStart > PUMP_MAX_MS
                    || mPumpFrames >= PUMP_MAX_FRAMES) {
                return false;
            }
            mPumpFrames++;
            return true;
        }
    }

    private void resetPump() {
        synchronized (mFrameLock) {
            mPumpFrames = 0;
            mPumpStable = 0;
        }
    }

    /** One `render` per invalidation, and only while the View can be seen. */
    private void requestFrame() {
        if (!renderable() || !mFrameDirty) {
            return;
        }
        synchronized (mFrameLock) {
            if (mFrameInFlight || !mFrameDirty) {
                return;
            }
            mFrameInFlight = true;
        }
        mFrameRequests++;
        Log.i(TAG, "requestFrame view=" + mView + " " + mWidth + "x" + mHeight + " frame="
                + (mFrame == null ? "none" : mFrame.getWidth() + "x" + mFrame.getHeight())
                + " -> render #" + mFrameRequests);
        Thread pull = new Thread(() -> {
            final List<Runnable> waiting;
            synchronized (mVisualCallbacks) {
                waiting = new ArrayList<>(mVisualCallbacks);
            }
            try {
                AcosWebViewTransport.Frame f = mTransport.render(mView);
                JSONObject result = f.result();
                long seq = result == null ? 0 : result.optLong("seq", 0);
                boolean hasDamage = result != null && result.optBoolean("hasDamage", false);
                updateEngineMetrics(result);
                if (f.blob != null && f.blob.length > 0) {
                    boolean changed = setFrame(f.blob, seq);
                    synchronized (mVisualCallbacks) {
                        mVisualCallbacks.removeAll(waiting);
                    }
                    for (Runnable done : waiting) {
                        postIfCreated(done);
                    }
                    WebView.PictureListener pictures = mPictureListener;
                    if (pictures != null) {
                        postIfCreated(() -> pictures.onNewPicture(mWebView, null));
                    }
                    if (hasDamage && pumpFrame(changed)) {
                        synchronized (mFrameLock) {
                            mFrameDirty = true;
                        }
                        mUi.postDelayed(() -> invalidate(), 16);
                    }
                } else {
                    Log.w(TAG, "render returned no frame data");
                }
                // A new frame can carry new page text: the previous ax
                // snapshot must not answer the next tree read.
                invalidateAxSnapshot();
            } catch (IOException e) {
                Log.w(TAG, "render failed: " + e);
                // A transient engine state (`FRAME_FAILED`, retryable
                // INTERNAL) must not end the frame pipeline: schedule one more
                // pull after a short delay, bounded so a broken engine fails
                // visibly instead of spinning.
                if (mFrameRetries++ < 20) {
                    mFrameDirty = true;
                    mUi.postDelayed(() -> {
                        invalidate();
                    }, 100);
                }
            } finally {
                synchronized (mFrameLock) {
                    mFrameInFlight = false;
                    mFrameLock.notifyAll();
                }
                boolean wanted;
                synchronized (mVisualCallbacks) {
                    wanted = !mVisualCallbacks.isEmpty();
                }
                if (mFrameDirtyDuringFlight || wanted) {
                    mUi.postDelayed(() -> {
                        mFrameDirty = true;
                        if (wanted) {
                            requestFrame();
                        }
                        invalidate();
                    }, 30);
                }
            }
        }, "acos-webview-frame");
        pull.setDaemon(true);
        pull.start();
    }

    // -- input --------------------------------------------------------------

    /** `ViewDelegate.onTouchEvent` -> `input.touch` (`WIRE.md` §4.2). */
    boolean onTouchEvent(MotionEvent event) {
        trackTouch(event);
        JSONObject params = params();
        try {
            params.put("view", mView);
            params.put("action", actionName(event.getActionMasked()));
            JSONArray points = new JSONArray();
            for (int i = 0; i < event.getPointerCount(); i++) {
                JSONObject point = new JSONObject();
                point.put("id", event.getPointerId(i));
                point.put("x", (double) event.getX(i));
                point.put("y", (double) event.getY(i));
                point.put("force", (double) event.getPressure(i));
                points.put(point);
            }
            params.put("points", points);
            mTransport.call("input.touch", params);
            invalidateAxSnapshot(true);
        } catch (Exception e) {
            Log.w(TAG, "input.touch failed: " + e);
        }
        return true;
    }

    /** The last touch point, for the hit test, and Android's long press on the page. */
    private void trackTouch(MotionEvent event) {
        WebView view = mWebView;
        if (view == null) {
            return;
        }
        int action = event.getActionMasked();
        mTouchX = event.getX();
        mTouchY = event.getY();
        if (action == MotionEvent.ACTION_DOWN) {
            mTouchDownX = mTouchX;
            mTouchDownY = mTouchY;
            if (view.isFocusableInTouchMode() && !view.isFocused()) {
                view.requestFocus();
            }
            mUi.postDelayed(mLongPress, android.view.ViewConfiguration.getLongPressTimeout());
        } else if (action != MotionEvent.ACTION_MOVE
                || Math.hypot(mTouchX - mTouchDownX, mTouchY - mTouchDownY)
                        > android.view.ViewConfiguration.get(view.getContext()).getScaledTouchSlop()) {
            mUi.removeCallbacks(mLongPress);
        }
    }

    // -- keys and wheel -------------------------------------------------------

    /** Route a key through the View chain (OnKeyListener, then onKeyDown/onKeyUp). */
    boolean dispatchKeyEvent(android.view.KeyEvent event) {
        WebView.PrivateAccess access = mWebViewPrivate;
        if (access != null) {
            return access.super_dispatchKeyEvent(event);
        }
        int action = event.getAction();
        if (action == android.view.KeyEvent.ACTION_DOWN) {
            return onKey(event, true);
        }
        if (action == android.view.KeyEvent.ACTION_UP) {
            return onKey(event, false);
        }
        return false;
    }

    /** Send a key to the page. False leaves it to the app (Back, volume, media keys). */
    boolean onKey(android.view.KeyEvent event, boolean down) {
        WebViewClient client = mClient;
        if (client != null && client.shouldOverrideKeyEvent(mWebView, event)) {
            return false;
        }
        return sendKeyToPage(event, down);
    }

    private boolean sendKeyToPage(android.view.KeyEvent event, boolean down) {
        if (!mCreated) {
            return false;
        }
        try {
            JSONObject key = AcosKeys.request(event, down);
            if (key == null) {
                return false;
            }
            sendInput("input.key", key);
            if (mBridgeInFlight.get() > 0) {
                mUi.removeCallbacks(mUnresponsiveCheck);
                mUi.postDelayed(mUnresponsiveCheck, 150);
            }
            final android.view.KeyEvent unhandled = new android.view.KeyEvent(event);
            final WebViewClient notifyClient = mClient;
            mUi.post(() -> {
                if (notifyClient != null && mWebView != null && mClient == notifyClient) {
                    notifyClient.onUnhandledKeyEvent(mWebView, unhandled);
                }
            });
            return true;
        } catch (org.json.JSONException e) {
            throw failure("input.key", e);
        }
    }

    boolean onGenericMotionEvent(MotionEvent event) {
        WebView.PrivateAccess access = mWebViewPrivate;
        if (mCreated && access != null && event.getActionMasked() == MotionEvent.ACTION_SCROLL
                && event.isFromSource(android.view.InputDevice.SOURCE_CLASS_POINTER)) {
            try {
                sendInput("input.scroll", params()
                        .put("x", (double) event.getX()).put("y", (double) event.getY())
                        .put("dx", -(double) event.getAxisValue(MotionEvent.AXIS_HSCROLL)
                                * access.getHorizontalScrollFactor())
                        .put("dy", -(double) event.getAxisValue(MotionEvent.AXIS_VSCROLL)
                                * access.getVerticalScrollFactor()));
                return true;
            } catch (org.json.JSONException e) {
                throw failure("input.scroll", e);
            }
        }
        return access != null && access.super_onGenericMotionEvent(event);
    }

    private void sendInput(String op, JSONObject params) {
        sInput.execute(() -> {
            try {
                syncFocus();
                request(op, params);
                invalidateAxSnapshot(true);
            } catch (Exception e) {
                Log.w(TAG, op + " failed: " + e);
            }
        });
    }

    boolean onHoverEvent(MotionEvent event) {
        WebView.PrivateAccess access = mWebViewPrivate;
        return access != null && access.super_onHoverEvent(event);
    }

    boolean performAccessibilityAction(int action, android.os.Bundle arguments) {
        WebView.PrivateAccess access = mWebViewPrivate;
        return access != null && access.super_performAccessibilityAction(action, arguments);
    }

    boolean performLongClick() {
        WebView view = mWebView;
        WebView.PrivateAccess access = mWebViewPrivate;
        return view != null && view.getParent() != null && access != null
                && access.super_performLongClick();
    }

    private static String actionName(int action) {
        switch (action) {
            case MotionEvent.ACTION_DOWN:
                return "down";
            case MotionEvent.ACTION_MOVE:
                return "move";
            case MotionEvent.ACTION_UP:
                return "up";
            default:
                return "cancel";
        }
    }

    /**
     * `ScrollDelegate.computeScroll`: the guest's own scroller has nothing to
     * advance (a WebView's scrolling is the engine's, and `flingScroll` is still
     * unsupported), so there is nothing to compute here. Reported in
     * `WIRE-ADDITIONS.md` §4: a real engine scroll needs a scroll-position
     * message, which WIRE v1 does not have.
     */
    void computeScroll() {
        // Nothing to advance: no guest scroller, no engine scroll request.
    }

    /**
     * `ScrollDelegate.compute*ScrollRange/Offset/Extent`.
     *
     * <p>v1.1 carries the engine's content size and scroll offset in every
     * `render` response (`contentWidth`, `contentHeight`, `scrollX`, `scrollY`),
     * so once one frame has arrived these answer from engine truth. Before the
     * first report the guest's own geometry is the only honest answer: the View
     * is as big as its viewport and has not scrolled. Never a fabricated content
     * height -- that would draw a scrollbar for a range nobody measured.
     */
    int computeHorizontalScrollRange() {
        return mHasEngineMetrics ? Math.max(mContentWidth, mWidth) : mWidth;
    }

    int computeHorizontalScrollOffset() {
        return mHasEngineMetrics ? mEngineScrollX : mScrollX;
    }

    int computeVerticalScrollRange() {
        return mHasEngineMetrics ? Math.max(mContentHeight, mHeight) : mHeight;
    }

    int computeVerticalScrollOffset() {
        return mHasEngineMetrics ? mEngineScrollY : mScrollY;
    }

    int computeVerticalScrollExtent() {
        return mHeight;
    }

    /**
     * `ViewDelegate.onScrollChanged` / `View.scrollTo`. The page's scroll is the
     * engine's; v1.1 `view.scrollTo` moves it and answers with engine metrics,
     * so the guest copies the engine's answer back instead of inventing one.
     */
    void onScrolled(int x, int y) {
        mScrollX = x;
        mScrollY = y;
        if (!mCreated || mEngineScrollSync) {
            return;
        }
        JSONObject params = params();
        try {
            params.put("view", mView);
            params.put("x", x);
            params.put("y", y);
            JSONObject result = mTransport.call("view.scrollTo", params).result();
            updateEngineMetrics(result);
        } catch (Exception e) {
            Log.w(TAG, "view.scrollTo failed: " + e);
        }
    }

    int scrollX() {
        return mScrollX;
    }

    int scrollY() {
        return mScrollY;
    }

    /** `WebViewDelegate.onMovedToDisplay` / `onConfigurationChanged`: density. */
    void onConfigurationChanged(Configuration config) {
        updateDensity(config);
    }

    void onMovedToDisplay(int displayId, Configuration config) {
        updateDensity(config);
    }

    private void updateDensity(Configuration config) {
        WebView view = mWebView;
        if (config == null || view == null) {
            return;
        }
        float density = view.getResources().getDisplayMetrics().density;
        if (density == mDensity) {
            return;
        }
        mDensity = density;
        if (!mCreated || mWidth <= 0) {
            return;
        }
        // A density change is a viewport change (`WIRE.md` §4.2 carries
        // `density`), so it is re-sent with the same pixel size.
        mLayoutWidth = 0;
        sendViewport(mWidth, mHeight);
    }

    /** `ViewDelegate.findFocus`: the framework's own answer stands. */
    View findFocus(View superFocus) {
        return superFocus;
    }

    /**
     * `ViewDelegate.onCheckIsTextEditor`: true when the page reports a focused
     * editable field through v1.1 `view.focusChanged` (WIRE.md §5.1). The
     * report is the page's own `document.activeElement`, not a guess.
     */
    boolean isTextEditor() {
        return mTextEditorFocused;
    }

    /**
     * `ViewDelegate.onCreateInputConnection`: an IME connection that commits
     * text through `input.text` (WIRE.md §4.2). Only while the page has a
     * focused editable field; otherwise `null` is the honest answer.
     */
    InputConnection onCreateInputConnection(EditorInfo outAttrs) {
        if (!mTextEditorFocused || mWebView == null) {
            return null;
        }
        if (outAttrs != null) {
            outAttrs.inputType = android.text.InputType.TYPE_CLASS_TEXT
                    | android.text.InputType.TYPE_TEXT_FLAG_MULTI_LINE;
            outAttrs.imeOptions = EditorInfo.IME_ACTION_NONE;
            outAttrs.initialSelStart = 0;
            outAttrs.initialSelEnd = 0;
        }
        return new BaseInputConnection(mWebView, true) {
            @Override
            public boolean commitText(CharSequence text, int newCursorPosition) {
                sendInputText(text == null ? "" : text.toString());
                return true;
            }

            @Override
            public boolean setComposingText(CharSequence text, int newCursorPosition) {
                // v1.1 has no composing-span message; the composed text is sent
                // as committed text rather than pretending a composition exists.
                sendInputText(text == null ? "" : text.toString());
                return true;
            }

            @Override
            public boolean deleteSurroundingText(int before, int after) {
                pressKeys(android.view.KeyEvent.KEYCODE_DEL, before);
                pressKeys(android.view.KeyEvent.KEYCODE_FORWARD_DEL, after);
                return true;
            }

            @Override
            public boolean performEditorAction(int action) {
                pressKeys(android.view.KeyEvent.KEYCODE_ENTER, 1);
                return true;
            }

            @Override
            public boolean finishComposingText() {
                return true;
            }
        };
    }

    private void pressKeys(int keyCode, int times) {
        for (int i = 0; i < times; i++) {
            try {
                sendInput("input.key", AcosKeys.request(new android.view.KeyEvent(
                        android.view.KeyEvent.ACTION_DOWN, keyCode), true).put("action", "press"));
            } catch (org.json.JSONException e) {
                throw failure("input.key", e);
            }
        }
    }

    private void sendInputText(String text) {
        if (text.isEmpty()) {
            return;
        }
        JSONObject params = params();
        try {
            params.put("view", mView);
            params.put("text", text);
            syncFocus();
            mTransport.call("input.text", params);
            invalidateAxSnapshot(true);
        } catch (Exception e) {
            Log.w(TAG, "input.text failed: " + e);
        }
    }

    // -- accessibility: the page's ax tree as virtual View nodes -------------

    /**
     * `ViewDelegate.getAccessibilityNodeProvider` (v1.1): the page's `ax` tree
     * exposed as virtual descendants of the WebView, so the ACOS UI tree (which
     * walks View accessibility node infos) can see page text and tap it.
     */
    AccessibilityNodeProvider getAccessibilityNodeProvider() {
        if (!mCreated) {
            return null;
        }
        synchronized (mAxLock) {
            if (mAxProvider == null) {
                mAxProvider = new AxProvider();
            }
            return mAxProvider;
        }
    }

    private final class AxProvider extends AccessibilityNodeProvider {
        @Override
        public AccessibilityNodeInfo createAccessibilityNodeInfo(int virtualViewId) {
            try {
                JSONObject snapshot = axSnapshot();
                if (snapshot == null) {
                    return null;
                }
                JSONArray nodes = snapshot.optJSONArray("nodes");
                if (nodes == null || nodes.length() == 0) {
                    return virtualViewId == HOST_VIEW_ID ? hostNode() : null;
                }
                int rootIndex = rootIndex(nodes);
                if (virtualViewId == HOST_VIEW_ID) {
                    AccessibilityNodeInfo info = hostNode();
                    for (int i = 0; i < nodes.length(); i++) {
                        if (i == rootIndex) {
                            continue;
                        }
                        JSONObject node = nodes.optJSONObject(i);
                        if (node == null) {
                            continue;
                        }
                        long parent = node.optLong("parent_id", Long.MIN_VALUE);
                        if (parent == Long.MIN_VALUE || parent == nodeId(nodes, rootIndex)
                                || indexOf(nodes, parent) < 0) {
                            info.addChild(mWebView, i + 1);
                        }
                    }
                    return info;
                }
                int index = virtualViewId - 1;
                if (index < 0 || index >= nodes.length() || index == rootIndex) {
                    return null;
                }
                return nodeInfo(nodes, index, rootIndex);
            } catch (Exception e) {
                Log.w(TAG, "ax virtual node " + virtualViewId + " failed: " + e);
                return null;
            }
        }

        @Override
        public java.util.List<AccessibilityNodeInfo> findAccessibilityNodeInfosByText(
                String text, int virtualViewId) {
            java.util.List<AccessibilityNodeInfo> out = new java.util.ArrayList<>();
            try {
                JSONObject snapshot = axSnapshot();
                JSONArray nodes = snapshot == null ? null : snapshot.optJSONArray("nodes");
                if (nodes == null || text == null) {
                    return out;
                }
                String needle = text.toLowerCase(java.util.Locale.ROOT);
                int rootIndex = rootIndex(nodes);
                for (int i = 0; i < nodes.length(); i++) {
                    if (i == rootIndex) {
                        continue;
                    }
                    JSONObject node = nodes.optJSONObject(i);
                    String name = node == null ? "" : optStr(node, "name");
                    if (name.toLowerCase(java.util.Locale.ROOT).contains(needle)) {
                        AccessibilityNodeInfo info = nodeInfo(nodes, i, rootIndex);
                        if (info != null) {
                            out.add(info);
                        }
                    }
                }
            } catch (Exception e) {
                Log.w(TAG, "findAccessibilityNodeInfosByText failed: " + e);
            }
            return out;
        }
    }

    private AccessibilityNodeInfo hostNode() {
        View host = mFullscreen.customView() != null ? mFullscreen.customView() : mWebView;
        AccessibilityNodeInfo info = AccessibilityNodeInfo.obtain(host);
        info.setClassName("android.webkit.WebView");
        info.setPackageName(mWebView.getContext().getPackageName());
        info.setSource(host);
        int[] origin = new int[2];
        host.getLocationOnScreen(origin);
        Rect rect = new Rect(origin[0], origin[1],
                origin[0] + host.getWidth(), origin[1] + host.getHeight());
        info.setBoundsInScreen(rect);
        info.setVisibleToUser(true);
        info.setEnabled(mWebView.isEnabled());
        info.setFocusable(true);
        info.setFocused(mViewFocused);
        info.setScrollable(false);
        return info;
    }

    private AccessibilityNodeInfo nodeInfo(JSONArray nodes, int index, int rootIndex) {
        JSONObject node = nodes.optJSONObject(index);
        if (node == null) {
            return null;
        }
        AccessibilityNodeInfo info = AccessibilityNodeInfo.obtain(mWebView, index + 1);
        String role = node.optString("role", "");
        info.setClassName(androidClass(role));
        info.setPackageName(mWebView.getContext().getPackageName());
        // `org.json.optString` turns a JSON null into the string "null"; the
        // ax export uses null for "no name/value", so read it explicitly.
        String name = optStr(node, "name");
        String value = optStr(node, "value");
        String description = optStr(node, "description");
        String text = value.isEmpty() ? name : value;
        info.setText(text);
        info.setContentDescription(description);
        info.setClickable(node.optBoolean("clickable", false));
        info.setEnabled(!node.optBoolean("disabled", false));
        info.setFocusable(true);
        info.setFocused(node.optBoolean("focused", false));
        info.setEditable(node.optBoolean("editable", false));
        boolean scrollable = "list".equals(role) || "listbox".equals(role)
                || "document".equals(role) || "RootWebArea".equals(role);
        info.setScrollable(scrollable);
        String checked = node.has("checked") && !node.isNull("checked")
                ? node.optString("checked", "") : null;
        if (checked != null && !checked.isEmpty()) {
            info.setCheckable(true);
            info.setChecked("true".equals(checked) || "mixed".equals(checked));
        }
        boolean hasBounds = node.optBoolean("has_bounds", false);
        View host = mFullscreen.customView() != null ? mFullscreen.customView() : mWebView;
        int[] origin = new int[2];
        host.getLocationOnScreen(origin);
        Rect rect = new Rect(0, 0, 0, 0);
        if (hasBounds) {
            JSONArray b = node.optJSONArray("bounds");
            if (b != null && b.length() >= 4) {
                int x = (int) Math.round(b.optDouble(0, 0));
                int y = (int) Math.round(b.optDouble(1, 0));
                int w = (int) Math.round(b.optDouble(2, 0));
                int h = (int) Math.round(b.optDouble(3, 0));
                rect.set(origin[0] + x, origin[1] + y, origin[0] + x + w, origin[1] + y + h);
            }
        }
        info.setBoundsInScreen(rect);
        info.setVisibleToUser(hasBounds && rect.width() > 0 && rect.height() > 0);
        // Parent and children, in the same virtual id space.
        long parent = node.optLong("parent_id", Long.MIN_VALUE);
        int parentIndex = parent == Long.MIN_VALUE ? -1 : indexOf(nodes, parent);
        if (parentIndex < 0 || parentIndex == rootIndex) {
            info.setParent(mWebView);
        } else {
            info.setParent(mWebView, parentIndex + 1);
        }
        long id = nodeId(nodes, index);
        for (int i = 0; i < nodes.length(); i++) {
            if (i == rootIndex) {
                continue;
            }
            JSONObject child = nodes.optJSONObject(i);
            if (child != null && child.optLong("parent_id", Long.MIN_VALUE) == id) {
                info.addChild(mWebView, i + 1);
            }
        }
        return info;
    }

    /**
     * WVFAIR: how long a *post-input* tree read may wait for the engine.
     *
     * The read runs on the UI thread (`AccessibilityNodeProvider`), and the
     * screen tree is every view's tree, so an unbounded wait for one page's
     * accessibility tree stalls the whole guest: the probe's tree sample went
     * missing for seconds while the second WebView was busy (`NO_FRESH_TREE`,
     * measured). A page that cannot answer its tree in this window is served
     * from the last snapshot, and the refresh keeps running in the background.
     */
    private static final long AX_SYNC_WAIT_MS = 250;

    private JSONObject axSnapshot() {
        boolean force;
        synchronized (mAxLock) {
            force = mAxForceSync;
            mAxForceSync = false;
            if (!force && mAxSnapshot != null && !mAxStale) {
                return mAxSnapshot;
            }
        }
        if (force) {
            // A tree read right after an input: answer from the engine so the
            // step cannot observe the pre-input text — but **bounded**, so a
            // page whose main thread is busy cannot hold the guest's UI thread
            // (and with it every other view's tree and every input) hostage.
            final JSONObject[] answer = new JSONObject[1];
            final java.util.concurrent.CountDownLatch done =
                    new java.util.concurrent.CountDownLatch(1);
            final long seq;
            synchronized (mAxLock) {
                seq = ++mAxReadSeq;
            }
            Thread read = new Thread(() -> {
                try {
                    JSONObject params = params();
                    params.put("view", mView);
                    JSONObject result = mTransport.call("ax", params).result();
                    synchronized (mAxLock) {
                        // A later read's answer wins: an abandoned read that
                        // finishes late must not put back an older tree.
                        if (seq >= mAxSnapshotSeq) {
                            mAxSnapshot = result;
                            mAxSnapshotSeq = seq;
                            mAxStale = false;
                        }
                    }
                    answer[0] = result;
                } catch (Exception e) {
                    Log.w(TAG, "sync ax failed: " + e);
                } finally {
                    done.countDown();
                }
            }, "acos-webview-ax-sync");
            read.setDaemon(true);
            read.start();
            try {
                done.await(AX_SYNC_WAIT_MS, java.util.concurrent.TimeUnit.MILLISECONDS);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
            if (answer[0] != null) {
                return answer[0];
            }
            Log.w(TAG, "ax: post-input refresh did not answer in " + AX_SYNC_WAIT_MS
                    + " ms (view=" + mView + "); serving the last snapshot");
        }
        requestAxRefresh();
        synchronized (mAxLock) {
            return mAxSnapshot;
        }
    }

    private static String optStr(JSONObject node, String key) {
        if (node == null || !node.has(key) || node.isNull(key)) {
            return "";
        }
        return node.optString(key, "");
    }

    private static int rootIndex(JSONArray nodes) {
        for (int i = 0; i < nodes.length(); i++) {
            JSONObject node = nodes.optJSONObject(i);
            if (node != null && "RootWebArea".equals(node.optString("role", ""))) {
                return i;
            }
        }
        for (int i = 0; i < nodes.length(); i++) {
            JSONObject node = nodes.optJSONObject(i);
            if (node != null && !node.has("parent_id")) {
                return i;
            }
        }
        return -1;
    }

    private static long nodeId(JSONArray nodes, int index) {
        JSONObject node = index < 0 ? null : nodes.optJSONObject(index);
        return node == null ? Long.MIN_VALUE : node.optLong("node_id", Long.MIN_VALUE);
    }

    private static int indexOf(JSONArray nodes, long nodeId) {
        for (int i = 0; i < nodes.length(); i++) {
            JSONObject node = nodes.optJSONObject(i);
            if (node != null && node.optLong("node_id", Long.MIN_VALUE) == nodeId) {
                return i;
            }
        }
        return -1;
    }

    private static String androidClass(String role) {
        switch (role) {
            case "button":
                return "android.widget.Button";
            case "textbox":
            case "textField":
            case "searchbox":
                return "android.widget.EditText";
            case "StaticText":
            case "heading":
            case "link":
                return "android.widget.TextView";
            case "image":
                return "android.widget.ImageView";
            case "list":
                return "android.widget.ListView";
            default:
                return "android.view.View";
        }
    }

    /**
     * `ViewDelegate.onInitializeAccessibilityNodeInfo`: what Chromium's
     * `AwContents` sets on the node a WebView exposes as a *View* (the page's
     * own virtual tree is the separate `ax` question, §5).
     */
    void onInitializeAccessibilityNodeInfo(android.view.accessibility.AccessibilityNodeInfo info) {
        if (info == null || mWebView == null) {
            return;
        }
        info.setClassName("android.webkit.WebView");
        info.setPackageName(mWebView.getContext().getPackageName());
        info.setSource(mWebView);
        info.setEnabled(mWebView.isEnabled());
        info.setFocusable(mWebView.isFocusable());
        info.setFocused(mViewFocused);
        info.setScrollable(false);
    }

    /** `ViewDelegate.onInitializeAccessibilityEvent`: the same class identity. */
    void onInitializeAccessibilityEvent(android.view.accessibility.AccessibilityEvent event) {
        if (event == null || mWebView == null) {
            return;
        }
        event.setClassName("android.webkit.WebView");
        event.setPackageName(mWebView.getContext().getPackageName());
    }

    // -- host -> guest ------------------------------------------------------

    private final class Events implements AcosWebViewTransport.EventHandler {
        private void progress(int value) {
            if (mProgress == value) {
                return;
            }
            mProgress = value;
            postIfCreated(() -> {
                WebChromeClient chrome = mChromeClient;
                if (chrome != null) {
                    chrome.onProgressChanged(mWebView, value);
                }
            });
        }

        private void title(String title) {
            if (title == null || title.equals(mTitle)) {
                return;
            }
            mTitle = title;
            postIfCreated(() -> {
                WebChromeClient chrome = mChromeClient;
                if (chrome != null) {
                    chrome.onReceivedTitle(mWebView, title);
                }
            });
        }

        /** The new document is in place: stock reports the start of a page at its commit. */
        private void started(WebViewClient client, String url) {
            mPageStarted = true;
            mPageStartedClient = client;
            if (client != null) {
                postIfCreated(() -> client.onPageStarted(mWebView, callbackUrl(url), null));
            }
        }

        /** The error page of a failed load starts and finishes too, as on Android. */
        private void failed(String url, String message, boolean aborted) {
            final WebViewClient client = mClient;
            if (!aborted && (!mPageStarted || mPageStartedClient != client)) {
                progress(10);
                started(client, url);
            }
            mPageStarted = false;
            mPageStartedClient = null;
            progress(100);
            if (!aborted) {
                synchronized (mFrameLock) {
                    if (mFrameInFlight) {
                        mFrameDirtyDuringFlight = true;
                    }
                    mFrameDirty = true;
                }
                invalidate();
            }
            if (client != null) {
                postIfCreated(() -> {
                    if (!aborted) {
                        reportError(client, url, message, "GET", true);
                    }
                    client.onPageFinished(mWebView, callbackUrl(url));
                });
            }
        }

        // Chromium finishes an overridden load before the callbacks of later page
        // events. One of them can already be in the queue, so this does not post.
        private void finishOverridden(WebViewClient client, String url) {
            mPageStarted = false;
            mPageStartedClient = null;
            mProgress = 100;
            for (int value : new int[] {10, 100}) {
                WebChromeClient chrome = mChromeClient;
                if (mCreated && chrome != null) {
                    chrome.onProgressChanged(mWebView, value);
                }
            }
            if (mCreated) {
                client.onPageFinished(mWebView, callbackUrl(url));
            }
        }

        private void visited(String url, boolean reload) {
            final WebViewClient client = mClient;
            if (client != null) {
                postIfCreated(() -> client.doUpdateVisitedHistory(mWebView, shownUrl(url), reload));
            }
        }

        private void console(JSONObject event) {
            android.webkit.ConsoleMessage message = new android.webkit.ConsoleMessage(
                    event.optString("text", ""), event.optString("url", ""),
                    event.optInt("line", 0), consoleLevel(event.optString("level", "log")));
            postIfCreated(() -> {
                WebChromeClient chrome = mChromeClient;
                if (chrome == null || !chrome.onConsoleMessage(message)) {
                    Log.i("chromium", "[INFO:CONSOLE(" + message.lineNumber() + ")] \""
                            + message.message() + "\", source: " + message.sourceId()
                            + " (" + message.lineNumber() + ")");
                }
            });
        }

        private android.webkit.ConsoleMessage.MessageLevel consoleLevel(String level) {
            switch (level) {
                case "error":
                    return android.webkit.ConsoleMessage.MessageLevel.ERROR;
                case "warning":
                    return android.webkit.ConsoleMessage.MessageLevel.WARNING;
                case "debug":
                    return android.webkit.ConsoleMessage.MessageLevel.DEBUG;
                default:
                    return android.webkit.ConsoleMessage.MessageLevel.LOG;
            }
        }

        private void httpError(WebViewClient client, JSONObject event) {
            String reason = event.optString("reason", "");
            WebResourceResponse response = new WebResourceResponse(
                    event.optString("mime", null), null, null);
            response.setStatusCodeAndReasonPhrase(
                    event.optInt("status", 400), reason.isEmpty() ? "UNKNOWN" : reason);
            response.setResponseHeaders(stringMap(event.optJSONObject("headers")));
            client.onReceivedHttpError(mWebView, new AcosWebResourceRequest(
                    event.optString("url", ""), event.optString("method", "GET"),
                    Collections.emptyMap(), event.optBoolean("isForMainFrame", false),
                    false, false), response);
        }

        @Override
        public void onEvent(JSONObject event) {
            String name = event.optString("event", "");
            switch (name) {
                case "navigation.finished": {
                    final String url = event.optString("url", mUrl);
                    mUrl = url;
                    mRendererStarted = true;
                    updateEngineMetrics(event);
                    refreshMetrics();
                    title(event.optString("title", mTitle));
                    progress(100);
                    mPageStarted = false;
                    mPageStartedClient = null;
                    inBackground("view.zoom", WebViewChromiumCore.this::applyInitialScale);
                    final WebViewClient client = mClient;
                    if (client != null) {
                        postIfCreated(() -> client.onPageFinished(mWebView, callbackUrl(url)));
                    }
                    break;
                }
                case "navigation.failed": {
                    // Stock never reports ERR_ABORTED as an error: a 204,
                    // stopLoading() and an overridden link only finish
                    // (AwContentsClientBridge.onReceivedError).
                    failed(event.optString("url", mUrl),
                            event.optString("message", "navigation failed"),
                            "ERR_ABORTED".equals(event.optString("code", "")));
                    break;
                }
                case "title.changed": {
                    title(event.optString("title", mTitle));
                    break;
                }
                case "navigation.routeChanged": {
                    // A History API route: getUrl() moves, no page callback.
                    mUrl = event.optString("url", mUrl);
                    title(event.optString("title", mTitle));
                    visited(mUrl, false);
                    break;
                }
                case "navigation.committed": {
                    final String url = event.optString("url", mUrl);
                    mRendererStarted = true;
                    mRemovedInterfaces.clear();
                    if (mHistoryJump) {
                        mHistoryJump = false;
                    } else if (!event.optBoolean("isReload", false)) {
                        mRestoredForward = Collections.emptyList();
                    }
                    mUrl = url;
                    mFavicon = null;
                    mTouchIconUrl = null;
                    mFitSteps = 0;
                    progress(10);
                    mUi.post(() -> {
                        mGeolocation.reset(true);
                        mPermissions.cancelAll();
                        mFullscreen.hide();
                    });
                    final WebViewClient client = mClient;
                    started(client, url);
                    visited(url, event.optBoolean("isReload", false));
                    if (client != null) {
                        afterNextFrame(() -> client.onPageCommitVisible(mWebView, callbackUrl(url)));
                    }
                    break;
                }
                case "js.dialog": {
                    mUi.post(() -> AcosJsDialogs.show(WebViewChromiumCore.this, event));
                    break;
                }
                case "fileChooser.open": {
                    mUi.post(() -> AcosFileChooser.show(WebViewChromiumCore.this, event));
                    break;
                }
                case "geolocation.request": {
                    mUi.post(() -> mGeolocation.onRequest(event));
                    break;
                }
                case "geolocation.cancel": {
                    final int reqId = event.optInt("requestId", 0);
                    mUi.post(() -> mGeolocation.onCancel(reqId));
                    break;
                }
                case "permission.request": {
                    mUi.post(() -> mPermissions.onRequest(event));
                    break;
                }
                case "fullscreen.enter": {
                    mUi.post(mFullscreen::onEnter);
                    break;
                }
                case "fullscreen.exit": {
                    mUi.post(mFullscreen::hide);
                    break;
                }
                case "http.authRequired": {
                    mUi.post(() -> AcosHttpAuth.show(WebViewChromiumCore.this, event));
                    break;
                }
                case "ssl.error": {
                    mUi.post(() -> AcosSslError.show(WebViewChromiumCore.this, event));
                    break;
                }
                case "page.icon": {
                    String dataB64 = event.optString("dataB64", "");
                    if (!dataB64.isEmpty()) {
                        try {
                            byte[] raw = android.util.Base64.decode(dataB64, android.util.Base64.DEFAULT);
                            Bitmap icon = BitmapFactory.decodeByteArray(raw, 0, raw.length);
                            if (icon != null) {
                                mFavicon = icon;
                                String pageUrl = mUrl;
                                if (pageUrl != null) {
                                    mFavicons.put(pageUrl, icon);
                                }
                                postIfCreated(() -> {
                                    WebChromeClient chrome = mChromeClient;
                                    if (chrome != null) {
                                        chrome.onReceivedIcon(mWebView, icon);
                                    }
                                });
                            }
                        } catch (Exception e) {
                            Log.w(TAG, "page.icon decode failed: " + e);
                        }
                    }
                    break;
                }
                case "page.touchIcon": {
                    final String iconUrl = event.optString("url", "");
                    final boolean precomposed = event.optBoolean("precomposed", false);
                    if (!iconUrl.isEmpty()) {
                        mTouchIconUrl = iconUrl;
                        postIfCreated(() -> {
                            WebChromeClient chrome = mChromeClient;
                            if (chrome != null) {
                                chrome.onReceivedTouchIconUrl(mWebView, iconUrl, precomposed);
                            }
                        });
                    }
                    break;
                }
                case "console.message": {
                    console(event);
                    break;
                }
                case "window.closed": {
                    postIfCreated(() -> {
                        WebChromeClient chrome = mChromeClient;
                        if (chrome != null) {
                            chrome.onCloseWindow(mWebView);
                        }
                    });
                    break;
                }
                case "resource.load":
                case "resource.httpError":
                case "resource.error": {
                    final WebViewClient client = mClient;
                    if (client == null) {
                        break;
                    }
                    final String url = event.optString("url", "");
                    postIfCreated(() -> {
                        if ("resource.load".equals(name)) {
                            client.onLoadResource(mWebView, url);
                        } else if ("resource.httpError".equals(name)) {
                            httpError(client, event);
                        } else {
                            reportError(client, url, event.optString("message", ""),
                                    event.optString("method", "GET"), false);
                        }
                    });
                    break;
                }
                case "render.invalidated": {
                    // Coalesced by the broker: one pull per invalidation, never
                    // one per pixel (`WIRE.md` §5.1). The pull happens in
                    // `onDraw` so it is the View's own draw that asks.
                    resetPump();
                    if (mFrameInFlight) {
                        mFrameDirtyDuringFlight = true;
                    }
                    mFrameDirty = true;
                    invalidateAxSnapshot();
                    invalidate();
                    refreshMetrics();
                    break;
                }
                case "download.start": {
                    final String url = event.optString("url", "");
                    final String userAgent = event.optString("userAgent", "");
                    String disposition = event.optString("contentDisposition", "");
                    String mime = event.optString("mimeType", "");
                    long length = event.optLong("contentLength", -1);
                    String[] meta = url == null ? null : mDownloadMeta.remove(url);
                    if (meta != null) {
                        if (meta[0] != null && !meta[0].isEmpty()) {
                            disposition = meta[0];
                        }
                        if (meta[1] != null && !meta[1].isEmpty()) {
                            mime = meta[1];
                        }
                        if (meta[2] != null && !meta[2].isEmpty()) {
                            try {
                                length = Long.parseLong(meta[2].trim());
                            } catch (NumberFormatException ignored) {
                            }
                        }
                    }
                    final long contentLength = length;
                    final String finalDisposition = disposition;
                    final String finalMime = mime;
                    final DownloadListener listener = mDownloadListener;
                    if (listener != null) {
                        mUi.post(() -> listener.onDownloadStart(
                                url, userAgent, finalDisposition, finalMime, contentLength));
                    }
                    break;
                }
                case "newWindow": {
                    final String targetId = event.optString("targetId", "");
                    final String popupUrl = event.optString("url", "");
                    final boolean isDialog = event.optBoolean("isDialog", false);
                    final boolean isUserGesture = event.optBoolean("isUserGesture", false);
                    mUi.post(() -> handleNewWindow(
                            targetId, popupUrl, isDialog, isUserGesture));
                    break;
                }
                case "view.focusChanged": {
                    // v1.1: the page's focused editable field, reported by the
                    // engine. It answers `onCheckIsTextEditor` and gates the IME
                    // connection; the ax snapshot is invalidated with it.
                    mTextEditorFocused = event.optBoolean("focused", false)
                            && event.optBoolean("editable", false);
                    mFocusedFieldType = event.optString("type", "");
                    invalidateAxSnapshot();
                    break;
                }
                case "webmessage.received": {
                    final String listenerName = event.optString("listener", "");
                    final Listener listener = mListeners.get(listenerName);
                    if (listener == null) {
                        break;
                    }
                    final String data = event.optString("data", "");
                    final String origin = event.optString("origin", "");
                    final boolean isMainFrame = event.optBoolean("isMainFrame", false);
                    final long contextId = event.optLong("contextId", -1);
                    if (contextId < 0) {
                        break;
                    }
                    postIfCreated(() -> SupportLibBoundary.onPostMessage(
                            listener.handler,
                            mWebView,
                            WebViewChromiumCore.this,
                            listenerName,
                            contextId,
                            data,
                            origin,
                            isMainFrame));
                    break;
                }
                case "webmessage.portMessage": {
                    final String portId = event.optString("port", "");
                    final MessagePort port = mPorts.get(portId);
                    if (port == null) {
                        break;
                    }
                    final String type = event.optString("type", "");
                    if (!"string".equals(type)) {
                        Log.w(TAG, "webmessage.portMessage: unsupported type " + type);
                        break;
                    }
                    final String data = event.optString("data", "");
                    final List<MessagePort> inbound =
                            inboundPorts(event.optJSONArray("ports"));
                    port.deliver(data, inbound);
                    break;
                }
                default:
                    // Unknown events are ignored (WIRE.md §2, forward compatible).
                    break;
            }
        }

        @Override
        public JSONObject onRequest(String op, JSONObject params) throws AcosWebViewTransport.TransportException {
            if ("nav.shouldOverride".equals(op)) {
                WebViewClient client = mClient;
                String url = params.optString("url", "");
                boolean allow = true;
                if (client != null) {
                    final boolean[] answer = new boolean[1];
                    final java.util.concurrent.CountDownLatch done =
                            new java.util.concurrent.CountDownLatch(1);
                    mUi.postAtFrontOfQueue(() -> {
                        answer[0] = mWebView != null && client.shouldOverrideUrlLoading(mWebView,
                                new AcosWebResourceRequest(url, "GET", Collections.emptyMap(),
                                        params.optBoolean("isMainFrame", true),
                                        params.optBoolean("gesture", false),
                                        params.optBoolean("isRedirect", false)));
                        if (answer[0] && params.optBoolean("isMainFrame", true)) {
                            finishOverridden(client, url);
                        }
                        done.countDown();
                    });
                    try {
                        done.await(25, java.util.concurrent.TimeUnit.SECONDS);
                    } catch (InterruptedException e) {
                        Thread.currentThread().interrupt();
                        throw new AcosWebViewTransport.TransportException(
                                "TIMEOUT", "shouldOverrideUrlLoading did not answer");
                    }
                    // `shouldOverrideUrlLoading` returning true means the *app*
                    // handles the URL, i.e. the engine must not navigate.
                    allow = !answer[0];
                }
                JSONObject result = new JSONObject();
                try {
                    result.put("allow", allow);
                } catch (org.json.JSONException e) {
                    throw new AcosWebViewTransport.TransportException("INTERNAL", e.toString());
                }
                return result;
            }
            if ("req.intercept".equals(op)) {
                JSONObject answer = intercept(params);
                if ("fail".equals(answer.optString("action", ""))) {
                    mRefusals.put(params.optString("url", ""), answer.optString("reason", ""));
                }
                return answer;
            }
            if ("js.call".equals(op)) {
                String name = params.optString("name", "");
                JavascriptInterfaceBridge bridge = mInterfaces.get(name);
                if (bridge == null) {
                    bridge = mRemovedInterfaces.get(name);
                }
                JSONObject result = new JSONObject();
                mBridgeInFlight.incrementAndGet();
                try {
                    if (bridge == null) {
                        result.put("resultJson", JSONObject.NULL);
                        result.put("error", "no such interface: " + name);
                        return result;
                    }
                    String value = bridge.invoke(
                            params.optString("method", ""), params.optString("argsJson", "[]"));
                    result.put("resultJson", value == null ? JSONObject.NULL : value);
                    return result;
                } catch (Exception e) {
                    try {
                        result.put("error", e.toString());
                    } catch (org.json.JSONException ignored) {
                    }
                    return result;
                } finally {
                    if (mBridgeInFlight.decrementAndGet() == 0) {
                        mUi.removeCallbacks(mUnresponsiveCheck);
                        if (mUnresponsiveReported.compareAndSet(true, false)) {
                            notifyRenderProcessClient(false);
                        }
                    }
                }
            }
            throw new AcosWebViewTransport.TransportException(
                    "UNSUPPORTED", "this provider does not serve host request " + op);
        }

        /**
         * v1.1 / WIRE.md §4.3: serve `file:///android_asset/*` from this APK's
         * assets, so a page loads without the bytes ever leaving the guest
         * except through this channel. `content://` has no guest resolver here
         * and fails loudly; http(s) continue to Chromium.
         */
        private JSONObject intercept(JSONObject params) {
            String url = params.optString("url", "");
            String method = params.optString("method", "GET");
            if ("Document".equals(params.optString("resourceType", ""))
                    && params.optBoolean("isForMainFrame", false)) {
                if ("POST".equalsIgnoreCase(method)) {
                    mLastMainRequestWasPost = true;
                    mLastPostUrl = url;
                    mLastPostData = params.optString("postData", "");
                    mLastPostHeaders = params.optJSONObject("headers");
                } else if ("GET".equalsIgnoreCase(method)) {
                    mLastMainRequestWasPost = false;
                }
            }
            JSONObject result = new JSONObject();
            try {
                if (params.optBoolean("serviceWorker", false)) {
                    AcosServiceWorkerController controller = mServiceWorkerController;
                    ServiceWorkerClient workerClient =
                            controller != null ? controller.client() : null;
                    if (workerClient != null) {
                        WebResourceResponse response =
                                callServiceWorkerShouldIntercept(workerClient, params, url);
                        if (response != null) {
                            return serializeResponse(result, response);
                        }
                    }
                    if (isLoopbackHttpUrl(url)) {
                        return fetchLoopback(params, url);
                    }
                    result.put("action", "continue");
                    return result;
                }
                if (mInterceptAll && mClient != null) {
                    WebResourceResponse response = callShouldIntercept(mClient, params, url);
                    if (response != null) {
                        return serializeResponse(result, response);
                    }
                }
                if (isLoopbackHttpUrl(url)) {
                    return fetchLoopback(params, url);
                }
                String prefix = "file:///android_asset/";
                if (url.startsWith(prefix)) {
                    String resourceType = params.optString("resourceType", "");
                    boolean scriptAccessRequest = "XHR".equals(resourceType)
                            || "Fetch".equals(resourceType);
                    if (scriptAccessRequest
                            && !mAllowFileAccessFromFileURLs
                            && !mAllowUniversalAccessFromFileURLs) {
                        return denied(result, "net::ERR_ACCESS_DENIED");
                    }
                    String path = url.substring(prefix.length());
                    int cut = path.indexOf('?');
                    if (cut >= 0) {
                        path = path.substring(0, cut);
                    }
                    int hash = path.indexOf('#');
                    if (hash >= 0) {
                        path = path.substring(0, hash);
                    }
                    path = android.net.Uri.decode(path);
                    byte[] body;
                    try {
                        InputStream in = mWebView.getContext().getAssets().open(path);
                        try {
                            ByteArrayOutputStream out = new ByteArrayOutputStream();
                            byte[] chunk = new byte[8192];
                            int n;
                            while ((n = in.read(chunk)) > 0) {
                                out.write(chunk, 0, n);
                            }
                            body = out.toByteArray();
                        } finally {
                            in.close();
                        }
                    } catch (IOException missing) {
                        result.put("action", "fail");
                        result.put("reason", "net::ERR_FILE_NOT_FOUND");
                        return result;
                    }
                    result.put("action", "fulfill");
                    result.put("status", 200);
                    result.put("mime", mimeOf(path));
                    JSONObject headers = new JSONObject();
                    if (mAllowFileAccessFromFileURLs || mAllowUniversalAccessFromFileURLs) {
                        headers.put("access-control-allow-origin", "*");
                    }
                    result.put("headers", headers);
                    result.put("bodyB64", Base64.encodeToString(body, Base64.NO_WRAP));
                    Log.i(TAG, "req.intercept asset " + path + " " + body.length + " bytes");
                    return result;
                }
                if (url.startsWith("file://")) {
                    if (!mAllowFileAccess) {
                        return denied(result, "net::ERR_ACCESS_DENIED");
                    }
                    String rest = url.substring("file://".length());
                    int cut = rest.indexOf('?');
                    if (cut >= 0) {
                        rest = rest.substring(0, cut);
                    }
                    cut = rest.indexOf('#');
                    if (cut >= 0) {
                        rest = rest.substring(0, cut);
                    }
                    rest = android.net.Uri.decode(rest);
                    if (rest.startsWith("localhost/")) {
                        rest = rest.substring("localhost".length());
                    }
                    if (!rest.startsWith("/") || rest.indexOf('\0') >= 0) {
                        return denied(result, "net::ERR_ACCESS_DENIED");
                    }
                    for (String segment : rest.split("/")) {
                        if ("..".equals(segment)) {
                            return denied(result, "net::ERR_ACCESS_DENIED");
                        }
                    }
                    Context ctx = mWebView != null ? mWebView.getContext() : null;
                    if (ctx == null || ctx.getDataDir() == null) {
                        return denied(result, "net::ERR_ACCESS_DENIED");
                    }
                    String root;
                    try {
                        root = ctx.getDataDir().getCanonicalPath();
                    } catch (IOException e) {
                        return denied(result, "net::ERR_ACCESS_DENIED");
                    }
                    String resourceType = params.optString("resourceType", "");
                    boolean scriptAccessRequest = "XHR".equals(resourceType)
                            || "Fetch".equals(resourceType);
                    if (scriptAccessRequest
                            && !mAllowFileAccessFromFileURLs
                            && !mAllowUniversalAccessFromFileURLs) {
                        return denied(result, "net::ERR_ACCESS_DENIED");
                    }
                    String failure = null;
                    byte[] body = new byte[0];
                    FileDescriptor fd = null;
                    try {
                        fd = Os.open(rest, OsConstants.O_RDONLY | OsConstants.O_CLOEXEC | OsConstants.O_NONBLOCK, 0);
                        StructStat stat = Os.fstat(fd);
                        if ((stat.st_mode & OsConstants.S_IFMT) != OsConstants.S_IFREG) {
                            return denied(result, "net::ERR_FILE_NOT_FOUND");
                        }
                        ParcelFileDescriptor dup = null;
                        String fdPath;
                        try {
                            dup = ParcelFileDescriptor.dup(fd);
                            fdPath = Os.readlink("/proc/self/fd/" + dup.getFd());
                        } finally {
                            if (dup != null) {
                                try {
                                    dup.close();
                                } catch (IOException ignored) {
                                }
                            }
                        }
                        if (!isWithinPath(fdPath, root)) {
                            return denied(result, "net::ERR_ACCESS_DENIED");
                        }
                        ByteArrayOutputStream out = new ByteArrayOutputStream();
                        byte[] chunk = new byte[8192];
                        while (true) {
                            int n;
                            try {
                                n = Os.read(fd, chunk, 0, chunk.length);
                            } catch (java.io.InterruptedIOException interrupted) {
                                continue;
                            }
                            if (n <= 0) {
                                break;
                            }
                            out.write(chunk, 0, n);
                        }
                        body = out.toByteArray();
                    } catch (ErrnoException e) {
                        if (e.errno == OsConstants.ENOENT || e.errno == OsConstants.ENOTDIR) {
                            failure = "net::ERR_FILE_NOT_FOUND";
                        } else {
                            failure = "net::ERR_ACCESS_DENIED";
                        }
                    } catch (IOException e) {
                        failure = "net::ERR_ACCESS_DENIED";
                    } finally {
                        if (fd != null) {
                            try {
                                Os.close(fd);
                            } catch (ErrnoException ignored) {
                            }
                        }
                    }
                    if (failure != null) {
                        return denied(result, failure);
                    }
                    result.put("action", "fulfill");
                    result.put("status", 200);
                    result.put("mime", mimeOf(rest));
                    JSONObject headers = new JSONObject();
                    if (mAllowFileAccessFromFileURLs || mAllowUniversalAccessFromFileURLs) {
                        headers.put("access-control-allow-origin", "*");
                    }
                    result.put("headers", headers);
                    result.put("bodyB64", Base64.encodeToString(body, Base64.NO_WRAP));
                    Log.i(TAG, "req.intercept file " + rest + " " + body.length + " bytes");
                    return result;
                }
                if (url.startsWith("content://")) {
                    if (!mAllowContentAccess) {
                        return denied(result, "net::ERR_ACCESS_DENIED");
                    }
                    Context ctx = mWebView != null ? mWebView.getContext() : null;
                    if (ctx == null) {
                        return denied(result, "net::ERR_ACCESS_DENIED");
                    }
                    byte[] body;
                    String mime;
                    try {
                        Uri uri = Uri.parse(url);
                        mime = ctx.getContentResolver().getType(uri);
                        InputStream in = ctx.getContentResolver().openInputStream(uri);
                        if (in == null) {
                            return denied(result, "net::ERR_FILE_NOT_FOUND");
                        }
                        try {
                            ByteArrayOutputStream out = new ByteArrayOutputStream();
                            byte[] chunk = new byte[8192];
                            int n;
                            while ((n = in.read(chunk)) > 0) {
                                out.write(chunk, 0, n);
                            }
                            body = out.toByteArray();
                        } finally {
                            in.close();
                        }
                    } catch (SecurityException deniedAccess) {
                        return denied(result, "net::ERR_ACCESS_DENIED");
                    } catch (Exception missing) {
                        return denied(result, "net::ERR_FILE_NOT_FOUND");
                    }
                    result.put("action", "fulfill");
                    result.put("status", 200);
                    if (mime != null && !mime.isEmpty()) {
                        result.put("mime", mime);
                    }
                    JSONObject headers = new JSONObject();
                    if (mAllowFileAccessFromFileURLs || mAllowUniversalAccessFromFileURLs) {
                        headers.put("access-control-allow-origin", "*");
                    }
                    result.put("headers", headers);
                    result.put("bodyB64", Base64.encodeToString(body, Base64.NO_WRAP));
                    Log.i(TAG, "req.intercept content " + url + " " + body.length + " bytes");
                    return result;
                }
                result.put("action", "continue");
                return result;
            } catch (Exception e) {
                try {
                    result.put("action", "fail");
                    result.put("reason", "net::ERR_FAILED");
                } catch (org.json.JSONException ignored) {
                }
                Log.w(TAG, "req.intercept failed: " + e);
                return result;
            }
        }

        private boolean guestHasNetwork() {
            try {
                java.io.BufferedReader reader = new java.io.BufferedReader(
                        new java.io.FileReader("/proc/net/dev"));
                try {
                    String line;
                    while ((line = reader.readLine()) != null) {
                        int colon = line.indexOf(':');
                        if (colon <= 0) {
                            continue;
                        }
                        String name = line.substring(0, colon).trim();
                        if (!name.isEmpty() && !"lo".equals(name)) {
                            return true;
                        }
                    }
                } finally {
                    reader.close();
                }
            } catch (Exception e) {
                Log.i(TAG, "req.intercept loopback network probe failed: " + e);
            }
            return false;
        }

        private Socket openLoopbackTlsSocket(URL parsed, String host, int port, String url)
                throws Exception {
            final String key = originKey(url);
            final boolean[] captured = new boolean[1];
            X509ExtendedTrustManager trust = new X509ExtendedTrustManager() {
                @Override
                public void checkClientTrusted(X509Certificate[] chain, String authType) {
                }

                @Override
                public void checkClientTrusted(X509Certificate[] chain, String authType,
                        Socket socket) {
                }

                @Override
                public void checkClientTrusted(X509Certificate[] chain, String authType,
                        SSLEngine engine) {
                }

                @Override
                public void checkServerTrusted(X509Certificate[] chain, String authType)
                        throws CertificateException {
                    verifyLoopbackServer(chain, url);
                }

                @Override
                public void checkServerTrusted(X509Certificate[] chain, String authType,
                        Socket socket) throws CertificateException {
                    verifyLoopbackServer(chain, url);
                }

                @Override
                public void checkServerTrusted(X509Certificate[] chain, String authType,
                        SSLEngine engine) throws CertificateException {
                    verifyLoopbackServer(chain, url);
                }

                private void verifyLoopbackServer(X509Certificate[] chain, String targetUrl)
                        throws CertificateException {
                    if (chain == null || chain.length == 0) {
                        throw new CertificateException("empty server chain");
                    }
                    if (!captured[0] && key != null) {
                        mLoopbackCertificates.put(key,
                                new android.net.http.SslCertificate(chain[0]));
                        captured[0] = true;
                    }
                    if (!confirmLoopbackSslError(targetUrl, chain[0])) {
                        throw new CertificateException("ssl error cancelled");
                    }
                }

                @Override
                public X509Certificate[] getAcceptedIssuers() {
                    return new X509Certificate[0];
                }
            };
            final Map<String, ClientCertChoice> active = new HashMap<>();
            X509ExtendedKeyManager keys = new X509ExtendedKeyManager() {
                @Override
                public String[] getClientAliases(String keyType, Principal[] issuers) {
                    return new String[] {"acos-client"};
                }

                @Override
                public String chooseClientAlias(String[] keyTypes, Principal[] issuers,
                        Socket socket) {
                    ClientCertChoice choice = chooseLoopbackClientCert(parsed.getHost(), port,
                            keyTypes, issuers);
                    if (choice == null || choice.key == null) {
                        return null;
                    }
                    active.put("acos-client", choice);
                    return "acos-client";
                }

                @Override
                public String[] getServerAliases(String keyType, Principal[] issuers) {
                    return null;
                }

                @Override
                public String chooseServerAlias(String keyType, Principal[] issuers,
                        Socket socket) {
                    return null;
                }

                @Override
                public X509Certificate[] getCertificateChain(String alias) {
                    ClientCertChoice choice = active.get(alias);
                    return choice == null ? null : choice.chain;
                }

                @Override
                public PrivateKey getPrivateKey(String alias) {
                    ClientCertChoice choice = active.get(alias);
                    return choice == null ? null : choice.key;
                }

                @Override
                public String chooseEngineClientAlias(String[] keyTypes, Principal[] issuers,
                        SSLEngine engine) {
                    return null;
                }

                @Override
                public String chooseEngineServerAlias(String keyType, Principal[] issuers,
                        SSLEngine engine) {
                    return null;
                }
            };
            SSLContext context = SSLContext.getInstance("TLS");
            context.init(new KeyManager[] {keys}, new TrustManager[] {trust}, null);
            SSLSocket socket = (SSLSocket) context.getSocketFactory().createSocket();
            socket.connect(new InetSocketAddress(host, port), 5000);
            try {
                socket.startHandshake();
            } catch (IOException e) {
                if (key != null) {
                    mLoopbackCertificates.remove(key);
                }
                throw e;
            }
            return socket;
        }

        /** Ask the WebViewClient to accept the localized loopback certificate for this URL. */
        private boolean confirmLoopbackSslError(String url, X509Certificate cert) {
            final String key = originKey(url);
            if (key != null && mAllowedSslHosts.contains(key)) {
                return true;
            }
            final java.util.concurrent.CountDownLatch answered =
                    new java.util.concurrent.CountDownLatch(1);
            final boolean[] proceed = new boolean[1];
            final java.util.concurrent.atomic.AtomicBoolean done =
                    new java.util.concurrent.atomic.AtomicBoolean(false);
            mUi.post(() -> {
                android.webkit.SslErrorHandler handler = new android.webkit.SslErrorHandler() {
                    @Override
                    public void proceed() {
                        if (done.compareAndSet(false, true)) {
                            proceed[0] = true;
                            answered.countDown();
                        }
                    }

                    @Override
                    public void cancel() {
                        if (done.compareAndSet(false, true)) {
                            proceed[0] = false;
                            answered.countDown();
                        }
                    }
                };
                WebView view = mWebView;
                WebViewClient client = mClient;
                if (view == null || client == null) {
                    handler.cancel();
                    return;
                }
                android.net.http.SslError error =
                        new android.net.http.SslError(android.net.http.SslError.SSL_UNTRUSTED,
                                cert, url);
                client.onReceivedSslError(view, handler, error);
            });
            try {
                if (!answered.await(15, java.util.concurrent.TimeUnit.SECONDS)) {
                    return false;
                }
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                return false;
            }
            if (proceed[0] && key != null) {
                mAllowedSslHosts.add(key);
            }
            return proceed[0];
        }

        /** Dispatch onReceivedClientCertRequest and cache proceed/cancel for the host. */
        private ClientCertChoice chooseLoopbackClientCert(String host, int port,
                String[] keyTypes, Principal[] issuers) {
            String key = host + ":" + port;
            ClientCertChoice cached = sClientCertChoices.get(key);
            if (cached != null) {
                return cached;
            }
            final AcosClientCertRequest request =
                    new AcosClientCertRequest(host, port, keyTypes, issuers);
            mUi.post(() -> {
                WebView view = mWebView;
                WebViewClient client = mClient;
                if (view == null || client == null) {
                    request.cancel();
                    return;
                }
                client.onReceivedClientCertRequest(view, request);
            });
            int action = request.await(15);
            if (action == AcosClientCertRequest.PROCEED) {
                ClientCertChoice choice =
                        new ClientCertChoice(request.key(), request.chain(), false);
                sClientCertChoices.put(key, choice);
                return choice;
            }
            if (action == AcosClientCertRequest.CANCEL) {
                ClientCertChoice choice = new ClientCertChoice(null, null, true);
                sClientCertChoices.put(key, choice);
                return choice;
            }
            return null;
        }

        private boolean isLoopbackHttpUrl(String url) {
            if (!url.startsWith("http://") && !url.startsWith("https://")) {
                return false;
            }
            String host;
            try {
                host = Uri.parse(url).getHost();
            } catch (Exception e) {
                return false;
            }
            if (host == null) {
                return false;
            }
            return "127.0.0.1".equals(host) || "localhost".equals(host) || "::1".equals(host);
        }

        private String sniffLoopbackMime(byte[] body, String url) {
            if (body.length >= 8 && (body[0] & 0xff) == 0x89 && body[1] == 'P'
                    && body[2] == 'N' && body[3] == 'G') {
                return "image/png";
            }
            if (body.length >= 3 && (body[0] & 0xff) == 0xff && (body[1] & 0xff) == 0xd8
                    && (body[2] & 0xff) == 0xff) {
                return "image/jpeg";
            }
            if (body.length >= 6 && body[0] == 'G' && body[1] == 'I' && body[2] == 'F'
                    && body[3] == '8') {
                return "image/gif";
            }
            if (body.length >= 12 && body[0] == 'R' && body[1] == 'I' && body[2] == 'F'
                    && body[3] == 'F' && body[8] == 'W' && body[9] == 'E' && body[10] == 'B'
                    && body[11] == 'P') {
                return "image/webp";
            }
            String path = url;
            int query = path.indexOf('?');
            if (query >= 0) {
                path = path.substring(0, query);
            }
            int fragment = path.indexOf('#');
            if (fragment >= 0) {
                path = path.substring(0, fragment);
            }
            int slash = path.lastIndexOf('/');
            String name = slash >= 0 ? path.substring(slash + 1) : path;
            int dot = name.lastIndexOf('.');
            String ext = dot >= 0 ? name.substring(dot + 1).toLowerCase(java.util.Locale.ROOT) : "";
            switch (ext) {
                case "html":
                case "htm":
                    return "text/html";
                case "css":
                    return "text/css";
                case "js":
                case "mjs":
                    return "application/javascript";
                case "json":
                    return "application/json";
                case "xml":
                    return "application/xml";
                case "txt":
                    return "text/plain";
                case "png":
                    return "image/png";
                case "jpg":
                case "jpeg":
                    return "image/jpeg";
                case "gif":
                    return "image/gif";
                case "webp":
                    return "image/webp";
                case "svg":
                    return "image/svg+xml";
                default:
                    return null;
            }
        }

        private void dispatchAutoLogin(String header, boolean mainFrame) {
            if (!mainFrame || header == null || header.isEmpty()) {
                return;
            }
            String realm = null;
            String account = null;
            String args = "";
            for (String part : header.split("&")) {
                int eq = part.indexOf('=');
                if (eq <= 0) {
                    continue;
                }
                String key = part.substring(0, eq);
                String value = part.substring(eq + 1);
                try {
                    value = java.net.URLDecoder.decode(value, "UTF-8");
                } catch (Exception ignored) {
                }
                if ("realm".equals(key)) {
                    realm = value;
                } else if ("account".equals(key)) {
                    account = value;
                } else if ("args".equals(key)) {
                    args = value;
                }
            }
            if (realm == null || account == null) {
                return;
            }
            final String loginRealm = realm;
            final String loginAccount = account;
            final String loginArgs = args;
            mUi.post(() -> {
                WebViewClient client = mClient;
                if (client != null && mWebView != null) {
                    client.onReceivedLoginRequest(mWebView, loginRealm, loginAccount, loginArgs);
                }
            });
        }

        private JSONObject fetchLoopback(JSONObject params, String url) throws Exception {
            String method = params.optString("method", "GET");
            if (method == null || method.isEmpty()) {
                method = "GET";
            }
            URL parsed = new URL(url);
            boolean tls = "https".equals(parsed.getProtocol());
            String authHost = parsed.getHost();
            String host = authHost;
            int port = parsed.getPort();
            if (port < 0) {
                port = tls ? 443 : 80;
            }
            if ("localhost".equals(host)) {
                host = "127.0.0.1";
            }
            String target = parsed.getFile();
            if (target == null || target.isEmpty()) {
                target = "/";
            }
            String postData = params.optString("postData", "");
            boolean hasBody = !postData.isEmpty()
                    && !"GET".equals(method)
                    && !"HEAD".equals(method);
            byte[] bodyBytes = hasBody ? postData.getBytes(StandardCharsets.UTF_8) : new byte[0];
            JSONObject requestHeaders = params.optJSONObject("headers");
            boolean baseCacheEligible = "GET".equals(method)
                    && !tls
                    && !loopbackRequestHasHeader(requestHeaders, "cookie")
                    && !loopbackRequestHasHeader(requestHeaders, "authorization");
            int cacheMode = mCacheMode;
            if (baseCacheEligible && cacheMode != WebSettings.LOAD_NO_CACHE) {
                JSONObject cached = lookupLoopbackCache(url, cacheMode);
                if (cached != null) {
                    return cached;
                }
                if (cacheMode == WebSettings.LOAD_CACHE_ONLY) {
                    return denied(new JSONObject(), "net::ERR_CACHE_MISS");
                }
            }
            String authHeader = null;
            int authAttempts = 0;
            while (true) {
                JSONObject result = new JSONObject();
                StringBuilder wire = new StringBuilder();
                wire.append(method).append(' ').append(target).append(" HTTP/1.1\r\n");
                boolean hostHeader = false;
                if (requestHeaders != null) {
                    java.util.Iterator<String> keys = requestHeaders.keys();
                    while (keys.hasNext()) {
                        String name = keys.next();
                        String lower = name.toLowerCase(java.util.Locale.ROOT);
                        if ("host".equals(lower)) {
                            hostHeader = true;
                        }
                        if ("host".equals(lower)
                                || "connection".equals(lower)
                                || "content-length".equals(lower)
                                || "transfer-encoding".equals(lower)
                                || "accept-encoding".equals(lower)
                                || "expect".equals(lower)
                                || "upgrade".equals(lower)
                                || ("authorization".equals(lower) && authHeader != null)) {
                            continue;
                        }
                        String value = requestHeaders.optString(name, null);
                        if (value != null) {
                            wire.append(name).append(": ").append(value).append("\r\n");
                        }
                    }
                }
                if (!hostHeader) {
                    wire.append("Host: ").append(host);
                    if (port != 80) {
                        wire.append(':').append(port);
                    }
                    wire.append("\r\n");
                }
                if (authHeader != null) {
                    wire.append("Authorization: ").append(authHeader).append("\r\n");
                }
                wire.append("Accept-Encoding: identity\r\n");
                if (hasBody) {
                    wire.append("Content-Length: ").append(bodyBytes.length).append("\r\n");
                }
                wire.append("Connection: close\r\n\r\n");
                Socket socket = new Socket();
                try {
                    try {
                        if (tls) {
                            socket = openLoopbackTlsSocket(parsed, host, port, url);
                        } else {
                            socket.connect(new InetSocketAddress(host, port), 5000);
                        }
                    } catch (Exception connectFailure) {
                        if (connectFailure instanceof javax.net.ssl.SSLException
                                || connectFailure instanceof java.security.GeneralSecurityException) {
                            Log.i(TAG, "req.intercept loopback tls failed " + url + ": "
                                    + connectFailure);
                            return denied(result, "net::ERR_SSL_PROTOCOL_ERROR");
                        }
                        if (!(connectFailure instanceof IOException)) {
                            throw connectFailure;
                        }
                        if (guestHasNetwork()) {
                            Log.i(TAG, "req.intercept loopback " + host + ":" + port
                                    + " refused in guest");
                            return denied(result, "net::ERR_CONNECTION_REFUSED");
                        }
                        Log.i(TAG, "req.intercept loopback " + host + ":" + port
                                + " not reachable in guest; continuing in engine");
                        result.put("action", "continue");
                        return result;
                    }
                    socket.setSoTimeout(10000);
                    OutputStream out = socket.getOutputStream();
                    out.write(wire.toString().getBytes(StandardCharsets.UTF_8));
                    if (hasBody) {
                        out.write(bodyBytes);
                    }
                    out.flush();
                    InputStream in = new BufferedInputStream(socket.getInputStream());
                    String statusLine = readHttpLine(in);
                    if (statusLine == null || statusLine.isEmpty()) {
                        return denied(result, "net::ERR_FAILED");
                    }
                    String[] statusParts = statusLine.split(" ", 3);
                    if (statusParts.length < 2) {
                        return denied(result, "net::ERR_FAILED");
                    }
                    int status;
                    try {
                        status = Integer.parseInt(statusParts[1].trim());
                    } catch (NumberFormatException e) {
                        return denied(result, "net::ERR_FAILED");
                    }
                    if (status < 100 || status > 999) {
                        return denied(result, "net::ERR_FAILED");
                    }
                    Map<String, List<String>> grouped = new java.util.LinkedHashMap<>();
                    Map<String, String> originalNames = new HashMap<>();
                    String contentType = null;
                    String contentLength = null;
                    boolean chunked = false;
                    while (true) {
                        String line = readHttpLine(in);
                        if (line == null || line.isEmpty()) {
                            break;
                        }
                        int colon = line.indexOf(':');
                        if (colon <= 0) {
                            continue;
                        }
                        String name = line.substring(0, colon).trim();
                        String value = line.substring(colon + 1).trim();
                        String lower = name.toLowerCase(java.util.Locale.ROOT);
                        if ("content-type".equals(lower)) {
                            contentType = value;
                        } else if ("content-length".equals(lower)) {
                            contentLength = value;
                        } else if ("transfer-encoding".equals(lower)) {
                            if (value.toLowerCase(java.util.Locale.ROOT).contains("chunked")) {
                                chunked = true;
                            }
                        }
                        originalNames.putIfAbsent(lower, name);
                        List<String> values = grouped.get(lower);
                        if (values == null) {
                            values = new ArrayList<>();
                            grouped.put(lower, values);
                        }
                        values.add(value);
                    }
                    List<String> autoLoginHeaders = grouped.get("x-auto-login");
                    if (autoLoginHeaders != null && !autoLoginHeaders.isEmpty()) {
                        dispatchAutoLogin(autoLoginHeaders.get(0),
                                params.optBoolean("isForMainFrame", false));
                    }
                    ByteArrayOutputStream body = new ByteArrayOutputStream();
                    if (!"HEAD".equals(method) && status != 204 && status != 304) {
                        if (chunked) {
                            if (!readChunked(in, body)) {
                                return denied(result, "net::ERR_TOO_LARGE");
                            }
                        } else if (contentLength != null) {
                            long length;
                            try {
                                length = Long.parseLong(contentLength.trim());
                            } catch (NumberFormatException e) {
                                return denied(result, "net::ERR_FAILED");
                            }
                            if (length > MAX_INTERCEPT_BODY) {
                                return denied(result, "net::ERR_TOO_LARGE");
                            }
                            byte[] chunk = new byte[8192];
                            long remaining = length;
                            while (remaining > 0) {
                                int n = in.read(chunk, 0, (int) Math.min(chunk.length, remaining));
                                if (n < 0) {
                                    return denied(result, "net::ERR_FAILED");
                                }
                                body.write(chunk, 0, n);
                                remaining -= n;
                            }
                        } else {
                            byte[] chunk = new byte[8192];
                            int n;
                            while ((n = in.read(chunk)) > 0) {
                                if (body.size() + n > MAX_INTERCEPT_BODY) {
                                    return denied(result, "net::ERR_TOO_LARGE");
                                }
                                body.write(chunk, 0, n);
                            }
                        }
                    }
                    if (status == 401 && authAttempts < 3 && mHttpAuthEnabled) {
                        List<String> challenges = grouped.get("www-authenticate");
                        String challenge = challenges == null || challenges.isEmpty()
                                ? null : challenges.get(0);
                        String realm = AcosHttpAuth.basicRealm(challenge);
                        if (realm != null) {
                            AcosHttpAuth.Decision decision = AcosHttpAuth.askLoopback(
                                    WebViewChromiumCore.this, authHost, realm,
                                    authAttempts == 0);
                            if (decision != null && decision.proceed) {
                                authHeader = basicAuthorization(
                                        decision.username, decision.password);
                                authAttempts++;
                                Log.i(TAG, "req.intercept loopback auth retry " + url
                                        + " attempt=" + authAttempts);
                                continue;
                            }
                        }
                    }
                    result.put("action", "fulfill");
                    result.put("status", status);
                    if (statusParts.length > 2 && !statusParts[2].trim().isEmpty()) {
                        result.put("reason", statusParts[2].trim());
                    }
                    String responseMime = contentType;
                    if (responseMime == null || responseMime.isEmpty()) {
                        responseMime = sniffLoopbackMime(body.toByteArray(), url);
                    }
                    if (responseMime != null && !responseMime.isEmpty()) {
                        String[] parts = responseMime.split(";");
                        result.put("mime", parts[0].trim());
                        for (int i = 1; i < parts.length; i++) {
                            String part = parts[i].trim();
                            if (part.toLowerCase(java.util.Locale.ROOT).startsWith("charset=")) {
                                result.put("encoding", part.substring("charset=".length()).trim());
                            }
                        }
                    }
                    List<String> dispositions = grouped.get("content-disposition");
                    String dispositionHeader = dispositions == null || dispositions.isEmpty()
                            ? null : dispositions.get(0);
                    String contentTypeHeader = contentType;
                    if (dispositionHeader != null) {
                        mDownloadMeta.put(url, new String[] {
                                dispositionHeader, contentTypeHeader, contentLength });
                    }
                    JSONObject headers = new JSONObject();
                    for (Map.Entry<String, List<String>> entry : grouped.entrySet()) {
                        String lower = entry.getKey();
                        if ("connection".equals(lower)
                                || "keep-alive".equals(lower)
                                || "transfer-encoding".equals(lower)
                                || "content-length".equals(lower)
                                || "content-type".equals(lower)) {
                            continue;
                        }
                        StringBuilder joined = new StringBuilder();
                        for (String value : entry.getValue()) {
                            if (value == null) {
                                continue;
                            }
                            if (joined.length() > 0) {
                                joined.append(", ");
                            }
                            joined.append(value);
                        }
                        if (joined.length() > 0) {
                            headers.put(originalNames.get(lower), joined.toString());
                        }
                    }
                    result.put("headers", headers);
                    result.put("bodyB64", Base64.encodeToString(body.toByteArray(), Base64.NO_WRAP));
                    if (baseCacheEligible && authHeader == null
                            && cacheMode != WebSettings.LOAD_NO_CACHE
                            && status == 200
                            && loopbackResponseCacheable(grouped)) {
                        LoopbackCacheEntry entry = new LoopbackCacheEntry();
                        entry.status = status;
                        if (statusParts.length > 2 && !statusParts[2].trim().isEmpty()) {
                            entry.reason = statusParts[2].trim();
                        }
                        if (responseMime != null && !responseMime.isEmpty()) {
                            String[] parts = responseMime.split(";");
                            entry.mime = parts[0].trim();
                            for (int i = 1; i < parts.length; i++) {
                                String part = parts[i].trim();
                                if (part.toLowerCase(java.util.Locale.ROOT)
                                        .startsWith("charset=")) {
                                    entry.encoding =
                                            part.substring("charset=".length()).trim();
                                }
                            }
                        }
                        entry.headers = headers;
                        entry.body = body.toByteArray();
                        entry.expiresAtMillis = loopbackExpiresAt(grouped);
                        putLoopbackCache(url, entry);
                    }
                    Log.i(TAG, "req.intercept loopback " + method + " " + url + " status=" + status);
                    return result;
                } catch (javax.net.ssl.SSLException sslFailure) {
                    Log.i(TAG, "req.intercept loopback tls read failed " + url + ": " + sslFailure);
                    return denied(result, "net::ERR_SSL_PROTOCOL_ERROR");
                } finally {
                    try {
                        socket.close();
                    } catch (IOException ignored) {
                    }
                }
            }
        }

        private String basicAuthorization(String username, String password) {
            String user = username == null ? "" : username;
            String pass = password == null ? "" : password;
            String token = Base64.encodeToString((user + ":" + pass).getBytes(StandardCharsets.UTF_8),
                    Base64.NO_WRAP);
            return "Basic " + token;
        }

        private String readHttpLine(InputStream in) throws IOException {
            ByteArrayOutputStream line = new ByteArrayOutputStream();
            int b;
            boolean any = false;
            while ((b = in.read()) >= 0) {
                any = true;
                if (b == '\n') {
                    break;
                }
                if (b != '\r') {
                    line.write(b);
                }
                if (line.size() > 65536) {
                    throw new IOException("HTTP line too long");
                }
            }
            if (!any) {
                return null;
            }
            return line.toString("UTF-8");
        }

        private boolean readChunked(InputStream in, ByteArrayOutputStream body) throws IOException {
            byte[] chunk = new byte[8192];
            while (true) {
                String sizeLine = readHttpLine(in);
                if (sizeLine == null) {
                    throw new IOException("truncated chunked body");
                }
                int semicolon = sizeLine.indexOf(';');
                String sizeText = (semicolon >= 0 ? sizeLine.substring(0, semicolon) : sizeLine).trim();
                int size;
                try {
                    size = Integer.parseInt(sizeText, 16);
                } catch (NumberFormatException e) {
                    throw new IOException("bad chunk size");
                }
                if (size == 0) {
                    while (true) {
                        String trailer = readHttpLine(in);
                        if (trailer == null || trailer.isEmpty()) {
                            return true;
                        }
                    }
                }
                if (size < 0 || size > MAX_INTERCEPT_BODY - body.size()) {
                    return false;
                }
                int remaining = size;
                while (remaining > 0) {
                    int n = in.read(chunk, 0, Math.min(chunk.length, remaining));
                    if (n < 0) {
                        throw new IOException("truncated chunk");
                    }
                    body.write(chunk, 0, n);
                    remaining -= n;
                }
                readHttpLine(in);
            }
        }

        private Map<String, String> stringMap(JSONObject raw) {
            Map<String, String> out = new HashMap<>();
            java.util.Iterator<String> keys =
                    raw == null ? Collections.emptyIterator() : raw.keys();
            while (keys.hasNext()) {
                String key = keys.next();
                if (!raw.isNull(key)) {
                    out.put(key, raw.optString(key, ""));
                }
            }
            return out;
        }

        private WebResourceResponse callServiceWorkerShouldIntercept(
                ServiceWorkerClient client, JSONObject params, String url) {
            Map<String, String> headers = stringMap(params.optJSONObject("headers"));
            String method = params.optString("method", "GET");
            AcosWebResourceRequest request = new AcosWebResourceRequest(
                    url, method, headers, params.optBoolean("isForMainFrame", false),
                    params.optBoolean("hasGesture", false), params.optBoolean("isRedirect", false));
            return client.shouldInterceptRequest((WebResourceRequest) request);
        }

        private WebResourceResponse callShouldIntercept(
                WebViewClient client, JSONObject params, String url) {
            Map<String, String> headers = stringMap(params.optJSONObject("headers"));
            String method = params.optString("method", "GET");
            AcosWebResourceRequest request = new AcosWebResourceRequest(
                    url, method, headers, params.optBoolean("isForMainFrame", false),
                    params.optBoolean("hasGesture", false), params.optBoolean("isRedirect", false));
            Log.i(TAG, "shouldInterceptRequest " + method + " " + url
                    + " main=" + request.isForMainFrame() + " gesture=" + request.hasGesture());
            return client.shouldInterceptRequest(mWebView, (WebResourceRequest) request);
        }

        private JSONObject serializeResponse(
                JSONObject result, WebResourceResponse response) throws Exception {
            result.put("action", "fulfill");
            int status = response.getStatusCode();
            String reason = response.getReasonPhrase();
            if (status < 100 || status > 999) {
                if (response.getData() == null) {
                    status = 404;
                    reason = "Not Found";
                } else {
                    status = 200;
                    reason = "OK";
                }
            }
            result.put("status", status);
            if (reason != null && !reason.isEmpty()) {
                result.put("reason", reason);
            }
            String mime = response.getMimeType();
            if (mime != null && !mime.isEmpty()) {
                result.put("mime", mime);
            }
            String encoding = response.getEncoding();
            if (encoding != null && !encoding.isEmpty()) {
                result.put("encoding", encoding);
            }
            JSONObject headers = new JSONObject();
            Map<String, String> responseHeaders = response.getResponseHeaders();
            if (responseHeaders != null) {
                for (Map.Entry<String, String> entry : responseHeaders.entrySet()) {
                    if (entry.getKey() != null && entry.getValue() != null) {
                        headers.put(entry.getKey(), entry.getValue());
                    }
                }
            }
            result.put("headers", headers);
            InputStream data = response.getData();
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            if (data != null) {
                try {
                    byte[] chunk = new byte[8192];
                    int total = 0;
                    int n;
                    while ((n = data.read(chunk)) > 0) {
                        total += n;
                        if (total > MAX_INTERCEPT_BODY) {
                            result.put("action", "fail");
                            result.put("reason", "net::ERR_TOO_LARGE");
                            Log.w(TAG, "shouldInterceptRequest response too large: " + result.optString("url", ""));
                            return result;
                        }
                        out.write(chunk, 0, n);
                    }
                } finally {
                    data.close();
                }
            }
            result.put("bodyB64", Base64.encodeToString(out.toByteArray(), Base64.NO_WRAP));
            return result;
        }

        private JSONObject denied(JSONObject result, String reason) {
            try {
                result.put("action", "fail");
                result.put("reason", reason);
            } catch (org.json.JSONException ignored) {
            }
            return result;
        }

        private boolean isWithinPath(String path, String root) {
            if (path == null || !path.startsWith("/")) {
                return false;
            }
            return path.equals(root) || path.startsWith(root + "/");
        }


        private String mimeOf(String path) {
            String lower = path.toLowerCase(java.util.Locale.ROOT);
            if (lower.endsWith(".html") || lower.endsWith(".htm")) {
                return "text/html";
            }
            if (lower.endsWith(".js")) {
                return "application/javascript";
            }
            if (lower.endsWith(".css")) {
                return "text/css";
            }
            if (lower.endsWith(".json")) {
                return "application/json";
            }
            if (lower.endsWith(".svg")) {
                return "image/svg+xml";
            }
            if (lower.endsWith(".png")) {
                return "image/png";
            }
            if (lower.endsWith(".jpg") || lower.endsWith(".jpeg")) {
                return "image/jpeg";
            }
            if (lower.endsWith(".gif")) {
                return "image/gif";
            }
            if (lower.endsWith(".webp")) {
                return "image/webp";
            }
            if (lower.endsWith(".woff2")) {
                return "font/woff2";
            }
            if (lower.endsWith(".woff")) {
                return "font/woff";
            }
            if (lower.endsWith(".ttf")) {
                return "font/ttf";
            }
            if (lower.endsWith(".ico")) {
                return "image/x-icon";
            }
            if (lower.endsWith(".txt")) {
                return "text/plain";
            }
            if (lower.endsWith(".xml")) {
                return "application/xml";
            }
            if (lower.endsWith(".wasm")) {
                return "application/wasm";
            }
            if (lower.endsWith(".mp3")) {
                return "audio/mpeg";
            }
            if (lower.endsWith(".mp4")) {
                return "video/mp4";
            }
            return "application/octet-stream";
        }
    }

    // -- helpers ------------------------------------------------------------

    private JSONObject params() {
        return new JSONObject();
    }

    private void call(String op) {
        JSONObject params = params();
        try {
            params.put("view", mView);
            mTransport.call(op, params);
        } catch (Exception e) {
            Log.w(TAG, op + " failed: " + e);
        }
    }

    private static RuntimeException failure(String op, Exception e) {
        return e instanceof RuntimeException
                ? (RuntimeException) e
                : new RuntimeException("ACOS WebView provider: " + op + " failed: " + e, e);
    }

    /** The view id the broker knows this View by (diagnostics only). */
    int viewId() {
        return mView;
    }

    /** The guest's density, i.e. what `view.setViewport` reported. */
    float density() {
        return mDensity;
    }

    String currentUrl() {
        return shownUrl(mUrl);
    }

    String currentTitle() {
        return mTitle;
    }

    Bitmap favicon() {
        return mFavicon;
    }

    String touchIconUrl() {
        return mTouchIconUrl;
    }

    int currentProgress() {
        return mProgress;
    }

    long frameSeq() {
        return mFrameSeq;
    }

    boolean privateBrowsing() {
        return mPrivateBrowsing;
    }

    void setPaused(boolean paused) {
        mPaused = paused;
    }

    boolean paused() {
        return mPaused;
    }

    void pauseTimers() {
        queueSessionTimers(true);
    }

    void resumeTimers() {
        queueSessionTimers(false);
    }

    private void queueSessionTimers(final boolean paused) {
        final AcosWebViewTransport.Transport transport = mTransport;
        try {
            sTimers.execute(() -> {
                try {
                    JSONObject params = new JSONObject();
                    params.put("paused", paused);
                    transport.call("session.setTimersPaused", params);
                } catch (Exception e) {
                    Log.w(TAG, "session.setTimersPaused failed: " + e);
                }
            });
        } catch (Exception e) {
            Log.w(TAG, "session.setTimersPaused rejected: " + e);
        }
    }
}
