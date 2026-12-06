package top.whaletown.mingyue;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.ServiceInfo;
import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioTrack;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.IBinder;
import android.os.PowerManager;
import android.util.Log;

import java.io.BufferedReader;
import java.io.File;
import java.io.FileWriter;
import java.io.InputStreamReader;
import java.util.Map;

/**
 * Multi-Layer Android Keep-Alive Foreground Service & Native Rust Engine Supervisor:
 * 1. Persistent ForegroundService (`specialUse`) with quick notification actions;
 * 2. CPU `PARTIAL_WAKE_LOCK` + Low-Latency `WifiLock` so screen-off never drops SSE/HTTP;
 * 3. Optional zero-amplitude PCM `AudioTrack` loop for aggressive OEM ROMs (HyperOS/MIUI/ColorOS/OriginOS);
 * 4. Process Watchdog supervising `nativeLibraryDir/libmingyue.so` on `127.0.0.1:8787`.
 */
public class MingyueKeepAliveService extends Service {
    private static final String TAG = "MingyueKeepAlive";
    private static final String CHANNEL_ID = "mingyue_hub_keepalive";
    private static final int NOTIF_ID = 8787;

    public static final String PREFS_NAME = "mingyue_keepalive_prefs";
    public static final String KEY_WAKE_LOCK = "wake_lock";
    public static final String KEY_WIFI_LOCK = "wifi_lock";
    public static final String KEY_SILENT_AUDIO = "silent_audio";
    public static final String KEY_BOOT_AUTO = "boot_auto";

    public static final String ACTION_REFRESH_LOCKS = "top.whaletown.mingyue.REFRESH_LOCKS";
    public static final String ACTION_RESTART_ENGINE = "top.whaletown.mingyue.RESTART_ENGINE";
    public static final String ACTION_STOP_ALL = "top.whaletown.mingyue.STOP_ALL";

    private static volatile boolean sEngineRunning = false;
    private static volatile boolean sStopping = false;

    private PowerManager.WakeLock mWakeLock;
    private WifiManager.WifiLock mWifiLock;
    private AudioTrack mSilentTrack;
    private Thread mAudioThread;
    private Thread mWatchdogThread;
    private volatile Process mEngineProcess;

    public static boolean isEngineRunning() {
        return sEngineRunning;
    }

