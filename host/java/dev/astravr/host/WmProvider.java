package dev.astravr.host;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.database.Cursor;
import android.net.Uri;
import android.os.Binder;
import android.os.Bundle;
import android.os.Process;

/**
 * How the window helper (running as the adb shell user) finds AstraVR: it calls "hello"
 * here with its Binder, and gets back AstraVR's uid and a token whose death tells it that
 * AstraVR is gone. Only the shell user (or root) may call.
 */
public class WmProvider extends ContentProvider {
    @Override
    public Bundle call(String method, String arg, Bundle extras) {
        int uid = Binder.getCallingUid();
        if (uid != 2000 && uid != 0) throw new SecurityException("only the AstraVR window helper may call this");
        if ("hello".equals(method) && extras != null && extras.getBinder("wm") != null) {
            Wm.attach(extras.getBinder("wm"));
            Bundle b = new Bundle();
            b.putInt("uid", Process.myUid());
            b.putBinder("token", Wm.TOKEN);
            return b;
        }
        return null;
    }

    @Override public boolean onCreate() { return true; }
    @Override public Cursor query(Uri u, String[] p, String s, String[] a, String o) { return null; }
    @Override public String getType(Uri u) { return null; }
    @Override public Uri insert(Uri u, ContentValues v) { return null; }
    @Override public int delete(Uri u, String s, String[] a) { return 0; }
    @Override public int update(Uri u, ContentValues v, String s, String[] a) { return 0; }
}
