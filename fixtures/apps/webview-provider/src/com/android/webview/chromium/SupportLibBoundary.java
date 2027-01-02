package com.android.webview.chromium;

import android.net.Uri;
import android.os.Handler;
import android.util.Log;
import android.webkit.WebChromeClient;
import android.webkit.WebMessage;
import android.webkit.WebMessagePort;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.Callable;
import java.util.concurrent.atomic.AtomicReference;

public final class SupportLibBoundary {
    private static final String TAG = "ACOSWvBoundary";

    private static final String[] FEATURES = {
        "WEB_MESSAGE_LISTENER",
        "DOCUMENT_START_SCRIPT:1",
        "WEB_MESSAGE_PORT_POST_MESSAGE",
        "WEB_MESSAGE_PORT_CLOSE",
        "WEB_MESSAGE_PORT_SET_MESSAGE_CALLBACK",
        "CREATE_WEB_MESSAGE_CHANNEL",
        "POST_WEB_MESSAGE",
        "WEB_MESSAGE_CALLBACK_ON_MESSAGE",
    };

    private static final Object[] NO_ARGS = new Object[0];

    private SupportLibBoundary() {}

    public static InvocationHandler createWebViewProviderFactory() {
        return new FactoryHandler();
    }

    static void onPostMessage(
            InvocationHandler listener,
            WebView webView,
            WebViewChromiumCore core,
            String name,
            long contextId,
            String data,
            String origin,
            boolean isMainFrame) {
        if (listener == null) {
            return;
        }
        try {
            MessageHandler message = new MessageHandler(core, data, null);
            ReplyProxyHandler reply = new ReplyProxyHandler(core, name, contextId);
            Uri uri = Uri.parse(origin == null || origin.isEmpty() ? "null" : origin);
            invokeBoundary(
                    listener,
                    "org.chromium.support_lib_boundary.WebMessageListenerBoundaryInterface",
                    "onPostMessage",
                    new Class<?>[] {
                        WebView.class,
                        InvocationHandler.class,
                        Uri.class,
                        boolean.class,
                        InvocationHandler.class
                    },
                    new Object[] {webView, message, uri, isMainFrame, reply});
        } catch (Throwable t) {
            Log.w(TAG, "WebMessageListener.onPostMessage failed: " + t);
        }
    }

    private static Object invokeBoundary(
            InvocationHandler handler,
            String interfaceName,
            String methodName,
            Class<?>[] parameterTypes,
            Object[] args) throws Throwable {
        ClassLoader loader = handler.getClass().getClassLoader();
        Class<?> iface = Class.forName(interfaceName, true, loader);
        Method method = iface.getMethod(methodName, parameterTypes);
        try {
            return handler.invoke(null, method, args);
        } catch (InvocationTargetException e) {
            throw e.getTargetException();
        }
    }

    private static WebMessage decodeMessage(InvocationHandler handler) throws Throwable {
        if (handler == null) {
            throw new NullPointerException("message must not be null");
        }
        String interfaceName = "org.chromium.support_lib_boundary.WebMessageBoundaryInterface";
        String data = (String)
                invokeBoundary(handler, interfaceName, "getData", new Class<?>[0], NO_ARGS);
        InvocationHandler[] portHandlers = (InvocationHandler[])
                invokeBoundary(handler, interfaceName, "getPorts", new Class<?>[0], NO_ARGS);
        List<WebMessagePort> ports = new ArrayList<>();
        if (portHandlers != null) {
            for (InvocationHandler port : portHandlers) {
                ports.add(resolvePort(port));
            }
        }
        if (data == null) {
            data = "";
        }
        return new WebMessage(data, ports.toArray(new WebMessagePort[0]));
    }

    private static WebViewChromiumCore.MessagePort resolvePort(InvocationHandler handler) {
        if (handler instanceof PortHandler) {
            return ((PortHandler) handler).mPort;
        }
        throw new IllegalArgumentException("unsupported WebMessagePort handler");
    }

    private abstract static class BaseHandler implements InvocationHandler {
        @Override
        public final Object invoke(Object proxy, Method method, Object[] args) throws Throwable {
            String name = method.getName();
            int count = method.getParameterCount();
            if ("toString".equals(name) && count == 0) {
                return getClass().getSimpleName();
            }
            if ("hashCode".equals(name) && count == 0) {
                return System.identityHashCode(this);
            }
            if ("equals".equals(name) && count == 1) {
                return proxy != null ? proxy == args[0] : this == args[0];
            }
            return handle(name, args == null ? NO_ARGS : args, method);
        }

        protected abstract Object handle(String name, Object[] args, Method method)
                throws Throwable;

