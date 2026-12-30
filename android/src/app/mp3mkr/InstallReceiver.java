package app.mp3mkr;

import android.app.Notification;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageInstaller;
import android.os.Handler;
import android.os.Looper;
import android.widget.Toast;

/** What Android says about the new version: it wants a yes, or it could not put it in place. */
public class InstallReceiver extends BroadcastReceiver {
    static final int NOTE = 3;

    @Override public void onReceive(Context c, Intent i) {
        int st = i.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE);
        if (st == PackageInstaller.STATUS_PENDING_USER_ACTION) {
            Intent ask = (Intent) i.getParcelableExtra(Intent.EXTRA_INTENT);
            if (ask == null) return;
            ask.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            if (MainActivity.shown) {
                c.startActivity(ask);
                return;
            }
            // mp3mkr is out of sight: Android shows its question when the notification is tapped
            PendingIntent pi = PendingIntent.getActivity(c, NOTE, ask, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
            c.getSystemService(NotificationManager.class).notify(NOTE, new Notification.Builder(c, SyncService.CH_NEWS)
                    .setSmallIcon(R.drawable.ic_stat)
                    .setContentTitle("A new mp3mkr is ready")
                    .setContentText("Tap to install it")
                    .setContentIntent(pi)
                    .setAutoCancel(true)
                    .build());
        } else if (st == PackageInstaller.STATUS_FAILURE_ABORTED) {
            failed(c, null);
        } else if (st != PackageInstaller.STATUS_SUCCESS) {
            failed(c, i.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE));
        }
    }

    /** why: null when it was cancelled. */
    static void failed(Context c, String why) {
        String t = why == null ? "mp3mkr was not updated" : "Could not update mp3mkr: " + why;
        new Handler(Looper.getMainLooper()).post(() -> Toast.makeText(c.getApplicationContext(), t, Toast.LENGTH_LONG).show());
    }
}
