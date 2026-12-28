//! Android platform calls through JNI: installed apps (with icons), launching them, and
//! the tablet's battery level.

use android_activity::AndroidApp;
use jni::{
    objects::{JIntArray, JObject, JValue},
    JNIEnv, JavaVM,
};
use std::sync::{Arc, Mutex};

pub const ICON_PX: usize = 128;

#[derive(Clone)]
pub struct AppInfo {
    pub label: String,
    pub package: String,
    pub activity: String,
    pub is_game: bool,
    /// Declares the Google Cardboard (or Daydream) intent category.
    pub cardboard: bool,
    /// An OpenXR activity (Khronos' immersive HMD category): it runs through AstraVR's
    /// OpenXR runtime.
    pub openxr: bool,
    /// Has a launcher entry (OpenXR-only activities have none and show only in the library).
    pub launcher: bool,
    /// ICON_PX x ICON_PX, RGBA8, straight alpha.
    pub icon: Vec<u8>,
}

pub type SharedApps = Arc<Mutex<Option<Vec<AppInfo>>>>;

/// Goes up each time the app list is replaced, so the launcher knows to reload icons.
pub static APPS_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn vm(app: &AndroidApp) -> jni::errors::Result<JavaVM> {
    unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) }
}

/// NativeActivity's object handle is a JNI global reference, usable from any thread.
fn activity(app: &AndroidApp) -> JObject<'static> {
    unsafe { JObject::from_raw(app.activity_as_ptr() as jni::sys::jobject) }
}

/// Enumerates launchable apps on a background thread (icons take a while), and keeps the
/// list current: every few seconds it asks Android whether any package changed since the
/// last scan (`PackageManager.getChangedPackages`, a cheap sequence-number check) and scans
/// again if so.
pub fn load_apps_async(app: &AndroidApp) -> SharedApps {
    let out: SharedApps = Arc::new(Mutex::new(None));
    let (vm_ptr, act_ptr) = (app.vm_as_ptr() as usize, app.activity_as_ptr() as usize);
    let dst = Arc::clone(&out);
    std::thread::Builder::new()
        .name("app-scan".into())
        .spawn(move || {
            let Ok(vm) = (unsafe { JavaVM::from_raw(vm_ptr as *mut _) }) else { return };
            let Ok(mut env) = vm.attach_current_thread() else { return };
            // This thread outlives activity instances (Android can recreate the activity, which
            // frees the reference it was started with): it works with the application context.
            let context = {
                let activity = unsafe { JObject::from_raw(act_ptr as jni::sys::jobject) };
                let ctx = env
                    .call_method(&activity, "getApplicationContext", "()Landroid/content/Context;", &[])
                    .and_then(|c| c.l())
                    .and_then(|c| env.new_global_ref(c));
                match ctx {
                    Ok(c) => c,
                    Err(e) => {
                        env.exception_clear().ok();
                        log::warn!("app list: no application context: {e}");
                        return;
                    }
                }
            };
            let activity = context.as_obj();
            let mut seq = change_sequence(&mut env, activity, 0).map_or(0, |(s, _)| s);
            loop {
                let t0 = std::time::Instant::now();
                match list_apps(&mut env, activity) {
                    Ok(apps) => {
                        log::info!(
                            "found {} launchable apps ({} Cardboard) in {:.1} s",
                            apps.len(),
                            apps.iter().filter(|a| a.cardboard).count(),
                            t0.elapsed().as_secs_f32()
                        );
                        *dst.lock().unwrap() = Some(apps);
                    }
                    Err(e) => {
                        env.exception_clear().ok();
                        log::error!("app scan failed: {e}");
                        dst.lock().unwrap().get_or_insert_with(Vec::new);
                    }
                }
                APPS_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                // Wait for a change.
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(3));
                    match change_sequence(&mut env, activity, seq) {
                        Some((next, changed)) if changed > 0 => {
                            log::info!("{changed} package(s) changed; rescanning apps");
                            seq = next;
                            break;
                        }
                        Some((next, _)) => seq = next,
                        None => {}
                    }
                }
            }
        })
        .unwrap();
    out
}

