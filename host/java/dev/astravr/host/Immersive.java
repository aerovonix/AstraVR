package dev.astravr.host;

import android.app.Activity;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;

/** Hides the status and navigation bars, so the tablet screen is just the picture. */
public final class Immersive {
    private Immersive() {}

    public static void apply(Activity activity) {
        activity.runOnUiThread(() -> {
            Window w = activity.getWindow();
            w.getAttributes().layoutInDisplayCutoutMode =
                    WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS;
            w.setDecorFitsSystemWindows(false);
            WindowInsetsController c = w.getInsetsController();
            if (c != null) {
                c.hide(WindowInsets.Type.systemBars());
                // A swipe from the edge shows them briefly; they hide again on their own.
                c.setSystemBarsBehavior(WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
            }
        });
    }
}
