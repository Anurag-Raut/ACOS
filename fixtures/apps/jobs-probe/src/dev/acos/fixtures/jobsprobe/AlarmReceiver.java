package dev.acos.fixtures.jobsprobe;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.util.Log;

/** Counts delivered alarm broadcasts (they only arrive when something delivers them). */
public class AlarmReceiver extends BroadcastReceiver {
    @Override public void onReceive(Context c, Intent i) {
        MainActivity.alarmsFired++;
        MainActivity.notifyCountersChanged();
        Log.i(MainActivity.TAG, "ALARM-FIRED " + i.getStringExtra("tag"));
    }
}
