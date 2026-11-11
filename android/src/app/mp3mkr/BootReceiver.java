package app.mp3mkr;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

/** Starts mp3mkr when the phone starts (if "Start with the phone" is on). */
public class BootReceiver extends BroadcastReceiver {
    @Override public void onReceive(Context c, Intent i) {
        if (SyncService.setting(c, "startAtLogin", false)) SyncService.start(c);
    }
}
