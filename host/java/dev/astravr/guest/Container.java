package dev.astravr.guest;

import android.app.AppComponentFactory;
import android.app.Application;
import android.app.Instrumentation;
import android.content.ContentProvider;
import android.content.Context;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.content.pm.ProviderInfo;
import android.os.Build;
import android.util.Log;

import com.oculus.systemdriver.DriverLoader;

import java.lang.reflect.Proxy;
import java.util.List;

/**
 * Turns AstraVR's {@code :guest} process into the imported app's process.
 *
 * <p>Android starts the process as AstraVR. Before any of the app's code runs, the container
 * points the process's package record ({@code LoadedApk}) at the imported APK: its code,
 * resources, native libraries and a data folder of its own. It then creates the app's own
 * {@code Application}, installs its content providers, and has the stub activity replaced by
 * the app's main activity when Android launches it. The process keeps AstraVR's package name
 * and uid, so everything the app asks of the system is asked as AstraVR.
 *
 * <p>Inside this process only, the device presents itself as a Quest headset, and the VR
 * driver the app looks for resolves to AstraVR's (see {@link PackageManagerProxy}).
 */
final class Container {
    static final String TAG = GuestStore.TAG;

    static Guest guest;
    /** Why the takeover failed, if it did; shown by {@link GuestActivity}. */
    static String failure;

    private static Object activityThread, loadedApk;
    private static Class<?> activityThreadClass;

    private Container() {}

    /** Step one, from {@code GuestApp.attachBaseContext}: before anything of the app's loads. */
    static void attach(Context base) {
        try {
            Native.load();
            if (!Native.exemptHiddenApis()) throw new IllegalStateException("couldn't lift hidden-API restrictions");
            guest = Guest.load(base, GuestStore.active(base));
            Log.i(TAG, "guest process for " + guest.pkg + " (" + guest.info.versionName + ")");

            presentAsQuest();
            System.setProperty(DriverLoader.LOOKUP_PROPERTY, Long.toString(Native.vrapiLookup()));

            activityThreadClass = Class.forName("android.app.ActivityThread");
            activityThread = Refl.callStatic(activityThreadClass, "currentActivityThread", new Class<?>[0]);
            Object bound = Refl.get(activityThread, "mBoundApplication");
            loadedApk = Refl.get(bound, "info");
            ApplicationInfo live = (ApplicationInfo) Refl.get(loadedApk, "mApplicationInfo");
            guest.hostApk = live.sourceDir;
            guest.hostLib = live.nativeLibraryDir;

            becomeGuest(live, bound);
            installPackageManager(base);
        } catch (Throwable t) {
            fail("setting up the guest process", t);
        }
    }

    /** Step two, from {@code GuestApp.onCreate}: create and start the app's own Application. */
    static void start(Application host) {
        if (failure != null) return;
        try {
            Class<?> contextImpl = Class.forName("android.app.ContextImpl");
            Context appContext = (Context) Refl.callStatic(contextImpl, "createAppContext",
                    new Class<?>[] {activityThreadClass, loadedApk.getClass()}, activityThread, loadedApk);

            String cls = guest.app.className;
            Application app = cls == null ? new Application()
                    : Instrumentation.newApplication(guest.loader.loadClass(cls), appContext);
            if (cls == null) Refl.call(app, "attach", new Class<?>[] {Context.class}, appContext);
            Refl.call(appContext, "setOuterContext", new Class<?>[] {Context.class}, app);

            Refl.set(loadedApk, "mApplication", app);
            Refl.set(activityThread, "mInitialApplication", app);
            @SuppressWarnings("unchecked")
            List<Application> all = (List<Application>) Refl.get(activityThread, "mAllApplications");
            all.remove(host);
            all.add(app);

            installProviders(app);

            Instrumentation original = (Instrumentation) Refl.get(activityThread, "mInstrumentation");
            GuestInstrumentation instrumentation = new GuestInstrumentation(original, guest);
            Refl.set(activityThread, "mInstrumentation", instrumentation);

            Log.i(TAG, "starting " + guest.pkg + (cls == null ? "" : " (" + cls + ")"));
            instrumentation.callApplicationOnCreate(app);
        } catch (Throwable t) {
            fail("starting the app", t);
        }
    }

