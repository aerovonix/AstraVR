package dev.astravr.guest;

import android.app.ActivityManager;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.drawable.Drawable;
import android.os.Process;
import android.util.Log;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.Enumeration;
import java.util.zip.ZipEntry;
import java.util.zip.ZipFile;

/**
 * Imported Quest apps: AstraVR's own copy of each app's APK, its unpacked native libraries
 * and a private data folder, under {@code files/guests/<package>/}. Nothing here is part of
 * AstraVR; people bring the apps they own.
 *
 * APKs dropped into {@code Android/data/dev.astravr.host/files/import/} are picked up by
 * {@link #importPending}.
 */
public final class GuestStore {
    static final String TAG = "AstraVR-guest";
    static final String ABI = "arm64-v8a";

    private GuestStore() {}

    static File root(Context c) {
        return new File(c.getFilesDir(), "guests");
    }

    static File dir(Context c, String pkg) {
        return new File(root(c), pkg);
    }

    static File apk(Context c, String pkg) {
        return new File(dir(c, pkg), "base.apk");
    }

    static File libDir(Context c, String pkg) {
        return new File(dir(c, pkg), "lib");
    }

    static File dataDir(Context c, String pkg) {
        return new File(dir(c, pkg), "data");
    }

    /** The app the next guest process will run. */
    static File activeFile(Context c) {
        return new File(root(c), "active");
    }

    public static File importDir(Context c) {
        File ext = c.getExternalFilesDir(null);
        return new File(ext != null ? ext : c.getFilesDir(), "import");
    }

    /** Parses an APK with everything the container needs from its manifest. */
    static PackageInfo parse(Context c, File apk) {
        long flags = PackageManager.GET_ACTIVITIES | PackageManager.GET_SERVICES | PackageManager.GET_RECEIVERS
                | PackageManager.GET_PROVIDERS | PackageManager.GET_META_DATA | PackageManager.GET_SIGNING_CERTIFICATES
                | PackageManager.GET_CONFIGURATIONS | PackageManager.GET_SHARED_LIBRARY_FILES;
        PackageInfo pi = c.getPackageManager().getPackageArchiveInfo(apk.getPath(), PackageManager.PackageInfoFlags.of(flags));
        if (pi != null && pi.applicationInfo != null) {
            pi.applicationInfo.sourceDir = apk.getPath();
            pi.applicationInfo.publicSourceDir = apk.getPath();
        }
        return pi;
    }

    /** Imports every APK waiting in the import folder; returns how many were imported. */
    public static int importPending(Context c) {
        File[] files = importDir(c).listFiles((d, n) -> n.toLowerCase().endsWith(".apk"));
        int n = 0;
        if (files == null) return 0;
        for (File f : files) {
            try {
                String pkg = importApk(c, f);
                Log.i(TAG, "imported " + pkg + " from " + f.getName());
                if (!f.delete()) Log.w(TAG, "could not remove " + f);
                n++;
            } catch (IOException e) {
                Log.e(TAG, "import of " + f.getName() + " failed: " + e.getMessage());
            }
        }
        return n;
    }

    /** Copies an APK into AstraVR's storage and unpacks its native libraries. Returns its package name. */
    public static String importApk(Context c, File src) throws IOException {
        PackageInfo pi = parse(c, src);
        if (pi == null) throw new IOException("not an APK Android can read");
        String pkg = pi.packageName;
        if (pkg.equals(c.getPackageName())) throw new IOException("that's AstraVR itself");

        File dir = dir(c, pkg);
        File apk = apk(c, pkg);
        File lib = libDir(c, pkg);
        if (apk.exists()) {
            if (!apk.setWritable(true)) Log.w(TAG, "could not make old copy writable");
            deleteTree(lib);
        }
        if (!dir.isDirectory() && !dir.mkdirs()) throw new IOException("can't create " + dir);
        File tmp = new File(dir, "base.apk.part");
        copy(new FileInputStream(src), new FileOutputStream(tmp));
        if (!tmp.renameTo(apk)) throw new IOException("can't move the copy into place");
        // Android 14+ only loads code from files the app can't write.
        if (!apk.setReadOnly()) throw new IOException("can't make the copy read-only");

        String runtime = unpackLibraries(apk, lib);
        if (!dataDir(c, pkg).isDirectory() && !dataDir(c, pkg).mkdirs()) throw new IOException("can't create its data folder");

        ApplicationInfo ai = parse(c, apk).applicationInfo;
        PackageManager pm = c.getPackageManager();
        JSONObject info = new JSONObject();
        try {
            info.put("package", pkg);
            info.put("label", String.valueOf(ai.loadLabel(pm)));
            info.put("version", pi.versionName == null ? "" : pi.versionName);
            info.put("runtime", runtime);
            info.put("devices", ai.metaData == null ? "" : String.valueOf(ai.metaData.get("com.oculus.supportedDevices")));
        } catch (org.json.JSONException e) {
            throw new IOException(e);
        }
        Files.write(new File(dir, "info.json").toPath(), info.toString().getBytes(StandardCharsets.UTF_8));
        saveIcon(ai.loadIcon(pm), new File(dir, "icon.png"));
        return pkg;
    }

