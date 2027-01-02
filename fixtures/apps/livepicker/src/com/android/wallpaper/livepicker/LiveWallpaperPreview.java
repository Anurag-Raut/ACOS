package com.android.wallpaper.livepicker;

import android.app.Activity;
import android.app.WallpaperInfo;
import android.app.WallpaperManager;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.ServiceConnection;
import android.graphics.Rect;
import android.os.Binder;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.os.RemoteException;
import android.service.wallpaper.WallpaperService;
import android.util.Log;
import android.view.View;
import android.widget.TextView;
import android.widget.Toast;

public class LiveWallpaperPreview extends Activity {
    static final String EXTRA_LIVE_WALLPAPER_INFO = "android.live_wallpaper.info";
    private static final String TAG = "AcosLivePicker";
    private static final String CONNECTION_DESCRIPTOR =
            "android.service.wallpaper.IWallpaperConnection";
    private static final String ENGINE_DESCRIPTOR =
            "android.service.wallpaper.IWallpaperEngine";
    private static final String SERVICE_DESCRIPTOR =
            "android.service.wallpaper.IWallpaperService";
    private static final int TYPE_APPLICATION_MEDIA = 1001;
    private static final int TX_SERVICE_ATTACH = 1;
    private static final int TX_CONNECTION_ATTACH_ENGINE = 1;
    private static final int TX_CONNECTION_ENGINE_SHOWN = 2;
    private static final int TX_CONNECTION_SET_WALLPAPER = 3;
    private static final int TX_CONNECTION_COLORS_CHANGED = 4;
    private static final int TX_CONNECTION_LOCAL_COLORS_CHANGED = 5;
    private static final int TX_ENGINE_SET_VISIBILITY = 3;
    private static final int TX_ENGINE_DESTROY = 10;

