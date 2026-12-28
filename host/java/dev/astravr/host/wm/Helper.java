package dev.astravr.host.wm;

import android.content.AttributionSource;
import android.content.Context;
import android.content.ContextWrapper;
import android.graphics.Bitmap;
import android.graphics.PixelFormat;
import android.hardware.display.DisplayManager;
import android.hardware.display.VirtualDisplay;
import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioRecord;
import android.media.AudioTrack;
import android.media.Image;
import android.media.ImageReader;
import android.os.Binder;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Looper;
import android.os.Parcel;
import android.os.Process;
import android.os.SystemClock;
import android.view.InputDevice;
import android.view.InputEvent;
import android.view.KeyCharacterMap;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.Surface;

import java.io.File;
import java.io.FileOutputStream;
import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.HashMap;
import java.util.Map;

/**
 * AstraVR window helper. Runs as the adb shell user (started over adb with app_process),
 * which may create trusted virtual displays, start any app on them and inject input.
 * AstraVR (an ordinary app) cannot do these itself.
 *
 * Start:  adb shell "CLASSPATH=$(pm path dev.astravr.host | cut -d: -f2) app_process / dev.astravr.host.wm.Helper"
 *
 * The helper finds AstraVR through its provider (dev.astravr.host.wm), hands it a Binder,
 * and from then on AstraVR calls it: open an app on a new display rendering into a Surface
 * AstraVR owns, send touches / scrolls / keys, close.
 */
public final class Helper {
    static final String PKG = "dev.astravr.host";
    static final String AUTHORITY = "dev.astravr.host.wm";
    static final int OPEN = 1, TOUCH = 2, SCROLL = 3, KEY = 4, CLOSE = 5, RESIZE = 6, PING = 7,
            AUDIO_START = 8, AUDIO_STOP = 9, TEXT = 10, LAUNCH = 11;
    static final int RATE = 48000;

    // DisplayManager.VIRTUAL_DISPLAY_FLAG_*
    static final int PUBLIC = 1, OWN_CONTENT_ONLY = 1 << 3, SUPPORTS_TOUCH = 1 << 6,
            DESTROY_CONTENT_ON_REMOVAL = 1 << 8, SYSTEM_DECORATIONS = 1 << 9, TRUSTED = 1 << 10,
            OWN_DISPLAY_GROUP = 1 << 11, ALWAYS_UNLOCKED = 1 << 12, TOUCH_FEEDBACK_DISABLED = 1 << 13,
            OWN_FOCUS = 1 << 14, DEVICE_DISPLAY_GROUP = 1 << 15;

    static Context ctx;
    static DisplayManager dm;
    static Object inputManager;
    static Method injectMethod, setDisplayIdMethod;
    static volatile int clientUid = -1;
    static volatile IBinder clientToken;
    static final Map<Integer, Win> wins = new HashMap<>();

    static final class Win {
        VirtualDisplay vd;
        long downTime;
        String pkg;
    }

    static void log(String s) {
        System.out.println("[astravr-wm] " + s);
        android.util.Log.i("AstraWM", s);
    }

    public static void main(String[] args) throws Exception {
        Looper.prepareMainLooper();
        ctx = shellContext();
        Constructor<DisplayManager> dc = DisplayManager.class.getDeclaredConstructor(Context.class);
        dc.setAccessible(true);
        dm = dc.newInstance(ctx);
        initInput();
        if (args.length > 0 && args[0].equals("tone")) {
            Audio.tone(args.length > 1 && args[1].equals("voice") ? AudioAttributes.USAGE_VOICE_COMMUNICATION : AudioAttributes.USAGE_MEDIA);
            return;
        }
        if (args.length > 0 && args[0].equals("audiotest")) {
            Audio.selftest();
            return;
        }
        if (args.length > 0 && args[0].equals("selftest")) {
            selftest(args);
            return;
        }
        log("running as uid " + Process.myUid() + "; waiting for AstraVR");
        Server server = new Server();
        // Started from an APK that a reinstall has since removed: step aside, so AstraVR (via
        // Shizuku) or tools/wm-helper.ps1 can start the new build's helper.
        String apk = System.getProperty("java.class.path", "");
        while (true) {
            if (!apk.isEmpty() && !new File(apk).exists()) {
                log("AstraVR was reinstalled; exiting");
                closeAll();
                Audio.stop();
                System.exit(0);
            }
            IBinder tok = clientToken;
            if (tok == null || !tok.isBinderAlive()) {
                if (tok != null) {
                    log("AstraVR went away; closing its windows");
                    clientToken = null;
                    closeAll();
                    Audio.stop();
                }
                if (astraRunning()) {
                    try {
                        hello(server);
                    } catch (Throwable t) {
                        log("hello failed: " + t);
                    }
                }
            }
            SystemClock.sleep(1500);
        }
    }

