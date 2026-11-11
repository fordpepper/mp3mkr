package app.mp3mkr;

import android.Manifest;
import android.app.Activity;
import android.app.AlertDialog;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.res.Configuration;
import android.graphics.Color;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.os.Handler;
import android.os.Looper;
import android.provider.Settings;
import android.view.View;
import android.view.Window;
import android.webkit.JavascriptInterface;
import android.webkit.WebChromeClient;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;

import java.net.HttpURLConnection;
import java.net.URL;
import java.net.URLEncoder;

/** Shows mp3mkr's page. The work happens in SyncService. */
public class MainActivity extends Activity {
    private WebView web;
    private boolean loaded;
    private String pendingAdd;
    private final Handler ui = new Handler(Looper.getMainLooper());

    @Override protected void onCreate(Bundle b) {
        super.onCreate(b);
        boolean night = (getResources().getConfiguration().uiMode & Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES;
        bars(night);
        web = new WebView(this);
        web.setBackgroundColor(night ? 0xff09090a : 0xfff6f6f7);
        WebSettings s = web.getSettings();
        s.setJavaScriptEnabled(true);
        s.setDomStorageEnabled(true);
        s.setMediaPlaybackRequiresUserGesture(true);
        web.addJavascriptInterface(new Bridge(), "mp3mkrApp");
        web.setWebViewClient(new WebViewClient() {
            @Override public boolean shouldOverrideUrlLoading(WebView v, String url) {
                if (url.startsWith(SyncService.URL)) return false;
                startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse(url)));
                return true;
            }
        });
        web.setWebChromeClient(new WebChromeClient());
        web.loadData(splash(night), "text/html", "utf-8");
        setContentView(web);
        pendingAdd = sharedLink(getIntent());
        askPermissions();
    }

    @Override protected void onNewIntent(Intent i) {
        super.onNewIntent(i);
        String link = sharedLink(i);
        if (link == null) return;
        if (loaded) web.evaluateJavascript("openAdd(" + jsString(link) + ")", null);
        else pendingAdd = link;
    }

    @Override protected void onResume() {
        super.onResume();
        if (loaded && !SyncService.running()) { // mp3mkr stopped while out of sight: start it again
            loaded = false;
            boolean night = (getResources().getConfiguration().uiMode & Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES;
            web.loadData(splash(night), "text/html", "utf-8");
        }
        if (loaded) web.evaluateJavascript("window.appShown && appShown()", null);
        else if (Build.VERSION.SDK_INT < 30 || Environment.isExternalStorageManager()) startAndLoad();
    }

    /** Out of sight: the page lets go, so mp3mkr can stop when nothing needs it. */
    @Override protected void onStop() {
        super.onStop();
        if (loaded) web.evaluateJavascript("window.appHidden && appHidden()", null);
    }

    private void askPermissions() {
        if (Build.VERSION.SDK_INT >= 33 && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED)
            requestPermissions(new String[]{Manifest.permission.POST_NOTIFICATIONS}, 1);
        if (Build.VERSION.SDK_INT >= 30) {
            if (!Environment.isExternalStorageManager()) {
                new AlertDialog.Builder(this)
                        .setTitle("Allow access to your files")
                        .setMessage("mp3mkr saves songs into your Music folder. On the next screen, turn on \"Allow access to manage all files\".")
                        .setCancelable(false)
                        .setPositiveButton("Continue", (d, w) -> {
                            try {
                                startActivity(new Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION, Uri.parse("package:" + getPackageName())));
                            } catch (Exception e) {
                                startActivity(new Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION));
                            }
                        })
                        .show();
            }
        } else if (checkSelfPermission(Manifest.permission.WRITE_EXTERNAL_STORAGE) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(new String[]{Manifest.permission.WRITE_EXTERNAL_STORAGE}, 2);
        }
    }

    private void startAndLoad() {
        if (loaded) return;
        SyncService.start(this);
        new Thread(() -> {
            for (int i = 0; i < 300 && !isFinishing(); i++) { // up to a minute
                if (ping()) {
                    ui.post(this::load);
                    return;
                }
                try { Thread.sleep(200); } catch (InterruptedException e) { return; }
            }
        }).start();
    }

    private void load() {
        if (loaded) return;
        loaded = true;
        String u = SyncService.URL;
        try {
            if (pendingAdd != null) u += "?add=" + URLEncoder.encode(pendingAdd, "UTF-8");
        } catch (Exception ignored) { }
        pendingAdd = null;
        web.loadUrl(u);
    }

    private static boolean ping() {
        try {
            HttpURLConnection c = (HttpURLConnection) new URL(SyncService.URL + "api/ping").openConnection();
            c.setConnectTimeout(300);
            c.setReadTimeout(500);
            return c.getResponseCode() == 200;
        } catch (Exception e) {
            return false;
        }
    }

    private static String sharedLink(Intent i) {
        if (i == null || !Intent.ACTION_SEND.equals(i.getAction())) return null;
        String t = i.getStringExtra(Intent.EXTRA_TEXT);
        if (t == null) return null;
        java.util.regex.Matcher m = java.util.regex.Pattern.compile("https?://\\S+").matcher(t);
        return m.find() ? m.group() : t.trim();
    }

    private static String jsString(String s) {
        return "'" + s.replace("\\", "\\\\").replace("'", "\\'").replace("\n", " ") + "'";
    }

    @Override public void onBackPressed() {
        if (loaded) {
            // close an open dialog or panel first; otherwise leave mp3mkr running
            web.evaluateJavascript("window.appBack ? appBack() : false", v -> {
                if (!"true".equals(v)) moveTaskToBack(true);
            });
        } else moveTaskToBack(true);
    }

    /** Status and navigation bar colours follow the page's theme. */
    private void bars(boolean dark) {
        Window w = getWindow();
        int bg = dark ? 0xff09090a : 0xfff6f6f7;
        w.setStatusBarColor(bg);
        w.setNavigationBarColor(bg);
        int f = 0;
        if (!dark) f |= View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR | View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR;
        w.getDecorView().setSystemUiVisibility(f);
        if (web != null) web.setBackgroundColor(bg);
    }

    private static String splash(boolean dark) {
        String bg = dark ? "#09090a" : "#f6f6f7", fg = dark ? "#f3f3f4" : "#121214", in = dark ? "#09090a" : "#fff";
        return "<html><body style='margin:0;height:100vh;display:grid;place-items:center;background:" + bg + "'>"
                + "<div style='width:64px;height:64px;border-radius:18px;background:" + fg + ";display:flex;align-items:flex-end;justify-content:center;gap:6px;padding-bottom:17px;box-sizing:border-box'>"
                + "<i style='width:7px;height:28px;border-radius:4px;background:" + in + ";transform-origin:bottom;animation:e 1s ease-in-out infinite'></i>"
                + "<i style='width:7px;height:28px;border-radius:4px;background:" + in + ";transform-origin:bottom;animation:e 1s -.35s ease-in-out infinite'></i>"
                + "<i style='width:7px;height:28px;border-radius:4px;background:" + in + ";transform-origin:bottom;animation:e 1s -.7s ease-in-out infinite'></i>"
                + "</div><style>@keyframes e{0%,100%{transform:scaleY(.25)}50%{transform:scaleY(1)}}</style></body></html>";
    }

    /** Called from the page (window.mp3mkrApp). */
    class Bridge {
        @JavascriptInterface public void setTheme(boolean dark) { ui.post(() -> bars(dark)); }
        @JavascriptInterface public void quit() { ui.post(() -> finishAndRemoveTask()); }
    }
}