/// `getChangedPackages(since)`: the current sequence number and how many packages changed
/// since `since` (None if the call failed).
fn change_sequence(env: &mut JNIEnv, activity: &JObject, since: i32) -> Option<(i32, usize)> {
    let r = env.with_local_frame(8, |env| -> jni::errors::Result<Option<(i32, usize)>> {
        let pm = env.call_method(activity, "getPackageManager", "()Landroid/content/pm/PackageManager;", &[])?.l()?;
        let ch = env.call_method(&pm, "getChangedPackages", "(I)Landroid/content/pm/ChangedPackages;", &[since.into()])?.l()?;
        if ch.is_null() {
            return Ok(Some((since, 0)));
        }
        let next = env.call_method(&ch, "getSequenceNumber", "()I", &[])?.i()?;
        let names = env.call_method(&ch, "getPackageNames", "()Ljava/util/List;", &[])?.l()?;
        let n = env.call_method(&names, "size", "()I", &[])?.i()?;
        Ok(Some((next, n.max(0) as usize)))
    });
    match r {
        Ok(v) => v,
        Err(e) => {
            env.exception_clear().ok();
            log::warn!("package change check: {e}");
            None
        }
    }
}

/// Activities with `category` and the MAIN action.
fn query(env: &mut JNIEnv, pm: &JObject, category: &str) -> jni::errors::Result<Vec<(String, String)>> {
    query_action(env, pm, Some("android.intent.action.MAIN"), category)
}

/// Activities with `category`; with no action, any activity whose filter has some action.
fn query_action(env: &mut JNIEnv, pm: &JObject, action: Option<&str>, category: &str) -> jni::errors::Result<Vec<(String, String)>> {
    env.with_local_frame(64, |env| {
        let intent = match action {
            Some(a) => {
                let action = env.new_string(a)?;
                env.new_object("android/content/Intent", "(Ljava/lang/String;)V", &[(&action).into()])?
            }
            None => env.new_object("android/content/Intent", "()V", &[])?,
        };
        let cat = env.new_string(category)?;
        env.call_method(&intent, "addCategory", "(Ljava/lang/String;)Landroid/content/Intent;", &[(&cat).into()])?;
        let list = env
            .call_method(pm, "queryIntentActivities", "(Landroid/content/Intent;I)Ljava/util/List;", &[(&intent).into(), 0.into()])?
            .l()?;
        let n = env.call_method(&list, "size", "()I", &[])?.i()?;
        let mut out = Vec::new();
        for i in 0..n {
            env.with_local_frame(16, |env| -> jni::errors::Result<()> {
                let ri = env.call_method(&list, "get", "(I)Ljava/lang/Object;", &[i.into()])?.l()?;
                let ai = env.get_field(&ri, "activityInfo", "Landroid/content/pm/ActivityInfo;")?.l()?;
                let pkg = get_string_field(env, &ai, "packageName")?;
                let name = get_string_field(env, &ai, "name")?;
                out.push((pkg, name));
                Ok(())
            })?;
        }
        Ok(out)
    })
}

fn get_string_field(env: &mut JNIEnv, obj: &JObject, name: &str) -> jni::errors::Result<String> {
    let s = env.get_field(obj, name, "Ljava/lang/String;")?.l()?;
    Ok(env.get_string(&s.into())?.into())
}

/// The action on DroidDeck's SteamVR activity.
const DROIDDECK_XR_ACTION: &str = "com.droiddeck.launcher.XR";

impl AppInfo {
    /// DroidDeck's SteamVR activity. Recognised by its class, which keeps DroidDeck's name
    /// when the app is installed under another package name (as some installs are, to get a
    /// game's performance profile).
    pub fn is_droiddeck(&self) -> bool {
        self.activity.starts_with("com.droiddeck.launcher.")
    }
}

