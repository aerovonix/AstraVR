package dev.astravr.host;

import android.app.Activity;
import android.app.ActivityManager;
import android.content.Intent;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.Process;
import android.util.Log;

/**
 * Restarts AstraVR. Runs in its own process (":restart"): it ends every other AstraVR
 * process (the launcher, the stream service, an imported app), waits for them to go, then
 * starts AstraVR fresh and exits. Being a visible activity, it is allowed to start one.
 */
public final class Restarter extends Activity {
    private static final String TAG = "AstraVR";

    /** Called from the launcher's Settings (on any thread). */
    public static void restart(Activity from) {
        Intent i = new Intent(from, Restarter.class);
        i.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_NO_ANIMATION);
        from.startActivity(i);
    }

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        ActivityManager am = getSystemService(ActivityManager.class);
        int me = Process.myPid();
        if (am != null && am.getRunningAppProcesses() != null) {
            for (ActivityManager.RunningAppProcessInfo p : am.getRunningAppProcesses()) {
                if (p.uid == Process.myUid() && p.pid != me) {
                    Log.i(TAG, "restart: ending " + p.processName + " (" + p.pid + ")");
                    Process.killProcess(p.pid);
                }
            }
        }
        new Handler(Looper.getMainLooper()).postDelayed(() -> {
            Intent launch = getPackageManager().getLaunchIntentForPackage(getPackageName());
            if (launch != null) {
                launch.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TASK);
                startActivity(launch);
            }
            finish();
            overridePendingTransition(0, 0);
            new Handler(Looper.getMainLooper()).postDelayed(() -> Process.killProcess(Process.myPid()), 500);
        }, 600);
    }
}
