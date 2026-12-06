package top.whaletown.mingyue;

import android.Manifest;
import android.annotation.SuppressLint;
import android.app.Activity;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.graphics.Color;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.PowerManager;
import android.provider.Settings;
import android.view.View;
import android.view.Window;
import android.view.WindowManager;
import android.webkit.JavascriptInterface;
import android.webkit.ValueCallback;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.FrameLayout;

import org.json.JSONObject;

import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;

/**
 * Chromeless Full-Bleed Browser Frontend Entry Activity:
 * Boots `MingyueKeepAliveService` immediately and opens straight into the full-viewport
 * Mingyue Dashboard (`http://127.0.0.1:8787/`) with native file upload/export & Keep-Alive JS bridge.
 */
public class MainActivity extends Activity {
    private static final String HUB_URL = "http://127.0.0.1:8787/";
    private static final int REQ_FILE_CHOOSER = 1001;
    private static final int REQ_SAVE_JSON = 1002;
    private static final int REQ_POST_NOTIF = 1003;

    private WebView mWebView;
    private ValueCallback<Uri[]> mUploadCallback;
    private String mPendingSaveContent;

    private static final String BOOT_SPLASH_HTML =
            "<!doctype html><html><head><meta charset='utf-8'>" +
            "<meta name='viewport' content='width=device-width,initial-scale=1'>" +
            "<style>body{margin:0;height:100vh;display:grid;place-items:center;background:#090d13;color:#e7edf6;font:14px/1.6 system-ui,sans-serif;text-align:center}" +
            ".dot{width:38px;height:38px;border-radius:12px;background:#131d2b;border:1px solid #283a52;display:inline-grid;place-items:center;color:#ecc978;font-size:20px;margin-bottom:10px}</style>" +
            "</head><body><div><div class='dot'>☽</div><div style='font-weight:700'>正在唤醒溟月中枢 Rust 引擎…</div>" +
            "<div style='color:#8b9eb7;font-size:12px;margin-top:4px'>本机回环 127.0.0.1:8787 · 后台常驻保活已激活</div></div></body></html>";

    @SuppressLint({"SetJavaScriptEnabled", "AddJavascriptInterface"})
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        Window win = getWindow();
        if (win != null) {
            win.addFlags(WindowManager.LayoutParams.FLAG_DRAWS_SYSTEM_BAR_BACKGROUNDS);
            win.setStatusBarColor(Color.parseColor("#090d13"));
            win.setNavigationBarColor(Color.parseColor("#090d13"));
        }

        requestNotificationPermissionIfNeeded();
        startKeepAliveService(null);

        FrameLayout container = new FrameLayout(this);
        container.setBackgroundColor(Color.parseColor("#090d13"));

        mWebView = new WebView(this);
        mWebView.setBackgroundColor(Color.parseColor("#090d13"));
        WebSettings ws = mWebView.getSettings();
        ws.setJavaScriptEnabled(true);
        ws.setDomStorageEnabled(true);
        ws.setDatabaseEnabled(true);
        ws.setAllowFileAccess(false);
        ws.setMediaPlaybackRequiresUserGesture(false);
        ws.setCacheMode(WebSettings.LOAD_DEFAULT);
        ws.setTextZoom(100);

        mWebView.addJavascriptInterface(new AndroidBridge(), "MingyueAndroid");

