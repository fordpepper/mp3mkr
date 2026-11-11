package app.mp3mkr;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

/** Alarms are lost when the phone restarts: run a quick check, which sets the next one. */
public class BootReceiver extends BroadcastReceiver {
    @Override public void onReceive(Context c, Intent i) {
        if (SyncService.wantsChecks(c)) SyncService.start(c, true);
    }
}
