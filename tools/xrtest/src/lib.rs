//! Test app for AstraVR's OpenXR runtime.
//!
//! It finds the runtime exactly as the Khronos loader (1.1.x, Android) does: it asks the
//! runtime broker content provider for the active runtime, dlopens the library it names,
//! calls `xrInitializeLoaderKHR` and negotiates. Then it runs an OpenGL ES session the way
//! DroidDeck's SteamVR view does: sRGB stereo swapchains, a quad layer, Touch controller
//! actions and haptics.
//!
//! What it draws, so a frame grab shows whether layers land where they should:
//! each eye is cleared to dark blue (left) or dark red (right), with a white square where a
//! point fixed in the world, 2 m ahead of the starting position at eye height, appears;
//! a green translucent quad layer hangs 1 m ahead, slightly lower;
//! and above it hangs an Android Surface panel (XR_KHR_android_surface_swapchain) drawn with a
//! Canvas: red on top, yellow below, a white block in its top left corner.
//!
//! Logs go to logcat under "XrTest"; a line starting "XRTEST PASS" or "XRTEST FAIL" sums up.

use android_activity::{AndroidApp, MainEvent, PollEvent};
use jni::{objects::JObject, JavaVM};
use openxr_sys as xr;
use std::ffi::{c_char, c_void, CStr, CString};
use std::time::{Duration, Instant};

mod gles {
    use std::ffi::c_void;
    pub const COLOR_BUFFER_BIT: u32 = 0x4000;
    pub const FRAMEBUFFER: u32 = 0x8D40;
    pub const COLOR_ATTACHMENT0: u32 = 0x8CE0;
    pub const TEXTURE_2D: u32 = 0x0DE1;
    pub const SCISSOR_TEST: u32 = 0x0C11;
    pub const FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;
    pub const FRAMEBUFFER_SRGB_EXT: u32 = 0x8DB9;

    #[link(name = "GLESv3")]
    extern "C" {
        pub fn glGenFramebuffers(n: i32, out: *mut u32);
        pub fn glBindFramebuffer(target: u32, fb: u32);
        pub fn glFramebufferTexture2D(target: u32, attachment: u32, textarget: u32, texture: u32, level: i32);
        pub fn glCheckFramebufferStatus(target: u32) -> u32;
        pub fn glViewport(x: i32, y: i32, w: i32, h: i32);
        pub fn glScissor(x: i32, y: i32, w: i32, h: i32);
        pub fn glEnable(cap: u32);
        pub fn glDisable(cap: u32);
        pub fn glClearColor(r: f32, g: f32, b: f32, a: f32);
        pub fn glClear(mask: u32);
        pub fn glFlush();
        pub fn glGetError() -> u32;
    }

    pub type EGLDisplay = *mut c_void;
    pub type EGLConfig = *mut c_void;
    pub type EGLContext = *mut c_void;
    pub type EGLSurface = *mut c_void;

    #[link(name = "EGL")]
    extern "C" {
        pub fn eglGetDisplay(id: *mut c_void) -> EGLDisplay;
        pub fn eglInitialize(d: EGLDisplay, major: *mut i32, minor: *mut i32) -> u32;
        pub fn eglChooseConfig(d: EGLDisplay, attribs: *const i32, configs: *mut EGLConfig, size: i32, n: *mut i32) -> u32;
        pub fn eglCreateContext(d: EGLDisplay, c: EGLConfig, share: EGLContext, attribs: *const i32) -> EGLContext;
        pub fn eglCreatePbufferSurface(d: EGLDisplay, c: EGLConfig, attribs: *const i32) -> EGLSurface;
        pub fn eglMakeCurrent(d: EGLDisplay, draw: EGLSurface, read: EGLSurface, c: EGLContext) -> u32;
        pub fn eglBindAPI(api: u32) -> u32;
        pub fn eglGetError() -> i32;
    }
}

macro_rules! xr_try {
    ($what:expr, $e:expr) => {{
        let r: xr::Result = $e;
        if r.into_raw() < 0 {
            return Err(format!("{} failed: {:?}", $what, r));
        }
        r
    }};
}

/// What the broker says the active runtime is.
struct BrokerRow {
    package: String,
    lib_dir: String,
    so: String,
    has_functions: i32,
}

fn abi() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else {
        "arm64-v8a"
    }
}

fn query_broker(vm: &JavaVM, activity: &JObject) -> Result<BrokerRow, String> {
    let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;
    let r = env.with_local_frame(32, |env| -> jni::errors::Result<Option<BrokerRow>> {
        let resolver = env.call_method(activity, "getContentResolver", "()Landroid/content/ContentResolver;", &[])?.l()?;
        let uri = env.new_string(format!("content://org.khronos.openxr.runtime_broker/openxr/1/abi/{}/runtimes/active", abi()))?;
        let uri = env.call_static_method("android/net/Uri", "parse", "(Ljava/lang/String;)Landroid/net/Uri;", &[(&uri).into()])?.l()?;
        let names = ["package_name", "native_lib_dir", "so_filename", "has_functions"];
        let cols = env.new_object_array(4, "java/lang/String", JObject::null())?;
        for (i, n) in names.iter().enumerate() {
            let s = env.new_string(n)?;
            env.set_object_array_element(&cols, i as i32, s)?;
        }
        let null = JObject::null();
        let cursor = env
            .call_method(
                &resolver,
                "query",
                "(Landroid/net/Uri;[Ljava/lang/String;Ljava/lang/String;[Ljava/lang/String;Ljava/lang/String;)Landroid/database/Cursor;",
                &[(&uri).into(), (&cols).into(), (&null).into(), (&null).into(), (&null).into()],
            )?
            .l()?;
        if cursor.is_null() {
            return Ok(None);
        }
        if !env.call_method(&cursor, "moveToFirst", "()Z", &[])?.z()? {
            env.call_method(&cursor, "close", "()V", &[])?;
            return Ok(None);
        }
        let mut col = |env: &mut jni::JNIEnv, name: &str| -> jni::errors::Result<i32> {
            let n = env.new_string(name)?;
            env.call_method(&cursor, "getColumnIndex", "(Ljava/lang/String;)I", &[(&n).into()])?.i()
        };
        let mut get = |env: &mut jni::JNIEnv, name: &str| -> jni::errors::Result<String> {
            let i = col(env, name)?;
            let s = env.call_method(&cursor, "getString", "(I)Ljava/lang/String;", &[i.into()])?.l()?;
            Ok(if s.is_null() { String::new() } else { env.get_string(&s.into())?.into() })
        };
        let package = get(env, "package_name")?;
        let lib_dir = get(env, "native_lib_dir")?;
        let so = get(env, "so_filename")?;
        let i = col(env, "has_functions")?;
        let has_functions = env.call_method(&cursor, "getInt", "(I)I", &[i.into()])?.i()?;
        env.call_method(&cursor, "close", "()V", &[])?;
        Ok(Some(BrokerRow { package, lib_dir, so, has_functions }))
    });
    match r {
        Ok(Some(row)) => Ok(row),
        Ok(None) => Err("the runtime broker offered no runtime".into()),
        Err(e) => {
            env.exception_describe().ok();
            env.exception_clear().ok();
            Err(format!("runtime broker query: {e} (is AstraVR installed?)"))
        }
    }
}

