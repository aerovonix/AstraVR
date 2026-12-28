package dev.astravr.host;

import android.os.Binder;
import android.os.IBinder;
import android.os.Parcel;
import android.util.Log;
import android.view.Surface;

/** AstraVR's side of the window helper link. The native code calls these statics. */
public final class Wm {
    static final int OPEN = 1, TOUCH = 2, SCROLL = 3, KEY = 4, CLOSE = 5, RESIZE = 6, PING = 7, AUDIO_START = 8, AUDIO_STOP = 9, TEXT = 10, LAUNCH = 11;
    static final Binder TOKEN = new Binder();
    private static volatile IBinder helper;

    static void attach(IBinder b) {
        try {
            b.linkToDeath(() -> {
                if (helper == b) {
                    helper = null;
                    Log.i("AstraVR", "window helper disconnected");
                }
            }, 0);
            helper = b;
            Log.i("AstraVR", "window helper connected");
        } catch (Exception e) {
            Log.w("AstraVR", "window helper link failed", e);
        }
    }

    public static boolean ready() {
        IBinder h = helper;
        return h != null && h.isBinderAlive();
    }

    /** Opens an app on a new display that renders into `surface`. Returns the display id, or -1. */
    public static int open(String pkg, String activity, int w, int h, int dpi, boolean decorations, Surface surface) {
        IBinder hb = helper;
        if (hb == null) return -1;
        Parcel d = Parcel.obtain(), r = Parcel.obtain();
        try {
            d.writeString(pkg);
            d.writeString(activity);
            d.writeInt(w);
            d.writeInt(h);
            d.writeInt(dpi);
            d.writeInt(decorations ? 1 : 0);
            d.writeInt(1);
            surface.writeToParcel(d, 0);
            hb.transact(OPEN, d, r, 0);
            return r.readInt();
        } catch (Exception e) {
            Log.w("AstraVR", "window open failed", e);
            return -1;
        } finally {
            d.recycle();
            r.recycle();
        }
    }

    /** Resizes a window's display and moves it to a new surface of that size. */
    public static boolean resize(int display, int w, int h, int dpi, Surface surface) {
        IBinder hb = helper;
        if (hb == null) return false;
        Parcel d = Parcel.obtain(), r = Parcel.obtain();
        try {
            d.writeInt(display);
            d.writeInt(w);
            d.writeInt(h);
            d.writeInt(dpi);
            d.writeInt(1);
            surface.writeToParcel(d, 0);
            hb.transact(RESIZE, d, r, 0);
            return r.readInt() == 1;
        } catch (Exception e) {
            Log.w("AstraVR", "window resize failed", e);
            return false;
        } finally {
            d.recycle();
            r.recycle();
        }
    }

    /**
     * What an activity's manifest asks for, in display pixels at `dpi`:
     * {width, height, orientation (0 any, 1 landscape, 2 portrait), resizable, minWidth, minHeight}.
     */
    public static int[] layout(android.content.Context ctx, String pkg, String activity, int dpi) {
        int[] r = new int[6];
        r[3] = 1;
        try {
            android.content.pm.ActivityInfo ai = ctx.getPackageManager()
                    .getActivityInfo(new android.content.ComponentName(pkg, activity), 0);
            switch (ai.screenOrientation) {
                case 0: case 6: case 8: case 11: r[2] = 1; break; // landscape variants
                case 1: case 7: case 9: case 12: r[2] = 2; break; // portrait variants
                default: break;
            }
            // ActivityInfo.resizeMode is hidden; RESIZE_MODE_UNRESIZEABLE is 0. Apps that
            // say nothing are resizable from API 24 on.
            try {
                r[3] = ai.getClass().getField("resizeMode").getInt(ai) != 0 ? 1 : 0;
            } catch (Throwable t) {
                r[3] = ai.applicationInfo.targetSdkVersion >= 24 ? 1 : 0;
            }
            float k = dpi / (float) ctx.getResources().getDisplayMetrics().densityDpi;
            android.content.pm.ActivityInfo.WindowLayout wl = ai.windowLayout;
            if (wl != null) {
                if (wl.width > 0) r[0] = Math.round(wl.width * k);
                if (wl.height > 0) r[1] = Math.round(wl.height * k);
                if (wl.minWidth > 0) r[4] = Math.round(wl.minWidth * k);
                if (wl.minHeight > 0) r[5] = Math.round(wl.minHeight * k);
            }
            Log.i("AstraVR", pkg + ": orientation " + ai.screenOrientation + ", resizable " + r[3]
                    + ", layout " + r[0] + "x" + r[1] + " min " + r[4] + "x" + r[5]);
        } catch (Exception e) {
            Log.w("AstraVR", "manifest of " + pkg + "/" + activity + ": " + e);
        }
        return r;
    }