fn list_apps(env: &mut JNIEnv, activity: &JObject) -> jni::errors::Result<Vec<AppInfo>> {
    let pm = env
        .call_method(activity, "getPackageManager", "()Landroid/content/pm/PackageManager;", &[])?
        .l()?;
    let own = env.call_method(activity, "getPackageName", "()Ljava/lang/String;", &[])?.l()?;
    let own: String = env.get_string(&own.into())?.into();

    let mut vr_pkgs = std::collections::HashSet::new();
    for cat in ["com.google.intent.category.CARDBOARD", "com.google.intent.category.DAYDREAM"] {
        if let Ok(list) = query(env, &pm, cat) {
            vr_pkgs.extend(list.into_iter().map(|(p, _)| p));
        }
    }

    let launchable = query(env, &pm, "android.intent.category.LAUNCHER")?;
    // OpenXR apps declare this category on their immersive activity, often next to a custom
    // action rather than MAIN (DroidDeck's SteamVR activity, for one). Some Android builds
    // match no filter for an intent without an action, so the known actions are asked too.
    let mut immersive: Vec<(String, String)> = Vec::new();
    for action in [None, Some("android.intent.action.MAIN"), Some(DROIDDECK_XR_ACTION)] {
        match query_action(env, &pm, action, "org.khronos.openxr.intent.category.IMMERSIVE_HMD") {
            Ok(list) => {
                for e in list {
                    if !immersive.contains(&e) {
                        immersive.push(e);
                    }
                }
            }
            Err(e) => {
                env.exception_clear().ok();
                log::warn!("OpenXR app query ({action:?}): {e}");
            }
        }
    }
    let mut entries: Vec<(String, String, bool)> = launchable.into_iter().map(|(p, a)| (p, a, true)).collect();
    for (p, a) in &immersive {
        if !entries.iter().any(|(ep, ea, _)| ep == p && ea == a) {
            entries.push((p.clone(), a.clone(), false));
        }
    }
    let mut apps = Vec::new();
    for (pkg, activity_name, in_launcher) in entries {
        if pkg == own {
            continue;
        }
        let openxr = immersive.iter().any(|(p, a)| *p == pkg && *a == activity_name);
        let info = env.with_local_frame(32, |env| -> jni::errors::Result<AppInfo> {
            let jpkg = env.new_string(&pkg)?;
            let jcls = env.new_string(&activity_name)?;
            let comp = env.new_object(
                "android/content/ComponentName",
                "(Ljava/lang/String;Ljava/lang/String;)V",
                &[(&jpkg).into(), (&jcls).into()],
            )?;
            let ai = env
                .call_method(&pm, "getActivityInfo", "(Landroid/content/ComponentName;I)Landroid/content/pm/ActivityInfo;", &[(&comp).into(), 0.into()])?
                .l()?;
            let label = env
                .call_method(&ai, "loadLabel", "(Landroid/content/pm/PackageManager;)Ljava/lang/CharSequence;", &[(&pm).into()])?
                .l()?;
            let label = env.call_method(&label, "toString", "()Ljava/lang/String;", &[])?.l()?;
            let label: String = env.get_string(&label.into())?.into();
            let appinfo = env.get_field(&ai, "applicationInfo", "Landroid/content/pm/ApplicationInfo;")?.l()?;
            let category = env.get_field(&appinfo, "category", "I")?.i()?;
            let flags = env.get_field(&appinfo, "flags", "I")?.i()?;
            let is_game = category == 0 /* CATEGORY_GAME */ || flags & (1 << 25) /* FLAG_IS_GAME */ != 0;
            let drawable = env
                .call_method(&ai, "loadIcon", "(Landroid/content/pm/PackageManager;)Landroid/graphics/drawable/Drawable;", &[(&pm).into()])?
                .l()?;
            let icon = rasterize(env, &drawable).unwrap_or_else(|_| {
                env.exception_clear().ok();
                vec![0; ICON_PX * ICON_PX * 4]
            });
            Ok(AppInfo {
                label,
                package: pkg.clone(),
                activity: activity_name.clone(),
                is_game,
                cardboard: vr_pkgs.contains(&pkg),
                openxr,
                launcher: in_launcher,
                icon,
            })
        });
        match info {
            Ok(i) => apps.push(i),
            Err(e) => {
                env.exception_clear().ok();
                log::warn!("skipping {pkg}: {e}");
            }
        }
    }
    apps.sort_by_key(|a| a.label.to_lowercase());
    Ok(apps)
}

