package dev.acos.fixtures.testlab;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import android.accessibilityservice.AccessibilityServiceInfo;
import android.app.UiAutomation;
import android.content.Context;
import android.content.pm.PackageManager;
import android.graphics.Bitmap;
import android.graphics.Rect;
import android.os.ParcelFileDescriptor;
import android.os.SystemClock;
import android.view.InputDevice;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.Window;
import android.view.accessibility.AccessibilityEvent;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityWindowInfo;
import android.view.inputmethod.InputMethodManager;
import android.widget.EditText;
import androidx.test.core.app.ActivityScenario;
import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.platform.app.InstrumentationRegistry;
import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.Test;
import org.junit.runner.RunWith;

@RunWith(AndroidJUnit4.class)
public final class UiAutomationTest {
    private static final String PACKAGE = "dev.acos.fixtures.testlab";

    private static UiAutomation automation() {
        return InstrumentationRegistry.getInstrumentation().getUiAutomation();
    }

    private static String readAll(InputStream input) throws Exception {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        byte[] buffer = new byte[1024];
        int n;
        while ((n = input.read(buffer)) >= 0) {
            out.write(buffer, 0, n);
        }
        return out.toString(StandardCharsets.UTF_8.name());
    }

    private static AccessibilityNodeInfo waitForText(UiAutomation ui, String text)
            throws Exception {
        for (int i = 0; i < 50; i++) {
            AccessibilityNodeInfo root = ui.getRootInActiveWindow();
            if (root != null) {
                List<AccessibilityNodeInfo> nodes = root.findAccessibilityNodeInfosByText(text);
                if (!nodes.isEmpty()) {
                    return nodes.get(0);
                }
            }
            Thread.sleep(100);
        }
        return null;
    }

    private static void enableWindowRetrieval(UiAutomation ui) {
        AccessibilityServiceInfo info = ui.getServiceInfo();
        assertNotNull(info);
        info.flags |= AccessibilityServiceInfo.FLAG_RETRIEVE_INTERACTIVE_WINDOWS;
        ui.setServiceInfo(info);
    }

    private static List<AccessibilityWindowInfo> windows(UiAutomation ui) {
        enableWindowRetrieval(ui);
        List<AccessibilityWindowInfo> windows = ui.getWindows();
        return windows == null
                ? Collections.<AccessibilityWindowInfo>emptyList()
                : windows;
    }

    private static AccessibilityWindowInfo waitForWindow(
            UiAutomation ui, WindowPredicate predicate) throws Exception {
        for (int i = 0; i < 50; i++) {
            for (AccessibilityWindowInfo window : windows(ui)) {
                if (predicate.test(window)) {
                    return window;
                }
            }
            Thread.sleep(100);
        }
        return null;
    }

    private static boolean rootHasText(AccessibilityWindowInfo window, String text) {
        AccessibilityNodeInfo root = window.getRoot();
        return root != null && !root.findAccessibilityNodeInfosByText(text).isEmpty();
    }

    private static boolean waitForResult(UiAutomation ui, String expected) throws Exception {
        for (int i = 0; i < 50; i++) {
            AccessibilityNodeInfo root = ui.getRootInActiveWindow();
            if (root != null && !root.findAccessibilityNodeInfosByText(expected).isEmpty()) {
                return true;
            }
            Thread.sleep(100);
        }
        return false;
    }

    private static void assertBlank(String message, Bitmap bitmap) {
        int[] samples = {
                0,
                bitmap.getWidth() / 2,
                bitmap.getWidth() - 1,
        };
        for (int x : samples) {
            for (int y : new int[] {0, bitmap.getHeight() / 2, bitmap.getHeight() - 1}) {
                int pixel = bitmap.getPixel(x, y);
                int color = pixel & 0x00ffffff;
                assertEquals(message + " at " + x + "," + y + " pixel " + Integer.toHexString(pixel),
                        0, color);
            }
        }
    }