    @Override
    public void onCreate() {
        super.onCreate();
        sStopping = false;
        ensureNotificationChannel();
        startForegroundCompat(buildNotification("正在启动内置 Rust 引擎 (127.0.0.1:8787)…"));
        applyKeepAliveLocks();
        startEngineWatchdog();
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent != null && intent.getAction() != null) {
            String act = intent.getAction();
            if (ACTION_STOP_ALL.equals(act)) {
                stopEverything();
                return START_NOT_STICKY;
            } else if (ACTION_RESTART_ENGINE.equals(act)) {
                killEngineProcess();
            } else if (ACTION_REFRESH_LOCKS.equals(act)) {
                applyKeepAliveLocks();
            }
        }
        updateNotification(sEngineRunning
                ? "Rust 中枢运行中 · 127.0.0.1:8787 · 后台保活已激活"
                : "正在拉起内置 Rust 引擎…");
        return START_STICKY;
    }

    @Override
    public void onTaskRemoved(Intent rootIntent) {
        if (!sStopping) {
            Intent restart = new Intent(getApplicationContext(), MingyueKeepAliveService.class);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                getApplicationContext().startForegroundService(restart);
            } else {
                getApplicationContext().startService(restart);
            }
        }
        super.onTaskRemoved(rootIntent);
    }

    @Override
    public void onDestroy() {
        sStopping = true;
        killEngineProcess();
        releaseAllLocks();
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    private void startForegroundCompat(Notification notif) {
        if (Build.VERSION.SDK_INT >= 34) {
            startForeground(NOTIF_ID, notif, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE);
        } else {
            startForeground(NOTIF_ID, notif);
        }
    }

    private void ensureNotificationChannel() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
            if (nm == null) return;
            NotificationChannel ch = new NotificationChannel(
                    CHANNEL_ID,
                    "溟月中枢后台驻守服务",
                    NotificationManager.IMPORTANCE_LOW
            );
            ch.setDescription("维持鲸鲸小镇智能体中枢在息屏与后台状态持续运行");
            ch.setShowBadge(false);
            nm.createNotificationChannel(ch);
        }
    }

    private Notification buildNotification(String statusText) {
        Intent openIntent = new Intent(this, MainActivity.class);
        openIntent.setFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_CLEAR_TOP);
        int piFlags = PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE;
        PendingIntent openPi = PendingIntent.getActivity(this, 1, openIntent, piFlags);

        Intent restartIntent = new Intent(this, MingyueKeepAliveService.class).setAction(ACTION_RESTART_ENGINE);
        PendingIntent restartPi = PendingIntent.getService(this, 2, restartIntent, piFlags);

        Intent stopIntent = new Intent(this, MingyueKeepAliveService.class).setAction(ACTION_STOP_ALL);
        PendingIntent stopPi = PendingIntent.getService(this, 3, stopIntent, piFlags);

        Notification.Builder b = Build.VERSION.SDK_INT >= Build.VERSION_CODES.O
                ? new Notification.Builder(this, CHANNEL_ID)
                : new Notification.Builder(this);

        b.setSmallIcon(android.R.drawable.ic_dialog_info)
                .setContentTitle("溟月中枢 · 鲸鲸小镇指挥台")
                .setContentText(statusText)
                .setContentIntent(openPi)
                .setOngoing(true)
                .addAction(new Notification.Action.Builder(null, "打开看板", openPi).build())
                .addAction(new Notification.Action.Builder(null, "重启引擎", restartPi).build())
                .addAction(new Notification.Action.Builder(null, "退出服务", stopPi).build());

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            b.setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE);
        }
        return b.build();
    }

    private void updateNotification(String text) {
        NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm != null) {
            nm.notify(NOTIF_ID, buildNotification(text));
        }
    }

    private synchronized void applyKeepAliveLocks() {
        SharedPreferences prefs = getSharedPreferences(PREFS_NAME, MODE_PRIVATE);
        boolean wantWake = prefs.getBoolean(KEY_WAKE_LOCK, true);
        boolean wantWifi = prefs.getBoolean(KEY_WIFI_LOCK, true);
        boolean wantAudio = prefs.getBoolean(KEY_SILENT_AUDIO, false);

        // 1. CPU WakeLock
        if (wantWake) {
            if (mWakeLock == null) {
                PowerManager pm = (PowerManager) getSystemService(Context.POWER_SERVICE);
                if (pm != null) {
                    mWakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "mingyue:EngineWakeLock");
                    mWakeLock.setReferenceCounted(false);
                }
            }
            if (mWakeLock != null && !mWakeLock.isHeld()) {
                mWakeLock.acquire();
            }
        } else if (mWakeLock != null && mWakeLock.isHeld()) {
            mWakeLock.release();
        }

        // 2. Wi-Fi High-Perf / Low-Latency Lock
        if (wantWifi) {
            if (mWifiLock == null) {
                WifiManager wm = (WifiManager) getApplicationContext().getSystemService(Context.WIFI_SERVICE);
                if (wm != null) {
                    int mode = Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q
                            ? WifiManager.WIFI_MODE_FULL_LOW_LATENCY
                            : WifiManager.WIFI_MODE_FULL_HIGH_PERF;
                    mWifiLock = wm.createWifiLock(mode, "mingyue:WifiKeepAlive");
                    mWifiLock.setReferenceCounted(false);
                }
            }
            if (mWifiLock != null && !mWifiLock.isHeld()) {
                mWifiLock.acquire();
            }
        } else if (mWifiLock != null && mWifiLock.isHeld()) {
            mWifiLock.release();
        }

        // 3. Optional Zero-Amplitude Silent Audio Loop (OEM Anti-Freeze)
        if (wantAudio) {
            startSilentAudioLoop();
        } else {
            stopSilentAudioLoop();
        }
    }

    private synchronized void startSilentAudioLoop() {
        if (mAudioThread != null && mAudioThread.isAlive()) return;
        mAudioThread = new Thread(() -> {
            try {
                int sampleRate = 8000;
                int minBuf = AudioTrack.getMinBufferSize(
                        sampleRate,
                        AudioFormat.CHANNEL_OUT_MONO,
                        AudioFormat.ENCODING_PCM_16BIT
                );
                int bufSize = Math.max(minBuf, 2048);
                AudioTrack track = new AudioTrack.Builder()
                        .setAudioAttributes(new AudioAttributes.Builder()
                                .setUsage(AudioAttributes.USAGE_MEDIA)
                                .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                                .build())
                        .setAudioFormat(new AudioFormat.Builder()
                                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                                .setSampleRate(sampleRate)
                                .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                                .build())
                        .setBufferSizeInBytes(bufSize)
                        .setTransferMode(AudioTrack.MODE_STREAM)
                        .build();
                track.setVolume(0.0f);
                track.play();
                mSilentTrack = track;
                byte[] zeroPcm = new byte[bufSize];
                while (!sStopping && getSharedPreferences(PREFS_NAME, MODE_PRIVATE).getBoolean(KEY_SILENT_AUDIO, false)) {
                    track.write(zeroPcm, 0, zeroPcm.length);
                }
            } catch (Throwable t) {
                Log.w(TAG, "Silent audio loop stopped: " + t.getMessage());
            } finally {
                stopSilentAudioLoop();
            }
        }, "mingyue-silent-keepalive");
        mAudioThread.setDaemon(true);
        mAudioThread.start();
    }

    private synchronized void stopSilentAudioLoop() {
        if (mSilentTrack != null) {
            try {
                mSilentTrack.stop();
            } catch (Throwable ignored) {}
            try {
                mSilentTrack.release();
            } catch (Throwable ignored) {}
            mSilentTrack = null;
        }
    }

    private synchronized void releaseAllLocks() {
        stopSilentAudioLoop();
        if (mWakeLock != null && mWakeLock.isHeld()) {
            try { mWakeLock.release(); } catch (Throwable ignored) {}
        }
        if (mWifiLock != null && mWifiLock.isHeld()) {
            try { mWifiLock.release(); } catch (Throwable ignored) {}
        }
    }

    private void startEngineWatchdog() {
        if (mWatchdogThread != null && mWatchdogThread.isAlive()) return;
        mWatchdogThread = new Thread(() -> {
            File baseFiles = getFilesDir();
            File hubDir = new File(baseFiles, "hub");
            //noinspection ResultOfMethodCallIgnored
            hubDir.mkdirs();
            File logFile = new File(hubDir, "engine.log");
            String binPath = getApplicationInfo().nativeLibraryDir + "/libmingyue.so";

            while (!sStopping) {
                File binFile = new File(binPath);
                if (!binFile.exists()) {
                    sEngineRunning = false;
                    updateNotification("未找到内置 libmingyue.so 引擎二进制");
                    sleepQuietly(5000);
                    continue;
                }
                //noinspection ResultOfMethodCallIgnored
                binFile.setExecutable(true, false);

                try {
                    ProcessBuilder pb = new ProcessBuilder(
                            binPath,
                            "serve",
                            "--host", "127.0.0.1",
                            "--port", "8787",
                            "--no-browser",
                            "--repo-root", hubDir.getAbsolutePath(),
                            "--data-dir", hubDir.getAbsolutePath()
                    );
                    pb.directory(hubDir);
                    pb.redirectErrorStream(true);
                    Map<String, String> env = pb.environment();
                    env.put("HOME", baseFiles.getAbsolutePath());
                    env.put("MINGYUE_DATA_DIR", hubDir.getAbsolutePath());
                    env.put("RUST_BACKTRACE", "1");

                    Process proc = pb.start();
                    mEngineProcess = proc;
                    sEngineRunning = true;
                    updateNotification("Rust 中枢运行中 · 127.0.0.1:8787 · 保活已就绪");

                    try (BufferedReader reader = new BufferedReader(new InputStreamReader(proc.getInputStream()));
                         FileWriter fw = new FileWriter(logFile, false)) {
                        String line;
                        while ((line = reader.readLine()) != null) {
                            fw.write(line);
                            fw.write('\n');
                            fw.flush();
                        }
                    } catch (Throwable ignored) {}

                    int code = proc.waitFor();
                    Log.i(TAG, "libmingyue.so exited with code " + code);
                } catch (Throwable t) {
                    Log.e(TAG, "Failed to run libmingyue.so", t);
                } finally {
                    sEngineRunning = false;
                    mEngineProcess = null;
                }

                if (!sStopping) {
                    updateNotification("引擎正在自动重连恢复…");
                    sleepQuietly(1500);
                }
            }
        }, "mingyue-engine-watchdog");
        mWatchdogThread.start();
    }

    private void killEngineProcess() {
        Process p = mEngineProcess;
        if (p != null) {
            try {
                p.destroy();
            } catch (Throwable ignored) {}
        }
    }

    private void stopEverything() {
        sStopping = true;
        killEngineProcess();
        releaseAllLocks();
        stopForeground(true);
        stopSelf();
    }

    private static void sleepQuietly(long ms) {
        try {
            Thread.sleep(ms);
        } catch (InterruptedException ignored) {}
    }
}
