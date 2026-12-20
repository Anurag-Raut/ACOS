package dev.acos.fixtures.gmsfcm;

import android.app.Activity;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.ServiceConnection;
import android.os.Bundle;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.Message;
import android.os.Messenger;
import android.os.Parcel;
import android.os.RemoteException;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

/**
 * Framework-only FCM registration probe. Binds the synthetic GMS REGISTER
 * service, requires the exact component and IMessenger descriptor in
 * onServiceConnected, and sends one two-way {@code what=1} token request from
 * that callback. Refresh repeats the request; Delete sends a delete request.
 */
public class MainActivity extends Activity {
    private static final String TAG = "AcosGmsFcm";
    private static final String GMS_PACKAGE = "com.google.android.gms";
    private static final String REGISTER_ACTION = "com.google.android.c2dm.intent.REGISTER";
    private static final String FCM_SERVICE = "com.google.android.gms.fcm.AcosFcmService";
    private static final String MESSENGER_DESCRIPTOR = "android.os.IMessenger";
    private static final int CONNECT_TIMEOUT_MS = 20000;

    private final StringBuilder out = new StringBuilder();
    private TextView report;
    private Handler handler;
    private Messenger serviceMessenger;
    private Messenger replyMessenger;
    private volatile boolean connected;
    private boolean bound;
    private int nextRequestId = 101;

    private final Runnable connectTimeout = new Runnable() {
        @Override
        public void run() {
            if (!connected) {
                line("connect.timeout");
            }
        }
    };

    private final ServiceConnection connection = new ServiceConnection() {
        @Override
        public void onServiceConnected(final ComponentName name, final IBinder service) {
            connected = true;
            handler.post(new Runnable() {
                @Override
                public void run() {
                    handleConnected(name, service);
                }
            });
        }

        @Override
        public void onServiceDisconnected(ComponentName name) {
            connected = false;
            line("disconnected");
        }
    };

    private void line(String text) {
        Log.i(TAG, text);
        out.append(text).append('\n');
        report.setText(out.toString());
    }

    private void handleConnected(ComponentName name, IBinder service) {
        handler.removeCallbacks(connectTimeout);
        boolean componentOk = name != null && GMS_PACKAGE.equals(name.getPackageName())
                && FCM_SERVICE.equals(name.getClassName());
        String descriptor = null;
        if (service != null) {
            try {
                descriptor = service.getInterfaceDescriptor();
            } catch (RemoteException e) {
                descriptor = "THROW:" + e.getClass().getSimpleName();
            }
        }
        boolean descriptorOk = MESSENGER_DESCRIPTOR.equals(descriptor);
        String component = name == null ? "null" : name.getPackageName() + "/" + name.getClassName();
        line("connected=" + (componentOk && descriptorOk) + " component=" + component
                + " descriptor=" + descriptor);
        if (!componentOk || !descriptorOk) {
            line("callback.rejected");
            return;
        }
        serviceMessenger = new Messenger(service);
        sendTokenRequest(false);
    }

    private void sendTokenRequest(boolean delete) {
        if (serviceMessenger == null || !connected) {
            line("send.skipped");
            return;
        }
        int requestId = nextRequestId++;
        Bundle request = new Bundle();
        request.putString("scope", "GCM");
        request.putString("sender", "gms-fcm-probe");
        if (delete) {
            request.putInt("delete", 1);
        }
        Bundle envelope = new Bundle();
        envelope.putBoolean("oneWay", false);
        envelope.putString("pkg", getPackageName());
        envelope.putBundle("data", request);
        Parcel data = Parcel.obtain();
        try {
            data.writeInterfaceToken(MESSENGER_DESCRIPTOR);
            data.writeInt(1);
            data.writeInt(1);
            data.writeInt(requestId);
            data.writeInt(0);
            data.writeInt(0);
            data.writeLong(0);
            data.writeBundle(envelope);
            data.writeStrongBinder(replyMessenger.getBinder());
            data.writeInt(0);
            line("send req=" + requestId + (delete ? " delete=true" : " token=true"));
            if (!serviceMessenger.getBinder().transact(1, data, null, IBinder.FLAG_ONEWAY)) {
                line("send.error req=" + requestId + " error=false");
            }
        } catch (RemoteException e) {
            line("send.error req=" + requestId + " error=" + e.getClass().getSimpleName());
        } finally {
            data.recycle();
        }
    }

    private void onReply(Message message) {
        int requestId = message.arg1;
        Bundle envelope = message.getData();
        if (envelope != null && envelope.getBoolean("unsupported", false)) {
            line("reply req=" + requestId + " unsupported=true");
            return;
        }
        Bundle data = envelope != null ? envelope.getBundle("data") : null;
        if (data == null) {
            line("reply req=" + requestId + " malformed=true");
            return;
        }
        String token = data.getString("registration_id");
        if (token != null) {
            line("reply req=" + requestId + " token=" + token);
            return;
        }
        String error = data.getString("error");
        if (error != null) {
            line("reply req=" + requestId + " error=" + error);
            return;
        }
        line("reply req=" + requestId + " empty=true");
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        report = (TextView) findViewById(R.id.report);
        handler = new Handler(Looper.getMainLooper());
        replyMessenger = new Messenger(new Handler(Looper.getMainLooper()) {
            @Override
            public void handleMessage(Message message) {
                onReply(message);
            }
        });
        ((Button) findViewById(R.id.refresh)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View view) {
                sendTokenRequest(false);
            }
        });
        ((Button) findViewById(R.id.delete)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View view) {
                sendTokenRequest(true);
            }
        });
        Intent intent = new Intent(REGISTER_ACTION);
        intent.setPackage(GMS_PACKAGE);
        bound = bindService(intent, connection, Context.BIND_AUTO_CREATE);
        line("bind.auto_create=" + bound);
        handler.postDelayed(connectTimeout, CONNECT_TIMEOUT_MS);
    }

    @Override
    protected void onDestroy() {
        handler.removeCallbacksAndMessages(null);
        if (bound) {
            unbindService(connection);
            bound = false;
        }
        super.onDestroy();
    }
}
