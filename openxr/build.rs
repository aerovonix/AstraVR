fn main() {
    // The OpenXR loader unloads the runtime when an app destroys its instance, but the
    // runtime's thread-local destructors (Rust std, jni attach guards) stay registered with
    // the app's threads; one exiting later would jump into unmapped code. Never unload.
    println!("cargo:rustc-cdylib-link-arg=-Wl,-z,nodelete");
}
