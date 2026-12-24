package com.nitro4csr.motioncsr;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.ServiceInfo;
import android.graphics.Color;
import android.os.Build;
import android.os.IBinder;
import android.os.PowerManager;

import java.io.File;
import java.io.IOException;

/**
 * Runs the web launcher (the PC's motion-csr, headless) on 127.0.0.1 (its port setting, default
 * {@link Native#DEFAULT_PORT}) as a
 * foreground service, so other apps on the phone can call its HTTP API while this app is in the
 * background.  A partial wake lock keeps the CPU running during optimizations.
 */
public class ServerService extends Service {
    static final String STOP = "com.nitro4csr.motioncsr.STOP";
    private static volatile Process process;
    private PowerManager.WakeLock lock;

    static boolean running() {
        Process p = process;
        return p != null && p.isAlive();
    }

    /** Ends the launcher process and starts a new one (the service keeps running). */
    static void restart(android.content.Context c) {
        Process p = process;
        process = null;
        if (p != null) {
            p.destroy();
            try {
                p.waitFor();
            } catch (InterruptedException ignored) {
            }
        }
        c.startForegroundService(new Intent(c, ServerService.class));
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent != null && STOP.equals(intent.getAction())) {
            stopSelf();
            return START_NOT_STICKY;
        }
        Notification n = notification(this);
        if (Build.VERSION.SDK_INT >= 34) {
            startForeground(1, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE);
        } else {
            startForeground(1, n);
        }
        if (lock == null) {
            lock = getSystemService(PowerManager.class)
                    .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "motioncsr:server");
            lock.acquire();
        }
        if (!running()) {
            try {
                start();
            } catch (IOException e) {
                try {
                    Native.writeFile(new File(Native.work(this), "launcher.log"), "start failed: " + e + "\n");
                } catch (IOException ignored) {
                }
                stopSelf();
            }
        }
        return START_STICKY;
    }

    /**
     * The server notification (2026-11-19): one icon, the white logo (Android tints it, with the
     * accent colour of the web UI theme where the system uses it; {@link Icons}).  HyperOS shows the
     * manifest's launcher icon there instead: the neutral white logo on a dark tile (gen_icons.py).
     */
    static Notification notification(Context c) {
        NotificationManager nm = c.getSystemService(NotificationManager.class);
        nm.createNotificationChannel(
                new NotificationChannel("server", "Motion CSR server", NotificationManager.IMPORTANCE_LOW));
        PendingIntent open = PendingIntent.getActivity(
                c, 0, new Intent(c, MainActivity.class), PendingIntent.FLAG_IMMUTABLE);
        PendingIntent stop = PendingIntent.getService(
                c, 1, new Intent(c, ServerService.class).setAction(STOP), PendingIntent.FLAG_IMMUTABLE);
        SharedPreferences p = c.getSharedPreferences("icons", Context.MODE_PRIVATE);
        int tile = color(p.getString("tile", null), 0xFFF5A524);
        return new Notification.Builder(c, "server")
                .setContentTitle("Motion CSR")
                .setContentText("Web UI and API on this phone (127.0.0.1)")
                .setSmallIcon(notificationIcon(c))
                .setColor(tile)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .setContentIntent(open)
                .addAction(new Notification.Action.Builder(null, "Stop", stop).build())
                .build();
    }

    /** A new theme in the web UI: the running server's notification in its colours. */
    static void refresh(Context c) {
        if (!running()) return;
        try {
            c.getSystemService(NotificationManager.class).notify(1, notification(c));
        } catch (Exception ignored) {
        }
    }

    private static int color(String css, int fallback) {
        int[] v = Icons.rgb(css);
        return v == null ? fallback : Color.rgb(v[0], v[1], v[2]);
    }

    /** res/drawable/ic_stat_motion (looked up by name: the app is built without an R class). */
    private static int notificationIcon(Context c) {
        int id = c.getResources().getIdentifier("ic_stat_motion", "drawable", c.getPackageName());
        return id != 0 ? id : android.R.drawable.stat_sys_upload_done;
    }

    private void start() throws IOException {
        File work = Native.work(this);
        ProcessBuilder pb = new ProcessBuilder(
                Native.launcher(this).getPath(),
                "--headless", "--no-browser",
                "--workdir", work.getPath(),
                "--state-dir", Native.state(this).getPath(),
                "--optimizer", Native.optimizer(this).getPath());
        pb.directory(work);
        pb.environment().put("HOME", work.getPath());
        pb.environment().put("TMPDIR", getCacheDir().getPath());
        pb.redirectErrorStream(true);
        pb.redirectOutput(new File(work, "launcher.log"));
        process = pb.start();
    }

    @Override
    public void onDestroy() {
        Process p = process;
        process = null;
        if (p != null) {
            p.destroy();
            try {
                p.waitFor();
            } catch (InterruptedException ignored) {
            }
        }
        if (lock != null && lock.isHeld()) lock.release();
        lock = null;
        super.onDestroy();
    }
}
