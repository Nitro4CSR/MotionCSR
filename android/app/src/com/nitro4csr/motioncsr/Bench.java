package com.nitro4csr.motioncsr;

import android.content.Context;

import org.json.JSONException;
import org.json.JSONObject;

import java.io.File;
import java.io.IOException;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;

/**
 * The phone benchmark: the requests of bench_requests.jsonl through the optimizer without the
 * cache (as on the PC), then a bit-for-bit comparison with the PC's results
 * (bench_reference_pc.jsonl).  Writes work/bench_results.jsonl, work/bench_compare.txt and, when
 * finished, work/bench_done.txt (read by android_test.bat over adb).
 */
final class Bench {
    private static final String[] KEYS = {"value", "tune", "launch", "controls", "stages"};

    private Bench() {}

    static String run(Context c, Native.Log log) throws IOException, InterruptedException {
        File work = Native.work(c);
        File done = new File(work, "bench_done.txt");
        done.delete();
        File results = new File(work, "bench_results.jsonl");
        File err = new File(work, "bench_err.log");
        int n = rows(new File(work, "bench_requests.jsonl")).size();
        log.say("benchmark: " + n + " requests running (keep the app open)…");
        ProcessBuilder pb = new ProcessBuilder(
                Native.optimizer(c).getPath(),
                "--out", new File(Native.data(c), "out").getPath(),
                "--meta", new File(Native.data(c), "metadata").getPath(),
                "--no-cache", "--quiet",
                "--batch", new File(work, "bench_requests.jsonl").getPath());
        pb.directory(work);
        pb.environment().put("HOME", work.getPath());
        pb.environment().put("TMPDIR", c.getCacheDir().getPath());
        pb.redirectOutput(results);
        pb.redirectError(err);
        long t0 = System.nanoTime();
        int code = pb.start().waitFor();
        double secs = (System.nanoTime() - t0) / 1e9;
        String report = String.format(Locale.ROOT, "%d requests in %.1f s (exit code %d)\n", n, secs, code)
                + compare(new File(work, "bench_reference_pc.jsonl"), results);
        if (code != 0 && code != 1) report += "\noptimizer errors:\n" + Native.tail(err, 20);
        Native.writeFile(new File(work, "bench_compare.txt"), report);
        Native.writeFile(done, "done\n");
        return report;
    }

    private static List<JSONObject> rows(File f) throws IOException {
        List<JSONObject> out = new ArrayList<>();
        if (!f.exists()) return out;
        for (String line : Native.readFile(f).split("\n")) {
            line = line.trim();
            if (line.startsWith("﻿")) line = line.substring(1);
            if (line.isEmpty()) continue;
            try {
                JSONObject o = new JSONObject(line);
                JSONObject r = o.optJSONObject("result");
                out.add(r != null ? r : o);
            } catch (JSONException e) {
                out.add(new JSONObject());
            }
        }
        return out;
    }

    /** Line by line: identical when value, tune, launch, controls and stages are equal. */
    static String compare(File pcFile, File phoneFile) throws IOException {
        List<JSONObject> pc = rows(pcFile), phone = rows(phoneFile);
        StringBuilder sb = new StringBuilder();
        int same = 0;
        double tPc = 0, tPhone = 0;
        for (int i = 0; i < Math.min(pc.size(), phone.size()); i++) {
            JSONObject a = pc.get(i), b = phone.get(i);
            StringBuilder diff = new StringBuilder();
            for (String k : KEYS) {
                if (!String.valueOf(a.opt(k)).equals(String.valueOf(b.opt(k)))) {
                    diff.append(diff.length() == 0 ? "" : ", ").append(k);
                }
            }
            if (diff.length() == 0) same++;
            double sa = a.optDouble("sec", 0), sb2 = b.optDouble("sec", 0);
            tPc += sa;
            tPhone += sb2;
            sb.append(String.format(Locale.ROOT, "%2d %-34.34s %-18.18s PC %6.2f s  phone %7.2f s  %s\n",
                    i + 1, a.optString("car"), a.optString("goal"), sa, sb2,
                    diff.length() == 0 ? "identical" : "DIFFERENT: " + diff));
        }
        sb.append(String.format(Locale.ROOT, "\n%d of %d identical (PC %d lines, phone %d lines)\n",
                same, pc.size(), pc.size(), phone.size()));
        if (tPc > 0) {
            sb.append(String.format(Locale.ROOT, "optimizer time: PC %.1f s, phone %.1f s (%.1fx)\n",
                    tPc, tPhone, tPhone / tPc));
        }
        return sb.toString();
    }
}
