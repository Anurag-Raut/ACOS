package dev.acos.fixtures.settingsprobe;

import android.accessibilityservice.AccessibilityService;
import android.content.Intent;
import android.util.Log;
import android.view.accessibility.AccessibilityEvent;

public class ProbeAccessibilityService extends AccessibilityService {
    private static final String TAG = "AcosSettingsProbe";

    @Override
    public void onAccessibilityEvent(AccessibilityEvent event) {
    }

    @Override
    public void onInterrupt() {
    }

    @Override
    protected void onServiceConnected() {
        super.onServiceConnected();
        Log.i(TAG, "ACOSPROBE a11y-connected component=" + getClass().getName());
    }

    @Override
    public boolean onUnbind(Intent intent) {
        Log.i(TAG, "ACOSPROBE a11y-unbound");
        return super.onUnbind(intent);
    }
}
