package dev.acos.fixtures.a11ybubble;

import android.accessibilityservice.AccessibilityService;
import android.accessibilityservice.AccessibilityServiceInfo;
import android.graphics.Color;
import android.graphics.PixelFormat;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.view.Gravity;
import android.view.MotionEvent;
import android.view.View;
import android.view.WindowManager;
import android.view.accessibility.AccessibilityEvent;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityWindowInfo;
import android.widget.TextView;

import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

public class BubbleService extends AccessibilityService {
    static final String TAG = "ACOSOVL";

    private final Handler main = new Handler(Looper.getMainLooper());
    private final ExecutorService worker = Executors.newSingleThreadExecutor();

    private WindowManager windowManager;
    private View bubble;
    private View toggle;
    private View sheet;
    private WindowManager.LayoutParams bubbleParams;

    @Override
    protected void onServiceConnected() {
        AccessibilityServiceInfo info = getServiceInfo();
        Log.i(TAG, "connected class=" + getClass().getSimpleName()
                + " pid=" + android.os.Process.myPid()
                + " events=" + (info == null ? -1 : info.eventTypes)
                + " capabilities=" + (info == null ? -1 : info.getCapabilities()));
        main.post(this::addOverlays);
    }

    private void addOverlays() {
        try {
            windowManager = (WindowManager) getSystemService(WINDOW_SERVICE);
            TextView bubbleView = new TextView(this);
            bubbleView.setText("bubble");
            bubbleView.setGravity(Gravity.CENTER);
            bubbleView.setBackgroundColor(Color.rgb(255, 80, 0));
            bubbleParams = params(160, 160, 40, 300,
                    WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                            | WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL);
            bubbleView.setOnTouchListener(new DragListener());
            windowManager.addView(bubbleView, bubbleParams);
            bubble = bubbleView;
            Log.i(TAG, "bubble_added type=" + bubbleParams.type
                    + " token=" + (bubbleParams.token == null ? "null" : "set"));

            TextView toggleView = new TextView(this);
            toggleView.setText("sheet");
            toggleView.setGravity(Gravity.CENTER);
            toggleView.setBackgroundColor(Color.argb(200, 0, 120, 255));
            WindowManager.LayoutParams toggleParams = params(160, 160, 40, 700,
                    WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                            | WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL);
            toggleView.setOnClickListener(v -> toggleSheet());
            windowManager.addView(toggleView, toggleParams);
            toggle = toggleView;
        } catch (Throwable failure) {
            Log.i(TAG, "bubble_added error=" + failure);
        }
    }

    private WindowManager.LayoutParams params(int width, int height, int x, int y, int flags) {
        WindowManager.LayoutParams params = new WindowManager.LayoutParams(
                width, height,
                WindowManager.LayoutParams.TYPE_ACCESSIBILITY_OVERLAY,
                flags, PixelFormat.TRANSLUCENT);
        params.gravity = Gravity.TOP | Gravity.START;
        params.x = x;
        params.y = y;
        return params;
    }

    private void toggleSheet() {
        try {
            if (sheet != null) {
                windowManager.removeView(sheet);
                sheet = null;
                Log.i(TAG, "sheet hidden");
                return;
            }
            TextView view = new TextView(this);
            view.setText("sheet-overlay");
            view.setGravity(Gravity.CENTER);
            view.setBackgroundColor(Color.argb(255, 20, 20, 40));
            view.setTextColor(Color.WHITE);
            view.setOnClickListener(v -> toggleSheet());
            WindowManager.LayoutParams params = params(
                    WindowManager.LayoutParams.MATCH_PARENT,
                    WindowManager.LayoutParams.MATCH_PARENT, 0, 0,
                    WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE);
            windowManager.addView(view, params);
            sheet = view;
            Log.i(TAG, "sheet shown");
        } catch (Throwable failure) {
            Log.i(TAG, "sheet error=" + failure);
        }
    }

    private final class DragListener implements View.OnTouchListener {
        private float downX;
        private float downY;
        private int startX;
        private int startY;
        private boolean dragging;
        private int moveCount;
        private int distinctMoves;
        private float lastMoveX;
        private float lastMoveY;

        @Override
        public boolean onTouch(View view, MotionEvent event) {
            switch (event.getActionMasked()) {
                case MotionEvent.ACTION_DOWN:
                    downX = event.getRawX();
                    downY = event.getRawY();
                    startX = bubbleParams.x;
                    startY = bubbleParams.y;
                    dragging = false;
                    moveCount = 0;
                    distinctMoves = 0;
                    lastMoveX = downX;
                    lastMoveY = downY;
                    Log.i(TAG, "bubble_down raw=" + (int) downX + "," + (int) downY);
                    return true;
                case MotionEvent.ACTION_MOVE: {
                    moveCount++;
                    float rawX = event.getRawX();
                    float rawY = event.getRawY();
                    float dx = rawX - downX;
                    float dy = rawY - downY;
                    if (Math.abs(rawX - lastMoveX) >= 1f || Math.abs(rawY - lastMoveY) >= 1f) {
                        distinctMoves++;
                        lastMoveX = rawX;
                        lastMoveY = rawY;
                    }
                    if (!dragging && Math.abs(dx) + Math.abs(dy) > 24f) {
                        dragging = true;
                        Log.i(TAG, "bubble_drag_start dx=" + Math.round(dx) + " dy=" + Math.round(dy));
                    }
                    return true;
                }
                case MotionEvent.ACTION_UP:
                    if (dragging) {
                        int dx = Math.round(event.getRawX() - downX);
                        int dy = Math.round(event.getRawY() - downY);
                        bubbleParams.x = startX + dx;
                        bubbleParams.y = startY + dy;
                        windowManager.updateViewLayout(bubble, bubbleParams);
                        Log.i(TAG, "bubble_drag_end x=" + bubbleParams.x + " y=" + bubbleParams.y
                                + " moves=" + moveCount + " distinct=" + distinctMoves
                                + " dx=" + dx + " dy=" + dy);
                    } else {
                        Log.i(TAG, "bubble_tap");
                        worker.execute(BubbleService.this::readOtherApps);
                    }
                    return true;
                default:
                    return true;
            }
        }
    }