        mWebView.setWebViewClient(new WebViewClient() {
            @Override
            public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                Uri uri = request.getUrl();
                if (uri == null) return false;
                String host = uri.getHost();
                if ("127.0.0.1".equals(host) || "localhost".equals(host)) {
                    return false;
                }
                try {
                    startActivity(new Intent(Intent.ACTION_VIEW, uri));
                } catch (Throwable ignored) {}
                return true;
            }
        });

        mWebView.setWebChromeClient(new WebChromeClient() {
            @Override
            public boolean onShowFileChooser(WebView webView, ValueCallback<Uri[]> filePathCallback, FileChooserParams fileChooserParams) {
                if (mUploadCallback != null) {
                    mUploadCallback.onReceiveValue(null);
                }
                mUploadCallback = filePathCallback;
                try {
                    Intent intent = fileChooserParams.createIntent();
                    startActivityForResult(intent, REQ_FILE_CHOOSER);
                    return true;
                } catch (Throwable t) {
                    mUploadCallback = null;
                    return false;
                }
            }
        });

        container.addView(mWebView, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT
        ));
        setContentView(container);

        mWebView.loadDataWithBaseURL("http://127.0.0.1:8787/", BOOT_SPLASH_HTML, "text/html", "UTF-8", null);
        waitForHubAndLoad();
    }

    private void waitForHubAndLoad() {
        new Thread(() -> {
            for (int i = 0; i < 60; i++) {
                if (probeLocalHub()) break;
                try {
                    Thread.sleep(100);
                } catch (InterruptedException ignored) {}
            }
            runOnUiThread(() -> {
                if (!isFinishing() && mWebView != null) {
                    mWebView.loadUrl(HUB_URL);
                }
            });
        }, "mingyue-ui-boot").start();
    }

    private boolean probeLocalHub() {
        HttpURLConnection conn = null;
        try {
            conn = (HttpURLConnection) new URL("http://127.0.0.1:8787/team/whoami").openConnection();
            conn.setConnectTimeout(250);
            conn.setReadTimeout(250);
            return conn.getResponseCode() == 200;
        } catch (Throwable ignored) {
            return false;
        } finally {
            if (conn != null) conn.disconnect();
        }
    }

    private void startKeepAliveService(String action) {
        Intent svc = new Intent(this, MingyueKeepAliveService.class);
        if (action != null) svc.setAction(action);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            startForegroundService(svc);
        } else {
            startService(svc);
        }
    }

    private void requestNotificationPermissionIfNeeded() {
        if (Build.VERSION.SDK_INT >= 33) {
            if (checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
                requestPermissions(new String[]{Manifest.permission.POST_NOTIFICATIONS}, REQ_POST_NOTIF);
            }
        }
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == REQ_FILE_CHOOSER) {
            if (mUploadCallback != null) {
                Uri[] results = WebChromeClient.FileChooserParams.parseResult(resultCode, data);
                if (results == null && resultCode == RESULT_OK && data != null && data.getClipData() != null) {
                    int count = data.getClipData().getItemCount();
                    results = new Uri[count];
                    for (int i = 0; i < count; i++) {
                        results[i] = data.getClipData().getItemAt(i).getUri();
                    }
                }
                mUploadCallback.onReceiveValue(results);
                mUploadCallback = null;
            }
        } else if (requestCode == REQ_SAVE_JSON) {
            if (resultCode == RESULT_OK && data != null && data.getData() != null && mPendingSaveContent != null) {
                try (OutputStream os = getContentResolver().openOutputStream(data.getData())) {
                    if (os != null) {
                        os.write(mPendingSaveContent.getBytes(StandardCharsets.UTF_8));
                        os.flush();
                    }
                } catch (Throwable ignored) {}
            }
            mPendingSaveContent = null;
        }
    }

    @SuppressWarnings("deprecation")
    @Override
    public void onBackPressed() {
        if (mWebView != null && mWebView.canGoBack()) {
            mWebView.goBack();
            return;
        }
        // Move task to background instead of killing Activity so WebView + Service stay instant
        moveTaskToBack(true);
    }

    @Override
    protected void onDestroy() {
        if (mWebView != null) {
            mWebView.destroy();
            mWebView = null;
        }
        super.onDestroy();
    }

    public final class AndroidBridge {
        @JavascriptInterface
        public String getKeepAliveState() {
            try {
                SharedPreferences prefs = getSharedPreferences(MingyueKeepAliveService.PREFS_NAME, Context.MODE_PRIVATE);
                PowerManager pm = (PowerManager) getSystemService(Context.POWER_SERVICE);
                boolean ignoringBattery = pm != null && pm.isIgnoringBatteryOptimizations(getPackageName());

                JSONObject obj = new JSONObject();
                obj.put("wakeLock", prefs.getBoolean(MingyueKeepAliveService.KEY_WAKE_LOCK, true));
                obj.put("wifiLock", prefs.getBoolean(MingyueKeepAliveService.KEY_WIFI_LOCK, true));
                obj.put("silentAudio", prefs.getBoolean(MingyueKeepAliveService.KEY_SILENT_AUDIO, false));
                obj.put("bootAutoStart", prefs.getBoolean(MingyueKeepAliveService.KEY_BOOT_AUTO, false));
                obj.put("ignoringBatteryOptimizations", ignoringBattery);
                obj.put("engineRunning", MingyueKeepAliveService.isEngineRunning());
                return obj.toString();
            } catch (Throwable ignored) {
                return "{}";
            }
        }

        @JavascriptInterface
        public void setWakeLock(boolean enabled) {
            getSharedPreferences(MingyueKeepAliveService.PREFS_NAME, Context.MODE_PRIVATE)
                    .edit().putBoolean(MingyueKeepAliveService.KEY_WAKE_LOCK, enabled).apply();
            startKeepAliveService(MingyueKeepAliveService.ACTION_REFRESH_LOCKS);
        }

        @JavascriptInterface
        public void setWifiLock(boolean enabled) {
            getSharedPreferences(MingyueKeepAliveService.PREFS_NAME, Context.MODE_PRIVATE)
                    .edit().putBoolean(MingyueKeepAliveService.KEY_WIFI_LOCK, enabled).apply();
            startKeepAliveService(MingyueKeepAliveService.ACTION_REFRESH_LOCKS);
        }

        @JavascriptInterface
        public void setSilentAudio(boolean enabled) {
            getSharedPreferences(MingyueKeepAliveService.PREFS_NAME, Context.MODE_PRIVATE)
                    .edit().putBoolean(MingyueKeepAliveService.KEY_SILENT_AUDIO, enabled).apply();
            startKeepAliveService(MingyueKeepAliveService.ACTION_REFRESH_LOCKS);
        }

        @JavascriptInterface
        public void setBootAutoStart(boolean enabled) {
            getSharedPreferences(MingyueKeepAliveService.PREFS_NAME, Context.MODE_PRIVATE)
                    .edit().putBoolean(MingyueKeepAliveService.KEY_BOOT_AUTO, enabled).apply();
        }

        @JavascriptInterface
        @SuppressLint("BatteryLife")
        public void requestIgnoreBatteryOptimizations() {
            runOnUiThread(() -> {
                try {
                    PowerManager pm = (PowerManager) getSystemService(Context.POWER_SERVICE);
                    if (pm != null && !pm.isIgnoringBatteryOptimizations(getPackageName())) {
                        Intent intent = new Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS);
                        intent.setData(Uri.parse("package:" + getPackageName()));
                        startActivity(intent);
                        return;
                    }
                    Intent fallback = new Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS);
                    startActivity(fallback);
                } catch (Throwable ignored) {}
            });
        }

        @JavascriptInterface
        public void openAutoStartSettings() {
            runOnUiThread(() -> {
                String[][] oemTargets = new String[][]{
                        {"com.miui.securitycenter", "com.miui.permcenter.autostart.AutoStartManagementActivity"},
                        {"com.coloros.safecenter", "com.coloros.safecenter.permission.startup.StartupAppListActivity"},
                        {"com.oplus.safecenter", "com.oplus.safecenter.permission.startup.StartupAppListActivity"},
                        {"com.iqoo.secure", "com.iqoo.secure.ui.phoneoptimize.AddWhiteListActivity"},
                        {"com.vivo.permissionmanager", "com.vivo.permissionmanager.activity.BgStartUpManagerActivity"},
                        {"com.huawei.systemmanager", "com.huawei.systemmanager.startupmgr.ui.StartupNormalAppListActivity"},
                        {"com.hihonor.systemmanager", "com.hihonor.systemmanager.startupmgr.ui.StartupNormalAppListActivity"}
                };
                for (String[] pair : oemTargets) {
                    try {
                        Intent i = new Intent();
                        i.setComponent(new ComponentName(pair[0], pair[1]));
                        i.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                        startActivity(i);
                        return;
                    } catch (Throwable ignored) {}
                }
                try {
                    Intent details = new Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS);
                    details.setData(Uri.parse("package:" + getPackageName()));
                    startActivity(details);
                } catch (Throwable ignored) {}
            });
        }

        @JavascriptInterface
        public void restartEngine() {
            startKeepAliveService(MingyueKeepAliveService.ACTION_RESTART_ENGINE);
        }

        @JavascriptInterface
        public void stopServiceAndExit() {
            runOnUiThread(() -> {
                startKeepAliveService(MingyueKeepAliveService.ACTION_STOP_ALL);
                finishAndRemoveTask();
            });
        }

        @JavascriptInterface
        public void saveJsonDownload(String filename, String content) {
            runOnUiThread(() -> {
                mPendingSaveContent = content;
                try {
                    Intent intent = new Intent(Intent.ACTION_CREATE_DOCUMENT);
                    intent.addCategory(Intent.CATEGORY_OPENABLE);
                    intent.setType("application/json");
                    intent.putExtra(Intent.EXTRA_TITLE, filename != null ? filename : "mingyue-backup.json");
                    startActivityForResult(intent, REQ_SAVE_JSON);
                } catch (Throwable ignored) {
                    mPendingSaveContent = null;
                }
            });
        }
    }
}
