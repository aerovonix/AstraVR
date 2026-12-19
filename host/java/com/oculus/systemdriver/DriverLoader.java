package com.oculus.systemdriver;

/**
 * The entry point that Quest apps' VrApi loader ({@code libvrapi.so}) looks for in a package
 * called {@code com.oculus.systemdriver}. Inside AstraVR's guest process that package name
 * resolves to AstraVR itself (see {@code dev.astravr.guest.PackageManagerProxy}), so the
 * loader finds this class and gets AstraVR's VrApi driver.
 *
 * The loader takes the returned value as a {@code void *lookup(const char *name)} function.
 * The guest container publishes its address before the app starts.
 */
public final class DriverLoader {
    /** Where {@code dev.astravr.guest.Container} leaves the driver's lookup function. */
    public static final String LOOKUP_PROPERTY = "dev.astravr.vrapi.lookup";

    private DriverLoader() {}

    private static long lookup() {
        String v = System.getProperty(LOOKUP_PROPERTY);
        if (v == null) {
            android.util.Log.e("AstraVR-guest", "VrApi driver requested, but no guest runtime is loaded");
            return 0;
        }
        return Long.parseLong(v);
    }

    public static long load64(android.content.Context app, android.content.Context driver,
                              int product, int major, int minor, int patch, int driverVersion) {
        android.util.Log.i("AstraVR-guest", "VrApi driver loaded (load64, app API " + major + "." + minor + "." + patch + ")");
        return lookup();
    }

    public static long load64Ext(android.content.Context app, android.content.Context driver,
                                 int product, int major, int minor, int patch, int driverVersion, long initParms) {
        android.util.Log.i("AstraVR-guest", "VrApi driver loaded (load64Ext, app API " + major + "." + minor + "." + patch + ")");
        return lookup();
    }

    public static long load32(android.content.Context app, android.content.Context driver,
                              int product, int major, int minor, int patch, int driverVersion) {
        return 0; // 32-bit apps are not supported
    }

    public static long load32Ext(android.content.Context app, android.content.Context driver,
                                 int product, int major, int minor, int patch, int driverVersion, long initParms) {
        return 0;
    }

    public static long getProcAddr(String name) {
        return 0;
    }
}
