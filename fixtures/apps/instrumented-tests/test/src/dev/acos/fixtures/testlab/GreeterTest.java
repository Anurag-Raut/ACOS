package dev.acos.fixtures.testlab;

import static org.junit.Assert.assertEquals;
import static org.junit.Assume.assumeTrue;

import android.content.Context;
import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.platform.app.InstrumentationRegistry;
import org.junit.Ignore;
import org.junit.Test;
import org.junit.runner.RunWith;

/** Plain JUnit tests: three pass, one is ignored, one does not apply. */
@RunWith(AndroidJUnit4.class)
public final class GreeterTest {
    @Test
    public void greetsByName() {
        assertEquals("Hello, Ada", Greeter.greet(" Ada "));
    }

    @Test
    public void nativeLibraryMatchesAppAbi() {
        Context target = InstrumentationRegistry.getInstrumentation().getTargetContext();
        String dir = target.getApplicationInfo().nativeLibraryDir;
        String expected = dir != null && dir.contains("arm64") ? "aarch64" : "x86_64";
        assertEquals(expected, Greeter.nativeArch());
    }

    @Test
    public void runsInTheAppUnderTest() {
        Context target = InstrumentationRegistry.getInstrumentation().getTargetContext();
        Context test = InstrumentationRegistry.getInstrumentation().getContext();
        assertEquals("dev.acos.fixtures.testlab", target.getPackageName());
        assertEquals("dev.acos.fixtures.testlab.test", test.getPackageName());
        assertEquals("Greet", target.getString(R.string.greet));
    }

    @Ignore("shows the ignored status")
    @Test
    public void ignored() {
        throw new AssertionError("an ignored test must not run");
    }

    @Test
    public void doesNotApply() {
        assumeTrue("shows the assumption status", false);
    }
}
