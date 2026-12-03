package dev.acos.fixtures.gmsprobe;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

/** Control: a manifest receiver the probe itself declares, so queryBroadcastReceivers must list it. */
public class PingReceiver extends BroadcastReceiver {
    @Override public void onReceive(Context context, Intent intent) { }
}
