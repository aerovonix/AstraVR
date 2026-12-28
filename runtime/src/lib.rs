//! AstraVR guest runtime.
//!
//! This library is loaded into the process that runs an imported Quest app (the `:guest`
//! process, see `dev.astravr.guest.Container`). It does two jobs there:
//!
//! - helps the Java container take over the process (`Native` below), and
//! - stands in for the headset's VR runtime: Quest apps built on VrApi find the
//!   driver through `com.oculus.systemdriver.DriverLoader`, which hands them `vrapi::lookup`.

use jni::objects::{JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jlong, JNI_FALSE, JNI_TRUE};
use jni::JNIEnv;
use std::sync::Once;

mod vrapi;

pub(crate) const TAG: &str = "AstraVR-guest";

fn init_logging() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        android_logger::init_once(
            android_logger::Config::default().with_tag(TAG).with_max_level(log::LevelFilter::Debug),
        );
    });
}

/// Exempts this process from Android's hidden-API restrictions, which the container needs
/// to reach `ActivityThread` and `LoadedApk`.
///
/// ART treats JNI calls with no Java caller on the stack (a freshly attached native
/// thread) as trusted, so `VMRuntime.setHiddenApiExemptions` can be called from one.
#[no_mangle]
pub extern "system" fn Java_dev_astravr_guest_Native_exemptHiddenApis(env: JNIEnv, _: JClass) -> jboolean {
    init_logging();
    let Ok(vm) = env.get_java_vm() else { return JNI_FALSE };
    let worked = std::thread::spawn(move || -> Result<(), String> {
        let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;
        let result = (|| -> jni::errors::Result<()> {
            let runtime = env
                .call_static_method("dalvik/system/VMRuntime", "getRuntime", "()Ldalvik/system/VMRuntime;", &[])?
                .l()?;
            let prefixes = env.new_object_array(1, "java/lang/String", JObject::null())?;
            let all = env.new_string("L")?;
            env.set_object_array_element(&prefixes, 0, all)?;
            env.call_method(&runtime, "setHiddenApiExemptions", "([Ljava/lang/String;)V", &[JValue::Object(&prefixes)])?;
            Ok(())
        })();
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_describe();
            let _ = env.exception_clear();
        }
        result.map_err(|e| e.to_string())
    })
    .join();
    match worked {
        Ok(Ok(())) => JNI_TRUE,
        Ok(Err(e)) => {
            log::error!("hidden API exemption failed: {e}");
            JNI_FALSE
        }
        Err(_) => JNI_FALSE,
    }
}

/// Sets a static field, final or not (JNI ignores `final`). Used for the `Build` fields
/// that describe the device to the guest app.
#[no_mangle]
pub extern "system" fn Java_dev_astravr_guest_Native_setStaticString(
    mut env: JNIEnv,
    _: JClass,
    class: JClass,
    name: JString,
    value: JString,
) -> jboolean {
    init_logging();
    let name: String = match env.get_string(&name) {
        Ok(s) => s.into(),
        Err(_) => return JNI_FALSE,
    };
    let ok = env
        .get_static_field_id(&class, name.as_str(), "Ljava/lang/String;")
        .and_then(|id| env.set_static_field(&class, id, JValue::Object(&value)))
        .is_ok();
    if !ok {
        let _ = env.exception_clear();
        log::warn!("could not set static field {name}");
    }
    if ok { JNI_TRUE } else { JNI_FALSE }
}

/// The VrApi driver's function lookup, as `DriverLoader.load64Ext` must return it.
#[no_mangle]
pub extern "system" fn Java_dev_astravr_guest_Native_vrapiLookup(_: JNIEnv, _: JClass) -> jlong {
    init_logging();
    vrapi::lookup as *const () as usize as jlong
}
