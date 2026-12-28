package dev.astravr.guest;

import java.lang.reflect.Field;
import java.lang.reflect.Method;

/** Reflection on framework internals, by name. Works once {@link Native#exemptHiddenApis} has run. */
final class Refl {
    private Refl() {}

    static Field field(Class<?> c, String name) throws NoSuchFieldException {
        for (Class<?> k = c; k != null; k = k.getSuperclass()) {
            try {
                Field f = k.getDeclaredField(name);
                f.setAccessible(true);
                return f;
            } catch (NoSuchFieldException ignored) {
            }
        }
        throw new NoSuchFieldException(c.getName() + "." + name);
    }

    static Object get(Object o, String name) throws ReflectiveOperationException {
        return field(o.getClass(), name).get(o);
    }

    static void set(Object o, String name, Object value) throws ReflectiveOperationException {
        field(o.getClass(), name).set(o, value);
    }

    /** Sets a field if this Android version has it; reports whether it did. */
    static boolean setIfPresent(Object o, String name, Object value) {
        try {
            set(o, name, value);
            return true;
        } catch (ReflectiveOperationException e) {
            return false;
        }
    }

    static Object getStatic(Class<?> c, String name) throws ReflectiveOperationException {
        return field(c, name).get(null);
    }

    static void setStatic(Class<?> c, String name, Object value) throws ReflectiveOperationException {
        field(c, name).set(null, value);
    }

    static Method method(Class<?> c, String name, Class<?>... params) throws NoSuchMethodException {
        for (Class<?> k = c; k != null; k = k.getSuperclass()) {
            try {
                Method m = k.getDeclaredMethod(name, params);
                m.setAccessible(true);
                return m;
            } catch (NoSuchMethodException ignored) {
            }
        }
        throw new NoSuchMethodException(c.getName() + "." + name);
    }

    static Object call(Object o, String name, Class<?>[] params, Object... args) throws ReflectiveOperationException {
        return method(o.getClass(), name, params).invoke(o, args);
    }

    static Object callStatic(Class<?> c, String name, Class<?>[] params, Object... args) throws ReflectiveOperationException {
        return method(c, name, params).invoke(null, args);
    }
}