    private static boolean injectTap(UiAutomation ui, AccessibilityNodeInfo node, boolean sync)
            throws Exception {
        Rect bounds = new Rect();
        node.getBoundsInScreen(bounds);
        float x = bounds.exactCenterX();
        float y = bounds.exactCenterY();
        long down = SystemClock.uptimeMillis();
        MotionEvent downEvent = MotionEvent.obtain(
                down, down, MotionEvent.ACTION_DOWN, x, y, 0);
        MotionEvent upEvent = MotionEvent.obtain(
                down, down + 20, MotionEvent.ACTION_UP, x, y, 0);
        try {
            boolean first = ui.injectInputEvent(downEvent, sync);
            boolean second = ui.injectInputEvent(upEvent, sync);
            return first && second;
        } finally {
            downEvent.recycle();
            upEvent.recycle();
        }
    }

    private interface WindowPredicate {
        boolean test(AccessibilityWindowInfo window);
    }

    @Test
    public void treeComesFromTheApp() throws Exception {
        UiAutomation ui = automation();
        try (ActivityScenario<MainActivity> scenario =
                ActivityScenario.launch(MainActivity.class)) {
            AccessibilityNodeInfo greet = waitForText(ui, "Greet");
            assertNotNull("the active window carries the app's Greet button", greet);
            AccessibilityNodeInfo root = ui.getRootInActiveWindow();
            assertNotNull(root);
            assertFalse(root.findAccessibilityNodeInfosByViewId(PACKAGE + ":id/greet").isEmpty());
            assertNotNull(ui.getWindows());
            AccessibilityServiceInfo info = ui.getServiceInfo();
            assertNotNull(info);
            List<AccessibilityWindowInfo> windows = windows(ui);
            assertTrue(windows.size() > 0);
        }
    }

    @Test
    public void nodeClickChangesTheApp() throws Exception {
        UiAutomation ui = automation();
        try (ActivityScenario<MainActivity> scenario =
                ActivityScenario.launch(MainActivity.class)) {
            boolean clicked = false;
            for (int i = 0; i < 50 && !clicked; i++) {
                AccessibilityNodeInfo root = ui.getRootInActiveWindow();
                if (root != null) {
                    List<AccessibilityNodeInfo> nodes = root.findAccessibilityNodeInfosByText("Greet");
                    if (!nodes.isEmpty()) {
                        clicked = nodes.get(0).performAction(AccessibilityNodeInfo.ACTION_CLICK);
                    }
                }
                if (!clicked) {
                    Thread.sleep(100);
                }
            }
            assertTrue("Greet accepted the click action", clicked);
            assertTrue(waitForResult(ui, "Hello, nobody"));
        }
    }

    @Test
    public void eventsReachListenerAndExecuteAndWaitForEvent() throws Exception {
        UiAutomation ui = automation();
        final List<Integer> seen =
                Collections.synchronizedList(new ArrayList<Integer>());
        ui.setOnAccessibilityEventListener(event -> seen.add(event.getEventType()));
        try (ActivityScenario<MainActivity> scenario =
                ActivityScenario.launch(MainActivity.class)) {
            AccessibilityNodeInfo greet = waitForText(ui, "Greet");
            assertNotNull(greet);
            ui.waitForIdle(200, 5000);
            AccessibilityEvent event = ui.executeAndWaitForEvent(
                    () -> greet.performAction(AccessibilityNodeInfo.ACTION_CLICK),
                    candidate -> candidate.getEventType() == AccessibilityEvent.TYPE_VIEW_CLICKED,
                    5000);
            assertNotNull(event);
            assertEquals(AccessibilityEvent.TYPE_VIEW_CLICKED, event.getEventType());
            assertEquals(PACKAGE, event.getPackageName().toString());
            long deadline = SystemClock.uptimeMillis() + 5000;
            boolean listenerSawClick = false;
            while (SystemClock.uptimeMillis() < deadline) {
                synchronized (seen) {
                    listenerSawClick = seen.contains(AccessibilityEvent.TYPE_VIEW_CLICKED);
                }
                if (listenerSawClick) {
                    break;
                }
                Thread.sleep(50);
            }
            assertTrue("listener saw TYPE_VIEW_CLICKED, saw " + seen, listenerSawClick);
            assertTrue(waitForResult(ui, "Hello, nobody"));
        } finally {
            ui.setOnAccessibilityEventListener(null);
        }
    }

