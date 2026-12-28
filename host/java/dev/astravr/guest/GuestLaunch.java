package dev.astravr.guest;

import android.app.Activity;
import android.content.Context;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.widget.Toast;

import org.json.JSONArray;

/**
 * Imports any APKs waiting in the import folder, then runs one imported app: the one named
 * by the {@code package} extra, or else the only one there is. Used by the launcher and for
 * testing ({@code am start -n dev.astravr.host/dev.astravr.guest.GuestLaunch --es package <name>}).
 */
public final class GuestLaunch extends Activity {
    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        Context app = getApplicationContext();
        String wanted = getIntent().getStringExtra("package");
        finish();
        Handler main = new Handler(Looper.getMainLooper());
        new Thread(() -> {
            String message = null;
            try {
                int n = GuestStore.importPending(app);
                if (n > 0) Log.i(GuestStore.TAG, "imported " + n + " app(s)");
                String pkg = wanted;
                if (pkg == null) {
                    JSONArray list = new JSONArray(GuestStore.listJson(app));
                    if (list.length() != 1) {
                        message = list.length() == 0 ? "No Quest apps imported yet" : "Say which app to run";
                    } else {
                        pkg = list.getJSONObject(0).getString("package");
                    }
                }
                if (pkg != null) {
                    final String p = pkg;
                    main.post(() -> {
                        try {
                            GuestStore.launch(app, p);
                        } catch (Exception e) {
                            Toast.makeText(app, e.getMessage(), Toast.LENGTH_LONG).show();
                        }
                    });
                }
            } catch (Exception e) {
                message = e.getMessage();
                Log.e(GuestStore.TAG, "launch failed", e);
            }
            if (message != null) {
                final String m = message;
                main.post(() -> Toast.makeText(app, m, Toast.LENGTH_LONG).show());
            }
        }, "guest-import").start();
    }
}
