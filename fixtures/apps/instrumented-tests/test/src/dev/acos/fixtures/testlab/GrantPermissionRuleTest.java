package dev.acos.fixtures.testlab;

import static org.junit.Assert.assertEquals;

import android.Manifest;
import android.content.Context;
import android.content.pm.PackageManager;
import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.platform.app.InstrumentationRegistry;
import androidx.test.rule.GrantPermissionRule;
import org.junit.Rule;
import org.junit.Test;
import org.junit.runner.RunWith;

@RunWith(AndroidJUnit4.class)
public final class GrantPermissionRuleTest {
    @Rule
    public final GrantPermissionRule camera = GrantPermissionRule.grant(Manifest.permission.CAMERA);

    @Test
    public void ruleGrantsTheRuntimePermission() {
        Context target = InstrumentationRegistry.getInstrumentation().getTargetContext();
        assertEquals(PackageManager.PERMISSION_GRANTED, target.checkSelfPermission(Manifest.permission.CAMERA));
    }
}