    // ------------------------------------------------------------------ connection

    static boolean astraRunning() {
        File[] procs = new File("/proc").listFiles();
        if (procs == null) return false;
        for (File p : procs) {
            String n = p.getName();
            if (n.isEmpty() || !Character.isDigit(n.charAt(0))) continue;
            try {
                byte[] b = Files.readAllBytes(new File(p, "cmdline").toPath());
                int end = 0;
                while (end < b.length && b[end] != 0) end++;
                if (new String(b, 0, end, StandardCharsets.UTF_8).equals(PKG)) return true;
            } catch (Exception ignored) {
            }
        }
        return false;
    }

    static void hello(Server server) throws Exception {
        Bundle extras = new Bundle();
        extras.putBinder("wm", server);
        extras.putInt("version", 1);
        Bundle r = callProvider("hello", extras);
        if (r == null) return;
        clientUid = r.getInt("uid", -1);
        clientToken = r.getBinder("token");
        log("connected to AstraVR (uid " + clientUid + ")");
    }

    static Bundle callProvider(String method, Bundle extras) throws Exception {
        Object am = Class.forName("android.app.ActivityManager").getMethod("getService").invoke(null);
        IBinder tok = new Binder();
        Method get = am.getClass().getMethod("getContentProviderExternal", String.class, int.class, IBinder.class, String.class);
        Object holder = get.invoke(am, AUTHORITY, 0, tok, "astravr-wm");
        if (holder == null) return null;
        try {
            Field pf = holder.getClass().getDeclaredField("provider");
            pf.setAccessible(true);
            Object provider = pf.get(holder);
            Method call = provider.getClass().getMethod("call", AttributionSource.class, String.class, String.class, String.class, Bundle.class);
            return (Bundle) call.invoke(provider, ctx.getAttributionSource(), AUTHORITY, method, null, extras);
        } finally {
            am.getClass().getMethod("removeContentProviderExternalAsUser", String.class, IBinder.class, int.class)
                    .invoke(am, AUTHORITY, tok, 0);
        }
    }

    static final class Server extends Binder {
        @Override
        protected boolean onTransact(int code, Parcel data, Parcel reply, int flags) {
            int uid = Binder.getCallingUid();
            if (uid != clientUid && uid != 0 && uid != 2000) {
                log("refused a call from uid " + uid);
                return false;
            }
            // Act as the shell user, not as AstraVR: permission checks made inside system
            // calls (audio routing, for one) otherwise use the calling uid.
            long ident = Binder.clearCallingIdentity();
            try {
                switch (code) {
                    case OPEN: {
                        String pkg = data.readString(), act = data.readString();
                        int w = data.readInt(), h = data.readInt(), dpi = data.readInt(), deco = data.readInt();
                        Surface s = data.readInt() != 0 ? Surface.CREATOR.createFromParcel(data) : null;
                        int id = open(pkg, act, w, h, dpi, deco != 0, s);
                        if (reply != null) reply.writeInt(id);
                        return true;
                    }
                    case TOUCH: touch(data.readInt(), data.readInt(), data.readFloat(), data.readFloat()); return true;
                    case SCROLL: scroll(data.readInt(), data.readFloat(), data.readFloat(), data.readFloat()); return true;
                    case KEY: key(data.readInt(), data.readInt()); return true;
                    case TEXT: text(data.readInt(), data.readString()); return true;
                    case CLOSE: close(data.readInt()); return true;
                    case LAUNCH: {
                        int display = data.readInt();
                        String pkg = data.readString(), act = data.readString();
                        new Thread(() -> launch(display, pkg, act)).start();
                        return true;
                    }
                    case RESIZE: {
                        int id = data.readInt(), w = data.readInt(), h = data.readInt(), dpi = data.readInt();
                        Win win;
                        synchronized (wins) { win = wins.get(id); }
                        Surface s = data.dataAvail() > 0 && data.readInt() != 0 ? Surface.CREATOR.createFromParcel(data) : null;
                        if (win != null) {
                            win.vd.resize(w, h, dpi);
                            if (s != null) win.vd.setSurface(s);
                            log("display " + id + " resized to " + w + "x" + h);
                        }
                        if (reply != null) reply.writeInt(win != null ? 1 : 0);
                        return true;
                    }
                    case PING: if (reply != null) reply.writeInt(1); return true;
                    case AUDIO_START: Audio.start(data.readInt(), data.readString()); return true;
                    case AUDIO_STOP: Audio.stop(); return true;
                }
            } catch (Throwable t) {
                log("call " + code + " failed: " + t);
                if (reply != null && code == OPEN) reply.writeInt(-1);
                return true;
            } finally {
                Binder.restoreCallingIdentity(ident);
            }
            return false;
        }
    }