    /** Points the process's package record at the imported app. */
    private static void becomeGuest(ApplicationInfo live, Object bound) throws ReflectiveOperationException {
        ApplicationInfo g = guest.app;
        live.sourceDir = live.publicSourceDir = g.sourceDir;
        live.splitSourceDirs = live.splitPublicSourceDirs = null;
        live.nativeLibraryDir = g.nativeLibraryDir;
        live.dataDir = g.dataDir;
        live.metaData = g.metaData;
        live.className = g.className;
        live.theme = g.theme;
        live.targetSdkVersion = g.targetSdkVersion;
        live.minSdkVersion = g.minSdkVersion;
        live.appComponentFactory = null;
        live.flags = (live.flags & ~ApplicationInfo.FLAG_HARDWARE_ACCELERATED) | (g.flags & ApplicationInfo.FLAG_HARDWARE_ACCELERATED);
        Refl.setIfPresent(live, "credentialProtectedDataDir", g.dataDir);
        Refl.setIfPresent(live, "deviceProtectedDataDir", g.dataDir);
        Refl.setIfPresent(live, "nativeLibraryRootDir", g.nativeLibraryDir);
        Refl.setIfPresent(bound, "appInfo", live);

        Object apk = loadedApk;
        Refl.set(apk, "mAppDir", g.sourceDir);
        Refl.set(apk, "mResDir", g.sourceDir);
        Refl.set(apk, "mSplitAppDirs", null);
        Refl.set(apk, "mSplitResDirs", null);
        Refl.set(apk, "mLibDir", g.nativeLibraryDir);
        Refl.set(apk, "mDataDir", g.dataDir);
        Refl.set(apk, "mDataDirFile", guest.data);
        Refl.setIfPresent(apk, "mCredentialProtectedDataDirFile", guest.data);
        Refl.setIfPresent(apk, "mDeviceProtectedDataDirFile", guest.data);
        Refl.set(apk, "mResources", null);
        Refl.set(apk, "mClassLoader", guest.loader);
        Refl.setIfPresent(apk, "mDefaultClassLoader", guest.loader);
        Refl.setIfPresent(apk, "mAppComponentFactory", new AppComponentFactory());

        // The runtime applies some behaviour by target SDK; use the app's.
        Object vm = Refl.callStatic(Class.forName("dalvik.system.VMRuntime"), "getRuntime", new Class<?>[0]);
        Refl.call(vm, "setTargetSdkVersion", new Class<?>[] {int.class}, g.targetSdkVersion);
    }

    private static void installPackageManager(Context base) throws ReflectiveOperationException {
        Object system = Refl.callStatic(activityThreadClass, "getPackageManager", new Class<?>[0]);
        Class<?> ipm = Class.forName("android.content.pm.IPackageManager");
        Object proxy = Proxy.newProxyInstance(ipm.getClassLoader(), new Class<?>[] {ipm}, new PackageManagerProxy(system, guest));
        Refl.setStatic(activityThreadClass, "sPackageManager", proxy);
        Refl.setIfPresent(base, "mPackageManager", null);
        // PackageManager keeps process-wide caches of these answers; they would bypass the proxy.
        for (String m : new String[] {"disableApplicationInfoCache", "disablePackageInfoCache"}) {
            try {
                Refl.callStatic(PackageManager.class, m, new Class<?>[0]);
            } catch (ReflectiveOperationException ignored) {
            }
        }
    }

    /** The app's own content providers (androidx.startup and friends), local to this process. */
    private static void installProviders(Application app) {
        if (guest.info.providers == null) return;
        for (ProviderInfo pi : guest.info.providers) {
            try {
                ContentProvider p = (ContentProvider) guest.loader.loadClass(pi.name).getDeclaredConstructor().newInstance();
                p.attachInfo(app, pi);
                Log.i(TAG, "provider " + pi.name);
            } catch (Throwable t) {
                Log.w(TAG, "provider " + pi.name + " failed: " + t);
            }
        }
    }

    /** What the app sees in {@code android.os.Build}: a Quest 2. */
    private static void presentAsQuest() {
        String[][] fields = {
            {"MANUFACTURER", "Oculus"}, {"BRAND", "oculus"}, {"MODEL", "Quest 2"},
            {"DEVICE", "hollywood"}, {"PRODUCT", "hollywood"},
        };
        for (String[] f : fields) Native.setStaticString(Build.class, f[0], f[1]);
        Log.i(TAG, "presenting as " + Build.MANUFACTURER + " " + Build.MODEL);
    }

    private static void fail(String what, Throwable t) {
        failure = what + ": " + t;
        Log.e(TAG, "failed " + what, t);
    }
}
