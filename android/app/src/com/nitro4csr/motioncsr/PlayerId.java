package com.nitro4csr.motioncsr;

import android.content.Context;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;

/**
 * The user's CSR2 Player ID (ZID, 2026-12-18): the game's metadata service only answers requests
 * that carry one.  The app asks for it at its first start ({@link MainActivity}), and keeps it
 * only once the required game metadata has been downloaded with it, as the PC launcher does
 * (game_assets.rs: normalize_player_id, verify_player_id, fetch_blocks; keep these in step).  The
 * phone has no curl, so the one download happens here.  The ID goes into the launcher's settings
 * (motion_csr.json, assets.player_id, in the state folder); the web UI never shows it.
 */
final class PlayerId {
    private static final String METADATA_URL =
            "https://csr2-production2-metadata.core.nmgx.co.uk/brewster/v5.php";
    private static final String USER_AGENT =
            "Dalvik/2.1.0 (Linux; U; Android 13; SM-G991B Build/TP1A.220624.014)";
    /** The seven blocks the launcher needs (game_assets.rs META_FILES). */
    private static final String[] REQUIRED = {
        "CarFusionProfileData", "CarFusionData", "CarTuningData", "PhysicsMetadata",
        "CarMilestoneData", "CarPricing", "AftermarketConfig",
    };

    private PlayerId() {}

    private static File settings(Context c) {
        return new File(Native.state(c), "motion_csr.json");
    }

    /** Whether the launcher settings hold a Player ID. */
    static boolean isSet(Context c) {
        try {
            File f = settings(c);
            if (!f.exists()) return false;
            JSONObject assets = new JSONObject(Native.readFile(f)).optJSONObject("assets");
            return assets != null && assets.optString("player_id", "").matches("\\d{5,20}");
        } catch (Exception e) {
            return false;
        }
    }

    /**
     * As typed or pasted: spaces and a leading "ZID" / "Player ID" label (with ':', '=' or '#') are
     * dropped; what is left must be 5 to 20 digits.
     */
    static String normalize(String text) {
        String t = text.replaceAll("\\s+", "");
        String lower = t.toLowerCase(Locale.ROOT);
        for (String label : new String[] {"playerid", "player-id", "player_id", "zid"}) {
            if (lower.startsWith(label)) {
                t = t.substring(label.length());
                break;
            }
        }
        t = t.replaceFirst("^[:=#]+", "");
        if (t.isEmpty()) return "";
        if (t.length() < 5 || t.length() > 20 || !t.matches("\\d+")) {
            throw new IllegalArgumentException("A Player ID (ZID) is a number of 5 to 20 digits.");
        }
        return t;
    }

    /**
     * Downloads the required game metadata once with this ID, for the installed metadata release
     * and else its fallback; returns the release that answered, or throws with the reason.
     */
    static String verify(Context c, String id) throws IOException {
        List<String> releases = new ArrayList<>();
        try {
            JSONObject v = new JSONObject(Native.readFile(
                    new File(new File(Native.data(c), "metadata"), "versions.json")));
            for (String k : new String[] {"current", "fallback"}) {
                String r = v.optString(k, "");
                if (!r.isEmpty() && !releases.contains(r)) releases.add(r);
            }
        } catch (Exception ignored) {
        }
        for (String r : new String[] {"6.9.1", "6.8.0"}) {
            if (!releases.contains(r)) releases.add(r);
        }
        String last = "";
        for (String release : releases.subList(0, 2)) {
            try {
                check(id, release);
                return release;
            } catch (IOException e) {
                last = e.getMessage();
            }
        }
        throw new IOException("the game metadata could not be downloaded with this Player ID (" + last + ")");
    }

    private static void check(String id, String release) throws IOException {
        String body = body(id, release, System.currentTimeMillis() / 1000);
        HttpURLConnection conn = (HttpURLConnection) new URL(METADATA_URL).openConnection();
        String text;
        try {
            conn.setConnectTimeout(20000);
            conn.setReadTimeout(60000);
            conn.setRequestMethod("POST");
            conn.setDoOutput(true);
            conn.setRequestProperty("Content-Type", "application/x-www-form-urlencoded");
            conn.setRequestProperty("User-Agent", USER_AGENT);
            try (OutputStream out = conn.getOutputStream()) {
                out.write(body.getBytes(StandardCharsets.UTF_8));
            }
            int code = conn.getResponseCode();
            if (code != 200) throw new IOException(release + ": HTTP " + code);
            try (InputStream in = conn.getInputStream()) {
                ByteArrayOutputStream buf = new ByteArrayOutputStream();
                Native.copy(in, buf);
                text = buf.toString("UTF-8");
            }
        } finally {
            conn.disconnect();
        }
        try {
            JSONObject doc = new JSONObject(text);
            int rc = doc.optInt("responseCode", -1);
            if (rc != 0 && rc != 610) {
                throw new IOException(release + ": metadata service answered " + rc + ": "
                        + doc.optString("responseMessage", ""));
            }
            List<JSONObject> found = new ArrayList<>();
            collect(doc.opt("responseData"), found);
            for (String name : REQUIRED) {
                if (!delivered(found, name)) {
                    throw new IOException(release + ": the metadata service did not return " + name);
                }
            }
        } catch (org.json.JSONException e) {
            throw new IOException(release + ": invalid answer from the metadata service");
        }
    }