        protected UnsupportedOperationException unsupported(String name) {
            return new UnsupportedOperationException(
                    "Raydo WebView support library boundary: unsupported method " + name);
        }
    }

    private static final class FactoryHandler extends BaseHandler {
        @Override
        protected Object handle(String name, Object[] args, Method method) throws Throwable {
            switch (name) {
                case "getSupportedFeatures":
                    return FEATURES.clone();
                case "createWebView": {
                    WebView view = (WebView) args[0];
                    WebViewChromiumCore core = WebViewChromiumCore.forWebView(view);
                    if (core == null) {
                        throw new IllegalStateException("no ACOS provider core for WebView");
                    }
                    return new ProviderHandler(core);
                }
                case "getWebkitToCompatConverter":
                    return new ConverterHandler();
                case "getStatics":
                    return new StaticsHandler();
                default:
                    throw unsupported(name);
            }
        }
    }

    private static final class ProviderHandler extends BaseHandler {
        private final WebViewChromiumCore mCore;

        ProviderHandler(WebViewChromiumCore core) {
            mCore = core;
        }

        @Override
        protected Object handle(String name, Object[] args, Method method) throws Throwable {
            switch (name) {
                case "createWebMessageChannel": {
                    WebMessagePort[] ports = mCore.createWebMessageChannel();
                    InvocationHandler[] handlers = new InvocationHandler[ports.length];
                    for (int i = 0; i < ports.length; i++) {
                        handlers[i] = new PortHandler(
                                mCore, (WebViewChromiumCore.MessagePort) ports[i]);
                    }
                    return handlers;
                }
                case "postMessageToMainFrame": {
                    InvocationHandler message = (InvocationHandler) args[0];
                    Uri targetOrigin = (Uri) args[1];
                    mCore.postMessageToMainFrame(decodeMessage(message), targetOrigin);
                    return null;
                }
                case "addWebMessageListener":
                    mCore.addWebMessageListener(
                            (String) args[0], (String[]) args[1], (InvocationHandler) args[2]);
                    return null;
                case "removeWebMessageListener":
                    mCore.removeWebMessageListener((String) args[0]);
                    return null;
                case "addDocumentStartJavaScript": {
                    long id = mCore.addDocumentStartScript(
                            (String) args[0], (String[]) args[1]);
                    return new ScriptHandler(mCore, id);
                }
                case "getWebViewClient":
                    return (WebViewClient) mCore.client();
                case "getWebChromeClient":
                    return (WebChromeClient) mCore.chromeClient();
                default:
                    throw unsupported(name);
            }
        }
    }

    private static final class StaticsHandler extends BaseHandler {
        @Override
        protected Object handle(String name, Object[] args, Method method) {
            switch (name) {
                case "getSafeBrowsingPrivacyPolicyUrl":
                    return Uri.parse("https://www.google.com/chrome/privacy/");
                case "initSafeBrowsing":
                case "setSafeBrowsingWhitelist":
                case "setSafeBrowsingAllowlist": {
                    Object cb = args.length > 1 ? args[1] : null;
                    if (cb instanceof android.webkit.ValueCallback) {
                        ((android.webkit.ValueCallback<Boolean>) cb).onReceiveValue(Boolean.FALSE);
                    }
                    return null;
                }
                case "isMultiProcessEnabled":
                    return Boolean.TRUE;
                case "getVariationsHeader":
                    return "";
                default:
                    throw unsupported(name);
            }
        }
    }

    private static final class ConverterHandler extends BaseHandler {
        @Override
        protected Object handle(String name, Object[] args, Method method) throws Throwable {
            if ("convertWebMessagePort".equals(name)) {
                Object value = args[0];
                if (value instanceof InvocationHandler) {
                    return resolvePort((InvocationHandler) value);
                }
                if (value instanceof WebViewChromiumCore.MessagePort) {
                    WebViewChromiumCore.MessagePort port =
                            (WebViewChromiumCore.MessagePort) value;
                    return new PortHandler(port.owner(), port);
                }
                throw new IllegalArgumentException(
                        "unsupported WebMessagePort conversion: " + value);
            }
            throw unsupported(name);
        }
    }

    private static final class PortHandler extends BaseHandler {
        private final WebViewChromiumCore mCore;
        private final WebViewChromiumCore.MessagePort mPort;

        PortHandler(WebViewChromiumCore core, WebViewChromiumCore.MessagePort port) {
            mCore = core;
            mPort = port;
        }

