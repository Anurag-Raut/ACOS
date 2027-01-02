package dev.acos.fixtures.guestfreeprobe;

import android.app.Activity;
import android.os.Bundle;
import android.util.Log;
import android.widget.TextView;

public class MainActivity extends Activity {
    private static final String TAG = "AcosGuestFreeProbe";

    static {
        System.loadLibrary("guestfree");
    }

    private static native long nativeFreeFunction();

    private static native long nativeAllocToken();

    private static native int nativeFreedCount();

    private static native int nativeBadFreeCount();

    private static native int nativeFreeFunctionNonExec();

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        final TextView status = (TextView) findViewById(R.id.free_status);
        new Thread(() -> {
            final String result = runProbe();
            Log.i(TAG, "ACOSPROBE guestfree " + result);
            runOnUiThread(() -> status.setText(result));
        }).start();
    }

    private static void registerOne(Object registry, java.lang.reflect.Method register, long token)
            throws Exception {
        Object referent = new byte[32];
        register.invoke(registry, referent, Long.valueOf(token));
    }

    private static String runProbe() {
        try {
            int before = nativeFreedCount();
            int badBefore = nativeBadFreeCount();
            int guest = nativeFreeFunctionNonExec();
            Class<?> nar = Class.forName("libcore.util.NativeAllocationRegistry");
            java.lang.reflect.Method createMalloced = nar.getMethod(
                    "createMalloced", ClassLoader.class, long.class);
            ClassLoader loader = MainActivity.class.getClassLoader();
            if (loader == null) {
                loader = ClassLoader.getSystemClassLoader();
            }
            Object registry = createMalloced.invoke(null, loader, Long.valueOf(nativeFreeFunction()));
            java.lang.reflect.Method register = nar.getMethod(
                    "registerNativeAllocation", Object.class, long.class);
            registerOne(registry, register, nativeAllocToken());
            for (int i = 0; i < 30 && nativeFreedCount() == before; i++) {
                System.gc();
                System.runFinalization();
                Thread.sleep(100);
            }
            int freed = nativeFreedCount() - before;
            int bad = nativeBadFreeCount() - badBefore;
            return "freed=" + freed + " bad=" + bad + " guest=" + guest;
        } catch (Throwable t) {
            return "error=" + t.getClass().getName() + ":" + t.getMessage();
        }
    }
}