    // ------------------------------------------------------------------ windows

    static int open(String pkg, String act, int w, int h, int dpi, boolean decorations, Surface surface) throws Exception {
        int flags = PUBLIC | OWN_CONTENT_ONLY | SUPPORTS_TOUCH | DESTROY_CONTENT_ON_REMOVAL | TRUSTED
                | OWN_DISPLAY_GROUP | ALWAYS_UNLOCKED | TOUCH_FEEDBACK_DISABLED | OWN_FOCUS | DEVICE_DISPLAY_GROUP;
        if (decorations) flags |= SYSTEM_DECORATIONS;
        VirtualDisplay vd = dm.createVirtualDisplay("AstraVR: " + pkg, w, h, dpi, surface, flags);
        int id = vd.getDisplay().getDisplayId();
        Win win = new Win();
        win.vd = vd;
        win.pkg = pkg;
        synchronized (wins) { wins.put(id, win); }
        log("display " + id + " (" + w + "x" + h + " @" + dpi + " dpi) for " + pkg);
        // Text fields here are typed into with AstraVR's own VR keyboard: keep the tablet's
        // on-screen keyboard from popping up over the main screen (DISPLAY_IME_POLICY_HIDE).
        try {
            Object wms = Class.forName("android.view.WindowManagerGlobal").getMethod("getWindowManagerService").invoke(null);
            wms.getClass().getMethod("setDisplayImePolicy", int.class, int.class).invoke(wms, id, 2);
        } catch (Throwable t) {
            log("ime policy: " + t);
        }
        // Starting a process takes a while; do not hold AstraVR's render thread for it.
        new Thread(() -> launch(id, pkg, act)).start();
        return id;
    }

    static void launch(int display, String pkg, String act) {
        try {
            String comp = act == null || act.isEmpty() ? pkg : pkg + "/" + act;
            String[] cmd = act == null || act.isEmpty()
                    ? new String[]{"monkey", "--display", "" + display, "-p", pkg, "-c", "android.intent.category.LAUNCHER", "1"}
                    : new String[]{"am", "start", "--display", "" + display, "--windowingMode", "1", "-f", "0x10000000", "-n", comp};
            java.lang.Process p = Runtime.getRuntime().exec(cmd);
            String out = new String(p.getInputStream().readAllBytes(), StandardCharsets.UTF_8).trim();
            String err = new String(p.getErrorStream().readAllBytes(), StandardCharsets.UTF_8).trim();
            p.waitFor();
            log("launch " + comp + " on " + display + ": " + out.replace('\n', ' ') + (err.isEmpty() ? "" : " | " + err.replace('\n', ' ')));
        } catch (Exception e) {
            log("launch failed: " + e);
        }
    }

