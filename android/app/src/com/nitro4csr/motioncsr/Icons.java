package com.nitro4csr.motioncsr;

import android.content.ComponentName;
import android.content.Context;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;

import org.json.JSONArray;
import org.json.JSONObject;

import java.util.Locale;

/**
 * The launcher icon in the web UI's theme colours (2026-11-19).  Android cannot recolour an icon,
 * so the app has one launcher entry (activity-alias) per theme colour pair (android/gen_icons.py,
 * assets/icons.json).  The web UI reports its tile and ink colours ({@link #choose}); when the app
 * goes to the background ({@link #apply}) the alias nearest to them is enabled and the others are
 * disabled, so a custom theme gets the closest built-in icon.
 */
final class Icons {
    private static final String PREFS = "icons";

    private Icons() {}

    static void choose(Context c, String tile, String ink) {
        c.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit()
                .putString("tile", tile).putString("ink", ink).apply();
    }

    static void apply(Context c) {
        SharedPreferences p = c.getSharedPreferences(PREFS, Context.MODE_PRIVATE);
        int[] tile = rgb(p.getString("tile", null));
        int[] ink = rgb(p.getString("ink", null));
        if (tile == null) return;
        JSONArray list;
        try {
            list = new JSONArray(Native.readAsset(c, "icons.json"));
        } catch (Exception e) {
            return;
        }
        int best = -1;
        double bestD = Double.MAX_VALUE;
        for (int i = 0; i < list.length(); i++) {
            JSONObject e = list.optJSONObject(i);
            // the neutral entry (installed default, notification icon) is no theme's icon
            if (e == null || e.optBoolean("neutral")) continue;
            int[] t = rgb(e.optString("tile")), k = rgb(e.optString("ink"));
            if (t == null) continue;
            double d = dist(tile, t) + (ink != null && k != null ? 0.25 * dist(ink, k) : 0);
            if (d < bestD) {
                bestD = d;
                best = i;
            }
        }
        if (best < 0) return;
        PackageManager pm = c.getPackageManager();
        // the new entry first, so the launcher never has none
        set(pm, c, list.optJSONObject(best), true);
        for (int i = 0; i < list.length(); i++) {
            if (i != best) set(pm, c, list.optJSONObject(i), false);
        }
    }

    private static void set(PackageManager pm, Context c, JSONObject e, boolean on) {
        if (e == null) return;
        ComponentName cn = new ComponentName(c.getPackageName(), e.optString("alias"));
        int state = pm.getComponentEnabledSetting(cn);
        boolean now = state == PackageManager.COMPONENT_ENABLED_STATE_ENABLED
                || (state == PackageManager.COMPONENT_ENABLED_STATE_DEFAULT && e.optBoolean("default"));
        if (now == on) return;
        try {
            pm.setComponentEnabledSetting(cn,
                    on ? PackageManager.COMPONENT_ENABLED_STATE_ENABLED
                            : PackageManager.COMPONENT_ENABLED_STATE_DISABLED,
                    PackageManager.DONT_KILL_APP);
        } catch (Exception ignored) {
        }
    }

    private static double dist(int[] a, int[] b) {
        double r = a[0] - b[0], g = a[1] - b[1], bl = a[2] - b[2];
        return Math.sqrt(r * r + g * g + bl * bl);
    }

    /** "#rgb", "#rrggbb", "#rrggbbaa" or "rgb(r, g, b)" / "rgba(...)" as {r, g, b}; else null. */
    static int[] rgb(String css) {
        if (css == null) return null;
        String s = css.trim().toLowerCase(Locale.ROOT);
        try {
            if (s.startsWith("#")) {
                String h = s.substring(1);
                if (h.length() == 3 || h.length() == 4) {
                    return new int[] {
                        17 * Integer.parseInt(h.substring(0, 1), 16),
                        17 * Integer.parseInt(h.substring(1, 2), 16),
                        17 * Integer.parseInt(h.substring(2, 3), 16)};
                }
                if (h.length() == 6 || h.length() == 8) {
                    return new int[] {
                        Integer.parseInt(h.substring(0, 2), 16),
                        Integer.parseInt(h.substring(2, 4), 16),
                        Integer.parseInt(h.substring(4, 6), 16)};
                }
                return null;
            }
            if (s.startsWith("rgb")) {
                String[] v = s.substring(s.indexOf('(') + 1, s.indexOf(')')).split("[,\\s/]+");
                return new int[] {
                    (int) Double.parseDouble(v[0]), (int) Double.parseDouble(v[1]), (int) Double.parseDouble(v[2])};
            }
        } catch (RuntimeException e) {
            return null;
        }
        return null;
    }
}
