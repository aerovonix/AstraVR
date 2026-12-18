//! Android networking helpers that need Java APIs.

use android_activity::AndroidApp;
use jni::{objects::JObject, JavaVM};
use log::{info, warn};

/// Holds a WifiManager.MulticastLock for the life of the app. Without it, Android
/// filters the multicast/broadcast packets the ALVR client uses for discovery.
pub struct MulticastLock {
    _lock: Option<jni::objects::GlobalRef>,
}

pub fn acquire_multicast_lock(app: &AndroidApp) -> MulticastLock {
    match try_acquire(app) {
        Ok(lock) => {
            info!("Wi-Fi multicast lock acquired");
            MulticastLock { _lock: Some(lock) }
        }
        Err(e) => {
            warn!("Could not take the Wi-Fi multicast lock ({e}); headset discovery may fail");
            MulticastLock { _lock: None }
        }
    }
}

fn try_acquire(app: &AndroidApp) -> jni::errors::Result<jni::objects::GlobalRef> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) }?;
    let mut env = vm.attach_current_thread_permanently()?;
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr() as jni::sys::jobject) };

    let name = env.new_string("wifi")?;
    let wifi = env
        .call_method(
            &activity,
            "getSystemService",
            "(Ljava/lang/String;)Ljava/lang/Object;",
            &[(&name).into()],
        )?
        .l()?;
    let tag = env.new_string("AstraVR")?;
    let lock = env
        .call_method(
            &wifi,
            "createMulticastLock",
            "(Ljava/lang/String;)Landroid/net/wifi/WifiManager$MulticastLock;",
            &[(&tag).into()],
        )?
        .l()?;
    env.call_method(&lock, "setReferenceCounted", "(Z)V", &[false.into()])?;
    env.call_method(&lock, "acquire", "()V", &[])?;
    env.new_global_ref(lock)
}
