package dev.astravr.guest;

/** The guest runtime library (runtime/ in the repository), loaded only in the guest process. */
final class Native {
    private Native() {}

    static void load() {
        System.loadLibrary("astravr_runtime");
    }

    /** Lifts the hidden-API restrictions for this process. */
    static native boolean exemptHiddenApis();

    /** Sets a static String field, final or not. */
    static native boolean setStaticString(Class<?> c, String name, String value);

    /** The VrApi driver's {@code void *lookup(const char *name)}, as an address. */
    static native long vrapiLookup();
}
