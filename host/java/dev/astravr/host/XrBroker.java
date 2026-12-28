package dev.astravr.host;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.content.pm.ApplicationInfo;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.Binder;
import android.os.ParcelFileDescriptor;
import android.system.ErrnoException;
import android.system.Os;
import android.system.OsConstants;
import android.util.Log;

import java.io.FileDescriptor;
import java.io.FileNotFoundException;
import java.io.IOException;
import java.util.ArrayDeque;
import java.util.List;

/**
 * Makes AstraVR the tablet's OpenXR runtime.
 *
 * <p>As {@code org.khronos.openxr.runtime_broker} it answers the Khronos loader's question
 * "which runtime is active?" with AstraVR's own {@code libastravr_openxr.so}, which the
 * loader then loads into the OpenXR app. As {@code dev.astravr.host.xr} it is how that
 * library, now running inside the app, reaches AstraVR: opening {@code /connect} returns one
 * end of a fresh socket pair, and AstraVR's native side picks up the other end with
 * {@link #next}.
 */
public class XrBroker extends ContentProvider {
    private static final String TAG = "AstraVR";
    static final String RUNTIME_LIB = "libastravr_openxr.so";

    private static final Object LOCK = new Object();
    private static final ArrayDeque<String> PENDING = new ArrayDeque<>();
    private static boolean listening;

    /** Called by AstraVR's native side while it can serve OpenXR apps (it is streaming). */
    public static void listen(boolean on) {
        synchronized (LOCK) {
            listening = on;
            if (!on) {
                // Nobody will take these; closing them tells the apps at once.
                for (String p : PENDING) {
                    try {
                        ParcelFileDescriptor.adoptFd(Integer.parseInt(p.split(" ", 2)[0])).close();
                    } catch (IOException | RuntimeException ignored) {
                    }
                }
                PENDING.clear();
            }
            LOCK.notifyAll();
        }
    }

    /**
     * The next app connection as "fd uid package", or null after {@code timeoutMs}. The
     * caller owns the fd.
     */
    public static String next(int timeoutMs) {
        long deadline = System.currentTimeMillis() + timeoutMs;
        synchronized (LOCK) {
            while (PENDING.isEmpty()) {
                long left = deadline - System.currentTimeMillis();
                if (left <= 0) return null;
                try {
                    LOCK.wait(left);
                } catch (InterruptedException e) {
                    return null;
                }
            }
            return PENDING.poll();
        }
    }

    /** "arm64-v8a" -> the directory name Android installs that ABI's libraries under. */
    private static String abiDir(String abi) {
        switch (abi) {
            case "arm64-v8a": return "arm64";
            case "armeabi-v7a": return "arm";
            default: return abi; // x86, x86_64
        }
    }

    @Override
    public Cursor query(Uri uri, String[] projection, String selection, String[] args, String order) {
        // /openxr/<major>/abi/<abi>/runtimes/active
        // /openxr/<major>/abi/<abi>/runtimes/<package>/functions
        List<String> p = uri.getPathSegments();
        if (p.size() < 6 || !"openxr".equals(p.get(0)) || !"1".equals(p.get(1))
                || !"abi".equals(p.get(2)) || !"runtimes".equals(p.get(4))) {
            return null;
        }
        if (p.size() == 7 && "functions".equals(p.get(6))) {
            // has_functions is 0: the runtime exports its entry points itself.
            return new MatrixCursor(new String[] {"function_name", "symbol_name"});
        }
        if (p.size() != 6 || !"active".equals(p.get(5))) return null;
        String[] cols = projection != null ? projection
                : new String[] {"package_name", "native_lib_dir", "so_filename", "has_functions"};
        MatrixCursor c = new MatrixCursor(cols);
        ApplicationInfo ai = getContext().getApplicationInfo();
        String dir = ai.nativeLibraryDir;
        String abi = p.get(3);
        // AstraVR's libraries are installed for one ABI. An app running another one could
        // not load them, so for it there is no runtime.
        if (dir == null || !dir.endsWith("/" + abiDir(abi))) {
            Log.w(TAG, "OpenXR runtime asked for ABI " + abi + "; AstraVR has " + dir);
            return c;
        }
        Object[] row = new Object[cols.length];
        for (int i = 0; i < cols.length; i++) {
            switch (cols[i]) {
                case "package_name": row[i] = getContext().getPackageName(); break;
                case "native_lib_dir": row[i] = dir; break;
                case "so_filename": row[i] = RUNTIME_LIB; break;
                case "has_functions": row[i] = 0; break;
                default: row[i] = null;
            }
        }
        c.addRow(row);
        Log.i(TAG, "OpenXR runtime requested by uid " + Binder.getCallingUid() + " (" + abi + ")");
        return c;
    }

    @Override
    public ParcelFileDescriptor openFile(Uri uri, String mode) throws FileNotFoundException {
        if (!"/connect".equals(uri.getPath())) throw new FileNotFoundException(uri.toString());
        int uid = Binder.getCallingUid();
        String pkg = getCallingPackage();
        if (pkg == null) pkg = "uid" + uid;
        synchronized (LOCK) {
            if (!listening) {
                throw new FileNotFoundException("AstraVR is not streaming to a headset");
            }
            // SOCK_SEQPACKET: the protocol relies on message boundaries (ParcelFileDescriptor's
            // own socket pairs are SOCK_STREAM).
            ParcelFileDescriptor[] pair = new ParcelFileDescriptor[2];
            FileDescriptor a = new FileDescriptor(), b = new FileDescriptor();
            try {
                Os.socketpair(OsConstants.AF_UNIX, OsConstants.SOCK_SEQPACKET, 0, a, b);
                pair[0] = ParcelFileDescriptor.dup(a);
                pair[1] = ParcelFileDescriptor.dup(b);
            } catch (ErrnoException | IOException e) {
                throw new FileNotFoundException("socket pair: " + e.getMessage());
            } finally {
                try { if (a.valid()) Os.close(a); } catch (ErrnoException ignored) { }
                try { if (b.valid()) Os.close(b); } catch (ErrnoException ignored) { }
            }
            PENDING.add(pair[0].detachFd() + " " + uid + " " + pkg);
            LOCK.notifyAll();
            Log.i(TAG, "OpenXR app connected: " + pkg + " (uid " + uid + ")");
            return pair[1];
        }
    }

    @Override public boolean onCreate() { return true; }
    @Override public String getType(Uri u) { return null; }
    @Override public Uri insert(Uri u, ContentValues v) { return null; }
    @Override public int delete(Uri u, String s, String[] a) { return 0; }
    @Override public int update(Uri u, ContentValues v, String s, String[] a) { return 0; }
}
