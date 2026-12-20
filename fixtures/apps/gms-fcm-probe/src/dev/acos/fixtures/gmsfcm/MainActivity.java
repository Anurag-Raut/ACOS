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
import android.os.RemoteException;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

/**
 * Framework-only FCM registration and push probe. Binds the synthetic GMS
 * REGISTER service, requires the exact component and IMessenger descriptor in
 * onServiceConnected, sends one two-way {@code what=1} token request from that
 * callback, and sends a same-UID control broadcast for the three RECEIVE
 * receivers. Refresh repeats the token request; Delete sends a delete request.
 */
public class MainActivity extends Activity {
    private static final String TAG = "AcosGmsFcm";
    private static final String GMS_PACKAGE = "com.google.android.gms";
    private static final String REGISTER_ACTION = "com.google.android.c2dm.intent.REGISTER";
    private static final String RECEIVE_ACTION = "com.google.android.c2dm.intent.RECEIVE";
    private static final String FCM_SERVICE = "com.google.android.gms.fcm.AcosFcmService";
    private static final String MESSENGER_DESCRIPTOR = "android.os.IMessenger";
    private static final int CONNECT_TIMEOUT_MS = 20000;

    private static volatile MainActivity instance;
    private static volatile Messenger receiverServiceMessenger;
    private static volatile Messenger receiverReplyMessenger;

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

    static void emitLine(String text) {
        Log.i(TAG, text);
        MainActivity current = instance;
        if (current != null) {
            current.appendLine(text);
        }
    }

    private synchronized void appendLine(String text) {
        out.append(text).append('\n');
        if (report != null) {
            report.setText(out.toString());
        }
    }

    private void line(String text) {
        emitLine(text);
    }

    static void sendAckRequestsFromReceiver(String packageName, String messageId) {
        Messenger service = receiverServiceMessenger;
        Messenger reply = receiverReplyMessenger;
        if (service == null || reply == null) {
            emitLine("ack.skip id=" + messageId);
            return;
        }
        sendAckRequest(service, reply, packageName, messageId, 201);
        sendAckRequest(service, reply, packageName, messageId, 202);
    }

    private static void sendAckRequest(Messenger service, Messenger reply, String packageName,
            String messageId, int requestId) {
        Bundle request = new Bundle();
        request.putString("google.message_id", messageId);
        Bundle envelope = new Bundle();
        envelope.putBoolean("oneWay", true);
        envelope.putString("pkg", packageName);
        envelope.putBundle("data", request);
        Message message = Message.obtain();
        message.what = 2;
        message.arg1 = requestId;
        message.replyTo = reply;
        message.setData(envelope);
        try {
            emitLine("ack.send req=" + requestId + " id=" + messageId);
            service.send(message);
        } catch (RemoteException e) {
            emitLine("ack.error req=" + requestId + " error=" + e.getClass().getSimpleName());
        }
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
        receiverServiceMessenger = serviceMessenger;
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
        Message message = Message.obtain();
        message.what = 1;
        message.arg1 = requestId;
        message.replyTo = replyMessenger;
        message.setData(envelope);
        try {
            line("send req=" + requestId + (delete ? " delete=true" : " token=true"));
            serviceMessenger.send(message);
        } catch (RemoteException e) {
            line("send.error req=" + requestId + " error=" + e.getClass().getSimpleName());
        }
    }

    private void onReply(Message message) {
        int requestId = message.arg1;
        Bundle envelope = message.getData();
        if (message.what == 2) {
            boolean ack = envelope != null && envelope.getBoolean("ack", false);
            line("ack req=" + requestId + " ack=" + ack);
            return;
        }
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
        receiverReplyMessenger = replyMessenger;
        instance = this;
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
        Intent control = new Intent(RECEIVE_ACTION);
        control.setPackage(getPackageName());
        sendBroadcast(control);
        Intent intent = new Intent(REGISTER_ACTION);
        intent.setPackage(GMS_PACKAGE);
        bound = bindService(intent, connection, Context.BIND_AUTO_CREATE);
        line("bind.auto_create=" + bound);
        handler.postDelayed(connectTimeout, CONNECT_TIMEOUT_MS);
    }

    @Override
    protected void onDestroy() {
        if (instance == this) {
            instance = null;
        }
        handler.removeCallbacksAndMessages(null);
        if (bound) {
            unbindService(connection);
            bound = false;
        }
        super.onDestroy();
    }
}
