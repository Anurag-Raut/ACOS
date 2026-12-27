package com.android.systemui.media;

import android.app.Activity;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.util.Log;
import android.widget.Button;
import android.widget.RadioButton;
import android.widget.TextView;

import java.lang.reflect.Method;

import com.android.systemui.R;

public class MediaProjectionPermissionActivity extends Activity {
    private static final String TAG = "AcosMediaProjection";
    private static final String SERVICE_NAME = "media_projection";
    private static final String DESCRIPTOR =
            "android.media.projection.IMediaProjectionManager";
    private static final String EXTRA_MEDIA_PROJECTION =
            "android.media.projection.extra.EXTRA_MEDIA_PROJECTION";
    private static final String EXTRA_REUSING_PACKAGE =
            "extra_media_projection_package_reusing_consent";
    private static final int TX_HAS_PERMISSION = 1;
    private static final int TX_CREATE_PROJECTION = 2;
    private static final int TYPE_SCREEN_CAPTURE = 3;

    private String mPackageName;
    private int mUid;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        mPackageName = getCallingPackage();
        if (mPackageName == null) {
            mPackageName = getIntent().getStringExtra(EXTRA_REUSING_PACKAGE);
        }
        if (mPackageName == null || mPackageName.isEmpty()) {
            Log.w(TAG, "ACOSMP consent missing calling package");
            cancel();
            return;
        }
        ApplicationInfo info;
        try {
            info = getPackageManager().getApplicationInfo(mPackageName, 0);
        } catch (PackageManager.NameNotFoundException e) {
            Log.w(TAG, "ACOSMP consent unknown package " + mPackageName, e);
            cancel();
            return;
        }
        mUid = info.uid;
        String appName;
        try {
            CharSequence label = getPackageManager().getApplicationLabel(info);
            appName = label == null ? mPackageName : label.toString();
        } catch (RuntimeException e) {
            appName = mPackageName;
        }
        if (appName == null || appName.isEmpty()) {
            appName = mPackageName;
        }
        try {
            if (hasProjectionPermission(mUid, mPackageName)) {
                grantProjection();
                return;
            }
        } catch (Throwable t) {
            Log.w(TAG, "ACOSMP consent permission check failed", t);
            cancel();
            return;
        }

        setContentView(R.layout.media_projection_permission);
        ((TextView) findViewById(R.id.media_projection_title))
                .setText(getString(R.string.media_projection_title, appName));
        ((TextView) findViewById(R.id.media_projection_warning))
                .setText(getString(R.string.media_projection_warning, appName));
        ((RadioButton) findViewById(R.id.media_projection_entire_screen)).setChecked(true);
        ((Button) findViewById(R.id.media_projection_cancel))
                .setOnClickListener(v -> cancel());
        ((Button) findViewById(R.id.media_projection_start))
                .setOnClickListener(v -> onStartClicked());
        Log.i(TAG, "ACOSMP consent package=" + mPackageName + " uid=" + mUid);
    }

    private void onStartClicked() {
        RadioButton single = findViewById(R.id.media_projection_single_app);
        if (single.isChecked()) {
            Log.i(TAG, "ACOSMP single-app-unsupported package=" + mPackageName);
            cancel();
            return;
        }
        try {
            grantProjection();
        } catch (Throwable t) {
            Log.w(TAG, "ACOSMP consent grant failed", t);
            cancel();
        }
    }

    private void grantProjection() throws Exception {
        IBinder token = createProjection(mUid, mPackageName, TYPE_SCREEN_CAPTURE, false);
        Intent result = new Intent();
        Bundle extras = new Bundle();
        extras.putBinder(EXTRA_MEDIA_PROJECTION, token);
        result.putExtras(extras);
        setResult(RESULT_OK, result);
        Log.i(TAG, "ACOSMP consent result=RESULT_OK package=" + mPackageName
                + " uid=" + mUid);
        finish();
    }

    private void cancel() {
        setResult(RESULT_CANCELED);
        Log.i(TAG, "ACOSMP consent result=RESULT_CANCELED package=" + mPackageName);
        finish();
    }

    @Override
    public void onBackPressed() {
        cancel();
    }

    private static IBinder service() throws Exception {
        Class<?> sm = Class.forName("android.os.ServiceManager");
        Method getService = sm.getMethod("getService", String.class);
        IBinder binder = (IBinder) getService.invoke(null, SERVICE_NAME);
        if (binder == null) {
            throw new IllegalStateException("media_projection service is not available");
        }
        return binder;
    }

    private static boolean hasProjectionPermission(int uid, String packageName)
            throws Exception {
        IBinder service = service();
        Parcel data = Parcel.obtain();
        Parcel reply = Parcel.obtain();
        try {
            data.writeInterfaceToken(DESCRIPTOR);
            data.writeInt(uid);
            data.writeString(packageName);
            service.transact(TX_HAS_PERMISSION, data, reply, 0);
            reply.readException();
            return reply.readInt() != 0;
        } finally {
            reply.recycle();
            data.recycle();
        }
    }

    private static IBinder createProjection(int uid, String packageName, int type,
            boolean permanentGrant) throws Exception {
        IBinder service = service();
        Parcel data = Parcel.obtain();
        Parcel reply = Parcel.obtain();
        try {
            data.writeInterfaceToken(DESCRIPTOR);
            data.writeInt(uid);
            data.writeString(packageName);
            data.writeInt(type);
            data.writeInt(permanentGrant ? 1 : 0);
            service.transact(TX_CREATE_PROJECTION, data, reply, 0);
            reply.readException();
            IBinder token = reply.readStrongBinder();
            if (token == null) {
                throw new IllegalStateException("media_projection returned a null token");
            }
            return token;
        } finally {
            reply.recycle();
            data.recycle();
        }
    }
}