/// Draws a Drawable into an ICON_PX square bitmap and reads it back as RGBA.
fn rasterize(env: &mut JNIEnv, drawable: &JObject) -> jni::errors::Result<Vec<u8>> {
    let s = ICON_PX as i32;
    let config = env
        .get_static_field("android/graphics/Bitmap$Config", "ARGB_8888", "Landroid/graphics/Bitmap$Config;")?
        .l()?;
    let bitmap = env
        .call_static_method(
            "android/graphics/Bitmap",
            "createBitmap",
            "(IILandroid/graphics/Bitmap$Config;)Landroid/graphics/Bitmap;",
            &[s.into(), s.into(), (&config).into()],
        )?
        .l()?;
    let canvas = env.new_object("android/graphics/Canvas", "(Landroid/graphics/Bitmap;)V", &[(&bitmap).into()])?;
    env.call_method(drawable, "setBounds", "(IIII)V", &[0.into(), 0.into(), s.into(), s.into()])?;
    env.call_method(drawable, "draw", "(Landroid/graphics/Canvas;)V", &[(&canvas).into()])?;
    let arr: JIntArray = env.new_int_array(s * s)?;
    env.call_method(
        &bitmap,
        "getPixels",
        "([IIIIIII)V",
        &[(&arr).into(), 0.into(), s.into(), 0.into(), 0.into(), s.into(), s.into()],
    )?;
    let mut px = vec![0i32; (s * s) as usize];
    env.get_int_array_region(&arr, 0, &mut px)?;
    env.call_method(&bitmap, "recycle", "()V", &[])?;
    // getPixels returns unpremultiplied ARGB.
    let mut rgba = Vec::with_capacity(px.len() * 4);
    for p in px {
        let p = p as u32;
        rgba.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8, (p >> 24) as u8]);
    }
    Ok(rgba)
}

/// Starts an installed app's launcher activity on the tablet.
pub fn launch_app(app: &AndroidApp, package: &str, activity_name: &str) -> jni::errors::Result<()> {
    let vm = vm(app)?;
    let mut env = vm.attach_current_thread()?;
    let act = activity(app);
    let r = env.with_local_frame(16, |env| -> jni::errors::Result<()> {
        let intent = env.new_object("android/content/Intent", "()V", &[])?;
        let p = env.new_string(package)?;
        let c = env.new_string(activity_name)?;
        env.call_method(&intent, "setClassName", "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;", &[(&p).into(), (&c).into()])?;
        env.call_method(&intent, "addFlags", "(I)Landroid/content/Intent;", &[0x1000_0000i32.into()])?; // NEW_TASK
        env.call_method(&act, "startActivity", "(Landroid/content/Intent;)V", &[(&intent).into()])?;
        Ok(())
    });
    if r.is_err() {
        env.exception_clear().ok();
    }
    r
}

/// Tablet battery percentage from the sticky ACTION_BATTERY_CHANGED broadcast.
pub fn tablet_battery(app: &AndroidApp) -> Option<u8> {
    let vm = vm(app).ok()?;
    let mut env = vm.attach_current_thread().ok()?;
    let act = activity(app);
    let r = env.with_local_frame(8, |env| -> jni::errors::Result<Option<u8>> {
        let action = env.new_string("android.intent.action.BATTERY_CHANGED")?;
        let filter = env.new_object("android/content/IntentFilter", "(Ljava/lang/String;)V", &[(&action).into()])?;
        let intent = env
            .call_method(
                &act,
                "registerReceiver",
                "(Landroid/content/BroadcastReceiver;Landroid/content/IntentFilter;)Landroid/content/Intent;",
                &[JValue::Object(&JObject::null()), (&filter).into()],
            )?
            .l()?;
        if intent.is_null() {
            return Ok(None);
        }
        let key = env.new_string("level")?;
        let level = env.call_method(&intent, "getIntExtra", "(Ljava/lang/String;I)I", &[(&key).into(), (-1).into()])?.i()?;
        let key = env.new_string("scale")?;
        let scale = env.call_method(&intent, "getIntExtra", "(Ljava/lang/String;I)I", &[(&key).into(), (-1).into()])?.i()?;
        Ok((level >= 0 && scale > 0).then(|| (level * 100 / scale) as u8))
    });
    match r {
        Ok(v) => v,
        Err(_) => {
            env.exception_clear().ok();
            None
        }
    }
}

