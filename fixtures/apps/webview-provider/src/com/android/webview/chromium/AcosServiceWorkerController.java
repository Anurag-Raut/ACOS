package com.android.webview.chromium;

import android.webkit.ServiceWorkerClient;
import android.webkit.ServiceWorkerController;
import android.webkit.ServiceWorkerWebSettings;

public class AcosServiceWorkerController extends ServiceWorkerController {
    private final AcosServiceWorkerWebSettings mSettings = new AcosServiceWorkerWebSettings();
    private volatile ServiceWorkerClient mClient;

    AcosServiceWorkerController() {}

    @Override
    public ServiceWorkerWebSettings getServiceWorkerWebSettings() {
        return mSettings;
    }

    @Override
    public void setServiceWorkerClient(ServiceWorkerClient client) {
        mClient = client;
    }

    ServiceWorkerClient client() {
        return mClient;
    }
}
