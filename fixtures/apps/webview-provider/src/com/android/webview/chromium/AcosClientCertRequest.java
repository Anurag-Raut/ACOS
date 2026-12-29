package com.android.webview.chromium;

import android.webkit.ClientCertRequest;
import java.security.Principal;
import java.security.PrivateKey;
import java.security.cert.X509Certificate;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

final class AcosClientCertRequest extends ClientCertRequest {
    static final int NONE = 0;
    static final int PROCEED = 1;
    static final int CANCEL = 2;
    static final int IGNORE = 3;

    private final String mHost;
    private final int mPort;
    private final String[] mKeyTypes;
    private final Principal[] mPrincipals;
    private final CountDownLatch mAnswered = new CountDownLatch(1);
    private volatile int mAction = NONE;
    private volatile PrivateKey mKey;
    private volatile X509Certificate[] mChain;

    AcosClientCertRequest(String host, int port, String[] keyTypes, Principal[] principals) {
        mHost = host;
        mPort = port;
        mKeyTypes = keyTypes;
        mPrincipals = principals;
    }

    @Override
    public String[] getKeyTypes() {
        return mKeyTypes;
    }

    @Override
    public Principal[] getPrincipals() {
        return mPrincipals;
    }

    @Override
    public String getHost() {
        return mHost;
    }

    @Override
    public int getPort() {
        return mPort;
    }

    @Override
    public void proceed(PrivateKey privateKey, X509Certificate[] chain) {
        if (mAnswered.getCount() == 0) {
            return;
        }
        mKey = privateKey;
        mChain = chain;
        mAction = PROCEED;
        mAnswered.countDown();
    }

    @Override
    public void cancel() {
        if (mAnswered.getCount() == 0) {
            return;
        }
        mAction = CANCEL;
        mAnswered.countDown();
    }

    @Override
    public void ignore() {
        if (mAnswered.getCount() == 0) {
            return;
        }
        mAction = IGNORE;
        mAnswered.countDown();
    }

    int await(long seconds) {
        try {
            if (!mAnswered.await(seconds, TimeUnit.SECONDS)) {
                return NONE;
            }
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            return NONE;
        }
        return mAction;
    }

    PrivateKey key() {
        return mKey;
    }

    X509Certificate[] chain() {
        return mChain;
    }
}
