package dev.astravr.guest;

import android.app.Application;
import android.content.Context;

/**
 * AstraVR's Application. In the main process it does nothing; in the {@code :guest}
 * process it hands the process over to the imported app ({@link Container}).
 */
public final class GuestApp extends Application {
    private static boolean isGuestProcess() {
        String name = Application.getProcessName();
        return name != null && name.endsWith(":guest");
    }

    @Override
    protected void attachBaseContext(Context base) {
        super.attachBaseContext(base);
        if (isGuestProcess()) Container.attach(base);
    }

    @Override
    public void onCreate() {
        super.onCreate();
        if (isGuestProcess()) Container.start(this);
    }
}
