package dev.astravr.host.wm;

import android.content.Context;
import android.os.Binder;
import android.os.Parcel;
import android.os.RemoteException;

/**
 * Runs inside a Shizuku user service, as the shell user, for the moment it takes to start the
 * window helper the same way tools/wm-helper.ps1 does over adb: app_process with this APK on
 * the classpath, in its own session so it outlives this service.
 */
public class ShizukuStart extends Binder {
    /** Shizuku's "destroy" transaction for user services. */
    private static final int DESTROY = 16777115;

    public ShizukuStart(Context ctx) {
        launch("'" + ctx.getApplicationInfo().sourceDir + "'");
    }

    public ShizukuStart() {
        launch("\"$(pm path dev.astravr.host | sed 's/^package://')\"");
    }

    private static void launch(String classpath) {
        // The class name only appears through $c, and [H] in the pattern, so pkill can't match
        // this shell's own command line (it would kill the shell before it starts the helper).
        String cmd = "c=dev.astravr.host.wm; pkill -f \"$c.[H]elper\"; "
                + "CLASSPATH=" + classpath + " setsid nohup app_process / $c.Helper"
                + " > /data/local/tmp/astravr-wm.log 2>&1 < /dev/null &";
        try {
            Runtime.getRuntime().exec(new String[] {"/system/bin/sh", "-c", cmd}).waitFor();
        } catch (Exception e) {
            android.util.Log.w("AstraWM", "could not start the window helper: " + e);
        }
    }

    @Override
    protected boolean onTransact(int code, Parcel data, Parcel reply, int flags) throws RemoteException {
        if (code == DESTROY) {
            System.exit(0);
            return true;
        }
        return super.onTransact(code, data, reply, flags);
    }
}