    @Test
    public void windowsListTheAppAndItsDialog() throws Exception {
        UiAutomation ui = automation();
        try (ActivityScenario<MainActivity> scenario =
                ActivityScenario.launch(MainActivity.class)) {
            AccessibilityNodeInfo greet = waitForText(ui, "Greet");
            assertNotNull(greet);
            AccessibilityWindowInfo appWindow = waitForWindow(ui,
                    window -> window.getType() == AccessibilityWindowInfo.TYPE_APPLICATION
                            && rootHasText(window, "Greet"));
            assertNotNull("the app window is listed", appWindow);
            int appWindowId = appWindow.getId();
            AccessibilityNodeInfo dialog = waitForText(ui, "Show dialog");
            assertNotNull(dialog);
            assertTrue(dialog.performAction(AccessibilityNodeInfo.ACTION_CLICK));
            AccessibilityWindowInfo dialogWindow = waitForWindow(ui,
                    window -> rootHasText(window, "Test dialog"));
            assertNotNull("the dialog is its own accessibility window", dialogWindow);
            assertEquals(AccessibilityWindowInfo.TYPE_APPLICATION, dialogWindow.getType());
            org.junit.Assert.assertNotEquals("the dialog is a new window",
                    appWindowId, dialogWindow.getId());
        }
    }

    @Test
    public void keyboardIsAWindow() throws Exception {
        UiAutomation ui = automation();
        try (ActivityScenario<MainActivity> scenario =
                ActivityScenario.launch(MainActivity.class)) {
            assertNotNull(waitForText(ui, "Greet"));
            scenario.onActivity(activity -> {
                EditText name = activity.findViewById(R.id.name);
                name.requestFocus();
                InputMethodManager imm = (InputMethodManager) activity.getSystemService(
                        Context.INPUT_METHOD_SERVICE);
                imm.showSoftInput(name, InputMethodManager.SHOW_IMPLICIT);
            });
            AccessibilityWindowInfo keyboard = waitForWindow(ui,
                    window -> window.getType() == AccessibilityWindowInfo.TYPE_INPUT_METHOD);
            assertNotNull("the keyboard is an accessibility window", keyboard);
        }
    }

    @Test
    public void permissionDialogIsAWindow() throws Exception {
        UiAutomation ui = automation();
        try (ActivityScenario<MainActivity> scenario =
                ActivityScenario.launch(MainActivity.class)) {
            assertNotNull(waitForText(ui, "Greet"));
            scenario.onActivity(activity -> activity.requestPermissions(
                    new String[] {"android.permission.READ_CONTACTS"}, 99));
            AccessibilityWindowInfo permissionWindow = waitForWindow(ui, window -> {
                AccessibilityNodeInfo root = window.getRoot();
                return root != null
                        && root.getPackageName().toString().contains("permissioncontroller");
            });
            assertNotNull("the permission dialog is an accessibility window", permissionWindow);
            AccessibilityNodeInfo root = permissionWindow.getRoot();
            assertNotNull(root);
            assertTrue(root.getPackageName().toString().contains("permissioncontroller"));
        }
    }

    @Test
    public void screenshotHasPixels() throws Exception {
        UiAutomation ui = automation();
        try (ActivityScenario<MainActivity> scenario =
                ActivityScenario.launch(MainActivity.class)) {
            ui.waitForIdle(1000, 5000);
            Bitmap bitmap = ui.takeScreenshot();
            assertNotNull(bitmap);
            assertTrue(bitmap.getWidth() > 0);
            assertTrue(bitmap.getHeight() > 0);
        }
    }

