package dev.acos.fixtures.a11ybubble;

import android.view.accessibility.AccessibilityEvent;

public class DyingService extends BubbleService {
    @Override
    void onEvent(AccessibilityEvent event) {
        CharSequence pkg = event.getPackageName();
        if (event.getEventType() == AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED
                && pkg != null && pkg.toString().equals("dev.acos.fixtures.a11ytarget")
                && "dev.acos.fixtures.a11ytarget.SecondActivity".contentEquals(event.getClassName())) {
            android.util.Log.i(TAG, "dying");
            android.os.Process.killProcess(android.os.Process.myPid());
        }
    }
}
