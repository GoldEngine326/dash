package pl.udash.app;

import android.app.Activity;
import android.app.AlertDialog;
import android.app.ProgressDialog;
import android.content.DialogInterface;
import android.content.Intent;
import android.content.SharedPreferences;
import android.net.Uri;
import android.os.Handler;
import android.os.Looper;
import android.widget.Toast;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;

/**
 * Self-update from GitHub Releases (same scheme as the Tuning Sensor app):
 * reads https://api.github.com/repos/OWNER/REPO/releases/latest, compares the tag (vX.Y)
 * with the installed versionName, downloads the .apk asset and opens the system installer.
 * Works only when the repository is public (the API answers 404 for a private one).
 */
final class Updater {
    static final String OWNER = "GoldEngine326";
    static final String REPO = "dash";
    static final String UA = "uDash-AndroidApp";
    private static final long CHECK_EVERY_MS = 6L * 3600 * 1000;

    private final Activity act;
    private final SharedPreferences prefs;
    private final Handler main = new Handler(Looper.getMainLooper());

    Updater(Activity act, SharedPreferences prefs) {
        this.act = act;
        this.prefs = prefs;
    }

    static String currentVersion(Activity a) {
        try {
            return a.getPackageManager().getPackageInfo(a.getPackageName(), 0).versionName;
        } catch (Exception e) {
            return "0";
        }
    }

    /** Automatic check at start-up: at most every few hours, silent on errors. */
    void checkOnStart() {
        long last = prefs.getLong("upd_last", 0);
        if (System.currentTimeMillis() - last < CHECK_EVERY_MS) return;
        check(false);
    }

    /** manual=true shows "up to date" and errors as toasts. */
    void check(final boolean manual) {
        new Thread(new Runnable() {
            public void run() {
                try {
                    JSONObject rel = new JSONObject(get("https://api.github.com/repos/" + OWNER + "/" + REPO + "/releases/latest"));
                    prefs.edit().putLong("upd_last", System.currentTimeMillis()).apply();
                    final String tag = rel.optString("tag_name", "").trim();
                    final String notes = rel.optString("body", "");
                    String apk = "";
                    JSONArray assets = rel.optJSONArray("assets");
                    if (assets != null) {
                        for (int i = 0; i < assets.length(); i++) {
                            JSONObject a = assets.getJSONObject(i);
                            if (a.optString("name", "").toLowerCase().endsWith(".apk")) {
                                apk = a.optString("browser_download_url", "");
                                break;
                            }
                        }
                    }
                    if (apk.isEmpty()) apk = "https://github.com/" + OWNER + "/" + REPO + "/releases/latest/download/uDash-latest.apk";
                    final String apkUrl = apk;
                    final boolean newer = isNewer(tag, currentVersion(act));
                    main.post(new Runnable() {
                        public void run() {
                            if (act.isFinishing()) return;
                            if (newer && (manual || !tag.equals(prefs.getString("upd_skip", "")))) offer(tag, notes, apkUrl);
                            else if (manual) toast("Masz najnowszą wersję (v" + currentVersion(act) + ")");
                        }
                    });
                } catch (final Exception e) {
                    if (manual) main.post(new Runnable() {
                        public void run() { toast("Nie udało się sprawdzić aktualizacji: " + e.getMessage()); }
                    });
                }
            }
        }).start();
    }

    static String clean(String v) {
        if (v == null) return "";
        v = v.trim();
        if (v.startsWith("v") || v.startsWith("V")) v = v.substring(1);
        return v;
    }

    /** True only when remote is strictly greater than current (numeric, dot-separated). */
    static boolean isNewer(String remote, String current) {
        String[] r = clean(remote).split("[^0-9]+"), c = clean(current).split("[^0-9]+");
        int n = Math.max(r.length, c.length);
        for (int i = 0; i < n; i++) {
            int a = i < r.length ? toInt(r[i]) : 0, b = i < c.length ? toInt(c[i]) : 0;
            if (a > b) return true;
            if (a < b) return false;
        }
        return false;
    }

    private static int toInt(String s) {
        try { return Integer.parseInt(s); } catch (Exception e) { return 0; }
    }