    private void readOtherApps() {
        List<AccessibilityWindowInfo> windows = getWindows();
        Log.i(TAG, "windows count=" + (windows == null ? -1 : windows.size()));
        if (windows != null) {
            for (AccessibilityWindowInfo window : windows) {
                if (window.getType() == AccessibilityWindowInfo.TYPE_ACCESSIBILITY_OVERLAY) {
                    continue;
                }
                AccessibilityNodeInfo root = window.getRoot();
                if (root == null) {
                    Log.i(TAG, "read window=" + window.getId() + " type=" + window.getType()
                            + " root=null");
                    continue;
                }
                List<String> texts = new ArrayList<>();
                List<String> passwords = new ArrayList<>();
                collect(root, texts, passwords, 0);
                List<String> head = texts.subList(0, Math.min(texts.size(), 12));
                Log.i(TAG, "read pkg=" + root.getPackageName() + " count=" + texts.size()
                        + " texts=" + head + " windows=" + windows.size());
                for (String query : new String[] {"hello-target", "row-00", "row-"}) {
                    List<AccessibilityNodeInfo> found = root.findAccessibilityNodeInfosByText(query);
                    Log.i(TAG, "find pkg=" + root.getPackageName() + " q=" + query + " count="
                            + (found == null ? -1 : found.size()));
                }
                Log.i(TAG, "read_password pkg=" + root.getPackageName() + " nodes="
                        + passwords.size() + " text=" + passwords);
            }
        }
        requestScreenshot();
    }

    private void collect(AccessibilityNodeInfo node, List<String> texts, List<String> passwords,
            int depth) {
        if (node == null || depth > 12) {
            return;
        }
        CharSequence text = node.getText();
        if (node.isPassword()) {
            passwords.add(text == null ? "null" : text.toString());
        } else if (text != null && text.length() > 0) {
            texts.add(text.toString());
        }
        for (int i = 0; i < node.getChildCount(); i++) {
            collect(node.getChild(i), texts, passwords, depth + 1);
        }
    }

    private void requestScreenshot() {
        try {
            takeScreenshot(android.view.Display.DEFAULT_DISPLAY, getMainExecutor(),
                    new TakeScreenshotCallback() {
                        @Override
                        public void onSuccess(ScreenshotResult result) {
                            Log.i(TAG, "screenshot status=0 width="
                                    + result.getHardwareBuffer().getWidth()
                                    + " height=" + result.getHardwareBuffer().getHeight());
                            result.getHardwareBuffer().close();
                        }

                        @Override
                        public void onFailure(int errorCode) {
                            Log.i(TAG, "screenshot status=" + errorCode);
                        }
                    });
        } catch (Throwable failure) {
            Log.i(TAG, "screenshot error=" + failure);
        }
    }

    @Override
    public void onAccessibilityEvent(AccessibilityEvent event) {
        CharSequence pkg = event.getPackageName();
        CharSequence cls = event.getClassName();
        String source = "n/a";
        if (pkg != null && !getPackageName().contentEquals(pkg)
                && event.getEventType() == AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED) {
            AccessibilityNodeInfo node = event.getSource();
            source = String.valueOf(node != null);
        }
        Log.i(TAG, "event type=" + event.getEventType()
                + " pkg=" + pkg + " cls=" + cls
                + " texts=" + event.getText() + " source=" + source);
        if (event.getEventType() == AccessibilityEvent.TYPE_NOTIFICATION_STATE_CHANGED) {
            Object data = event.getParcelableData();
            String title = "null";
            String text = "null";
            if (data instanceof android.app.Notification) {
                android.os.Bundle extras = ((android.app.Notification) data).extras;
                title = String.valueOf(extras.getCharSequence(android.app.Notification.EXTRA_TITLE));
                text = String.valueOf(extras.getCharSequence(android.app.Notification.EXTRA_TEXT));
            }
            Log.i(TAG, "notification_event pkg=" + pkg + " data="
                    + (data == null ? "null" : data.getClass().getName())
                    + " title=" + title + " text=" + text);
        }
        onEvent(event);
    }

    void onEvent(AccessibilityEvent event) {
    }

    @Override
    public void onInterrupt() {
        Log.i(TAG, "interrupt");
    }

    @Override
    public boolean onUnbind(android.content.Intent intent) {
        Log.i(TAG, "unbind class=" + getClass().getSimpleName());
        try {
            if (sheet != null) {
                windowManager.removeView(sheet);
                sheet = null;
            }
            if (bubble != null) {
                windowManager.removeView(bubble);
                bubble = null;
            }
            if (toggle != null) {
                windowManager.removeView(toggle);
                toggle = null;
            }
        } catch (Throwable failure) {
            Log.i(TAG, "unbind error=" + failure);
        }
        return super.onUnbind(intent);
    }
}
