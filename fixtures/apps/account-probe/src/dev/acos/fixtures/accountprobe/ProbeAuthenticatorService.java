package dev.acos.fixtures.accountprobe;

import android.app.Service;
import android.content.Intent;
import android.os.IBinder;

public class ProbeAuthenticatorService extends Service {
    private ProbeAuthenticator authenticator;

    @Override public void onCreate() {
        super.onCreate();
        authenticator = new ProbeAuthenticator(this);
    }

    @Override public IBinder onBind(Intent intent) {
        return authenticator.getIBinder();
    }
}