    private void offer(final String tag, String notes, final String url) {
        String msg = "Twoja wersja: v" + currentVersion(act) + "\nNowa wersja: " + tag;
        if (notes != null && !notes.trim().isEmpty()) msg += "\n\n" + notes.trim();
        new AlertDialog.Builder(act)
            .setTitle("Dostępna aktualizacja uDash")
            .setMessage(msg)
            .setPositiveButton("Aktualizuj", new DialogInterface.OnClickListener() {
                public void onClick(DialogInterface d, int w) { download(url); }
            })
            .setNeutralButton("Pomiń tę wersję", new DialogInterface.OnClickListener() {
                public void onClick(DialogInterface d, int w) { prefs.edit().putString("upd_skip", tag).apply(); }
            })
            .setNegativeButton("Później", null)
            .show();
    }

    @SuppressWarnings("deprecation")
    private void download(final String url) {
        final ProgressDialog pd = new ProgressDialog(act);
        pd.setTitle("Pobieranie aktualizacji");
        pd.setProgressStyle(ProgressDialog.STYLE_HORIZONTAL);
        pd.setMax(100);
        pd.setCancelable(false);
        pd.show();
        new Thread(new Runnable() {
            public void run() {
                try {
                    if (!url.startsWith("https://")) throw new Exception("wymagany adres HTTPS");
                    HttpURLConnection c = open(url);
                    int code = c.getResponseCode();
                    if (code != 200) throw new Exception("HTTP " + code);
                    final int len = c.getContentLength();
                    File f = new File(act.getCacheDir(), ApkProvider.FILE_NAME);
                    InputStream in = c.getInputStream();
                    OutputStream out = new FileOutputStream(f);
                    byte[] buf = new byte[16384];
                    long total = 0;
                    int n, lastPct = -1;
                    while ((n = in.read(buf)) != -1) {
                        out.write(buf, 0, n);
                        total += n;
                        if (len > 0) {
                            final int pct = (int) (total * 100 / len);
                            if (pct != lastPct) {
                                lastPct = pct;
                                main.post(new Runnable() { public void run() { pd.setProgress(pct); } });
                            }
                        }
                    }
                    out.close();
                    in.close();
                    main.post(new Runnable() {
                        public void run() {
                            pd.dismiss();
                            install();
                        }
                    });
                } catch (final Exception e) {
                    main.post(new Runnable() {
                        public void run() {
                            pd.dismiss();
                            toast("Błąd pobierania aktualizacji: " + e.getMessage());
                        }
                    });
                }
            }
        }).start();
    }

    private void install() {
        try {
            Uri uri = Uri.parse("content://" + act.getPackageName() + ".apk/" + ApkProvider.FILE_NAME);
            Intent i = new Intent(Intent.ACTION_VIEW);
            i.setDataAndType(uri, "application/vnd.android.package-archive");
            i.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_ACTIVITY_NEW_TASK);
            act.startActivity(i);
        } catch (Exception e) {
            toast("Nie udało się uruchomić instalatora: " + e.getMessage());
        }
    }

    private void toast(String s) {
        Toast.makeText(act, s, Toast.LENGTH_LONG).show();
    }

    private static HttpURLConnection open(String url) throws Exception {
        HttpURLConnection c = (HttpURLConnection) new URL(url).openConnection();
        c.setRequestProperty("User-Agent", UA);
        c.setRequestProperty("Accept", "application/vnd.github+json");
        c.setConnectTimeout(10000);
        c.setReadTimeout(30000);
        c.setInstanceFollowRedirects(true);
        return c;
    }

    private static String get(String url) throws Exception {
        HttpURLConnection c = open(url);
        int code = c.getResponseCode();
        if (code == 404) throw new Exception("brak wydań albo repozytorium jest prywatne");
        if (code != 200) throw new Exception("HTTP " + code);
        InputStream in = c.getInputStream();
        ByteArrayOutputStream bo = new ByteArrayOutputStream();
        byte[] buf = new byte[8192];
        int n;
        while ((n = in.read(buf)) != -1) bo.write(buf, 0, n);
        in.close();
        return bo.toString("UTF-8");
    }
}