    protected WallpaperInfo mInfo;
    private ComponentName mComponent;
    private Intent mWallpaperIntent;
    private ConnectionBinder mConnection;
    private volatile IBinder mEngine;
    private boolean mBound;
    private boolean mDestroyed;
    private volatile boolean mVisible = true;
    private volatile boolean mEngineVisible;
    private TextView mStatus;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Log.i(TAG, "preview create action="
                + (getIntent() != null ? String.valueOf(getIntent().getAction()) : "null"));
        init();
    }

    protected void init() {
        WallpaperInfo info = getIntent() != null
                ? getIntent().getParcelableExtra(EXTRA_LIVE_WALLPAPER_INFO)
                : null;
        if (info == null) {
            Log.w(TAG, "preview missing wallpaper info");
            finish();
            return;
        }
        initUI(info);
    }

    protected void initUI(WallpaperInfo info) {
        mInfo = info;
        mComponent = new ComponentName(info.getPackageName(), info.getServiceName());
        mWallpaperIntent = new Intent(WallpaperService.SERVICE_INTERFACE)
                .setClassName(info.getPackageName(), info.getServiceName());
        setContentView(R.layout.live_wallpaper_preview);
        mStatus = findViewById(R.id.preview_status);
        TextView title = findViewById(R.id.preview_title);
        title.setText(info.loadLabel(getPackageManager()));
        findViewById(R.id.preview_back).setOnClickListener(v -> onBackPressed());
        findViewById(R.id.set_wallpaper).setOnClickListener(this::setLiveWallpaper);
        Log.i(TAG, "preview info package=" + info.getPackageName()
                + " service=" + info.getServiceName()
                + " label=" + info.loadLabel(getPackageManager()));
        mConnection = new ConnectionBinder();
        getWindow().getDecorView().post(this::connect);
    }

    private void connect() {
        if (mDestroyed || mBound) {
            return;
        }
        boolean bound;
        try {
            bound = bindService(mWallpaperIntent, mConnection, Context.BIND_AUTO_CREATE);
        } catch (RuntimeException e) {
            Log.w(TAG, "bindService failed component=" + mComponent.flattenToShortString(), e);
            bound = false;
        }
        if (!bound) {
            runOnUiThread(() -> {
                if (!isFinishing()) {
                    mStatus.setText("Wallpaper service unavailable");
                }
            });
            Log.w(TAG, "preview bind failed component=" + mComponent.flattenToShortString());
            return;
        }
        mBound = true;
        Log.i(TAG, "preview bind requested component=" + mComponent.flattenToShortString());
    }

    private void attachEngine(IBinder service) {
        View root = getWindow().getDecorView();
        int width = root.getWidth() > 0
                ? root.getWidth() : getResources().getDisplayMetrics().widthPixels;
        int height = root.getHeight() > 0
                ? root.getHeight() : getResources().getDisplayMetrics().heightPixels;
        IBinder windowToken = root.getWindowToken();
        Parcel data = Parcel.obtain();
        try {
            data.writeInterfaceToken(SERVICE_DESCRIPTOR);
            data.writeStrongBinder(mConnection);
            data.writeStrongBinder(windowToken);
            data.writeInt(TYPE_APPLICATION_MEDIA);
            data.writeInt(1);
            data.writeInt(width);
            data.writeInt(height);
            data.writeTypedObject(new Rect(0, 0, 0, 0), 0);
            data.writeInt(0);
            data.writeInt(WallpaperManager.FLAG_SYSTEM);
            service.transact(TX_SERVICE_ATTACH, data, null, IBinder.FLAG_ONEWAY);
            Log.i(TAG, "preview attach requested size=" + width + "x" + height + " display=0");
            runOnUiThread(() -> {
                if (!isFinishing()) {
                    mStatus.setText("Preview loading");
                }
            });
        } catch (Throwable t) {
            Log.w(TAG, "preview attach failed component=" + mComponent.flattenToShortString(), t);
            runOnUiThread(() -> {
                if (!isFinishing()) {
                    mStatus.setText("Preview unavailable");
                }
            });
        } finally {
            data.recycle();
        }
    }

    private void send(IBinder target, int code, int intArg) {
        Parcel data = Parcel.obtain();
        try {
            data.writeInterfaceToken(ENGINE_DESCRIPTOR);
            if (code == TX_ENGINE_SET_VISIBILITY) {
                data.writeInt(intArg);
            }
            target.transact(code, data, null, IBinder.FLAG_ONEWAY);
        } catch (RemoteException e) {
            Log.w(TAG, "engine transact code=" + code + " failed", e);
        } finally {
            data.recycle();
        }
    }

    private void setEngineVisibility(boolean visible) {
        IBinder engine = mEngine;
        if (engine == null || visible == mEngineVisible) {
            return;
        }
        send(engine, TX_ENGINE_SET_VISIBILITY, visible ? 1 : 0);
        mEngineVisible = visible;
        Log.i(TAG, "engine setVisibility=" + visible);
    }

    private void setLiveWallpaper(View v) {
        try {
            WallpaperManager manager = WallpaperManager.getInstance(this);
            java.lang.reflect.Method setter = WallpaperManager.class
                    .getMethod("setWallpaperComponent", ComponentName.class);
            Object result = setter.invoke(manager, mComponent);
            if (!Boolean.TRUE.equals(result)) {
                throw new IllegalStateException("setWallpaperComponent returned false");
            }
            manager.setWallpaperOffsetSteps(0.5f, 0.0f);
            manager.setWallpaperOffsets(getWindow().getDecorView().getWindowToken(), 0.5f, 0.0f);
            WallpaperInfo info = manager.getWallpaperInfo();
            if (info == null) {
                throw new IllegalStateException("getWallpaperInfo returned null");
            }
            ComponentName active = new ComponentName(info.getPackageName(), info.getServiceName());
            if (!mComponent.equals(active)) {
                throw new IllegalStateException("getWallpaperInfo mismatch: "
                        + active.flattenToShortString());
            }
            Log.i(TAG, "set info package=" + info.getPackageName()
                    + " service=" + info.getServiceName());
            setResult(RESULT_OK);
            Log.i(TAG, "set result=RESULT_OK component=" + mComponent.flattenToShortString());
        } catch (Throwable t) {
            Throwable cause = unwrap(t);
            setResult(RESULT_CANCELED);
            Log.w(TAG, "set failed result=RESULT_CANCELED component="
                    + mComponent.flattenToShortString() + " error=" + cause, cause);
            Toast.makeText(this, "Could not set live wallpaper: " + cause.getMessage(),
                    Toast.LENGTH_LONG).show();
        }
        finish();
    }

    protected void finishFromBack() {
        setResult(RESULT_CANCELED);
        Log.i(TAG, "back result=RESULT_CANCELED component=" + mComponent.flattenToShortString());
        finish();
    }

    @Override
    public void onBackPressed() {
        finishFromBack();
    }

    @Override
    protected void onResume() {
        super.onResume();
        mVisible = true;
        setEngineVisibility(true);
    }

    @Override
    protected void onPause() {
        mVisible = false;
        setEngineVisibility(false);
        super.onPause();
    }

    @Override
    protected void onDestroy() {
        mDestroyed = true;
        disconnect();
        super.onDestroy();
    }

    private void disconnect() {
        IBinder engine = mEngine;
        mEngine = null;
        mEngineVisible = false;
        if (engine != null) {
            send(engine, TX_ENGINE_DESTROY, 0);
        }
        if (mBound) {
            mBound = false;
            try {
                unbindService(mConnection);
            } catch (RuntimeException ignored) {
            }
        }
        mConnection = null;
    }

    private static Throwable unwrap(Throwable t) {
        Throwable current = t;
        while (current.getCause() != null && current instanceof java.lang.reflect.InvocationTargetException) {
            current = current.getCause();
        }
        return current;
    }

    private final class ConnectionBinder extends Binder implements ServiceConnection {
        @Override
        public void onServiceConnected(ComponentName name, IBinder service) {
            Log.i(TAG, "preview connected component="
                    + (name != null ? name.flattenToShortString() : "null"));
            attachEngine(service);
        }

        @Override
        public void onServiceDisconnected(ComponentName name) {
            Log.w(TAG, "preview disconnected component="
                    + (name != null ? name.flattenToShortString() : "null"));
            mEngine = null;
            mEngineVisible = false;
            runOnUiThread(() -> {
                if (!isFinishing()) {
                    mStatus.setText("Wallpaper service disconnected");
                }
            });
        }

        @Override
        protected boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                throws RemoteException {
            if (code == IBinder.INTERFACE_TRANSACTION) {
                return super.onTransact(code, data, reply, flags);
            }
            try {
                data.enforceInterface(CONNECTION_DESCRIPTOR);
            } catch (SecurityException e) {
                Log.w(TAG, "connection rejected code=" + code, e);
                return false;
            }
            switch (code) {
                case TX_CONNECTION_ATTACH_ENGINE: {
                    IBinder engine = data.readStrongBinder();
                    int displayId = data.readInt();
                    mEngine = engine;
                    Log.i(TAG, "attachEngine display=" + displayId + " engine=" + (engine != null));
                    if (engine != null && mVisible) {
                        setEngineVisibility(true);
                    }
                    reply.writeNoException();
                    return true;
                }
                case TX_CONNECTION_ENGINE_SHOWN: {
                    data.readStrongBinder();
                    Log.i(TAG, "engineShown component=" + mComponent.flattenToShortString());
                    runOnUiThread(() -> {
                        if (!isFinishing()) {
                            mStatus.setText("Preview ready");
                        }
                    });
                    reply.writeNoException();
                    return true;
                }
                case TX_CONNECTION_SET_WALLPAPER: {
                    data.readString();
                    reply.writeNoException();
                    reply.writeInt(0);
                    return true;
                }
                case TX_CONNECTION_COLORS_CHANGED:
                case TX_CONNECTION_LOCAL_COLORS_CHANGED: {
                    reply.writeNoException();
                    return true;
                }
                default:
                    Log.w(TAG, "connection unknown code=" + code);
                    return false;
            }
        }
    }
}
