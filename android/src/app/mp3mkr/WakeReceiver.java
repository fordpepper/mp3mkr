package app.mp3mkr;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.os.PowerManager;

/** Woken by the alarm: give the scheduler a minute to run its checks. */
public class WakeReceiver extends BroadcastReceiver {
    @Override public void onReceive(Context c, Intent i) {
        if (!SyncService.running()) return;
        PowerManager.WakeLock l = c.getSystemService(PowerManager.class).newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "mp3mkr:tick");
        l.acquire(60 * 1000L);
    }
}
