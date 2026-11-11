package app.mp3mkr;

import android.app.AlarmManager;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.media.MediaScannerConnection;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.os.Build;
import android.os.IBinder;
import android.os.PowerManager;
import android.os.SystemClock;

import org.json.JSONObject;

import java.io.BufferedReader;
import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStreamReader;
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

    static void start(Context c) {
        Intent i = new Intent(c, SyncService.class);
        if (Build.VERSION.SDK_INT >= 26) c.startForegroundService(i); else c.startService(i);
    }

    static boolean running() { return proc != null && proc.isAlive(); }

    @Override public void onCreate() {
        super.onCreate();
        NotificationManager nm = getSystemService(NotificationManager.class);
        NotificationChannel run = new NotificationChannel(CH_RUN, "Running in the background", NotificationManager.IMPORTANCE_MIN);
        run.setShowBadge(false);
        nm.createNotificationChannel(run);
        nm.createNotificationChannel(new NotificationChannel(CH_NEWS, "Playlist changes", NotificationManager.IMPORTANCE_DEFAULT));
        watchNetwork();
        scheduleWakeups();
    }

    @Override public int onStartCommand(Intent intent, int flags, int startId) {
        Notification n = new Notification.Builder(this, CH_RUN)
                .setSmallIcon(R.drawable.ic_stat)
                .setContentTitle("mp3mkr is running")
                .setContentText("Tap to open")
                .setContentIntent(openApp(this))
                .setOngoing(true)
                .build();
        if (Build.VERSION.SDK_INT >= 34) startForeground(1, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE);
        else startForeground(1, n);
        if (!running()) launch();
        return START_STICKY;
    }

    static PendingIntent openApp(Context c) {
        Intent i = new Intent(c, MainActivity.class).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        return PendingIntent.getActivity(c, 0, i, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
    }

    private void launch() {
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

    /** Wakes the phone every ~15 minutes so scheduled checks run during deep sleep. */
    private void scheduleWakeups() {
        AlarmManager am = getSystemService(AlarmManager.class);
        PendingIntent pi = PendingIntent.getBroadcast(this, 1, new Intent(this, WakeReceiver.class), PendingIntent.FLAG_IMMUTABLE);
        am.setInexactRepeating(AlarmManager.ELAPSED_REALTIME_WAKEUP, SystemClock.elapsedRealtime() + AlarmManager.INTERVAL_FIFTEEN_MINUTES,
                AlarmManager.INTERVAL_FIFTEEN_MINUTES, pi);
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
        try {
            File f = new File(c.getFilesDir(), ".config/mp3mkr/config.json");
            JSONObject s = new JSONObject(new String(Files.readAllBytes(f.toPath()), StandardCharsets.UTF_8)).optJSONObject("settings");
            return s == null ? def : s.optBoolean(key, def);
        } catch (Exception e) {
            return def;
        }
    }

    @Override public void onDestroy() {
        try { getSystemService(ConnectivityManager.class).unregisterNetworkCallback(netCb); } catch (Exception ignored) { }
        AlarmManager am = getSystemService(AlarmManager.class);
        am.cancel(PendingIntent.getBroadcast(this, 1, new Intent(this, WakeReceiver.class), PendingIntent.FLAG_IMMUTABLE));
        hold(false);
        super.onDestroy();
    }
}
