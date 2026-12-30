package app.mp3mkr;

import android.app.AlarmManager;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageInstaller;
import android.content.pm.ServiceInfo;
import android.media.MediaScannerConnection;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.os.Build;
import android.os.IBinder;
import android.os.PowerManager;

import org.json.JSONObject;

import java.io.BufferedReader;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;

/**
 * Runs the mp3mkr program (libmp3mkr.so, built from the Go code) in the
 * background and carries out what it asks for: notifications, adding new
 * songs to the phone's music library, and keeping the phone awake while it
 * works.
 */
public class SyncService extends Service {
    static final String URL = "http://127.0.0.1:47823/";
    static final String CH_RUN = "running", CH_NEWS = "news";
    private static Process proc;
    private PowerManager.WakeLock busyLock;
    private ConnectivityManager.NetworkCallback netCb;

    @Override public IBinder onBind(Intent i) { return null; }

    static void start(Context c) { start(c, false); }

    /** wake: started by the alarm (or at boot) to run a due check, then stop. */
    static void start(Context c, boolean wake) {
        Intent i = new Intent(c, SyncService.class).putExtra("wake", wake);
        try {
            if (Build.VERSION.SDK_INT >= 26) c.startForegroundService(i); else c.startService(i);
        } catch (Exception e) {
            // Android may refuse a start from the background; the next alarm tries again
        }
    }

    static boolean running() { return proc != null && proc.isAlive(); }

    @Override public void onCreate() {
        super.onCreate();
        NotificationManager nm = getSystemService(NotificationManager.class);
        NotificationChannel run = new NotificationChannel(CH_RUN, "Running in the background", NotificationManager.IMPORTANCE_MIN);
        run.setShowBadge(false);
        nm.createNotificationChannel(run);
        nm.createNotificationChannel(new NotificationChannel(CH_NEWS, "Playlist changes", NotificationManager.IMPORTANCE_DEFAULT));
        new File(getCacheDir(), APK).delete(); // a new version that was never put in place
        watchNetwork();
    }

    @Override public int onStartCommand(Intent intent, int flags, int startId) {
        boolean wake = intent != null && intent.getBooleanExtra("wake", false) && !running();
        Notification n = new Notification.Builder(this, CH_RUN)
                .setSmallIcon(R.drawable.ic_stat)
                .setContentTitle(wake ? "Checking your playlists" : "mp3mkr is open")
                .setContentText(wake ? "Stops by itself when done" : "Stops by itself when not needed")
                .setContentIntent(openApp(this))
                .setOngoing(true)
                .build();
        if (Build.VERSION.SDK_INT >= 34) startForeground(1, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE);
        else startForeground(1, n);
        if (!running()) launch(wake);
        return START_NOT_STICKY;
    }

