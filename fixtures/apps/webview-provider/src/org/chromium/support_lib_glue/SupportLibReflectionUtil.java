package org.chromium.support_lib_glue;

import java.lang.reflect.InvocationHandler;

public final class SupportLibReflectionUtil {
    private SupportLibReflectionUtil() {}

    public static InvocationHandler createWebViewProviderFactory() {
        return com.android.webview.chromium.SupportLibBoundary.createWebViewProviderFactory();
    }
}