/// Starts the foreground service that keeps streaming alive while another app is on screen.
pub fn start_stream_service(app: &AndroidApp) {
    let r = (|| -> jni::errors::Result<()> {
        let vm = vm(app)?;
        let mut env = vm.attach_current_thread()?;
        let act = activity(app);
        let r = env.with_local_frame(8, |env| -> jni::errors::Result<()> {
            let pkg = env.call_method(&act, "getPackageName", "()Ljava/lang/String;", &[])?.l()?;
            let cls = env.new_string("dev.astravr.host.StreamService")?;
            let intent = env.new_object("android/content/Intent", "()V", &[])?;
            env.call_method(&intent, "setClassName", "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;", &[(&pkg).into(), (&cls).into()])?;
            env.call_method(&act, "startForegroundService", "(Landroid/content/Intent;)Landroid/content/ComponentName;", &[(&intent).into()])?;
            Ok(())
        });
        if r.is_err() {
            env.exception_describe().ok();
            env.exception_clear().ok();
        }
        r
    })();
    match r {
        Ok(()) => log::info!("foreground service started"),
        Err(e) => log::warn!("could not start the foreground service: {e}"),
    }
}

/// Restarts AstraVR (see Restarter.java); this process ends shortly after.
pub fn restart(app: &AndroidApp) {
    let r = (|| -> jni::errors::Result<()> {
        let vm = vm(app)?;
        let mut env = vm.attach_current_thread()?;
        let act = activity(app);
        let r = env.with_local_frame(8, |env| -> jni::errors::Result<()> {
            let cls = app_class(env, &act, "dev.astravr.host.Restarter")?;
            env.call_static_method(&cls, "restart", "(Landroid/app/Activity;)V", &[(&act).into()])?;
            Ok(())
        });
        if r.is_err() {
            env.exception_describe().ok();
            env.exception_clear().ok();
        }
        r
    })();
    if let Err(e) = r {
        log::warn!("restart: {e}");
    }
}

