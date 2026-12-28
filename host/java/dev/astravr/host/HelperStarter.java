package dev.astravr.host;

import android.content.ComponentName;
import android.content.Context;
import android.content.ServiceConnection;
import android.content.pm.PackageManager;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;

import rikka.shizuku.Shizuku;

/**
 * Starts the window helper through Shizuku, so no computer is needed: Shizuku runs
 * wm.ShizukuStart as the shell user, which launches the helper. Native code calls start()
 * while the helper isn't connected, and shows state() to the user.
 */
public final class HelperStarter {
    private static final String SHIZUKU = "moe.shizuku.privileged.api";
    private static final int REQUEST = 7;

    private static volatile String state = "";
    private static Context app;
    private static boolean listening, asked, binding;
    private static Shizuku.UserServiceArgs args;

    private static final ServiceConnection CONN = new ServiceConnection() {
        @Override public void onServiceConnected(ComponentName name, IBinder service) {
            // The service did its work while being created; it isn't needed any more.
            state = "Starting the window helper";
            binding = false;
            try {
                Shizuku.unbindUserService(args, this, true);
            } catch (Throwable ignored) {
            }
        }

        @Override public void onServiceDisconnected(ComponentName name) {
            binding = false;
        }
    };

    private HelperStarter() {}

    /** What stands between the user and VR windows, or "" when nothing does. */
    public static String state() {
        return state;
    }

    /** Safe to call repeatedly; does its work on the main thread. */
    public static void start(Context ctx) {
        app = ctx.getApplicationContext();
        new Handler(Looper.getMainLooper()).post(HelperStarter::step);
    }

    private static void step() {
        try {
            stepUnchecked();
        } catch (Throwable t) {
            state = "Shizuku: " + t.getMessage();
            binding = false;
        }
    }

    private static void stepUnchecked() {
        if (!installed()) {
            state = "Install Shizuku (or start the helper from a computer) to open apps in VR";
            return;
        }
        if (!listening) {
            listening = true;
            Shizuku.addBinderReceivedListenerSticky(HelperStarter::step);
            Shizuku.addRequestPermissionResultListener((code, result) -> {
                if (code != REQUEST) return;
                if (result == PackageManager.PERMISSION_GRANTED) {
                    step();
                } else {
                    state = "Shizuku permission denied · allow AstraVR in the Shizuku app";
                }
            });
        }
        if (!Shizuku.pingBinder()) {
            state = "Start Shizuku to open apps in VR";
            return;
        }
        if (Shizuku.isPreV11()) {
            state = "Shizuku is too old · update it";
            return;
        }
        if (Shizuku.checkSelfPermission() != PackageManager.PERMISSION_GRANTED) {
            if (!asked && !Shizuku.shouldShowRequestPermissionRationale()) {
                asked = true;
                Shizuku.requestPermission(REQUEST);
                state = "Allow AstraVR in Shizuku's prompt on the tablet";
            } else {
                state = "Shizuku permission denied · allow AstraVR in the Shizuku app";
            }
            return;
        }
        if (binding) return;
        binding = true;
        state = "Starting the window helper";
        args = new Shizuku.UserServiceArgs(new ComponentName(app.getPackageName(), "dev.astravr.host.wm.ShizukuStart"))
                .daemon(false)
                .processNameSuffix("wmstart")
                .version(versionCode());
        Shizuku.bindUserService(args, CONN);
    }

    private static boolean installed() {
        try {
            app.getPackageManager().getPackageInfo(SHIZUKU, 0);
            return true;
        } catch (PackageManager.NameNotFoundException e) {
            return false;
        }
    }

    private static int versionCode() {
        try {
            // Changes with every install, so Shizuku never reuses a service from an old APK.
            return (int) (app.getPackageManager().getPackageInfo(app.getPackageName(), 0).lastUpdateTime / 1000);
        } catch (PackageManager.NameNotFoundException e) {
            return 1;
        }
    }
}
