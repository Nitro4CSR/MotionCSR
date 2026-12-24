package com.nitro4csr.motioncsr;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.Intent;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.text.InputType;
import android.util.TypedValue;
import android.view.WindowManager;
import android.widget.Button;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.TextView;
import android.webkit.JavascriptInterface;
import android.webkit.WebResourceRequest;
import android.webkit.WebView;
import android.webkit.WebViewClient;

import java.io.File;
import java.net.HttpURLConnection;
import java.net.InetAddress;
import java.net.NetworkInterface;
import java.net.URL;
import java.util.Collections;

/**
 * The app's screen: the launcher's web UI alone, full screen (everything is controlled from it).
 * Links to other sites open in the browser; the launcher's own addresses stay in the app (in
 * the Network setting the web UI moves to the phone's network address).  The page reports its theme colours through
 * window.MotionCSRApp, and the launcher icon follows them ({@link Icons}).  Started with the extra
 * "bench" = true (android_test.bat over adb) it also runs the benchmark once the server is up.
 * Without a CSR2 Player ID in the settings it first asks for one (2026-12-18, {@link PlayerId}):
 * a dialog that cannot be skipped and closes only once the game metadata has been downloaded
 * with the ID.  An update the launcher downloaded is offered at the start and installed from the
 * web UI's Update button (2026-12-20, {@link Updater}).
 */