        @Override
        protected Object handle(String name, Object[] args, Method method) throws Throwable {
            switch (name) {
                case "postMessage":
                    mPort.postMessage(decodeMessage((InvocationHandler) args[0]));
                    return null;
                case "close":
                    mPort.close();
                    return null;
                case "setWebMessageCallback": {
                    InvocationHandler callback = (InvocationHandler) args[0];
                    Handler handler = args.length > 1 ? (Handler) args[1] : null;
                    mPort.setWebMessageCallback(
                            new WebMessagePort.WebMessageCallback() {
                                @Override
                                public void onMessage(WebMessagePort port, WebMessage message) {
                                    if (callback == null) {
                                        return;
                                    }
                                    try {
                                        WebViewChromiumCore.MessagePort[] inbound =
                                                message.getPorts() == null
                                                        ? new WebViewChromiumCore.MessagePort[0]
                                                        : toCorePorts(message.getPorts());
                                        MessageHandler messageHandler = new MessageHandler(
                                                mCore, message.getData(), inbound);
                                        invokeBoundary(
                                                callback,
                                                "org.chromium.support_lib_boundary."
                                                        + "WebMessageCallbackBoundaryInterface",
                                                "onMessage",
                                                new Class<?>[] {
                                                    InvocationHandler.class,
                                                    InvocationHandler.class
                                                },
                                                new Object[] {PortHandler.this, messageHandler});
                                    } catch (Throwable t) {
                                        Log.w(TAG, "WebMessageCallback.onMessage failed: " + t);
                                    }
                                }
                            },
                            handler);
                    return null;
                }
                default:
                    throw unsupported(name);
            }
        }

        private static WebViewChromiumCore.MessagePort[] toCorePorts(WebMessagePort[] ports) {
            WebViewChromiumCore.MessagePort[] out =
                    new WebViewChromiumCore.MessagePort[ports.length];
            for (int i = 0; i < ports.length; i++) {
                if (!(ports[i] instanceof WebViewChromiumCore.MessagePort)) {
                    throw new IllegalArgumentException("unsupported WebMessagePort in message");
                }
                out[i] = (WebViewChromiumCore.MessagePort) ports[i];
            }
            return out;
        }
    }

    private static final class MessageHandler extends BaseHandler {
        private final WebViewChromiumCore mCore;
        private final String mData;
        private final WebViewChromiumCore.MessagePort[] mPorts;

        MessageHandler(
                WebViewChromiumCore core,
                String data,
                WebViewChromiumCore.MessagePort[] ports) {
            mCore = core;
            mData = data == null ? "" : data;
            mPorts = ports == null ? new WebViewChromiumCore.MessagePort[0] : ports;
        }

        @Override
        protected Object handle(String name, Object[] args, Method method) throws Throwable {
            switch (name) {
                case "getData":
                    return mData;
                case "getPorts": {
                    InvocationHandler[] handlers = new InvocationHandler[mPorts.length];
                    for (int i = 0; i < mPorts.length; i++) {
                        handlers[i] = new PortHandler(mCore, mPorts[i]);
                    }
                    return handlers;
                }
                case "getMessagePayload":
                    return null;
                case "getSupportedFeatures":
                    return new String[0];
                default:
                    throw unsupported(name);
            }
        }
    }

    private static final class ReplyProxyHandler extends BaseHandler {
        private final WebViewChromiumCore mCore;
        private final String mName;
        private final long mContextId;
        private final AtomicReference<Object> mPeer = new AtomicReference<>();

        ReplyProxyHandler(WebViewChromiumCore core, String name, long contextId) {
            mCore = core;
            mName = name;
            mContextId = contextId;
        }

        @Override
        protected Object handle(String name, Object[] args, Method method) throws Throwable {
            switch (name) {
                case "postMessage":
                    mCore.replyToListener(mName, mContextId, (String) args[0]);
                    return null;
                case "getOrCreatePeer": {
                    Object peer = mPeer.get();
                    if (peer != null) {
                        return peer;
                    }
                    synchronized (this) {
                        peer = mPeer.get();
                        if (peer == null) {
                            peer = ((Callable<?>) args[0]).call();
                            mPeer.set(peer);
                        }
                    }
                    return peer;
                }
                case "postMessageWithPayload":
                    throw unsupported(name);
                default:
                    throw unsupported(name);
            }
        }
    }

    private static final class ScriptHandler extends BaseHandler {
        private final WebViewChromiumCore mCore;
        private long mId;

        ScriptHandler(WebViewChromiumCore core, long id) {
            mCore = core;
            mId = id;
        }

        @Override
        protected Object handle(String name, Object[] args, Method method) throws Throwable {
            if ("remove".equals(name)) {
                long id = mId;
                mId = -1;
                if (id >= 0) {
                    mCore.removeDocumentStartScript(id);
                }
                return null;
            }
            throw unsupported(name);
        }
    }
}
