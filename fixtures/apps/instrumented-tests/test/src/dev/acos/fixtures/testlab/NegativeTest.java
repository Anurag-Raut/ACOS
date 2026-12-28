package dev.acos.fixtures.testlab;

import static androidx.test.espresso.Espresso.onView;
import static androidx.test.espresso.assertion.ViewAssertions.matches;
import static androidx.test.espresso.matcher.ViewMatchers.withId;
import static androidx.test.espresso.matcher.ViewMatchers.withText;
import static org.junit.Assert.assertEquals;

import android.os.Handler;
import android.os.Looper;
import androidx.test.core.app.ActivityScenario;
import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.platform.app.InstrumentationRegistry;
import org.junit.Test;
import org.junit.runner.RunWith;

/** Tests that must never be reported as a pass. Run them one at a time. */
@RunWith(AndroidJUnit4.class)
public final class NegativeTest {
    @Test
    public void wrongLogicFails() {
        assertEquals("Hello, Bob", Greeter.greet("Ada"));
    }

    @Test
    public void wrongViewTextFails() {
        try (ActivityScenario<MainActivity> scenario =
                ActivityScenario.launch(MainActivity.class)) {
            onView(withId(R.id.greet)).check(matches(withText("Wrong")));
        }
    }

    @Test
    public void crashOnTheMainThread() throws Exception {
        new Handler(Looper.getMainLooper()).post(() -> {
            throw new IllegalStateException("deliberate crash");
        });
        Thread.sleep(60_000);
    }

    @Test
    public void processExitsWithoutAResult() {
        Runtime.getRuntime().halt(0);
    }

    @Test
    public void neverEnds() throws Exception {
        Thread.sleep(Long.MAX_VALUE);
    }

    @Test
    public void unsupportedUiAutomationCapabilityFails() {
        InstrumentationRegistry.getInstrumentation().getUiAutomation().getWindowContentFrameStats(0);
    }
}