    static void close(int id) {
        Win win;
        synchronized (wins) { win = wins.remove(id); }
        if (win != null) {
            win.vd.release();
            log("closed display " + id);
        }
    }

    static void closeAll() {
        Integer[] ids;
        synchronized (wins) { ids = wins.keySet().toArray(new Integer[0]); }
        for (int id : ids) close(id);
    }

    // ------------------------------------------------------------------ input

    static void initInput() throws Exception {
        Class<?> c;
        try {
            c = Class.forName("android.hardware.input.InputManagerGlobal");
        } catch (ClassNotFoundException e) {
            c = Class.forName("android.hardware.input.InputManager");
        }
        inputManager = c.getMethod("getInstance").invoke(null);
        injectMethod = inputManager.getClass().getMethod("injectInputEvent", InputEvent.class, int.class);
        setDisplayIdMethod = InputEvent.class.getMethod("setDisplayId", int.class);
    }

    static void inject(InputEvent e, int display) throws Exception {
        setDisplayIdMethod.invoke(e, display);
        injectMethod.invoke(inputManager, e, 0); // INJECT_INPUT_EVENT_MODE_ASYNC
    }

    static void touch(int display, int action, float x, float y) throws Exception {
        Win win;
        synchronized (wins) { win = wins.get(display); }
        if (win == null) return;
        long now = SystemClock.uptimeMillis();
        if (action == MotionEvent.ACTION_DOWN) win.downTime = now;
        MotionEvent.PointerProperties[] pp = {new MotionEvent.PointerProperties()};
        pp[0].id = 0;
        pp[0].toolType = MotionEvent.TOOL_TYPE_FINGER;
        MotionEvent.PointerCoords[] pc = {new MotionEvent.PointerCoords()};
        pc[0].x = x;
        pc[0].y = y;
        pc[0].pressure = action == MotionEvent.ACTION_UP ? 0f : 1f;
        pc[0].size = 1f;
        MotionEvent e = MotionEvent.obtain(win.downTime, now, action, 1, pp, pc, 0, 0, 1f, 1f, 0, 0,
                InputDevice.SOURCE_TOUCHSCREEN, 0);
        inject(e, display);
        e.recycle();
    }

    static void scroll(int display, float x, float y, float v) throws Exception {
        long now = SystemClock.uptimeMillis();
        MotionEvent.PointerProperties[] pp = {new MotionEvent.PointerProperties()};
        pp[0].id = 0;
        pp[0].toolType = MotionEvent.TOOL_TYPE_MOUSE;
        MotionEvent.PointerCoords[] pc = {new MotionEvent.PointerCoords()};
        pc[0].x = x;
        pc[0].y = y;
        pc[0].setAxisValue(MotionEvent.AXIS_VSCROLL, v);
        MotionEvent e = MotionEvent.obtain(now, now, MotionEvent.ACTION_SCROLL, 1, pp, pc, 0, 0, 1f, 1f, 0, 0,
                InputDevice.SOURCE_MOUSE, 0);
        inject(e, display);
        e.recycle();
    }

    static void key(int display, int code) throws Exception {
        long now = SystemClock.uptimeMillis();
        for (int action : new int[]{KeyEvent.ACTION_DOWN, KeyEvent.ACTION_UP}) {
            KeyEvent e = new KeyEvent(now, now, action, code, 0, 0, KeyCharacterMap.VIRTUAL_KEYBOARD, 0, 0,
                    InputDevice.SOURCE_KEYBOARD);
            inject(e, display);
        }
    }

    /** Types text as key events (like `input text`), on one display only. */
    static void text(int display, String s) throws Exception {
        if (s == null || s.isEmpty()) return;
        KeyEvent[] events = KeyCharacterMap.load(KeyCharacterMap.VIRTUAL_KEYBOARD).getEvents(s.toCharArray());
        if (events == null) {
            log("cannot type " + s.length() + " chars: no key mapping");
            return;
        }
        // Fresh timestamps per key: events that share a down time read as duplicates (a
        // repeated letter would be dropped).
        long down = 0;
        for (KeyEvent e : events) {
            long now = SystemClock.uptimeMillis();
            if (e.getAction() == KeyEvent.ACTION_DOWN) down = now;
            inject(new KeyEvent(down, now, e.getAction(), e.getKeyCode(), 0, e.getMetaState(),
                    KeyCharacterMap.VIRTUAL_KEYBOARD, 0, 0, InputDevice.SOURCE_KEYBOARD), display);
        }
    }

