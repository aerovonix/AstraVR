package dev.astravr.guest;

import android.content.Context;
import android.content.pm.ActivityInfo;
import android.content.pm.ApplicationInfo;
import android.content.pm.ComponentInfo;
import android.content.pm.PackageInfo;
import android.content.pm.ProviderInfo;
import android.content.pm.ServiceInfo;
import android.content.pm.Signature;
import android.os.Process;

import java.io.File;
import java.io.IOException;

import dalvik.system.PathClassLoader;

/**
 * The imported app this guest process runs, described the way it must appear to itself:
 * its own code, resources, manifest and signatures, but under AstraVR's package name and
 * uid, which is what the system knows this process by.
 */
final class Guest {
    /** The app's own package name. */
    final String pkg;
    /** AstraVR's package name, which the app runs under. */
    final String hostPkg;
    final File apk, lib, data;
    /** Its parsed manifest, components rewritten to belong to {@link #hostPkg}. */
    final PackageInfo info;
    /** {@code info.applicationInfo}, pointing at the imported copy and this process. */
    final ApplicationInfo app;
    final ActivityInfo launcher;
    final ClassLoader loader;

    /** AstraVR's own APK and native library folder (for the VR driver package). */
    String hostApk, hostLib;

    private Guest(Context c, String pkg) throws IOException {
        this.pkg = pkg;
        hostPkg = c.getPackageName();
        apk = GuestStore.apk(c, pkg);
        lib = GuestStore.libDir(c, pkg);
        data = GuestStore.dataDir(c, pkg);
        info = GuestStore.parse(c, apk);
        if (info == null) throw new IOException("can't read " + apk);
        app = info.applicationInfo;

        app.packageName = hostPkg;
        app.sourceDir = app.publicSourceDir = apk.getPath();
        app.splitSourceDirs = app.splitPublicSourceDirs = null;
        app.nativeLibraryDir = lib.getPath();
        app.dataDir = data.getPath();
        app.uid = Process.myUid();
        app.processName = hostPkg + ":guest";
        app.enabled = true;
        app.flags |= ApplicationInfo.FLAG_HAS_CODE | ApplicationInfo.FLAG_INSTALLED;
        app.flags &= ~ApplicationInfo.FLAG_DEBUGGABLE;
        Refl.setIfPresent(app, "credentialProtectedDataDir", data.getPath());
        Refl.setIfPresent(app, "deviceProtectedDataDir", data.getPath());
        Refl.setIfPresent(app, "nativeLibraryRootDir", lib.getPath());
        Refl.setIfPresent(app, "primaryCpuAbi", GuestStore.ABI);

        info.packageName = hostPkg;
        adopt(info.activities);
        adopt(info.receivers);
        adopt(info.services);
        adopt(info.providers);
        if (info.signingInfo != null && info.signatures == null) {
            Signature[] s = info.signingInfo.getApkContentsSigners();
            info.signatures = s;
        }
        launcher = pickLauncher(info.activities);
        if (launcher == null) throw new IOException("it has no activity to start");

        loader = new PathClassLoader(apk.getPath(), lib.getPath(), ClassLoader.getSystemClassLoader().getParent());
    }

    static Guest load(Context c, String pkg) throws IOException {
        return new Guest(c, pkg);
    }

    private void adopt(ComponentInfo[] components) {
        if (components == null) return;
        for (ComponentInfo ci : components) {
            ci.packageName = hostPkg;
            ci.applicationInfo = app;
            ci.processName = app.processName;
            if (ci instanceof ProviderInfo) {
                ProviderInfo p = (ProviderInfo) ci;
                // Keep its authorities unique to this process; they are not registered with the system.
                p.authority = p.authority == null ? null : p.authority.replace(pkg, hostPkg + ".guest");
            }
        }
    }

    /**
     * The activity the app starts with. An archive's parsed manifest carries no intent
     * filters, so this goes by what Quest apps' main activities are called.
     */
    private static ActivityInfo pickLauncher(ActivityInfo[] activities) {
        if (activities == null || activities.length == 0) return null;
        String[] known = {
            "com.unity3d.player.UnityPlayerActivity", "com.unity3d.player.UnityPlayerGameActivity",
            "com.epicgames.unreal.GameActivity", "com.epicgames.ue4.GameActivity", "android.app.NativeActivity",
        };
        for (String k : known) for (ActivityInfo a : activities) if (a.name.equals(k)) return a;
        for (ActivityInfo a : activities) if (a.name.contains("UnityPlayer") || a.name.endsWith("MainActivity")) return a;
        return activities[0];
    }

    ActivityInfo activity(String className) {
        if (info.activities != null) for (ActivityInfo a : info.activities) if (a.name.equals(className)) return a;
        return null;
    }

    ComponentInfo component(String className) {
        for (ComponentInfo[] list : new ComponentInfo[][] {info.activities, info.services, info.receivers, info.providers}) {
            if (list != null) for (ComponentInfo ci : list) if (ci.name.equals(className)) return ci;
        }
        return null;
    }

    ServiceInfo service(String className) {
        ComponentInfo ci = component(className);
        return ci instanceof ServiceInfo ? (ServiceInfo) ci : null;
    }
}