/// Loads the runtime as the Khronos loader does; returns its xrGetInstanceProcAddr.
/// Uses the Khronos OpenXR loader (libopenxr_loader.so in the app's own libraries), as an app
/// built with the loader AAR does: xrInitializeLoaderKHR, then everything through the loader's
/// xrGetInstanceProcAddr (which discovers and negotiates with the runtime on xrCreateInstance).
unsafe fn khronos_loader(vm: *mut c_void, context: *mut c_void) -> Result<Option<xr::pfn::GetInstanceProcAddr>, String> {
    let lib = libc::dlopen(c"libopenxr_loader.so".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
    if lib.is_null() {
        return Ok(None);
    }
    let sym = libc::dlsym(lib, c"xrGetInstanceProcAddr".as_ptr());
    if sym.is_null() {
        return Err("libopenxr_loader.so has no xrGetInstanceProcAddr".into());
    }
    let gipa: xr::pfn::GetInstanceProcAddr = std::mem::transmute(sym);
    let mut f: Option<xr::pfn::VoidFunction> = None;
    xr_try!("gipa(xrInitializeLoaderKHR)", gipa(xr::Instance::NULL, c"xrInitializeLoaderKHR".as_ptr(), &mut f));
    let init: xr::pfn::InitializeLoaderKHR = std::mem::transmute(f.ok_or("loader gave no xrInitializeLoaderKHR")?);
    let info = xr::LoaderInitInfoAndroidKHR {
        ty: xr::StructureType::LOADER_INIT_INFO_ANDROID_KHR,
        next: std::ptr::null(),
        application_vm: vm,
        application_context: context,
    };
    xr_try!("xrInitializeLoaderKHR (Khronos loader)", init(&info as *const _ as *const xr::LoaderInitInfoBaseHeaderKHR));
    log::info!("using the Khronos OpenXR loader");
    Ok(Some(gipa))
}

unsafe fn load_runtime(row: &BrokerRow, vm: *mut c_void, context: *mut c_void) -> Result<xr::pfn::GetInstanceProcAddr, String> {
    let path = format!("{}/{}", row.lib_dir, row.so);
    let cpath = CString::new(path.clone()).unwrap();
    let lib = libc::dlopen(cpath.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
    if lib.is_null() {
        let e = CStr::from_ptr(libc::dlerror()).to_string_lossy().into_owned();
        return Err(format!("dlopen {path}: {e}"));
    }
    log::info!("loaded runtime {path} from {} (has_functions {})", row.package, row.has_functions);
    let sym = |n: &str| {
        let c = CString::new(n).unwrap();
        libc::dlsym(lib, c.as_ptr())
    };
    // The loader forwards XR_KHR_loader_init before negotiating, if the runtime exports it.
    let init = sym("xrInitializeLoaderKHR");
    if !init.is_null() {
        let f: xr::pfn::InitializeLoaderKHR = std::mem::transmute(init);
        let info = xr::LoaderInitInfoAndroidKHR {
            ty: xr::StructureType::LOADER_INIT_INFO_ANDROID_KHR,
            next: std::ptr::null(),
            application_vm: vm,
            application_context: context,
        };
        xr_try!("xrInitializeLoaderKHR", f(&info as *const _ as *const xr::LoaderInitInfoBaseHeaderKHR));
    }
    let neg = sym("xrNegotiateLoaderRuntimeInterface");
    if neg.is_null() {
        return Err("runtime does not export xrNegotiateLoaderRuntimeInterface".into());
    }
    type Negotiate = unsafe extern "system" fn(*const xr::loader::XrNegotiateLoaderInfo, *mut xr::loader::XrNegotiateRuntimeRequest) -> xr::Result;
    let neg: Negotiate = std::mem::transmute(neg);
    let li = xr::loader::XrNegotiateLoaderInfo {
        ty: xr::loader::XrNegotiateLoaderInfo::TYPE,
        struct_version: xr::loader::XrNegotiateLoaderInfo::VERSION,
        struct_size: std::mem::size_of::<xr::loader::XrNegotiateLoaderInfo>(),
        min_interface_version: 1,
        max_interface_version: xr::loader::CURRENT_LOADER_RUNTIME_VERSION,
        min_api_version: xr::Version::new(1, 0, 0),
        max_api_version: xr::Version::new(1, 0x3ff, 0xfff),
    };
    let mut rr = xr::loader::XrNegotiateRuntimeRequest {
        ty: xr::loader::XrNegotiateRuntimeRequest::TYPE,
        struct_version: xr::loader::XrNegotiateRuntimeRequest::VERSION,
        struct_size: std::mem::size_of::<xr::loader::XrNegotiateRuntimeRequest>(),
        runtime_interface_version: 0,
        runtime_api_version: xr::Version::from_raw(0),
        get_instance_proc_addr: None,
    };
    xr_try!("xrNegotiateLoaderRuntimeInterface", neg(&li, &mut rr));
    let api = rr.runtime_api_version;
    log::info!(
        "negotiated: interface {}, API {}.{}.{}",
        rr.runtime_interface_version,
        api.major(),
        api.minor(),
        api.patch()
    );
    rr.get_instance_proc_addr.ok_or_else(|| "negotiation returned no xrGetInstanceProcAddr".into())
}

/// Function table, loaded through xrGetInstanceProcAddr.
macro_rules! fns {
    ($($field:ident : $ty:ident = $name:literal),* $(,)?) => {
        struct Fns { $($field: xr::pfn::$ty,)* }
        impl Fns {
            unsafe fn load(gipa: xr::pfn::GetInstanceProcAddr, instance: xr::Instance) -> Result<Self, String> {
                Ok(Self { $($field: {
                    let mut f = None;
                    let n = concat!($name, "\0");
                    xr_try!($name, gipa(instance, n.as_ptr() as *const c_char, &mut f));
                    std::mem::transmute::<xr::pfn::VoidFunction, xr::pfn::$ty>(f.ok_or(concat!($name, " is null"))?)
                },)* })
            }
        }
    };
}

fns! {
    destroy_instance: DestroyInstance = "xrDestroyInstance",
    get_instance_properties: GetInstanceProperties = "xrGetInstanceProperties",
    get_system: GetSystem = "xrGetSystem",
    get_system_properties: GetSystemProperties = "xrGetSystemProperties",
    enumerate_view_configuration_views: EnumerateViewConfigurationViews = "xrEnumerateViewConfigurationViews",
    enumerate_swapchain_formats: EnumerateSwapchainFormats = "xrEnumerateSwapchainFormats",
    get_gles_requirements: GetOpenGLESGraphicsRequirementsKHR = "xrGetOpenGLESGraphicsRequirementsKHR",
    create_session: CreateSession = "xrCreateSession",
    destroy_session: DestroySession = "xrDestroySession",
    begin_session: BeginSession = "xrBeginSession",
    end_session: EndSession = "xrEndSession",
    poll_event: PollEvent = "xrPollEvent",
    create_reference_space: CreateReferenceSpace = "xrCreateReferenceSpace",
    create_action_space: CreateActionSpace = "xrCreateActionSpace",
    locate_space: LocateSpace = "xrLocateSpace",
    create_swapchain: CreateSwapchain = "xrCreateSwapchain",
    enumerate_swapchain_images: EnumerateSwapchainImages = "xrEnumerateSwapchainImages",
    acquire_swapchain_image: AcquireSwapchainImage = "xrAcquireSwapchainImage",
    wait_swapchain_image: WaitSwapchainImage = "xrWaitSwapchainImage",
    release_swapchain_image: ReleaseSwapchainImage = "xrReleaseSwapchainImage",
    wait_frame: WaitFrame = "xrWaitFrame",
    begin_frame: BeginFrame = "xrBeginFrame",
    end_frame: EndFrame = "xrEndFrame",
    locate_views: LocateViews = "xrLocateViews",
    string_to_path: StringToPath = "xrStringToPath",
    create_action_set: CreateActionSet = "xrCreateActionSet",
    create_action: CreateAction = "xrCreateAction",
    suggest_bindings: SuggestInteractionProfileBindings = "xrSuggestInteractionProfileBindings",
    attach_action_sets: AttachSessionActionSets = "xrAttachSessionActionSets",
    sync_actions: SyncActions = "xrSyncActions",
    get_action_state_float: GetActionStateFloat = "xrGetActionStateFloat",
    get_action_state_pose: GetActionStatePose = "xrGetActionStatePose",
    apply_haptic_feedback: ApplyHapticFeedback = "xrApplyHapticFeedback",
    get_current_interaction_profile: GetCurrentInteractionProfile = "xrGetCurrentInteractionProfile",
    path_to_string: PathToString = "xrPathToString",
}

fn cstr<const N: usize>(s: &str) -> [c_char; N] {
    let mut out = [0 as c_char; N];
    for (d, b) in out.iter_mut().zip(s.bytes().take(N - 1)) {
        *d = b as c_char;
    }
    out
}

fn read(s: &[c_char]) -> String {
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    s[..end].iter().map(|&c| c as u8 as char).collect()
}

struct Swapchain {
    handle: xr::Swapchain,
    width: i32,
    height: i32,
    framebuffers: Vec<u32>,
}

impl Swapchain {
    unsafe fn new(f: &Fns, session: xr::Session, format: i64, width: u32, height: u32) -> Result<Self, String> {
        let info = xr::SwapchainCreateInfo {
            ty: xr::StructureType::SWAPCHAIN_CREATE_INFO,
            next: std::ptr::null(),
            create_flags: xr::SwapchainCreateFlags::EMPTY,
            usage_flags: xr::SwapchainUsageFlags::COLOR_ATTACHMENT | xr::SwapchainUsageFlags::SAMPLED,
            format,
            sample_count: 1,
            width,
            height,
            face_count: 1,
            array_size: 1,
            mip_count: 1,
        };
        let mut handle = xr::Swapchain::NULL;
        xr_try!("xrCreateSwapchain", (f.create_swapchain)(session, &info, &mut handle));
        let mut n = 0;
        xr_try!("xrEnumerateSwapchainImages", (f.enumerate_swapchain_images)(handle, 0, &mut n, std::ptr::null_mut()));
        let mut images = vec![
            xr::SwapchainImageOpenGLESKHR { ty: xr::StructureType::SWAPCHAIN_IMAGE_OPENGL_ES_KHR, next: std::ptr::null_mut(), image: 0 };
            n as usize
        ];
        xr_try!(
            "xrEnumerateSwapchainImages",
            (f.enumerate_swapchain_images)(handle, n, &mut n, images.as_mut_ptr() as *mut xr::SwapchainImageBaseHeader)
        );
        let mut framebuffers = vec![0u32; images.len()];
        gles::glGenFramebuffers(framebuffers.len() as i32, framebuffers.as_mut_ptr());
        for (fb, im) in framebuffers.iter().zip(&images) {
            gles::glBindFramebuffer(gles::FRAMEBUFFER, *fb);
            gles::glFramebufferTexture2D(gles::FRAMEBUFFER, gles::COLOR_ATTACHMENT0, gles::TEXTURE_2D, im.image, 0);
            let st = gles::glCheckFramebufferStatus(gles::FRAMEBUFFER);
            if st != gles::FRAMEBUFFER_COMPLETE {
                return Err(format!("swapchain image {} framebuffer incomplete: 0x{st:x}", im.image));
            }
        }
        gles::glBindFramebuffer(gles::FRAMEBUFFER, 0);
        log::info!("swapchain {width}x{height} format 0x{format:x}: {} images", images.len());
        Ok(Self { handle, width: width as i32, height: height as i32, framebuffers })
    }

    /// Acquires an image, binds its framebuffer, runs `draw`, releases.
    unsafe fn render(&self, f: &Fns, draw: impl FnOnce()) -> Result<(), String> {
        let mut i = 0;
        xr_try!("xrAcquireSwapchainImage", (f.acquire_swapchain_image)(self.handle, std::ptr::null(), &mut i));
        let wait = xr::SwapchainImageWaitInfo {
            ty: xr::StructureType::SWAPCHAIN_IMAGE_WAIT_INFO,
            next: std::ptr::null(),
            timeout: xr::Duration::INFINITE,
        };
        xr_try!("xrWaitSwapchainImage", (f.wait_swapchain_image)(self.handle, &wait));
        gles::glBindFramebuffer(gles::FRAMEBUFFER, self.framebuffers[i as usize]);
        gles::glViewport(0, 0, self.width, self.height);
        draw();
        gles::glBindFramebuffer(gles::FRAMEBUFFER, 0);
        xr_try!("xrReleaseSwapchainImage", (f.release_swapchain_image)(self.handle, std::ptr::null()));
        Ok(())
    }
}

/// A panel drawn with Android's Canvas, through `XR_KHR_android_surface_swapchain`.
struct SurfacePanel {
    handle: xr::Swapchain,
    surface: jni::objects::GlobalRef,
    width: i32,
    height: i32,
}

impl SurfacePanel {
    unsafe fn new(gipa: xr::pfn::GetInstanceProcAddr, vm: &JavaVM, instance: xr::Instance, session: xr::Session, width: i32, height: i32) -> Result<Self, String> {
        let mut f = None;
        xr_try!("gipa(xrCreateSwapchainAndroidSurfaceKHR)", gipa(instance, c"xrCreateSwapchainAndroidSurfaceKHR".as_ptr(), &mut f));
        let create: unsafe extern "system" fn(xr::Session, *const xr::SwapchainCreateInfo, *mut xr::Swapchain, *mut jni::sys::jobject) -> xr::Result =
            std::mem::transmute(f.ok_or("xrCreateSwapchainAndroidSurfaceKHR is null")?);
        // The extension wants everything but the size and usage left at zero.
        let info = xr::SwapchainCreateInfo {
            ty: xr::StructureType::SWAPCHAIN_CREATE_INFO,
            next: std::ptr::null(),
            create_flags: xr::SwapchainCreateFlags::EMPTY,
            usage_flags: xr::SwapchainUsageFlags::COLOR_ATTACHMENT | xr::SwapchainUsageFlags::SAMPLED,
            format: 0,
            sample_count: 0,
            width: width as u32,
            height: height as u32,
            face_count: 0,
            array_size: 0,
            mip_count: 0,
        };
        let env = vm.attach_current_thread_permanently().map_err(|e| e.to_string())?;
        let mut handle = xr::Swapchain::NULL;
        let mut obj: jni::sys::jobject = std::ptr::null_mut();
        xr_try!("xrCreateSwapchainAndroidSurfaceKHR", create(session, &info, &mut handle, &mut obj));
        if obj.is_null() {
            return Err("xrCreateSwapchainAndroidSurfaceKHR gave no Surface".into());
        }
        let surface = env.new_global_ref(JObject::from_raw(obj)).map_err(|e| e.to_string())?;
        log::info!("surface swapchain {width}x{height}");
        Ok(Self { handle, surface, width, height })
    }

    fn draw(&self, vm: &JavaVM) -> Result<(), String> {
        let mut env = vm.attach_current_thread_permanently().map_err(|e| e.to_string())?;
        let (w, h) = (self.width as f32, self.height as f32);
        let r = env.with_local_frame(16, |env| -> jni::errors::Result<()> {
            let canvas = env.call_method(&self.surface, "lockHardwareCanvas", "()Landroid/graphics/Canvas;", &[])?.l()?;
            let paint = env.new_object("android/graphics/Paint", "()V", &[])?;
            for (color, x1, y0, y1) in [(0xFFFF0000u32, w, 0.0, h / 2.0), (0xFFFFFF00, w, h / 2.0, h), (0xFFFFFFFF, w / 8.0, 0.0, h / 4.0)] {
                env.call_method(&paint, "setColor", "(I)V", &[(color as i32).into()])?;
                env.call_method(&canvas, "drawRect", "(FFFFLandroid/graphics/Paint;)V", &[0f32.into(), y0.into(), x1.into(), y1.into(), (&paint).into()])?;
            }
            env.call_method(&self.surface, "unlockCanvasAndPost", "(Landroid/graphics/Canvas;)V", &[(&canvas).into()])?;
            Ok(())
        });
        r.map_err(|e| {
            env.exception_describe().ok();
            env.exception_clear().ok();
            format!("drawing into the Surface: {e}")
        })
    }
}

fn quat_rotate(q: xr::Quaternionf, v: [f32; 3]) -> [f32; 3] {
    // v' = v + 2w(u x v) + 2 u x (u x v)
    let u = [q.x, q.y, q.z];
    let cross = |a: [f32; 3], b: [f32; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let t = cross(u, v).map(|x| 2.0 * x);
    let c = cross(u, t);
    [v[0] + q.w * t[0] + c[0], v[1] + q.w * t[1] + c[1], v[2] + q.w * t[2] + c[2]]
}

/// Where a world point lands in a view's image, as (x, y) in 0..1 (y up), if in front.
fn project(view: &xr::View, p: [f32; 3]) -> Option<(f32, f32)> {
    let q = view.pose.orientation;
    let inv = xr::Quaternionf { x: -q.x, y: -q.y, z: -q.z, w: q.w };
    let o = view.pose.position;
    let local = quat_rotate(inv, [p[0] - o.x, p[1] - o.y, p[2] - o.z]);
    if local[2] >= -0.01 {
        return None;
    }
    let (tx, ty) = (local[0] / -local[2], local[1] / -local[2]);
    let f = view.fov;
    let (l, r, u, d) = (f.angle_left.tan(), f.angle_right.tan(), f.angle_up.tan(), f.angle_down.tan());
    Some(((tx - l) / (r - l), (ty - d) / (u - d)))
}

#[no_mangle]
fn android_main(app: AndroidApp) {
    android_logger::init_once(android_logger::Config::default().with_tag("XrTest").with_max_level(log::LevelFilter::Info));
    match run(&app) {
        Ok(summary) => log::info!("XRTEST PASS: {summary}"),
        Err(e) => log::error!("XRTEST FAIL: {e}"),
    }
    // Stay alive until Android stops us, so the log can be read.
    loop {
        let mut destroy = false;
        app.poll_events(Some(Duration::from_millis(500)), |e| {
            if let PollEvent::Main(MainEvent::Destroy) = e {
                destroy = true;
            }
        });
        if destroy {
            break;
        }
    }
}

fn run(app: &AndroidApp) -> Result<String, String> {
    let vm_ptr = app.vm_as_ptr();
    let activity_ptr = app.activity_as_ptr();
    let vm = unsafe { JavaVM::from_raw(vm_ptr as *mut _) }.map_err(|e| e.to_string())?;
    let activity = unsafe { JObject::from_raw(activity_ptr as jni::sys::jobject) };

    // ---- the Khronos loader, if it was packaged with the app (build.py --loader); else find
    // and load the runtime the way the loader does
    let gipa = match unsafe { khronos_loader(vm_ptr, activity_ptr)? } {
        Some(gipa) => gipa,
        None => {
            let row = query_broker(&vm, &activity)?;
            log::info!("broker: package {}, lib {}/{}", row.package, row.lib_dir, row.so);
            unsafe { load_runtime(&row, vm_ptr, activity_ptr)? }
        }
    };

    unsafe {
        // ---- instance
        let mut create_instance: Option<xr::pfn::VoidFunction> = None;
        xr_try!("gipa(xrCreateInstance)", gipa(xr::Instance::NULL, c"xrCreateInstance".as_ptr(), &mut create_instance));
        let create_instance: xr::pfn::CreateInstance = std::mem::transmute(create_instance.ok_or("xrCreateInstance is null")?);
        let android = xr::InstanceCreateInfoAndroidKHR {
            ty: xr::StructureType::INSTANCE_CREATE_INFO_ANDROID_KHR,
            next: std::ptr::null(),
            application_vm: vm_ptr,
            application_activity: activity_ptr,
        };
        let exts = [c"XR_KHR_android_create_instance".as_ptr(), c"XR_KHR_opengl_es_enable".as_ptr(), c"XR_KHR_android_surface_swapchain".as_ptr()];
        let info = xr::InstanceCreateInfo {
            ty: xr::StructureType::INSTANCE_CREATE_INFO,
            next: &android as *const _ as *const c_void,
            create_flags: xr::InstanceCreateFlags::EMPTY,
            application_info: xr::ApplicationInfo {
                application_name: cstr("AstraVR XR test"),
                application_version: 1,
                engine_name: cstr("none"),
                engine_version: 0,
                api_version: xr::Version::new(1, 0, 0),
            },
            enabled_api_layer_count: 0,
            enabled_api_layer_names: std::ptr::null(),
            enabled_extension_count: exts.len() as u32,
            enabled_extension_names: exts.as_ptr(),
        };
        let mut instance = xr::Instance::NULL;
        xr_try!("xrCreateInstance", create_instance(&info, &mut instance));
        let f = Fns::load(gipa, instance)?;
        let mut props: xr::InstanceProperties = std::mem::zeroed();
        props.ty = xr::StructureType::INSTANCE_PROPERTIES;
        xr_try!("xrGetInstanceProperties", (f.get_instance_properties)(instance, &mut props));
        log::info!("runtime: {} {}.{}.{}", read(&props.runtime_name), props.runtime_version.major(), props.runtime_version.minor(), props.runtime_version.patch());

        // ---- system
        let sys_info = xr::SystemGetInfo { ty: xr::StructureType::SYSTEM_GET_INFO, next: std::ptr::null(), form_factor: xr::FormFactor::HEAD_MOUNTED_DISPLAY };
        let mut system = xr::SystemId::NULL;
        xr_try!("xrGetSystem", (f.get_system)(instance, &sys_info, &mut system));
        let mut sp: xr::SystemProperties = std::mem::zeroed();
        sp.ty = xr::StructureType::SYSTEM_PROPERTIES;
        xr_try!("xrGetSystemProperties", (f.get_system_properties)(instance, system, &mut sp));
        log::info!("system: {}", read(&sp.system_name));
        let mut n = 0;
        xr_try!("views", (f.enumerate_view_configuration_views)(instance, system, xr::ViewConfigurationType::PRIMARY_STEREO, 0, &mut n, std::ptr::null_mut()));
        let mut views_cfg = vec![std::mem::zeroed::<xr::ViewConfigurationView>(); n as usize];
        for v in &mut views_cfg {
            v.ty = xr::StructureType::VIEW_CONFIGURATION_VIEW;
        }
        xr_try!("views", (f.enumerate_view_configuration_views)(instance, system, xr::ViewConfigurationType::PRIMARY_STEREO, n, &mut n, views_cfg.as_mut_ptr()));
        if n != 2 {
            return Err(format!("{n} views (want 2)"));
        }
        // A third of the recommended size: plenty for the test, light on the emulator.
        let (ew, eh) = (views_cfg[0].recommended_image_rect_width / 3, views_cfg[0].recommended_image_rect_height / 3);
        log::info!("views: recommended {}x{}, rendering {ew}x{eh}", views_cfg[0].recommended_image_rect_width, views_cfg[0].recommended_image_rect_height);
        let mut req: xr::GraphicsRequirementsOpenGLESKHR = std::mem::zeroed();
        req.ty = xr::StructureType::GRAPHICS_REQUIREMENTS_OPENGL_ES_KHR;
        xr_try!("xrGetOpenGLESGraphicsRequirementsKHR", (f.get_gles_requirements)(instance, system, &mut req));

        // ---- EGL: the app's own context, current before xrCreateSession (as DroidDeck does)
        let display = gles::eglGetDisplay(std::ptr::null_mut());
        gles::eglInitialize(display, std::ptr::null_mut(), std::ptr::null_mut());
        gles::eglBindAPI(0x30A0); // EGL_OPENGL_ES_API
        let attribs = [0x3024, 8, 0x3023, 8, 0x3022, 8, 0x3021, 8, 0x3040, 0x40 /* ES3 */, 0x3033, 0x1 /* PBUFFER */, 0x3038];
        let mut config = std::ptr::null_mut();
        let mut nc = 0;
        if gles::eglChooseConfig(display, attribs.as_ptr(), &mut config, 1, &mut nc) == 0 || nc == 0 {
            return Err("no EGL config".into());
        }
        let context = gles::eglCreateContext(display, config, std::ptr::null_mut(), [0x3098, 3, 0x3038].as_ptr());
        let pbuffer = gles::eglCreatePbufferSurface(display, config, [0x3057, 16, 0x3056, 16, 0x3038].as_ptr());
        if context.is_null() || gles::eglMakeCurrent(display, pbuffer, pbuffer, context) == 0 {
            return Err(format!("EGL context: 0x{:x}", gles::eglGetError()));
        }

        // ---- session
        let binding = xr::GraphicsBindingOpenGLESAndroidKHR {
            ty: xr::StructureType::GRAPHICS_BINDING_OPENGL_ES_ANDROID_KHR,
            next: std::ptr::null(),
            display,
            config,
            context,
        };
        let si = xr::SessionCreateInfo {
            ty: xr::StructureType::SESSION_CREATE_INFO,
            next: &binding as *const _ as *const c_void,
            create_flags: xr::SessionCreateFlags::EMPTY,
            system_id: system,
        };
        let mut session = xr::Session::NULL;
        xr_try!("xrCreateSession", (f.create_session)(instance, &si, &mut session));
        let space = |t: xr::ReferenceSpaceType| -> Result<xr::Space, String> {
            let i = xr::ReferenceSpaceCreateInfo {
                ty: xr::StructureType::REFERENCE_SPACE_CREATE_INFO,
                next: std::ptr::null(),
                reference_space_type: t,
                pose_in_reference_space: xr::Posef::IDENTITY,
            };
            let mut s = xr::Space::NULL;
            xr_try!("xrCreateReferenceSpace", (f.create_reference_space)(session, &i, &mut s));
            Ok(s)
        };
        let local = space(xr::ReferenceSpaceType::LOCAL)?;
        let view_space = space(xr::ReferenceSpaceType::VIEW)?;

        // ---- actions (DroidDeck binds the same Touch paths)
        let path = |s: &str| -> Result<xr::Path, String> {
            let c = CString::new(s).unwrap();
            let mut p = xr::Path::NULL;
            xr_try!(s, (f.string_to_path)(instance, c.as_ptr(), &mut p));
            Ok(p)
        };
        let hands = [path("/user/hand/left")?, path("/user/hand/right")?];
        let asi = xr::ActionSetCreateInfo {
            ty: xr::StructureType::ACTION_SET_CREATE_INFO,
            next: std::ptr::null(),
            action_set_name: cstr("test"),
            localized_action_set_name: cstr("Test"),
            priority: 0,
        };
        let mut set = xr::ActionSet::NULL;
        xr_try!("xrCreateActionSet", (f.create_action_set)(instance, &asi, &mut set));
        let action = |name: &str, ty: xr::ActionType| -> Result<xr::Action, String> {
            let i = xr::ActionCreateInfo {
                ty: xr::StructureType::ACTION_CREATE_INFO,
                next: std::ptr::null(),
                action_name: cstr(name),
                action_type: ty,
                count_subaction_paths: 2,
                subaction_paths: hands.as_ptr(),
                localized_action_name: cstr(name),
            };
            let mut a = xr::Action::NULL;
            xr_try!("xrCreateAction", (f.create_action)(set, &i, &mut a));
            Ok(a)
        };
        let trigger = action("trigger", xr::ActionType::FLOAT_INPUT)?;
        let grip = action("grip_pose", xr::ActionType::POSE_INPUT)?;
        let buzz = action("vibration", xr::ActionType::VIBRATION_OUTPUT)?;
        let mut bindings = Vec::new();
        for side in ["left", "right"] {
            bindings.push(xr::ActionSuggestedBinding { action: trigger, binding: path(&format!("/user/hand/{side}/input/trigger/value"))? });
            bindings.push(xr::ActionSuggestedBinding { action: grip, binding: path(&format!("/user/hand/{side}/input/grip/pose"))? });
            bindings.push(xr::ActionSuggestedBinding { action: buzz, binding: path(&format!("/user/hand/{side}/output/haptic"))? });
        }
        let sb = xr::InteractionProfileSuggestedBinding {
            ty: xr::StructureType::INTERACTION_PROFILE_SUGGESTED_BINDING,
            next: std::ptr::null(),
            interaction_profile: path("/interaction_profiles/oculus/touch_controller")?,
            count_suggested_bindings: bindings.len() as u32,
            suggested_bindings: bindings.as_ptr(),
        };
        xr_try!("xrSuggestInteractionProfileBindings", (f.suggest_bindings)(instance, &sb));
        let ai = xr::SessionActionSetsAttachInfo {
            ty: xr::StructureType::SESSION_ACTION_SETS_ATTACH_INFO,
            next: std::ptr::null(),
            count_action_sets: 1,
            action_sets: &set,
        };
        xr_try!("xrAttachSessionActionSets", (f.attach_action_sets)(session, &ai));
        let mut grip_spaces = Vec::new();
        for h in hands {
            let i = xr::ActionSpaceCreateInfo {
                ty: xr::StructureType::ACTION_SPACE_CREATE_INFO,
                next: std::ptr::null(),
                action: grip,
                subaction_path: h,
                pose_in_action_space: xr::Posef::IDENTITY,
            };
            let mut s = xr::Space::NULL;
            xr_try!("xrCreateActionSpace", (f.create_action_space)(session, &i, &mut s));
            grip_spaces.push(s);
        }

        // ---- swapchains: sRGB eyes (as DroidDeck), an RGBA8 quad
        let mut nf = 0;
        xr_try!("formats", (f.enumerate_swapchain_formats)(session, 0, &mut nf, std::ptr::null_mut()));
        let mut formats = vec![0i64; nf as usize];
        xr_try!("formats", (f.enumerate_swapchain_formats)(session, nf, &mut nf, formats.as_mut_ptr()));
        log::info!("swapchain formats: {:x?}", formats);
        if !formats.contains(&0x8C43) {
            return Err("no GL_SRGB8_ALPHA8 swapchain format".into());
        }
        let eyes = [Swapchain::new(&f, session, 0x8C43, ew, eh)?, Swapchain::new(&f, session, 0x8C43, ew, eh)?];
        let quad = Swapchain::new(&f, session, 0x8058, 256, 128)?;

        let panel = SurfacePanel::new(gipa, &vm, instance, session, 256, 128)?;

        // ---- frame loop
        let start = Instant::now();
        let mut running = false;
        let mut frames = 0u64;
        let mut rendered = 0u64;
        let mut focused_frames = 0u64;
        // Frames in which, while focused, the right grip located with a valid position.
        let mut grip_frames = 0u64;
        let mut grip_last = xr::Vector3f { x: 0.0, y: 0.0, z: 0.0 };
        let mut world_point: Option<[f32; 3]> = None;
        let mut last_log = Instant::now();
        let mut max_trigger = 0f32;
        // Trigger pulls seen (a pull is the trigger crossing 0.9); each sends a haptic pulse.
        let mut pulls = 0u32;
        let mut pulled = [false; 2];
        let mut profile_logged = false;
        let mut state = xr::SessionState::UNKNOWN;
        while start.elapsed() < Duration::from_secs(600) {
            app.poll_events(Some(Duration::ZERO), |_| {});
            loop {
                let mut ev: xr::EventDataBuffer = std::mem::zeroed();
                ev.ty = xr::StructureType::EVENT_DATA_BUFFER;
                let r = (f.poll_event)(instance, &mut ev);
                if r != xr::Result::SUCCESS {
                    break;
                }
                match ev.ty {
                    xr::StructureType::EVENT_DATA_SESSION_STATE_CHANGED => {
                        let e = &*(&ev as *const _ as *const xr::EventDataSessionStateChanged);
                        state = e.state;
                        log::info!("session state {:?}", e.state);
                        match e.state {
                            xr::SessionState::READY => {
                                let bi = xr::SessionBeginInfo {
                                    ty: xr::StructureType::SESSION_BEGIN_INFO,
                                    next: std::ptr::null(),
                                    primary_view_configuration_type: xr::ViewConfigurationType::PRIMARY_STEREO,
                                };
                                xr_try!("xrBeginSession", (f.begin_session)(session, &bi));
                                running = true;
                            }
                            xr::SessionState::STOPPING => {
                                xr_try!("xrEndSession", (f.end_session)(session));
                                running = false;
                            }
                            xr::SessionState::EXITING | xr::SessionState::LOSS_PENDING => {
                                return Err(format!("session ended ({:?}) after {frames} frames", e.state));
                            }
                            _ => {}
                        }
                    }
                    xr::StructureType::EVENT_DATA_INTERACTION_PROFILE_CHANGED => {
                        let mut ps = xr::InteractionProfileState { ty: xr::StructureType::INTERACTION_PROFILE_STATE, next: std::ptr::null_mut(), interaction_profile: xr::Path::NULL };
                        xr_try!("xrGetCurrentInteractionProfile", (f.get_current_interaction_profile)(session, hands[1], &mut ps));
                        let mut buf = [0 as c_char; 128];
                        let mut len = 0;
                        if ps.interaction_profile != xr::Path::NULL {
                            (f.path_to_string)(instance, ps.interaction_profile, 128, &mut len, buf.as_mut_ptr());
                        }
                        log::info!("interaction profile: {}", read(&buf));
                        profile_logged = true;
                    }
                    other => log::info!("event {other:?}"),
                }
            }
            if !running {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            let mut fs = xr::FrameState { ty: xr::StructureType::FRAME_STATE, next: std::ptr::null_mut(), predicted_display_time: xr::Time::from_nanos(0), predicted_display_period: xr::Duration::from_nanos(0), should_render: xr::FALSE };
            xr_try!("xrWaitFrame", (f.wait_frame)(session, std::ptr::null(), &mut fs));
            xr_try!("xrBeginFrame", (f.begin_frame)(session, std::ptr::null()));
            frames += 1;
            let t = fs.predicted_display_time;

            // Input, only while focused (as DroidDeck).
            if state == xr::SessionState::FOCUSED {
                focused_frames += 1;
                let active = xr::ActiveActionSet { action_set: set, subaction_path: xr::Path::NULL };
                let sync = xr::ActionsSyncInfo { ty: xr::StructureType::ACTIONS_SYNC_INFO, next: std::ptr::null(), count_active_action_sets: 1, active_action_sets: &active };
                xr_try!("xrSyncActions", (f.sync_actions)(session, &sync));
                let mut grip = xr::SpaceLocation { ty: xr::StructureType::SPACE_LOCATION, next: std::ptr::null_mut(), location_flags: xr::SpaceLocationFlags::EMPTY, pose: xr::Posef::IDENTITY };
                xr_try!("xrLocateSpace", (f.locate_space)(grip_spaces[1], local, t, &mut grip));
                if grip.location_flags.contains(xr::SpaceLocationFlags::POSITION_VALID) {
                    grip_frames += 1;
                    grip_last = grip.pose.position;
                }
                for h in hands {
                    let gi = xr::ActionStateGetInfo { ty: xr::StructureType::ACTION_STATE_GET_INFO, next: std::ptr::null(), action: trigger, subaction_path: h };
                    let mut st: xr::ActionStateFloat = std::mem::zeroed();
                    st.ty = xr::StructureType::ACTION_STATE_FLOAT;
                    xr_try!("xrGetActionStateFloat", (f.get_action_state_float)(session, &gi, &mut st));
                    max_trigger = max_trigger.max(st.current_state);
                    let i = if h == hands[0] { 0 } else { 1 };
                    if st.current_state > 0.9 && !pulled[i] {
                        pulls += 1;
                        let hi = xr::HapticActionInfo { ty: xr::StructureType::HAPTIC_ACTION_INFO, next: std::ptr::null(), action: buzz, subaction_path: h };
                        let v = xr::HapticVibration { ty: xr::StructureType::HAPTIC_VIBRATION, next: std::ptr::null(), duration: xr::Duration::from_nanos(100_000_000), frequency: 0.0, amplitude: 0.8 };
                        xr_try!("xrApplyHapticFeedback", (f.apply_haptic_feedback)(session, &hi, &v as *const _ as *const xr::HapticBaseHeader));
                        log::info!("trigger pull {pulls}: sent a haptic pulse");
                    }
                    pulled[i] = st.current_state > 0.9;
                }
            }

            let mut layers: Vec<*const xr::CompositionLayerBaseHeader> = Vec::new();
            let mut proj_views = [std::mem::zeroed::<xr::CompositionLayerProjectionView>(); 2];
            let quad_layer;
            let panel_layer;
            let proj;
            if fs.should_render.into() {
                let vli = xr::ViewLocateInfo { ty: xr::StructureType::VIEW_LOCATE_INFO, next: std::ptr::null(), view_configuration_type: xr::ViewConfigurationType::PRIMARY_STEREO, display_time: t, space: local };
                let mut vs = xr::ViewState { ty: xr::StructureType::VIEW_STATE, next: std::ptr::null_mut(), view_state_flags: xr::ViewStateFlags::EMPTY };
                let mut views = [xr::View { ty: xr::StructureType::VIEW, next: std::ptr::null_mut(), pose: xr::Posef::IDENTITY, fov: std::mem::zeroed() }; 2];
                let mut vn = 0;
                xr_try!("xrLocateViews", (f.locate_views)(session, &vli, &mut vs, 2, &mut vn, views.as_mut_ptr()));
                // The marker: 2 m ahead of where the head first was, at eye height.
                let wp = *world_point.get_or_insert_with(|| {
                    let p = views[0].pose.position;
                    let fwd = quat_rotate(views[0].pose.orientation, [0.0, 0.0, -2.0]);
                    [p.x + fwd[0], p.y, p.z + fwd[2]]
                });
                for eye in 0..2 {
                    let sc = &eyes[eye];
                    let v = views[eye];
                    sc.render(&f, || {
                        gles::glDisable(gles::SCISSOR_TEST);
                        if eye == 0 {
                            gles::glClearColor(0.02, 0.03, 0.12, 1.0);
                        } else {
                            gles::glClearColor(0.12, 0.02, 0.03, 1.0);
                        }
                        gles::glClear(gles::COLOR_BUFFER_BIT);
                        if let Some((x, y)) = project(&v, wp) {
                            let s = (sc.height / 12).max(4);
                            gles::glEnable(gles::SCISSOR_TEST);
                            gles::glScissor((x * sc.width as f32) as i32 - s / 2, (y * sc.height as f32) as i32 - s / 2, s, s);
                            gles::glClearColor(1.0, 1.0, 1.0, 1.0);
                            gles::glClear(gles::COLOR_BUFFER_BIT);
                            gles::glDisable(gles::SCISSOR_TEST);
                        }
                    })?;
                    proj_views[eye] = xr::CompositionLayerProjectionView {
                        ty: xr::StructureType::COMPOSITION_LAYER_PROJECTION_VIEW,
                        next: std::ptr::null(),
                        pose: v.pose,
                        fov: v.fov,
                        sub_image: xr::SwapchainSubImage {
                            swapchain: sc.handle,
                            image_rect: xr::Rect2Di { offset: xr::Offset2Di { x: 0, y: 0 }, extent: xr::Extent2Di { width: sc.width, height: sc.height } },
                            image_array_index: 0,
                        },
                    };
                }
                // Quad: redrawn once a second only; in between it is resubmitted as is.
                if rendered % 72 == 0 {
                    let pulse = (start.elapsed().as_secs_f32() * 2.0).sin() * 0.5 + 0.5;
                    quad.render(&f, || {
                        gles::glDisable(gles::SCISSOR_TEST);
                        gles::glClearColor(0.0, 0.5 + 0.3 * pulse, 0.2, 0.8);
                        gles::glClear(gles::COLOR_BUFFER_BIT);
                    })?;
                }
                proj = xr::CompositionLayerProjection {
                    ty: xr::StructureType::COMPOSITION_LAYER_PROJECTION,
                    next: std::ptr::null(),
                    layer_flags: xr::CompositionLayerFlags::EMPTY,
                    space: local,
                    view_count: 2,
                    views: proj_views.as_ptr(),
                };
                quad_layer = xr::CompositionLayerQuad {
                    ty: xr::StructureType::COMPOSITION_LAYER_QUAD,
                    next: std::ptr::null(),
                    layer_flags: xr::CompositionLayerFlags::BLEND_TEXTURE_SOURCE_ALPHA,
                    space: local,
                    eye_visibility: xr::EyeVisibility::BOTH,
                    sub_image: xr::SwapchainSubImage {
                        swapchain: quad.handle,
                        image_rect: xr::Rect2Di { offset: xr::Offset2Di { x: 0, y: 0 }, extent: xr::Extent2Di { width: quad.width, height: quad.height } },
                        image_array_index: 0,
                    },
                    pose: xr::Posef { orientation: xr::Quaternionf::IDENTITY, position: xr::Vector3f { x: 0.0, y: -0.3, z: -1.0 } },
                    size: xr::Extent2Df { width: 0.5, height: 0.25 },
                };
                // The panel is submitted before it is first drawn into: the runtime leaves it out
                // until then. After that it is redrawn a few times a second, as a UI would be.
                if rendered >= 10 && rendered % 10 == 0 {
                    panel.draw(&vm)?;
                }
                panel_layer = xr::CompositionLayerQuad {
                    sub_image: xr::SwapchainSubImage {
                        swapchain: panel.handle,
                        image_rect: xr::Rect2Di { offset: xr::Offset2Di { x: 0, y: 0 }, extent: xr::Extent2Di { width: panel.width, height: panel.height } },
                        image_array_index: 0,
                    },
                    pose: xr::Posef { orientation: xr::Quaternionf::IDENTITY, position: xr::Vector3f { x: 0.0, y: 0.3, z: -1.0 } },
                    ..quad_layer
                };
                layers.push(&proj as *const _ as *const xr::CompositionLayerBaseHeader);
                layers.push(&panel_layer as *const _ as *const xr::CompositionLayerBaseHeader);
                layers.push(&quad_layer as *const _ as *const xr::CompositionLayerBaseHeader);
                rendered += 1;
            }
            let fe = xr::FrameEndInfo {
                ty: xr::StructureType::FRAME_END_INFO,
                next: std::ptr::null(),
                display_time: t,
                environment_blend_mode: xr::EnvironmentBlendMode::OPAQUE,
                layer_count: layers.len() as u32,
                layers: layers.as_ptr(),
            };
            xr_try!("xrEndFrame", (f.end_frame)(session, &fe));
            gles::glFlush();

            if last_log.elapsed() > Duration::from_secs(5) {
                last_log = Instant::now();
                let mut loc = xr::SpaceLocation { ty: xr::StructureType::SPACE_LOCATION, next: std::ptr::null_mut(), location_flags: xr::SpaceLocationFlags::EMPTY, pose: xr::Posef::IDENTITY };
                xr_try!("xrLocateSpace", (f.locate_space)(view_space, local, t, &mut loc));
                let mut hand_loc = loc;
                xr_try!("xrLocateSpace", (f.locate_space)(grip_spaces[1], local, t, &mut hand_loc));
                let p = loc.pose.position;
                let hp = hand_loc.pose.position;
                log::info!(
                    "{frames} frames ({rendered} rendered, {focused_frames} focused, right grip tracked in {grip_frames}, last ({:.2},{:.2},{:.2})) in {:.0}s; head ({:.2},{:.2},{:.2}); right grip {} ({:.2},{:.2},{:.2}); max trigger {max_trigger:.2}; gl error 0x{:x}",
                    grip_last.x, grip_last.y, grip_last.z,
                    start.elapsed().as_secs_f32(),
                    p.x, p.y, p.z,
                    if hand_loc.location_flags.contains(xr::SpaceLocationFlags::POSITION_VALID) { "tracked" } else { "untracked" },
                    hp.x, hp.y, hp.z,
                    gles::glGetError()
                );
                if frames >= 300 && rendered > 0 {
                    log::info!("XRTEST PASS: {frames} frames, {rendered} rendered, profile event {}", profile_logged);
                }
            }
        }
        (f.destroy_session)(session);
        (f.destroy_instance)(instance);
        Ok(format!("{frames} frames"))
    }
}