    // ------------------------------------------------------------------ audio

    /**
     * App audio for the headset: an audio policy (as the shell user, which holds
     * MODIFY_AUDIO_ROUTING and CAPTURE_VOICE_COMMUNICATION_OUTPUT) loops playback back to us
     * instead of the tablet speakers: media and games, and also calls, ringtones,
     * notifications and alarms, which someone in VR would otherwise hear (or miss) from a
     * tablet across the room. The PCM (48 kHz stereo s16) goes to AstraVR over a localhost
     * socket.
     */
    static final class Audio {
        /** What the headset hears. */
        static final int[] ALL_USAGES = {
            AudioAttributes.USAGE_MEDIA, AudioAttributes.USAGE_GAME, AudioAttributes.USAGE_UNKNOWN,
            AudioAttributes.USAGE_VOICE_COMMUNICATION, AudioAttributes.USAGE_VOICE_COMMUNICATION_SIGNALLING,
            AudioAttributes.USAGE_NOTIFICATION_RINGTONE, AudioAttributes.USAGE_NOTIFICATION,
            AudioAttributes.USAGE_NOTIFICATION_EVENT, AudioAttributes.USAGE_ALARM,
            AudioAttributes.USAGE_ASSISTANT, AudioAttributes.USAGE_ASSISTANCE_NAVIGATION_GUIDANCE,
        };
        /** If the system refuses the wider set: what worked before. */
        static final int[] MEDIA_USAGES = {AudioAttributes.USAGE_MEDIA, AudioAttributes.USAGE_GAME, AudioAttributes.USAGE_UNKNOWN};

        static Object policy;
        static AudioRecord record;
        static Thread thread;
        static volatile boolean running;

        static synchronized void start(int port, String token) {
            stop();
            try {
                record = capture(ALL_USAGES);
            } catch (Throwable t) {
                log("audio capture of calls and alerts refused (" + t + "); media only");
                stop();
                try {
                    record = capture(MEDIA_USAGES);
                } catch (Throwable t2) {
                    log("audio capture unavailable: " + t2);
                    return;
                }
            }
            if (record == null) {
                log("audio capture unavailable: no AudioRecord sink");
                return;
            }
            running = true;
            AudioRecord rec = record;
            thread = new Thread(() -> pump(rec, port, token), "audio");
            thread.start();
            log("audio capture started -> port " + port);
        }

        static synchronized void stop() {
            running = false;
            if (thread != null) {
                try { thread.join(500); } catch (InterruptedException ignored) {}
                thread = null;
            }
            if (record != null) {
                try { record.stop(); } catch (Throwable ignored) {}
                record.release();
                record = null;
            }
            if (policy != null) {
                try {
                    Method un = AudioManager.class.getDeclaredMethod("unregisterAudioPolicyAsyncStatic", Class.forName("android.media.audiopolicy.AudioPolicy"));
                    un.setAccessible(true);
                    un.invoke(null, policy);
                } catch (Throwable t) {
                    log("audio policy unregister: " + t);
                }
                policy = null;
                log("audio capture stopped; tablet speakers restored");
            }
        }

        static void pump(AudioRecord rec, int port, String token) {
            byte[] buf = new byte[RATE / 100 * 4]; // 10 ms
            try (java.net.Socket sock = new java.net.Socket("127.0.0.1", port)) {
                sock.setTcpNoDelay(true);
                java.io.OutputStream out = sock.getOutputStream();
                out.write((token + "\n").getBytes(StandardCharsets.US_ASCII));
                rec.startRecording();
                while (running) {
                    int n = rec.read(buf, 0, buf.length);
                    if (n > 0) out.write(buf, 0, n);
                    else if (n < 0) {
                        log("audio read error " + n);
                        break;
                    }
                }
            } catch (Exception e) {
                if (running) log("audio link: " + e);
            }
        }

