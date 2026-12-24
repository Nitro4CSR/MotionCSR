package com.nitro4csr.motioncsr;

import android.app.Activity;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageInstaller;
import android.net.Uri;
import android.os.Build;
import android.provider.Settings;
import android.widget.Toast;

import org.json.JSONObject;

import java.io.File;
import java.io.FileInputStream;
import java.io.InputStream;
import java.io.OutputStream;

/**
 * Installing an update (2026-12-20).  The launcher downloads a newer release of the update channel
 * and checks it against the release's SHA256SUMS.txt (motion_csr/self_update.rs): the APK of this
 * device's ABI (MotionCSR-android-arm64.apk or -x86_64.apk) waits in update/&lt;version&gt;/ of the
 * state folder, with update/ready.json.  It is
 * handed to Android's installer when Update is tapped in the web UI (window.MotionCSRApp
 * .installUpdate) and at the next start of the app.  Android asks once whether Motion CSR may
 * install apps and then shows its update confirmation; from Android 12 on, once Motion CSR has
 * installed itself, later updates may install without the confirmation.  The update replaces the
 * app and keeps its data; Android closes the app for it.
 */
final class Updater {
    private Updater() {
    }

    /** Asked for the permission to install apps: install when the screen comes back. */
    static volatile boolean afterPermission;

    /** The downloaded APK when it is another version than this app; else null. */
    static File waiting(Context c) {
        File dir = new File(Native.state(c), "update");
        File ready = new File(dir, "ready.json");
        if (!ready.isFile()) return null;
        try {
            String v = new JSONObject(Native.readFile(ready)).getString("version");
            String mine = c.getPackageManager().getPackageInfo(c.getPackageName(), 0).versionName;
            if (v.equals(mine)) return null;
            File[] apks = new File(dir, v).listFiles((d, n) -> n.endsWith(".apk"));
            return apks != null && apks.length == 1 ? apks[0] : null;
        } catch (Exception e) {
            return null;
        }
    }

    /** Hands the waiting APK to Android's installer (UI thread). */
    static void install(Activity a) {
        File apk = waiting(a);
        if (apk == null) {
            Toast.makeText(a, "No update has been downloaded yet.", Toast.LENGTH_LONG).show();
            return;
        }
        if (!a.getPackageManager().canRequestPackageInstalls()) {
            // Android asks once whether Motion CSR may install apps (Settings); onResume goes on
            afterPermission = true;
            Toast.makeText(a, "Allow Motion CSR to install its updates, then go back.", Toast.LENGTH_LONG).show();
            a.startActivity(new Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                    Uri.parse("package:" + a.getPackageName())));
            return;
        }
        Context app = a.getApplicationContext();
        new Thread(() -> {
            try {
                PackageInstaller pi = app.getPackageManager().getPackageInstaller();
                PackageInstaller.SessionParams p =
                        new PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL);
                p.setAppPackageName(app.getPackageName());
                if (Build.VERSION.SDK_INT >= 31) {
                    p.setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED);
                }
                int id = pi.createSession(p);
                try (PackageInstaller.Session s = pi.openSession(id)) {
                    try (InputStream in = new FileInputStream(apk);
                         OutputStream out = s.openWrite("base.apk", 0, apk.length())) {
                        Native.copy(in, out);
                        s.fsync(out);
                    }
                    Intent done = new Intent(app, Done.class);
                    // FLAG_MUTABLE (Android 12+): the installer adds the result to the intent
                    int flags = PendingIntent.FLAG_UPDATE_CURRENT | (Build.VERSION.SDK_INT >= 31 ? 0x02000000 : 0);
                    s.commit(PendingIntent.getBroadcast(app, id, done, flags).getIntentSender());
                }
            } catch (Exception e) {
                a.runOnUiThread(() -> Toast.makeText(a, "Update not installed: " + e.getMessage(),
                        Toast.LENGTH_LONG).show());
            }
        }).start();
    }

    /** The installer's answer: its confirmation screen, or why it failed. */
    public static final class Done extends BroadcastReceiver {
        @Override
        @SuppressWarnings("deprecation")
        public void onReceive(Context c, Intent i) {
            int status = i.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE);
            if (status == PackageInstaller.STATUS_PENDING_USER_ACTION) {
                Intent confirm = i.getParcelableExtra(Intent.EXTRA_INTENT);
                if (confirm != null) {
                    confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                    c.startActivity(confirm);
                }
            } else if (status != PackageInstaller.STATUS_SUCCESS) {
                String why = i.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE);
                Toast.makeText(c, "Update not installed" + (why != null ? ": " + why : "."),
                        Toast.LENGTH_LONG).show();
            }
        }
    }
}
