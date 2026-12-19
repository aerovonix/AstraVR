package dev.astravr.guest;

import android.app.Activity;
import android.app.Instrumentation;
import android.content.Intent;
import android.util.Log;

import java.lang.reflect.Field;
import java.lang.reflect.Modifier;

/**
 * Creates the guest's activities in place of the stub Android launches.
 *
 * <p>AstraVR's manifest declares one activity for the guest process, {@link GuestActivity}.
 * When Android starts it, this hands back the app's main activity instead, created from the
 * app's own code.
 */
final class GuestInstrumentation extends Instrumentation {
    private final Guest guest;

    GuestInstrumentation(Instrumentation original, Guest guest) throws IllegalAccessException {
        this.guest = guest;
        // Carry over the state ActivityThread initialised the original with.
        for (Class<?> c = Instrumentation.class; c != null && c != Object.class; c = c.getSuperclass()) {
            for (Field f : c.getDeclaredFields()) {
                if (Modifier.isStatic(f.getModifiers())) continue;
                f.setAccessible(true);
                f.set(this, f.get(original));
            }
        }
    }

    @Override
    public Activity newActivity(ClassLoader cl, String className, Intent intent)
            throws InstantiationException, IllegalAccessException, ClassNotFoundException {
        String target = className.equals(GuestActivity.class.getName()) ? guest.launcher.name : className;
        if (!target.equals(className)) Log.i(GuestStore.TAG, "launching " + target);
        if (intent != null) intent.setExtrasClassLoader(guest.loader);
        try {
            return (Activity) guest.loader.loadClass(target).getDeclaredConstructor().newInstance();
        } catch (ReflectiveOperationException e) {
            if (e instanceof ClassNotFoundException) throw (ClassNotFoundException) e;
            InstantiationException ie = new InstantiationException(e.toString());
            ie.initCause(e);
            throw ie;
        }
    }
}