        static AudioRecord capture(int[] usages) throws Exception {
            Class<?> ruleC = Class.forName("android.media.audiopolicy.AudioMixingRule");
            Class<?> ruleB = Class.forName("android.media.audiopolicy.AudioMixingRule$Builder");
            Class<?> mixC = Class.forName("android.media.audiopolicy.AudioMix");
            Class<?> mixB = Class.forName("android.media.audiopolicy.AudioMix$Builder");
            Class<?> polC = Class.forName("android.media.audiopolicy.AudioPolicy");
            Class<?> polB = Class.forName("android.media.audiopolicy.AudioPolicy$Builder");

            Object rb = ruleB.getConstructor().newInstance();
            ruleB.getMethod("setTargetMixRole", int.class).invoke(rb, ruleC.getField("MIX_ROLE_PLAYERS").getInt(null));
            int matchUsage = ruleC.getField("RULE_MATCH_ATTRIBUTE_USAGE").getInt(null);
            Method addRule = ruleB.getMethod("addMixRule", int.class, Object.class);
            for (int usage : usages) {
                addRule.invoke(rb, matchUsage, new AudioAttributes.Builder().setUsage(usage).build());
            }
            Object rule = ruleB.getMethod("build").invoke(rb);

            Object mb = mixB.getConstructor(ruleC).newInstance(rule);
            AudioFormat fmt = new AudioFormat.Builder().setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                    .setSampleRate(RATE).setChannelMask(AudioFormat.CHANNEL_IN_STEREO).build();
            mixB.getMethod("setFormat", AudioFormat.class).invoke(mb, fmt);
            // LOOP_BACK (not LOOP_BACK_RENDER): the audio goes to us only, not the speakers.
            mixB.getMethod("setRouteFlags", int.class).invoke(mb, mixC.getField("ROUTE_FLAG_LOOP_BACK").getInt(null));
            Object mix = mixB.getMethod("build").invoke(mb);

            Object pb = polB.getConstructor(Context.class).newInstance(ctx);
            polB.getMethod("addMix", mixC).invoke(pb, mix);
            Object pol = polB.getMethod("build").invoke(pb);
            Method reg = AudioManager.class.getDeclaredMethod("registerAudioPolicyStatic", polC);
            reg.setAccessible(true);
            int r = (int) reg.invoke(null, pol);
            if (r != 0) throw new RuntimeException("registerAudioPolicy returned " + r);
            policy = pol;
            return (AudioRecord) polC.getMethod("createAudioRecordSink", mixC).invoke(pol, mix);
        }

        /** Plays a short two-note chime with this usage (to test routing to the headset). */
        static void tone(int usage) throws Exception {
            int frames = RATE * 3 / 2;
            short[] pcm = new short[frames * 2];
            for (int i = 0; i < frames; i++) {
                double t = (double) i / RATE, f = t < 0.4 ? 660 : 880;
                double env = Math.min(1, t * 50) * Math.exp(-2.2 * (t < 0.4 ? t : t - 0.4));
                short v = (short) (Math.sin(2 * Math.PI * f * t) * 9000 * env);
                pcm[2 * i] = v;
                pcm[2 * i + 1] = v;
            }
            AudioTrack track = new AudioTrack.Builder()
                    .setAudioAttributes(new AudioAttributes.Builder().setUsage(usage).build())
                    .setAudioFormat(new AudioFormat.Builder().setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                            .setSampleRate(RATE).setChannelMask(AudioFormat.CHANNEL_OUT_STEREO).build())
                    .setTransferMode(AudioTrack.MODE_STATIC).setBufferSizeInBytes(pcm.length * 2).build();
            track.write(pcm, 0, pcm.length);
            track.play();
            SystemClock.sleep(1800);
            track.release();
            System.exit(0);
        }

