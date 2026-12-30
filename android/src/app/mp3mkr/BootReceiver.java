package app.mp3mkr;

import android.app.Notification;
import android.app.NotificationManager;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

/**
 * Alarms are lost when the phone restarts: run a quick check, which sets the next one.
 * After an update the same, and a note that the new version is in place (the open
 * app closed for it).
 */
public class BootReceiver extends BroadcastReceiver {
    @Override public void onReceive(Context c, Intent i) {
        if (Intent.ACTION_MY_PACKAGE_REPLACED.equals(i.getAction())) {
            String v = "";
            try { v = " " + c.getPackageManager().getPackageInfo(c.getPackageName(), 0).versionName; } catch (Exception ignored) { }
            c.getSystemService(NotificationManager.class).notify(InstallReceiver.NOTE, new Notification.Builder(c, SyncService.CH_NEWS)
                    .setSmallIcon(R.drawable.ic_stat)
                    .setContentTitle("mp3mkr" + v + " is installed")
                    .setContentText("Tap to open it")
                    .setContentIntent(SyncService.openApp(c))
                    .setAutoCancel(true)
                    .build());
        }
        if (SyncService.wantsChecks(c)) SyncService.start(c, true);
    }
}
