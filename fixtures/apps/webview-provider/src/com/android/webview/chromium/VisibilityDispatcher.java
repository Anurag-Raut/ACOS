package com.android.webview.chromium;

import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.RejectedExecutionException;

/**
 * Ordered `view.setVisibility` updates for one WebView: skips unchanged
 * repeat states and sends each change, in order, on one daemon worker.
 */
final class VisibilityDispatcher {
    interface Sink {
        void send(boolean visible, boolean windowVisible);
    }

    private final Sink mSink;
    private final Object mLock = new Object();
    private ExecutorService mWorker = newWorker();
    private Boolean mSent;
    private boolean mClosed;

    VisibilityDispatcher(Sink sink) {
        mSink = sink;
    }

    private static ExecutorService newWorker() {
        return Executors.newSingleThreadExecutor(r -> {
            Thread thread = new Thread(r, "acos-webview-visibility");
            thread.setDaemon(true);
            return thread;
        });
    }

    /** Whether `(visible, windowVisible)` differs from the last claimed state. */
    boolean claim(boolean visible, boolean windowVisible) {
        synchronized (mLock) {
            return !mClosed && claimLocked(visible, windowVisible);
        }
    }

    private boolean claimLocked(boolean visible, boolean windowVisible) {
        boolean shown = visible && windowVisible;
        if (mSent == null) {
            if (shown) {
                mSent = Boolean.TRUE;
                return false;
            }
        } else if (mSent.booleanValue() == shown) {
            return false;
        }
        mSent = Boolean.valueOf(shown);
        return true;
    }

    /** Claim the state and queue a send on the one ordered worker when changed. */
    void update(final boolean visible, final boolean windowVisible) {
        synchronized (mLock) {
            if (mClosed || !claimLocked(visible, windowVisible)) {
                return;
            }
            try {
                mWorker.execute(() -> mSink.send(visible, windowVisible));
            } catch (RejectedExecutionException ignored) {
            }
        }
    }

    /** Forget the tracked state and drop queued sends (cancelled adoption). */
    void reset() {
        ExecutorService previous;
        synchronized (mLock) {
            mSent = null;
            previous = mWorker;
            mWorker = newWorker();
        }
        previous.shutdownNow();
    }

    /** Drop queued sends and reject new work (view destroyed). */
    void close() {
        ExecutorService previous;
        synchronized (mLock) {
            mClosed = true;
            mSent = null;
            previous = mWorker;
        }
        previous.shutdownNow();
    }
}
