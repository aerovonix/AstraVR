package dev.astravr.guest;

import android.app.Activity;
import android.os.Bundle;
import android.view.Gravity;
import android.widget.TextView;

/**
 * The activity AstraVR's manifest declares for the guest process. When the container is
 * working, Android never gets one of these: {@link GuestInstrumentation} creates the imported
 * app's main activity in its place. If the container failed, this says why.
 */
public final class GuestActivity extends Activity {
    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        TextView t = new TextView(this);
        t.setGravity(Gravity.CENTER);
        t.setPadding(48, 48, 48, 48);
        t.setText(Container.failure != null ? "This app couldn't start in AstraVR.\n\n" + Container.failure
                : "No app is set up to run here.");
        setContentView(t);
    }
}