    /** Unpacks lib/arm64-v8a/*.so; reports which VR API the app is built on. */
    private static String unpackLibraries(File apk, File lib) throws IOException {
        if (!lib.isDirectory() && !lib.mkdirs()) throw new IOException("can't create " + lib);
        boolean vrapi = false, openxr = false, any = false;
        try (ZipFile z = new ZipFile(apk)) {
            Enumeration<? extends ZipEntry> en = z.entries();
            String prefix = "lib/" + ABI + "/";
            while (en.hasMoreElements()) {
                ZipEntry e = en.nextElement();
                String n = e.getName();
                if (!n.startsWith(prefix) || !n.endsWith(".so") || n.indexOf('/', prefix.length()) >= 0) continue;
                String name = n.substring(prefix.length());
                if (name.contains("..")) continue;
                copy(z.getInputStream(e), new FileOutputStream(new File(lib, name)));
                any = true;
                vrapi |= name.equals("libvrapi.so");
                openxr |= name.equals("libopenxr_loader.so");
            }
        }
        if (!any) throw new IOException("it has no " + ABI + " code, so it can't run here");
        return openxr ? (vrapi ? "openxr+vrapi" : "openxr") : vrapi ? "vrapi" : "none";
    }

    /** Imported apps as JSON, for the launcher. */
    public static String listJson(Context c) {
        JSONArray out = new JSONArray();
        File[] dirs = root(c).listFiles(File::isDirectory);
        if (dirs != null) {
            for (File d : dirs) {
                try {
                    JSONObject o = new JSONObject(new String(Files.readAllBytes(new File(d, "info.json").toPath()), StandardCharsets.UTF_8));
                    o.put("icon", new File(d, "icon.png").getPath());
                    out.put(o);
                } catch (Exception e) {
                    Log.w(TAG, "skipping " + d.getName() + ": " + e.getMessage());
                }
            }
        }
        return out.toString();
    }

    /** Runs an imported app in the guest process, replacing whatever ran there. */
    public static void launch(Context c, String pkg) throws IOException {
        if (!apk(c, pkg).isFile()) throw new IOException(pkg + " isn't imported");
        stopGuest(c);
        Files.write(activeFile(c).toPath(), pkg.getBytes(StandardCharsets.UTF_8));
        Intent i = new Intent(c, GuestActivity.class);
        i.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TASK);
        c.startActivity(i);
    }

    /** Ends the guest process, if one is running. */
    public static void stopGuest(Context c) {
        ActivityManager am = c.getSystemService(ActivityManager.class);
        if (am == null || am.getRunningAppProcesses() == null) return;
        for (ActivityManager.RunningAppProcessInfo p : am.getRunningAppProcesses()) {
            if (p.uid == Process.myUid() && p.processName.endsWith(":guest")) {
                Log.i(TAG, "stopping the guest process (pid " + p.pid + ")");
                Process.killProcess(p.pid);
            }
        }
    }

    public static void remove(Context c, String pkg) {
        stopGuest(c);
        File apk = apk(c, pkg);
        if (apk.exists() && !apk.setWritable(true)) Log.w(TAG, "could not make " + apk + " writable");
        deleteTree(dir(c, pkg));
    }

    static String active(Context c) throws IOException {
        return new String(Files.readAllBytes(activeFile(c).toPath()), StandardCharsets.UTF_8).trim();
    }

    private static void saveIcon(Drawable d, File out) {
        try {
            int w = Math.max(1, Math.min(256, d.getIntrinsicWidth() > 0 ? d.getIntrinsicWidth() : 192));
            int h = Math.max(1, Math.min(256, d.getIntrinsicHeight() > 0 ? d.getIntrinsicHeight() : 192));
            Bitmap b = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888);
            d.setBounds(0, 0, w, h);
            d.draw(new Canvas(b));
            try (OutputStream o = new FileOutputStream(out)) {
                b.compress(Bitmap.CompressFormat.PNG, 100, o);
            }
        } catch (Exception e) {
            Log.w(TAG, "no icon: " + e.getMessage());
        }
    }

    private static void copy(InputStream in, OutputStream out) throws IOException {
        try (InputStream i = in; OutputStream o = out) {
            byte[] buf = new byte[1 << 20];
            for (int n; (n = i.read(buf)) > 0; ) o.write(buf, 0, n);
        }
    }

    private static void deleteTree(File f) {
        File[] kids = f.listFiles();
        if (kids != null) for (File k : kids) deleteTree(k);
        if (f.exists() && !f.delete()) Log.w(TAG, "could not delete " + f);
    }
}