public class MainActivity extends Activity {
    private final Handler ui = new Handler(Looper.getMainLooper());
    private WebView web;
    private volatile boolean busy;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        // optimizations run while the app is open: no screen timeout meanwhile
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        web = new WebView(this);
        web.getSettings().setJavaScriptEnabled(true);
        web.getSettings().setDomStorageEnabled(true);
        web.setWebViewClient(new WebViewClient() {
            @Override
            public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                Uri u = request.getUrl();
                if (ownHost(u.getHost())) return false;
                try {
                    startActivity(new Intent(Intent.ACTION_VIEW, u));
                } catch (Exception ignored) {
                }
                return true;
            }
        });
        web.addJavascriptInterface(new Bridge(), "MotionCSRApp");
        setContentView(web);
        page("Motion CSR", "Starting…");
        if (Build.VERSION.SDK_INT >= 33) {
            requestPermissions(new String[] {"android.permission.POST_NOTIFICATIONS"}, 1);
        }
        // only on a fresh start: a light/dark switch recreates the screen with the same intent
        boolean bench = state == null && getIntent().getBooleanExtra("bench", false);
        boolean fresh = state == null;
        background(() -> {
            try {
                Native.prepare(this, line -> page("Motion CSR", line));
            } catch (Exception e) {
                page("Motion CSR could not start", e.toString());
                return;
            }
            // the Player ID before anything else: the dialog closes only for an ID that downloaded
            // the game metadata (a recreated screen asks again; this thread then ends)
            if (!PlayerId.isSet(this)) {
                page("Motion CSR", "Waiting for your CSR2 Player ID…");
                ui.post(this::askPlayerId);
                while (!PlayerId.isSet(this)) {
                    if (isDestroyed()) return;
                    sleep(300);
                }
                // a launcher still running from before reads its settings again
                if (ServerService.running()) ServerService.restart(this);
            }
            // an update downloaded during an earlier run: installed at this start (Android asks)
            if (fresh && Updater.waiting(this) != null) ui.post(() -> Updater.install(this));
            // the server first: its foreground service holds the wake lock during the benchmark
            startServer();
            if (bench) runBenchmark();
        });
    }

    /**
     * The first-start question for the CSR2 Player ID: no way past it (no cancel button, not
     * closed by Back or a tap outside) but an ID with which the game metadata downloads.
     */
    private void askPlayerId() {
        if (isFinishing() || isDestroyed()) return;
        int pad = (int) TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, 20, getResources().getDisplayMetrics());
        LinearLayout box = new LinearLayout(this);
        box.setOrientation(LinearLayout.VERTICAL);
        box.setPadding(pad, pad / 2, pad, 0);
        TextView why = new TextView(this);
        why.setText("Motion CSR downloads the game's metadata, and the game's metadata service needs "
                + "your CSR2 Player ID (ZID). You find it in CSR2's settings.\n\nIt is checked once by "
                + "downloading the metadata and stays on this phone.");
        EditText field = new EditText(this);
        field.setInputType(InputType.TYPE_CLASS_NUMBER);
        field.setSingleLine(true);
        field.setHint("Player ID");
        TextView status = new TextView(this);
        status.setPadding(0, pad / 2, 0, 0);
        box.addView(why);
        box.addView(field);
        box.addView(status);
        AlertDialog d = new AlertDialog.Builder(this)
                .setTitle("Your CSR2 Player ID")
                .setView(box)
                .setPositiveButton("Check", null)
                .setCancelable(false)
                .create();
        d.setCanceledOnTouchOutside(false);
        d.setOnShowListener(x -> {
            Button check = d.getButton(AlertDialog.BUTTON_POSITIVE);
            // the button checks; the dialog stays open until an ID passed
            check.setOnClickListener(v -> {
                String id;
                try {
                    id = PlayerId.normalize(field.getText().toString());
                } catch (IllegalArgumentException e) {
                    status.setText(e.getMessage());
                    return;
                }
                if (id.isEmpty()) {
                    status.setText("Enter your Player ID.");
                    return;
                }
                check.setEnabled(false);
                field.setEnabled(false);
                status.setText("Downloading the game metadata to check it…");
                background(() -> {
                    String error = null;
                    try {
                        PlayerId.verify(MainActivity.this, id);
                        PlayerId.save(MainActivity.this, id);
                    } catch (Exception e) {
                        error = e.getMessage() != null ? e.getMessage() : e.toString();
                    }
                    String failed = error;
                    ui.post(() -> {
                        if (failed == null) {
                            d.dismiss();
                            return;
                        }
                        status.setText("Not saved: " + failed);
                        check.setEnabled(true);
                        field.setEnabled(true);
                    });
                });
            });
        });
        d.getWindow().setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_STATE_VISIBLE);
        d.show();
        field.requestFocus();
    }

    /** window.MotionCSRApp in the web UI. */
    private final class Bridge {
        @JavascriptInterface
        public void setTheme(String tile, String ink) {
            Icons.choose(MainActivity.this, tile, ink);
            ServerService.refresh(MainActivity.this);
        }

        /** The web UI's Update button: install the downloaded update. */
        @JavascriptInterface
        public void installUpdate() {
            ui.post(() -> Updater.install(MainActivity.this));
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        // back from the permission to install apps
        if (Updater.afterPermission) {
            Updater.afterPermission = false;
            if (getPackageManager().canRequestPackageInstalls()) Updater.install(this);
        }
    }

    @Override
    protected void onStop() {
        super.onStop();
        // the launcher icon changes while the app is in the background
        Icons.apply(this);
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        if (intent.getBooleanExtra("bench", false) && !busy) background(this::runBenchmark);
    }

    /**
     * Back (button or gesture) leaves the app like Home: the screen goes to the background, the
     * server keeps running, and the web UI is as it was when the app is opened again.  The web
     * UI is one page, so there is nothing to go back to inside it (2026-11-24).
     */
    @Override
    @SuppressWarnings("deprecation")
    public void onBackPressed() {
        moveTaskToBack(true);
    }

    /** This phone: loopback, or an address of one of its network interfaces (Wi-Fi, hotspot…). */
    private static boolean ownHost(String host) {
        if (host == null) return false;
        String h = host.replace("[", "").replace("]", "");
        if (h.equals("127.0.0.1") || h.equalsIgnoreCase("localhost") || h.equals("::1")) return true;
        try {
            for (NetworkInterface ni : Collections.list(NetworkInterface.getNetworkInterfaces())) {
                for (InetAddress a : Collections.list(ni.getInetAddresses())) {
                    String s = a.getHostAddress();
                    int zone = s.indexOf('%');
                    if (zone >= 0) s = s.substring(0, zone);
                    if (h.equalsIgnoreCase(s)) return true;
                }
            }
        } catch (Exception ignored) {
        }
        return false;
    }

    private void background(Runnable r) {
        new Thread(r, "motioncsr").start();
    }

    /** A plain status page (before the server answers, or when it cannot start). */
    private void page(String title, String text) {
        String html = "<!doctype html><meta name=viewport content='width=device-width'>"
                + "<meta name=color-scheme content='light dark'>"
                + "<body style='font-family:system-ui,sans-serif;padding:24px'><h3>" + esc(title) + "</h3><pre "
                + "style='white-space:pre-wrap;font-size:13px'>" + esc(text) + "</pre></body>";
        ui.post(() -> web.loadDataWithBaseURL(null, html, "text/html", "utf-8", null));
    }

    private static String esc(String s) {
        return s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;");
    }

    /**
     * Starts the service and shows the web UI once the server answers on its port.  While the
     * launcher downloads or checks the game data (the first start takes a few minutes) its log lines
     * are shown and there is no time limit; it is not restarted then.  Otherwise a launcher that runs
     * without answering (its server stopped from the web UI) is restarted once after 10 s, and the
     * app gives up after 60 s.
     */
    private void startServer() {
        startForegroundService(new Intent(this, ServerService.class));
        File log = new File(Native.work(this), "launcher.log");
        boolean restarted = false;
        boolean setupSeen = false;
        String shown = null;
        for (int waited = 0; waited < 120; ) {
            String base = "http://127.0.0.1:" + Native.serverPort(this) + "/";
            if (answers(base + "api/status")) {
                ui.post(() -> web.loadUrl(base));
                return;
            }
            String text = log.exists() ? Native.tail(log, 400) : "";
            boolean setup = (text.contains("first-time setup") || text.contains("checking for new game data"))
                    && !text.contains("cars loaded");
            if (setup && ServerService.running()) {
                setupSeen = true;
                String now = Native.tail(log, 8);
                if (!now.equals(shown)) {
                    shown = now;
                    page(text.contains("first-time setup") ? "Downloading the game data" : "Checking for new game data",
                            "The first start takes a few minutes; keep the app open.\n\n" + now);
                }
            } else {
                if (setupSeen && !ServerService.running()) break;
                if (waited == 20 && !restarted && ServerService.running()) {
                    restarted = true;
                    ServerService.restart(this);
                }
                waited++;
            }
            sleep(500);
        }
        page(setupSeen ? "The game data could not be set up" : "The server did not start",
                (setupSeen ? "Check the internet connection and open Motion CSR again.\n\n" : "")
                        + Native.tail(log, 20));
    }

    private static boolean answers(String url) {
        try {
            HttpURLConnection c = (HttpURLConnection) new URL(url).openConnection();
            c.setConnectTimeout(1000);
            c.setReadTimeout(2000);
            int code = c.getResponseCode();
            c.disconnect();
            return code == 200;
        } catch (Exception e) {
            return false;
        }
    }

    private static void sleep(long ms) {
        try {
            Thread.sleep(ms);
        } catch (InterruptedException ignored) {
        }
    }

    /** android_test.bat: results in work/ (bench_results.jsonl, bench_compare.txt, bench_done.txt). */
    private void runBenchmark() {
        if (busy) return;
        busy = true;
        try {
            Bench.run(this, line -> {});
        } catch (Exception e) {
            try {
                Native.writeFile(new File(Native.work(this), "bench_compare.txt"), "benchmark failed: " + e + "\n");
                Native.writeFile(new File(Native.work(this), "bench_done.txt"), "done\n");
            } catch (Exception ignored) {
            }
        } finally {
            busy = false;
        }
    }
}
