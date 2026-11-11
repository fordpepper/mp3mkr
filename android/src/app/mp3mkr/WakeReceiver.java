package app.mp3mkr;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.os.PowerManager;

/** The alarm for the next check went off: start mp3mkr for it (it stops by itself after). */
public class WakeReceiver extends BroadcastReceiver {
    @Override public void onReceive(Context c, Intent i) {
        if (SyncService.running()) { // open anyway: give its scheduler a minute
            PowerManager.WakeLock l = c.getSystemService(PowerManager.class).newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "mp3mkr:tick");
            l.acquire(60 * 1000L);
            return;
        }
        if (!SyncService.wantsChecks(c)) { // switched off since the alarm was set
            SyncService.setAlarm(c, 0);
            return;
        }
        SyncService.start(c, true);
    }
}