    /** The request: the same fields, order and encoding as the launcher's (fetch_blocks). */
    static String body(String id, String release, long clientUtc) {
        StringBuilder blocks = new StringBuilder("[");
        for (int i = 0; i < REQUIRED.length; i++) {
            if (i > 0) blocks.append(',');
            blocks.append("{\"id\":\"").append(REQUIRED[i])
                    .append("\",\"hash\":\"00000000000000000000000000000000\"}");
        }
        blocks.append(']');
        return "protocolVersion=5"
                + "&zid=" + id
                + "&productName=" + quote("csr2")
                + "&productVersion=" + quote(release)
                + "&productPlatform=googleplay"
                + "&clientUtc=" + clientUtc
                + "&utcOffset=+0.00"
                + "&sk=" + "0000000000000000000000000000000000000000"
                + "&lastUniqueId=" + quote("")
                + "&eosEnv="
                + "&segmentsParams={}"
                + "&blockTypes=" + quote(blocks.toString())
                + "&ducs={\"hash\":\"\",\"cohort\":\"\"}"
                + "&a=1";
    }

    /** Every object with a "data" field, at any depth (game_assets.rs collect_blocks). */
    private static void collect(Object node, List<JSONObject> out) {
        if (node instanceof JSONObject) {
            JSONObject o = (JSONObject) node;
            if (o.has("data")) {
                out.add(o);
                return;
            }
            JSONArray names = o.names();
            if (names != null) for (int i = 0; i < names.length(); i++) collect(o.opt(names.optString(i)), out);
        } else if (node instanceof JSONArray) {
            JSONArray a = (JSONArray) node;
            for (int i = 0; i < a.length(); i++) collect(a.opt(i), out);
        }
    }

    /** The block for `name` came with its metadata object. */
    private static boolean delivered(List<JSONObject> blocks, String name) {
        for (JSONObject b : blocks) {
            if (!name.equals(b.optString("id"))) continue;
            Object data = b.opt("data");
            try {
                JSONObject value = data instanceof JSONObject ? (JSONObject) data
                        : data instanceof String && !"null".equals(data) ? new JSONObject((String) data) : null;
                if (value == null) return false;
                return value.has(name) ? value.optJSONObject(name) != null : true;
            } catch (org.json.JSONException e) {
                return false;
            }
        }
        return false;
    }

    /** Percent-encoding as the launcher's quote(): letters, digits and _.-~ stay. */
    private static String quote(String s) {
        StringBuilder o = new StringBuilder();
        for (byte b : s.getBytes(StandardCharsets.UTF_8)) {
            int v = b & 0xFF;
            if ((v >= 'a' && v <= 'z') || (v >= 'A' && v <= 'Z') || (v >= '0' && v <= '9') || "_.-~".indexOf(v) >= 0) {
                o.append((char) v);
            } else {
                o.append(String.format(Locale.ROOT, "%%%02X", v));
            }
        }
        return o.toString();
    }

    /** Into the launcher's settings (the other settings stay as they are). */
    static void save(Context c, String id) throws IOException {
        File f = settings(c);
        try {
            JSONObject j = f.exists() ? new JSONObject(Native.readFile(f)) : new JSONObject();
            JSONObject assets = j.optJSONObject("assets");
            if (assets == null) assets = new JSONObject();
            assets.put("player_id", id);
            j.put("assets", assets);
            File tmp = new File(f.getPath() + ".tmp");
            Native.writeFile(tmp, j.toString(2) + "\n");
            if (!tmp.renameTo(f)) throw new IOException("cannot write " + f);
        } catch (org.json.JSONException e) {
            throw new IOException(f + ": " + e.getMessage());
        }
    }
}
