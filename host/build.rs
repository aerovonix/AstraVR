fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        // khronos-egl's "static" feature expects pkg-config to add this; the NDK has no
        // pkg-config, so link the system EGL library directly.
        println!("cargo:rustc-link-lib=EGL");
        // oboe (ALVR's audio dependency) is C++; link the NDK's C++ runtime statically
        // so the APK needs no libc++_shared.so.
        println!("cargo:rustc-link-lib=static=c++_static");
        println!("cargo:rustc-link-lib=static=c++abi");
    }
}