    @Test
    public void windowScreenshotHasPixelsAndSecureWindowAnswersNull() throws Exception {
        UiAutomation ui = automation();
        try (ActivityScenario<MainActivity> scenario =
                ActivityScenario.launch(MainActivity.class)) {
            AtomicReference<Window> window = new AtomicReference<>();
            scenario.onActivity(activity -> window.set(activity.getWindow()));
            assertNotNull(window.get());
            ui.waitForIdle(1000, 5000);
            Bitmap bitmap = ui.takeScreenshot(window.get());
            assertNotNull(bitmap);
            assertTrue(bitmap.getWidth() > 0);
            assertTrue(bitmap.getHeight() > 0);
            assertNotNull(ui.takeScreenshot());
        }
        try (ActivityScenario<SecureActivity> scenario =
                ActivityScenario.launch(SecureActivity.class)) {
            AtomicReference<Window> window = new AtomicReference<>();
            scenario.onActivity(activity -> window.set(activity.getWindow()));
            ui.waitForIdle(1000, 5000);
            Bitmap secureDisplay = ui.takeScreenshot();
            assertNotNull("a secure display gives a blank screenshot", secureDisplay);
            assertTrue("secure display screenshot has pixels", secureDisplay.getWidth() > 0
                    && secureDisplay.getHeight() > 0);
            assertBlank("the secure window's pixels are blacked out", secureDisplay);
            assertNull("a secure window gives no window screenshot",
                    ui.takeScreenshot(window.get()));
        }
        try (ActivityScenario<MainActivity> scenario =
                ActivityScenario.launch(MainActivity.class)) {
            ui.waitForIdle(1000, 5000);
            assertNotNull("screenshots work again once the secure window is gone",
                    ui.takeScreenshot());
        }
    }

    @Test
    public void injectsTouchSyncAndAsync() throws Exception {
        UiAutomation ui = automation();
        try (ActivityScenario<MainActivity> scenario =
                ActivityScenario.launch(MainActivity.class)) {
            AccessibilityNodeInfo greet = waitForText(ui, "Greet");
            assertNotNull(greet);
            assertTrue(injectTap(ui, greet, true));
            assertTrue(waitForResult(ui, "Hello, nobody"));
        }
        try (ActivityScenario<MainActivity> scenario =
                ActivityScenario.launch(MainActivity.class)) {
            AccessibilityNodeInfo greet = waitForText(ui, "Greet");
            assertNotNull(greet);
            assertTrue(injectTap(ui, greet, false));
            assertTrue(waitForResult(ui, "Hello, nobody"));
        }
    }

    @Test
    public void injectsKeyEvents() throws Exception {
        UiAutomation ui = automation();
        try (ActivityScenario<MainActivity> scenario =
                ActivityScenario.launch(MainActivity.class)) {
            scenario.onActivity(activity ->
                    activity.findViewById(R.id.name).requestFocus());
            assertTrue(waitForText(ui, "Greet") != null);
            long now = SystemClock.uptimeMillis();
            KeyEvent down = new KeyEvent(now, now, KeyEvent.ACTION_DOWN,
                    KeyEvent.KEYCODE_A, 0);
            down.setSource(InputDevice.SOURCE_KEYBOARD);
            KeyEvent up = new KeyEvent(now, now + 20, KeyEvent.ACTION_UP,
                    KeyEvent.KEYCODE_A, 0);
            up.setSource(InputDevice.SOURCE_KEYBOARD);
            assertTrue(ui.injectInputEvent(down, true));
            assertTrue(ui.injectInputEvent(up, true));
            boolean found = false;
            for (int i = 0; i < 50 && !found; i++) {
                AccessibilityNodeInfo root = ui.getRootInActiveWindow();
                if (root != null) {
                    List<AccessibilityNodeInfo> nodes =
                            root.findAccessibilityNodeInfosByViewId(PACKAGE + ":id/name");
                    found = !nodes.isEmpty() && "a".contentEquals(nodes.get(0).getText());
                }
                if (!found) {
                    Thread.sleep(100);
                }
            }
            assertTrue("the focused EditText received the injected key", found);
        }
    }

