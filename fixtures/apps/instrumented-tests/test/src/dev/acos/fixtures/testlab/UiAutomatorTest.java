package dev.acos.fixtures.testlab;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertTrue;

import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import androidx.test.ext.junit.rules.ActivityScenarioRule;
import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.platform.app.InstrumentationRegistry;
import androidx.test.uiautomator.By;
import androidx.test.uiautomator.Direction;
import androidx.test.uiautomator.UiDevice;
import androidx.test.uiautomator.UiObject2;
import androidx.test.uiautomator.UiScrollable;
import androidx.test.uiautomator.UiSelector;
import androidx.test.uiautomator.Until;
import java.io.File;
import java.util.Arrays;
import org.junit.Rule;
import org.junit.Test;
import org.junit.runner.RunWith;

@RunWith(AndroidJUnit4.class)
public final class UiAutomatorTest {
    private static final String PACKAGE = "dev.acos.fixtures.testlab";

    @Rule
    public final ActivityScenarioRule<MainActivity> rule =
            new ActivityScenarioRule<>(MainActivity.class);

    private static UiDevice device() {
        return UiDevice.getInstance(InstrumentationRegistry.getInstrumentation());
    }

    private static UiObject2 waitFor(UiDevice device, String resource) {
        UiObject2 object = device.wait(Until.findObject(By.res(PACKAGE, resource)), 5000);
        assertNotNull("waiting for " + resource, object);
        return object;
    }

    @Test
    public void findClickAndWait() {
        UiDevice device = device();
        UiObject2 greet = waitFor(device, "greet");
        greet.click();
        assertTrue(device.wait(Until.hasObject(By.text("Hello, nobody")), 5000));
        assertEquals("Hello, nobody", waitFor(device, "result").getText());
    }

    @Test
    public void typeAndClick() {
        UiDevice device = device();
        UiObject2 name = waitFor(device, "name");
        name.setText("Ada");
        waitFor(device, "greet").click();
        assertTrue(device.wait(Until.hasObject(By.text("Hello, Ada")), 5000));
    }

    @Test
    public void scrollReachesTheLastRow() throws Exception {
        UiDevice device = device();
        UiScrollable scroll = new UiScrollable(new UiSelector().scrollable(true));
        assertTrue(scroll.scrollTextIntoView("Row 59"));
        assertNotNull(device.findObject(By.text("Row 59")));
    }

    @Test
    public void dialogOpensAndClosesWithBack() {
        UiDevice device = device();
        waitFor(device, "dialog").click();
        assertTrue(device.wait(Until.hasObject(By.text("Test dialog")), 5000));
        assertNotNull(device.findObject(By.text("Dialog body")));
        device.pressBack();
        assertTrue(device.wait(Until.gone(By.text("Test dialog")), 5000));
        assertNotNull(waitFor(device, "greet"));
    }

    @Test
    public void dialogClosesWithPositiveButton() {
        UiDevice device = device();
        waitFor(device, "dialog").click();
        assertTrue(device.wait(Until.hasObject(By.text("Test dialog")), 5000));
        UiObject2 ok = device.wait(Until.findObject(By.text("OK")), 5000);
        assertNotNull(ok);
        ok.click();
        assertTrue(device.wait(Until.gone(By.text("Test dialog")), 5000));
    }

    @Test
    public void pressHomeLeavesTheApp() {
        UiDevice device = device();
        waitFor(device, "greet");
        device.pressHome();
        assertTrue(device.wait(Until.gone(By.pkg(PACKAGE)), 5000));
        assertFalse(PACKAGE.equals(device.getCurrentPackageName()));
    }

    @Test
    public void screenshotWritesARealPng() {
        UiDevice device = device();
        waitFor(device, "greet");
        File file = new File(
                InstrumentationRegistry.getInstrumentation().getTargetContext().getCacheDir(),
                "uiautomator-shot.png");
        assertTrue(device.takeScreenshot(file));
        assertTrue(file.length() > 0);
        Bitmap bitmap = BitmapFactory.decodeFile(file.getAbsolutePath());
        assertNotNull(bitmap);
        assertTrue(bitmap.getWidth() > 0);
        assertTrue(bitmap.getHeight() > 0);
    }

    @Test
    public void rotationFreezesAndUnfreezes() throws Exception {
        UiDevice device = device();
        waitFor(device, "greet");
        int original = device.getDisplayRotation();
        device.freezeRotation();
        assertEquals(original, device.getDisplayRotation());
        device.setOrientationLeft();
        assertEquals(1, device.getDisplayRotation());
        device.unfreezeRotation();
        device.setOrientationNatural();
        assertEquals(0, device.getDisplayRotation());
        assertTrue(Arrays.asList(0, 1, 2, 3).contains(original));
    }
}
