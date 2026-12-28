package dev.astravr.guest;

import android.content.ComponentName;
import android.content.pm.ApplicationInfo;
import android.content.pm.ComponentInfo;
import android.content.pm.PackageInfo;
import android.os.Parcel;
import android.os.Parcelable;
import android.os.Process;
import android.util.Log;

import java.lang.reflect.InvocationHandler;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.util.HashSet;
import java.util.Set;

/**
 * Stands between the guest app and the system's package manager (the binder interface
 * {@code IPackageManager}, which every {@code PackageManager} call in the process goes through).
 *
 * <ul>
 * <li>Questions about AstraVR's own package (which is what the app runs as) are answered
 *     with the imported app's manifest, so it finds its own metadata, activities and signatures.
 * <li>{@code com.oculus.systemdriver}, where VrApi apps look for the headset's VR driver,
 *     resolves to AstraVR's APK, whose {@code com.oculus.systemdriver.DriverLoader} hands
 *     out AstraVR's driver.
 * <li>Questions about Quest system features are answered yes.
 * </ul>
 * Everything else goes to the system unchanged.
 */
final class PackageManagerProxy implements InvocationHandler {
    static final String SYSTEM_DRIVER = "com.oculus.systemdriver";

    private final Object system;
    private final Guest guest;
    private final Set<String> logged = new HashSet<>();

    PackageManagerProxy(Object system, Guest guest) {
        this.system = system;
        this.guest = guest;
    }

    @Override
    public Object invoke(Object proxy, Method m, Object[] args) throws Throwable {
        String name = m.getName();
        Object first = args != null && args.length > 0 ? args[0] : null;
        switch (name) {
            case "getApplicationInfo":
                if (guest.hostPkg.equals(first)) return copy(guest.app);
                if (SYSTEM_DRIVER.equals(first)) return driverApp();
                break;
            case "getPackageInfo":
                if (guest.hostPkg.equals(first)) return packageInfo();
                if (SYSTEM_DRIVER.equals(first)) return driverPackage();
                break;
            case "getActivityInfo":
            case "getServiceInfo":
            case "getReceiverInfo":
            case "getProviderInfo":
                if (first instanceof ComponentName && guest.hostPkg.equals(((ComponentName) first).getPackageName())) {
                    ComponentInfo ci = componentFor(((ComponentName) first).getClassName());
                    if (ci instanceof Parcelable) return copy((Parcelable) ci);
                }
                break;
            case "hasSystemFeature":
                if (first instanceof String && isQuestFeature((String) first)) {
                    note("feature " + first + ": yes");
                    return true;
                }
                break;
            case "getInstallerPackageName":
                if (guest.hostPkg.equals(first)) return null;
                break;
            default:
                break;
        }
        try {
            return m.invoke(system, args);
        } catch (InvocationTargetException e) {
            throw e.getCause();
        }
    }

    /** The guest's component by class name; the stub activity stands for the app's main activity. */
    private ComponentInfo componentFor(String className) {
        if (className.equals(GuestActivity.class.getName())) return guest.launcher;
        return guest.component(className);
    }

    private static boolean isQuestFeature(String f) {
        return f.startsWith("oculus.") || f.startsWith("com.oculus.") || f.equals("android.hardware.vr.headtracking");
    }

    private PackageInfo packageInfo() {
        PackageInfo pi = copy(guest.info);
        pi.applicationInfo = copy(guest.app);
        return pi;
    }

    private ApplicationInfo driverApp() {
        note("VR driver package requested");
        ApplicationInfo ai = new ApplicationInfo();
        ai.packageName = SYSTEM_DRIVER;
        ai.processName = SYSTEM_DRIVER;
        ai.sourceDir = ai.publicSourceDir = guest.hostApk;
        ai.nativeLibraryDir = guest.hostLib;
        ai.dataDir = guest.data.getPath();
        ai.uid = Process.myUid();
        ai.enabled = true;
        ai.targetSdkVersion = 29;
        ai.flags = ApplicationInfo.FLAG_SYSTEM | ApplicationInfo.FLAG_HAS_CODE | ApplicationInfo.FLAG_INSTALLED;
        return ai;
    }

    private PackageInfo driverPackage() {
        PackageInfo pi = new PackageInfo();
        pi.packageName = SYSTEM_DRIVER;
        pi.versionName = "AstraVR";
        pi.setLongVersionCode(1);
        pi.applicationInfo = driverApp();
        return pi;
    }

    private void note(String what) {
        if (logged.add(what)) Log.i(GuestStore.TAG, what);
    }

    /** Callers may modify what they get; hand out copies. */
    @SuppressWarnings("unchecked")
    private static <T extends Parcelable> T copy(T value) {
        Parcel p = Parcel.obtain();
        try {
            p.writeParcelable(value, 0);
            p.setDataPosition(0);
            return (T) p.readParcelable(value.getClass().getClassLoader(), value.getClass());
        } finally {
            p.recycle();
        }
    }

}