    @Test
    public void injectsMouseEvents() throws Exception {
        UiAutomation ui = automation();
        try (ActivityScenario<MainActivity> scenario =
                ActivityScenario.launch(MainActivity.class)) {
            AccessibilityNodeInfo greet = waitForText(ui, "Greet");
            assertNotNull(greet);
            Rect bounds = new Rect();
            greet.getBoundsInScreen(bounds);
            float x = bounds.exactCenterX();
            float y = bounds.exactCenterY();
            long now = SystemClock.uptimeMillis();
            MotionEvent down = MotionEvent.obtain(now, now, MotionEvent.ACTION_DOWN,
                    x, y, 0);
            down.setSource(InputDevice.SOURCE_MOUSE);
            MotionEvent up = MotionEvent.obtain(now, now + 20, MotionEvent.ACTION_UP,
                    x, y, 0);
            up.setSource(InputDevice.SOURCE_MOUSE);
            boolean first;
            boolean second;
            try {
                first = ui.injectInputEvent(down, true);
                second = ui.injectInputEvent(up, true);
            } finally {
                down.recycle();
                up.recycle();
            }
            assertTrue("mouse down accepted", first);
            assertTrue("mouse up accepted", second);
            assertTrue(waitForResult(ui, "Hello, nobody"));
        }
    }

    @Test
    public void shellCommandsBridgeRealPipes() throws Exception {
        UiAutomation ui = automation();
        ParcelFileDescriptor echo = ui.executeShellCommand("echo hello world");
        try (InputStream input = new ParcelFileDescriptor.AutoCloseInputStream(echo)) {
            assertEquals("hello world\n", readAll(input));
        }
        ParcelFileDescriptor id = ui.executeShellCommand("id");
        try (InputStream input = new ParcelFileDescriptor.AutoCloseInputStream(id)) {
            assertTrue(readAll(input).contains("uid=2000(shell)"));
        }
        ParcelFileDescriptor[] rw = ui.executeShellCommandRw("cat");
        ParcelFileDescriptor out = rw[0];
        try (OutputStream output =
                new ParcelFileDescriptor.AutoCloseOutputStream(rw[1])) {
            output.write("from stdin\n".getBytes(StandardCharsets.UTF_8));
        }
        try (InputStream input = new ParcelFileDescriptor.AutoCloseInputStream(out)) {
            assertEquals("from stdin\n", readAll(input));
        }
    }

    @Test
    public void unknownShellCommandReportsItsRealError() throws Exception {
        UiAutomation ui = automation();
        String missing = "acos_missing_command";
        ParcelFileDescriptor[] rwe = ui.executeShellCommandRwe("sh -c " + missing);
        rwe[1].close();
        String stdout;
        String stderr;
        try (InputStream input =
                new ParcelFileDescriptor.AutoCloseInputStream(rwe[0]);
                InputStream err =
                        new ParcelFileDescriptor.AutoCloseInputStream(rwe[2])) {
            stdout = readAll(input);
            stderr = readAll(err);
        }
        assertEquals("", stdout);
        assertTrue("stderr names the missing command: " + stderr,
                stderr.contains(missing));
        assertFalse(stderr.trim().isEmpty());
    }

    @Test
    public void grantAdoptAndAnimationScaleAreServed() throws Exception {
        UiAutomation ui = automation();
        Context target = InstrumentationRegistry.getInstrumentation().getTargetContext();
        ui.grantRuntimePermission(PACKAGE, "android.permission.CAMERA");
        assertEquals(PackageManager.PERMISSION_GRANTED,
                target.checkSelfPermission("android.permission.CAMERA"));
        ui.adoptShellPermissionIdentity("android.permission.CAMERA");
        ui.dropShellPermissionIdentity();
        ui.setAnimationScale(0.5f);
        ui.setAnimationScale(1.0f);
        ui.clearWindowAnimationFrameStats();
        assertNotNull(ui.getWindowAnimationFrameStats());
    }

    @Test
    public void rotationAnswersTrue() {
        UiAutomation ui = automation();
        assertTrue(ui.setRotation(UiAutomation.ROTATION_FREEZE_90));
        assertTrue(ui.setRotation(UiAutomation.ROTATION_UNFREEZE));
    }
}