        /** Plays a 440 Hz tone as media and reports how loud the capture is. */
        static void selftest() throws Exception {
            AudioRecord rec = capture(ALL_USAGES);
            rec.startRecording();
            int frames = RATE / 2;
            short[] tone = new short[frames * 2];
            for (int i = 0; i < frames; i++) {
                short v = (short) (Math.sin(2 * Math.PI * 440 * i / RATE) * 12000);
                tone[2 * i] = v;
                tone[2 * i + 1] = v;
            }
            AudioTrack track = new AudioTrack.Builder()
                    .setAudioAttributes(new AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).build())
                    .setAudioFormat(new AudioFormat.Builder().setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                            .setSampleRate(RATE).setChannelMask(AudioFormat.CHANNEL_OUT_STEREO).build())
                    .setTransferMode(AudioTrack.MODE_STATIC).setBufferSizeInBytes(tone.length * 2).build();
            track.write(tone, 0, tone.length);
            track.play();
            short[] buf = new short[RATE / 10 * 2];
            for (int k = 0; k < 6; k++) {
                int n = rec.read(buf, 0, buf.length);
                double sum = 0;
                for (int i = 0; i < Math.max(n, 0); i++) sum += (double) buf[i] * buf[i];
                log("captured " + n + " samples, rms " + (n > 0 ? (int) Math.sqrt(sum / n) : 0));
            }
            track.release();
            record = rec;
            stop();
            System.exit(0);
        }
    }

    // ------------------------------------------------------------------ shell context

    /** A Context that says it is com.android.shell (uid 2000), built on the system context. */
    static Context shellContext() throws Exception {
        Class<?> at = Class.forName("android.app.ActivityThread");
        Constructor<?> c = at.getDeclaredConstructor();
        c.setAccessible(true);
        Object thread = c.newInstance();
        Field cur = at.getDeclaredField("sCurrentActivityThread");
        cur.setAccessible(true);
        cur.set(null, thread);
        Field sys = at.getDeclaredField("mSystemThread");
        sys.setAccessible(true);
        sys.setBoolean(thread, true);
        Context system = (Context) at.getDeclaredMethod("getSystemContext").invoke(thread);
        return new ShellContext(system);
    }

    static final class ShellContext extends ContextWrapper {
        ShellContext(Context base) { super(base); }
        @Override public String getPackageName() { return "com.android.shell"; }
        @Override public String getOpPackageName() { return "com.android.shell"; }
        @Override public Context getApplicationContext() { return this; }
        @Override public AttributionSource getAttributionSource() {
            return new AttributionSource.Builder(2000).setPackageName("com.android.shell").build();
        }
    }

    // ------------------------------------------------------------------ self test

    /** selftest [decorations]: open Settings on a display of its own and save screenshots. */
    static void selftest(String[] args) throws Exception {
        boolean deco = args.length > 1 && args[1].equals("deco");
        ImageReader reader = ImageReader.newInstance(1280, 800, PixelFormat.RGBA_8888, 2);
        int id = open("com.android.settings", ".Settings", 1280, 800, 200, deco, reader.getSurface());
        SystemClock.sleep(3500);
        save(reader, "/data/local/tmp/wm_1.png");
        touch(id, MotionEvent.ACTION_DOWN, 300, 400);
        touch(id, MotionEvent.ACTION_UP, 300, 400);
        SystemClock.sleep(1500);
        save(reader, "/data/local/tmp/wm_2.png");
        key(id, KeyEvent.KEYCODE_BACK);
        SystemClock.sleep(1000);
        save(reader, "/data/local/tmp/wm_3.png");
        close(id);
        log("selftest done");
        System.exit(0);
    }

    static void save(ImageReader reader, String path) throws Exception {
        Image img = reader.acquireLatestImage();
        if (img == null) {
            log("no frame for " + path);
            return;
        }
        Image.Plane p = img.getPlanes()[0];
        int w = img.getWidth(), h = img.getHeight();
        Bitmap bmp = Bitmap.createBitmap(p.getRowStride() / p.getPixelStride(), h, Bitmap.Config.ARGB_8888);
        ByteBuffer buf = p.getBuffer();
        bmp.copyPixelsFromBuffer(buf);
        img.close();
        try (FileOutputStream out = new FileOutputStream(path)) {
            Bitmap.createBitmap(bmp, 0, 0, w, h).compress(Bitmap.CompressFormat.PNG, 90, out);
        }
        log("saved " + path);
    }
}