    static PendingIntent openApp(Context c) {
        Intent i = new Intent(c, MainActivity.class).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        return PendingIntent.getActivity(c, 0, i, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
    }

    private void launch(boolean wake) {
        File lib = new File(getApplicationInfo().nativeLibraryDir);
        File tools = new File(getNoBackupFilesDir(), "tools");
        tools.mkdirs();
        ProcessBuilder pb = new ProcessBuilder(new File(lib, "libmp3mkr.so").getAbsolutePath());
        Map<String, String> env = pb.environment();
        env.put("MP3MKR_APP", "android");
        env.put("MP3MKR_NATIVE", lib.getAbsolutePath());
        env.put("MP3MKR_DATA", tools.getAbsolutePath());
        env.put("MP3MKR_NET", new File(getFilesDir(), "net").getAbsolutePath());
        env.put("HOME", getFilesDir().getAbsolutePath());
        env.put("TMPDIR", getCacheDir().getAbsolutePath());
        env.put("TZ", java.util.TimeZone.getDefault().getID());
        if (wake) env.put("MP3MKR_WAKE", "1");
        pb.redirectErrorStream(false);
        pb.redirectError(new File(getFilesDir(), "mp3mkr-stderr.log"));
        try {
            proc = pb.start();
        } catch (Exception e) {
            stopSelf();
            return;
        }
        final Process p = proc;
        new Thread(() -> {
            try (BufferedReader r = new BufferedReader(new InputStreamReader(p.getInputStream(), StandardCharsets.UTF_8))) {
                String line;
                while ((line = r.readLine()) != null) handle(line);
            } catch (Exception ignored) {
            }
            try { p.waitFor(); } catch (InterruptedException ignored) { }
            hold(false);
            if (proc == p) {
                proc = null;
                stopForeground(true);
                stopSelf();
            }
        }, "mp3mkr-out").start();
    }

    /** Lines from the program look like "@mp3mkr\tKIND\targ\targ". */
    private void handle(String line) {
        if (!line.startsWith("@mp3mkr\t")) return;
        String[] a = line.split("\t", -1);
        if (a.length < 2) return;
        switch (a[1]) {
            case "NOTIFY":
                if (a.length >= 4) notifyUser(a[2], a[3]);
                break;
            case "SCAN":
                if (a.length >= 3) scan(new File(a[2]));
                break;
            case "HOLD":
                hold(a.length >= 3 && a[2].equals("1"));
                break;
            case "NEXT":
                try { setAlarm(this, a.length >= 3 ? Long.parseLong(a[2]) : 0); } catch (NumberFormatException ignored) { }
                break;
            case "INSTALL":
                if (a.length >= 3) install(new File(a[2]));
                break;
        }
    }

    /** The new version, downloaded and checked by the program into the cache. */
    static final String APK = "mp3mkr-update.apk";

    /**
     * Hands the new version to Android and deletes the file right away: Android
     * keeps its own copy until it is in place. Android 12 and newer put it in place
     * without asking once "Install unknown apps" is allowed for mp3mkr; otherwise
     * Android asks (InstallReceiver shows that).
     */
    private void install(File apk) {
        PackageInstaller pi = getPackageManager().getPackageInstaller();
        int id = -1;
        try {
            PackageInstaller.SessionParams p = new PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL);
            p.setAppPackageName(getPackageName());
            p.setSize(apk.length());
            if (Build.VERSION.SDK_INT >= 31) p.setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED);
            id = pi.createSession(p);
            try (PackageInstaller.Session s = pi.openSession(id)) {
                try (InputStream in = new FileInputStream(apk); OutputStream out = s.openWrite("mp3mkr.apk", 0, apk.length())) {
                    byte[] b = new byte[1 << 16];
                    for (int n; (n = in.read(b)) > 0; ) out.write(b, 0, n);
                    s.fsync(out);
                }
                apk.delete();
                int f = PendingIntent.FLAG_UPDATE_CURRENT | (Build.VERSION.SDK_INT >= 31 ? PendingIntent.FLAG_MUTABLE : 0);
                s.commit(PendingIntent.getBroadcast(this, 3, new Intent(this, InstallReceiver.class), f).getIntentSender());
            }
        } catch (Exception e) {
            if (id >= 0) try { pi.abandonSession(id); } catch (Exception ignored) { }
            InstallReceiver.failed(this, String.valueOf(e.getMessage()));
        } finally {
            apk.delete();
        }
    }

    private void notifyUser(String title, String body) {
        Notification n = new Notification.Builder(this, CH_NEWS)
                .setSmallIcon(R.drawable.ic_stat)
                .setContentTitle(title)
                .setContentText(body)
                .setStyle(new Notification.BigTextStyle().bigText(body))
                .setContentIntent(openApp(this))
                .setAutoCancel(true)
                .build();
        getSystemService(NotificationManager.class).notify(2, n);
    }

    private void scan(File dir) {
        File[] fs = dir.listFiles();
        if (fs == null) return;
        List<String> paths = new ArrayList<>();
        for (File f : fs) if (f.getName().toLowerCase().endsWith(".mp3")) paths.add(f.getAbsolutePath());
        if (!paths.isEmpty()) MediaScannerConnection.scanFile(this, paths.toArray(new String[0]), null, null);
    }

    private synchronized void hold(boolean on) {
        if (on) {
            if (busyLock == null) {
                busyLock = getSystemService(PowerManager.class).newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "mp3mkr:sync");
                busyLock.setReferenceCounted(false);
            }
            busyLock.acquire(3 * 60 * 60 * 1000L); // a sync never takes this long
        } else if (busyLock != null && busyLock.isHeld()) {
            busyLock.release();
        }
    }

    /** Tells the program whether we are on Wi-Fi (for "Only on Wi-Fi"). */
    private void watchNetwork() {
        ConnectivityManager cm = getSystemService(ConnectivityManager.class);
        netCb = new ConnectivityManager.NetworkCallback() {
            @Override public void onCapabilitiesChanged(Network n, NetworkCapabilities c) {
                String t = c.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ? "wifi"
                        : c.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) ? "ethernet"
                        : c.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) ? "cellular" : "other";
                writeNet(t);
            }
            @Override public void onLost(Network n) { writeNet("none"); }
        };
        try { cm.registerDefaultNetworkCallback(netCb); } catch (Exception ignored) { }
    }

    private void writeNet(String t) {
        try (FileOutputStream o = new FileOutputStream(new File(getFilesDir(), "net"))) {
            o.write(t.getBytes(StandardCharsets.UTF_8));
        } catch (Exception ignored) { }
    }

    /**
     * Wakes mp3mkr for its next check (ms since 1970; 0 = none). In between,
     * nothing runs. Exact alarms may start the service from the background.
     */
    static void setAlarm(Context c, long at) {
        AlarmManager am = c.getSystemService(AlarmManager.class);
        PendingIntent pi = PendingIntent.getBroadcast(c, 1, new Intent(c, WakeReceiver.class), PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
        am.cancel(pi);
        if (at <= 0) return;
        try {
            if (Build.VERSION.SDK_INT < 31 || am.canScheduleExactAlarms()) am.setExactAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, at, pi);
            else am.setAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, at, pi);
        } catch (SecurityException e) {
            am.setAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, at, pi);
        }
    }

    /** "Keep checking" is on and a schedule is set (the defaults: yes, every 10 minutes). */
    static boolean wantsChecks(Context c) {
        JSONObject s = settings(c);
        if (s == null) return true;
        return s.optBoolean("background", true) && (s.optInt("everyMin", 0) > 0 || !s.optString("dailyAt", "").isEmpty());
    }

    /** Swiped away from recent apps: quit unless "Keep running" is on. */
    @Override public void onTaskRemoved(Intent rootIntent) {
        if (!setting(this, "background", true)) quit();
    }

    static void quit() {
        new Thread(() -> {
            try {
                HttpURLConnection c = (HttpURLConnection) new URL(URL + "api/quit").openConnection();
                c.setRequestMethod("POST");
                c.setRequestProperty("Content-Type", "application/json");
                c.setDoOutput(true);
                c.getOutputStream().write("{}".getBytes());
                c.getResponseCode();
            } catch (Exception e) {
                if (proc != null) proc.destroy();
            }
        }).start();
    }

    /** Reads one switch from the program's settings file. */
    static boolean setting(Context c, String key, boolean def) {
        JSONObject s = settings(c);
        return s == null ? def : s.optBoolean(key, def);
    }

    static JSONObject settings(Context c) {
        try {
            File f = new File(c.getFilesDir(), ".config/mp3mkr/config.json");
            return new JSONObject(new String(Files.readAllBytes(f.toPath()), StandardCharsets.UTF_8)).optJSONObject("settings");
        } catch (Exception e) {
            return null;
        }
    }

    @Override public void onDestroy() {
        try { getSystemService(ConnectivityManager.class).unregisterNetworkCallback(netCb); } catch (Exception ignored) { }
        hold(false);
        super.onDestroy();
    }
}
