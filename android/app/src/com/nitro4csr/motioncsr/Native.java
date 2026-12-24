package com.nitro4csr.motioncsr;

import android.content.Context;
import android.os.Environment;

import java.io.BufferedReader;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/**
 * Paths of the native programs and the data.  The APK carries no game data (2026-12-20): the
 * launcher downloads it on the first start, as on a PC, and keeps it up to date.
 */
final class Native {
    /** The launcher's default port (as on Windows and Linux); its settings may name another. */
    static final int DEFAULT_PORT = 4444;

    private Native() {}

    /** The web launcher (motion-csr, packed as a native library so Android extracts it). */
    static File launcher(Context c) {
        return new File(c.getApplicationInfo().nativeLibraryDir, "libmotioncsr.so");
    }

    /** The optimizer (csr2-optimize). */
    static File optimizer(Context c) {
        return new File(c.getApplicationInfo().nativeLibraryDir, "liboptimize.so");
    }

    /**
     * The launcher's working folder (app storage): the game data the launcher downloaded (data/),
     * the launcher log and the benchmark files.
     */
    static File work(Context c) {
        return new File(c.getFilesDir(), "work");
    }

    /**
     * The user's state (launcher --state-dir): launcher and web UI settings, theme, history and the
     * result cache, in Android/media/com.nitro4csr.motioncsr/ where an app update leaves them
     * alone (2026-11-24).  App storage when shared storage is not mounted.
     */
    @SuppressWarnings("deprecation")
    static File state(Context c) {
        File[] media = c.getExternalMediaDirs();
        for (File m : media) {
            if (m != null && Environment.MEDIA_MOUNTED.equals(Environment.getExternalStorageState(m))) {
                return m;
            }
        }
        return new File(work(c), "state");
    }

    static File data(Context c) {
        return new File(work(c), "data");
    }

    interface Log {
        void say(String line);
    }

    /**
     * Creates the folders and copies the benchmark files of a development build (a release APK has
     * none).  Game data installed by an older APK stays: the launcher updates it.
     */
    static void prepare(Context c, Log log) throws IOException {
        File work = work(c);
        if (!work.isDirectory() && !work.mkdirs()) throw new IOException("cannot create " + work);
        // the bookkeeping of the bundled data of older APKs
        new File(work, "data_version.txt").delete();
        File state = state(c);
        if (!state.isDirectory() && !state.mkdirs()) throw new IOException("cannot create " + state);
        // the gallery and media apps leave the folder alone
        File nomedia = new File(state, ".nomedia");
        if (!nomedia.exists()) writeFile(nomedia, "");
        for (String name : new String[] {"bench_requests.jsonl", "bench_reference_pc.jsonl"}) {
            InputStream in;
            try {
                in = c.getAssets().open(name);
            } catch (IOException missing) {
                continue;
            }
            try (InputStream src = in; OutputStream out = new FileOutputStream(new File(work, name))) {
                copy(src, out);
            }
        }
    }

    /** The port the launcher serves on: its last "http://127.0.0.1:N/" log line, else the default. */
    static int serverPort(Context c) {
        File log = new File(work(c), "launcher.log");
        int port = DEFAULT_PORT;
        if (log.exists()) {
            try {
                Matcher m = Pattern.compile("http://127\\.0\\.0\\.1:(\\d+)/").matcher(readFile(log));
                while (m.find()) port = Integer.parseInt(m.group(1));
            } catch (Exception ignored) {
            }
        }
        return port;
    }

    static void deleteTree(File f) {
        File[] kids = f.listFiles();
        if (kids != null) for (File k : kids) deleteTree(k);
        f.delete();
    }

    static void copy(InputStream in, OutputStream out) throws IOException {
        byte[] buf = new byte[1 << 16];
        int n;
        while ((n = in.read(buf)) > 0) out.write(buf, 0, n);
    }

    static String readAsset(Context c, String name) throws IOException {
        try (InputStream in = c.getAssets().open(name)) {
            return readAll(in);
        }
    }

    static String readFile(File f) throws IOException {
        try (InputStream in = new FileInputStream(f)) {
            return readAll(in);
        }
    }

    static String readAll(InputStream in) throws IOException {
        StringBuilder sb = new StringBuilder();
        try (BufferedReader r = new BufferedReader(new InputStreamReader(in, StandardCharsets.UTF_8))) {
            String line;
            while ((line = r.readLine()) != null) sb.append(line).append('\n');
        }
        return sb.toString();
    }

    static void writeFile(File f, String text) throws IOException {
        try (OutputStream out = new FileOutputStream(f)) {
            out.write(text.getBytes(StandardCharsets.UTF_8));
        }
    }

    /** The last lines of a text file (for errors shown in the app). */
    static String tail(File f, int lines) {
        try {
            String[] all = readFile(f).split("\n");
            StringBuilder sb = new StringBuilder();
            for (int i = Math.max(0, all.length - lines); i < all.length; i++) sb.append(all[i]).append('\n');
            return sb.toString();
        } catch (IOException e) {
            return "";
        }
    }
}
