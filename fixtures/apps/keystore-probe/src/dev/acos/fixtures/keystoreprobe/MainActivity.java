package dev.acos.fixtures.keystoreprobe;

import android.app.Activity;
import android.os.Bundle;
import android.widget.TextView;

/**
 * The APK vehicle for the K5b probe.
 *
 * <p>It exists so the *app-session* path (`acos-art launch` / `acos launch`
 * through LaunchMain) is measured: with no keystore requested, a real app
 * session keeps the honest `AndroidKeyStore not found` failure, and with
 * `security.keystore:real` attached the same activity runs the fidelity suite.
 *
 * <p>The mode is read from `ACOS_ART_KEYPROBE_MODE` (forwarded by
 * `acos-art launch`); with no mode set it selects `launch_fidelity` when
 * LaunchMain installed `AndroidKeyStore` and `default_off` otherwise. The
 * guarded K5b driver is `tools/keystore-k5b/run.sh`.
 */
public final class MainActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        TextView v = new TextView(this);
        v.setId(android.R.id.text1);
        setContentView(v);
        String extra = getIntent() == null ? null
                : getIntent().getStringExtra("keystore_mode");
        String mode = extra;
        if (mode == null || mode.trim().isEmpty()) {
            mode = System.getenv("ACOS_ART_KEYPROBE_MODE");
        }
        if (mode == null || mode.trim().isEmpty()) {
            mode = java.security.Security.getProvider("AndroidKeyStore") != null
                    ? "launch_fidelity" : "default_off";
        } else {
            mode = mode.trim();
        }
        KeystoreProbe probe = new KeystoreProbe(getFilesDir(), getPackageName());
        probe.run(mode);
        String summary = probe.summaryText(mode);
        v.setText(summary);
        android.util.Log.i("KeystoreProbe", summary);
    }
}