/// Full-screen: hides the status and navigation bars (on the UI thread, via Java).
pub fn immersive(app: &AndroidApp) {
    let r = (|| -> jni::errors::Result<()> {
        let vm = vm(app)?;
        let mut env = vm.attach_current_thread()?;
        let act = activity(app);
        let r = env.with_local_frame(8, |env| -> jni::errors::Result<()> {
            let loader = env.call_method(&act, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?.l()?;
            let name = env.new_string("dev.astravr.host.Immersive")?;
            let cls = env.call_method(&loader, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;", &[(&name).into()])?.l()?;
            let cls: jni::objects::JClass = cls.into();
            env.call_static_method(&cls, "apply", "(Landroid/app/Activity;)V", &[(&act).into()])?;
            Ok(())
        });
        if r.is_err() {
            env.exception_describe().ok();
            env.exception_clear().ok();
        }
        r
    })();
    if let Err(e) = r {
        log::warn!("immersive mode: {e}");
    }
}

/// What to call this device: the name set in Android's settings (About, Device name), else
/// manufacturer and model from the build properties.
pub fn device_model(app: &AndroidApp) -> String {
    if let Some(n) = settings_device_name(app).filter(|n| !n.trim().is_empty()) {
        return n;
    }
    let prop = |k: &str| {
        std::process::Command::new("/system/bin/getprop")
            .arg(k)
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
    };
    match (prop("ro.product.manufacturer"), prop("ro.product.marketname").or_else(|| prop("ro.product.model"))) {
        (Some(m), Some(n)) if !n.to_lowercase().starts_with(&m.to_lowercase()) => format!("{m} {n}"),
        (_, Some(n)) => n,
        _ => "Android device".into(),
    }
}

fn settings_device_name(app: &AndroidApp) -> Option<String> {
    let vm = vm(app).ok()?;
    let mut env = vm.attach_current_thread().ok()?;
    let act = activity(app);
    let r = env.with_local_frame(8, |env| -> jni::errors::Result<Option<String>> {
        let resolver = env.call_method(&act, "getContentResolver", "()Landroid/content/ContentResolver;", &[])?.l()?;
        let key = env.new_string("device_name")?;
        let v = env
            .call_static_method(
                "android/provider/Settings$Global",
                "getString",
                "(Landroid/content/ContentResolver;Ljava/lang/String;)Ljava/lang/String;",
                &[(&resolver).into(), (&key).into()],
            )?
            .l()?;
        if v.is_null() {
            return Ok(None);
        }
        Ok(Some(env.get_string(&v.into())?.into()))
    });
    match r {
        Ok(v) => v,
        Err(_) => {
            env.exception_clear().ok();
            None
        }
    }
}

/// Loads one of AstraVR's own Java classes (the app class loader, not the system one).
fn app_class<'a>(env: &mut JNIEnv<'a>, act: &JObject, name: &str) -> jni::errors::Result<jni::objects::JClass<'a>> {
    let loader = env.call_method(act, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?.l()?;
    let name = env.new_string(name)?;
    Ok(env.call_method(&loader, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;", &[(&name).into()])?.l()?.into())
}

/// Asks Shizuku to start the window helper (see HelperStarter.java). Safe to repeat.
pub fn start_helper(app: &AndroidApp) {
    let r = (|| -> jni::errors::Result<()> {
        let vm = vm(app)?;
        let mut env = vm.attach_current_thread()?;
        let act = activity(app);
        let r = env.with_local_frame(8, |env| -> jni::errors::Result<()> {
            let cls = app_class(env, &act, "dev.astravr.host.HelperStarter")?;
            env.call_static_method(&cls, "start", "(Landroid/content/Context;)V", &[(&act).into()])?;
            Ok(())
        });
        if r.is_err() {
            env.exception_describe().ok();
            env.exception_clear().ok();
        }
        r
    })();
    if let Err(e) = r {
        log::warn!("window helper via Shizuku: {e}");
    }
}

/// What HelperStarter says is in the way of VR windows ("" when nothing is known).
pub fn helper_state(app: &AndroidApp) -> String {
    (|| -> jni::errors::Result<String> {
        let vm = vm(app)?;
        let mut env = vm.attach_current_thread()?;
        let act = activity(app);
        let r = env.with_local_frame(8, |env| -> jni::errors::Result<String> {
            let cls = app_class(env, &act, "dev.astravr.host.HelperStarter")?;
            let s = env.call_static_method(&cls, "state", "()Ljava/lang/String;", &[])?.l()?;
            Ok(env.get_string(&s.into())?.into())
        });
        if r.is_err() {
            env.exception_describe().ok();
            env.exception_clear().ok();
        }
        r
    })()
    .unwrap_or_default()
}

/// Runs `f` with AstraVR's EncoderCaps class; None if anything throws.
fn with_encoder_caps<T>(app: &AndroidApp, f: impl FnOnce(&mut JNIEnv, &jni::objects::JClass) -> jni::errors::Result<T>) -> Option<T> {
    let vm = vm(app).ok()?;
    let mut env = vm.attach_current_thread().ok()?;
    let act = activity(app);
    let r = env.with_local_frame(16, |env| -> jni::errors::Result<T> {
        let cls = app_class(env, &act, "dev.astravr.host.EncoderCaps")?;
        f(env, &cls)
    });
    if r.is_err() {
        env.exception_describe().ok();
        env.exception_clear().ok();
    }
    r.ok()
}

/// The top bitrate of this device's encoder for `mime` in bits/s (0: no such encoder).
pub fn encoder_max_bitrate(app: &AndroidApp, mime: &str) -> u32 {
    with_encoder_caps(app, |env, cls| {
        let m = env.new_string(mime)?;
        Ok(env.call_static_method(cls, "maxBitrate", "(Ljava/lang/String;)I", &[(&m).into()])?.i()?.max(0) as u32)
    })
    .unwrap_or(0)
}

/// The largest resolution scale (0.5 to 2.0, steps of 0.05) the encoder for `mime` can
/// deliver for two eyes of `eye` pixels at `fps`; 0 if none.
pub fn encoder_max_scale(app: &AndroidApp, mime: &str, eye: (u32, u32), fps: f32) -> f32 {
    with_encoder_caps(app, |env, cls| {
        let m = env.new_string(mime)?;
        Ok(env
            .call_static_method(cls, "maxScale", "(Ljava/lang/String;IIF)F", &[(&m).into(), (eye.0 as i32).into(), (eye.1 as i32).into(), fps.into()])?
            .f()?)
    })
    .unwrap_or(0.0)
}