    private static void send(int code, int display, int i, float a, float b, float c) {
        IBinder hb = helper;
        if (hb == null) return;
        Parcel d = Parcel.obtain();
        try {
            d.writeInt(display);
            switch (code) {
                case TOUCH: d.writeInt(i); d.writeFloat(a); d.writeFloat(b); break;
                case SCROLL: d.writeFloat(a); d.writeFloat(b); d.writeFloat(c); break;
                case KEY: d.writeInt(i); break;
                default: break;
            }
            hb.transact(code, d, null, IBinder.FLAG_ONEWAY);
        } catch (Exception e) {
            Log.w("AstraVR", "window call " + code + " failed", e);
        } finally {
            d.recycle();
        }
    }

    /** action: MotionEvent.ACTION_DOWN (0), UP (1), MOVE (2), CANCEL (3). x, y in display pixels. */
    public static void touch(int display, int action, float x, float y) { send(TOUCH, display, action, x, y, 0); }
    public static void scroll(int display, float x, float y, float v) { send(SCROLL, display, 0, x, y, v); }
    public static void key(int display, int keycode) { send(KEY, display, keycode, 0, 0, 0); }
    public static void close(int display) { send(CLOSE, display, 0, 0, 0, 0); }

    /** Starts an activity on a window's display (beside what already runs there). */
    public static void launch(int display, String pkg, String activity) {
        IBinder hb = helper;
        if (hb == null) return;
        Parcel d = Parcel.obtain();
        try {
            d.writeInt(display);
            d.writeString(pkg);
            d.writeString(activity);
            hb.transact(LAUNCH, d, null, IBinder.FLAG_ONEWAY);
        } catch (Exception e) {
            Log.w("AstraVR", "launch failed", e);
        } finally {
            d.recycle();
        }
    }

    /** Types text into the app on `display`. */
    public static void text(int display, String s) {
        IBinder hb = helper;
        if (hb == null) return;
        Parcel d = Parcel.obtain();
        try {
            d.writeInt(display);
            d.writeString(s);
            hb.transact(TEXT, d, null, IBinder.FLAG_ONEWAY);
        } catch (Exception e) {
            Log.w("AstraVR", "text failed", e);
        } finally {
            d.recycle();
        }
    }

    /** Starts app audio capture; the helper streams PCM to 127.0.0.1:port after sending token. */
    public static boolean audio(int port, String token) {
        IBinder hb = helper;
        if (hb == null) return false;
        Parcel d = Parcel.obtain();
        try {
            d.writeInt(port);
            d.writeString(token);
            return hb.transact(AUDIO_START, d, null, IBinder.FLAG_ONEWAY);
        } catch (Exception e) {
            Log.w("AstraVR", "audio start failed", e);
            return false;
        } finally {
            d.recycle();
        }
    }

    public static void audioStop() {
        IBinder hb = helper;
        if (hb == null) return;
        Parcel d = Parcel.obtain();
        try {
            hb.transact(AUDIO_STOP, d, null, IBinder.FLAG_ONEWAY);
        } catch (Exception ignored) {
        } finally {
            d.recycle();
        }
    }
}
