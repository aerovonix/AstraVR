//! A VrApi driver for Quest apps built on Meta's VrApi (the pre-OpenXR mobile API).
//!
//! Such apps ship a small loader, `libvrapi.so`. On `vrapi_Initialize` it calls
//! `com.oculus.systemdriver.DriverLoader.load64Ext`, takes the returned pointer as
//! `void *lookup(const char *name)` and asks it for every `vrapi_*` function; a single
//! null answer fails initialization. `lookup` therefore answers every name.
//!
//! Struct layouts follow the public VrApi headers (Oculus Mobile SDK); sizes are asserted.
//! Functions not yet implemented log their raw arguments, which is how the next ones to
//! implement are chosen.

use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr};
use std::sync::Mutex;

// ---- Types (VrApi_Types.h) ----

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Vector3f {
    x: f32,
    y: f32,
    z: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Quatf {
    x: f32,
    y: f32,
    z: f32,
    w: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Posef {
    orientation: Quatf,
    position: Vector3f,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Matrix4f {
    /// Row-major.
    m: [[f32; 4]; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RigidBodyPosef {
    pose: Posef,
    angular_velocity: Vector3f,
    linear_velocity: Vector3f,
    angular_acceleration: Vector3f,
    linear_acceleration: Vector3f,
    _pad: u32,
    time_in_seconds: f64,
    prediction_in_seconds: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct EyeMatrices {
    projection: Matrix4f,
    view: Matrix4f,
}

#[repr(C)]
struct Tracking2 {
    status: u32,
    _pad: u32,
    head_pose: RigidBodyPosef,
    eye: [EyeMatrices; 2],
}

#[repr(C)]
struct Tracking {
    status: u32,
    _pad: u32,
    head_pose: RigidBodyPosef,
}

#[repr(C)]
struct Java {
    vm: *mut c_void,
    env: *mut c_void,
    activity: *mut c_void,
}

#[repr(C)]
struct InitParms {
    ty: i32,
    product_version: i32,
    major_version: i32,
    minor_version: i32,
    patch_version: i32,
    graphics_api: i32,
    java: Java,
}

#[repr(C)]
struct ModeParms {
    ty: i32,
    flags: u32,
    java: Java,
    display: u64,
    window_surface: u64,
    share_context: u64,
}

const _: () = assert!(std::mem::size_of::<Posef>() == 28);
const _: () = assert!(std::mem::size_of::<RigidBodyPosef>() == 96);
const _: () = assert!(std::mem::size_of::<Tracking2>() == 360);
const _: () = assert!(std::mem::size_of::<Tracking>() == 104);
const _: () = assert!(std::mem::size_of::<InitParms>() == 48);
const _: () = assert!(std::mem::size_of::<ModeParms>() == 56);

const TRACKING_ORIENTATION: u32 = 0x1;
const TRACKING_POSITION: u32 = 0x2;
const TRACKING_HMD_CONNECTED: u32 = 0x80;

// ---- The headset AstraVR presents (until the connected headset's values are wired in) ----

/// `VRAPI_DEVICE_TYPE_OCULUSQUEST2`.
const DEVICE_TYPE_QUEST2: i32 = 320;
const EYE_WIDTH: i32 = 1440;
const EYE_HEIGHT: i32 = 1584;
const REFRESH_HZ: f32 = 72.0;
const FOV_DEGREES: f32 = 90.0;
const IPD_METERS: f32 = 0.063;
const NEAR_Z: f32 = 0.1;

// ---- Implemented functions ----

fn now_seconds() -> f64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as f64 + ts.tv_nsec as f64 * 1e-9
}

extern "C" fn get_version_string() -> *const c_char {
    c"1.1.64.0-AstraVR".as_ptr()
}

extern "C" fn get_time_in_seconds() -> f64 {
    now_seconds()
}

extern "C" fn initialize(parms: *const InitParms) -> i32 {
    if let Some(p) = unsafe { parms.as_ref() } {
        log::info!(
            "vrapi_Initialize: app built against VrApi {}.{}.{}.{}, graphics API 0x{:x}",
            p.product_version, p.major_version, p.minor_version, p.patch_version, p.graphics_api
        );
    }
    0 // VRAPI_INITIALIZE_SUCCESS
}

extern "C" fn shutdown() {
    log::info!("vrapi_Shutdown");
}

extern "C" fn get_system_property_int(_java: *const Java, prop: i32) -> i32 {
    let v = match prop {
        0 => DEVICE_TYPE_QUEST2,
        1 => 4,               // MAX_FULLSPEED_FRAMEBUFFER_SAMPLES
        2 => EYE_WIDTH * 2,   // DISPLAY_PIXELS_WIDE
        3 => EYE_HEIGHT,      // DISPLAY_PIXELS_HIGH
        4 => REFRESH_HZ as i32,
        5 => EYE_WIDTH,       // SUGGESTED_EYE_TEXTURE_WIDTH
        6 => EYE_HEIGHT,
        15 => 2,              // DOMINANT_HAND: right
        128 | 129 => 1,       // MULTIVIEW_AVAILABLE, SRGB_LAYER_SOURCE_AVAILABLE
        _ => 0,
    };
    once(&format!("vrapi_GetSystemPropertyInt({prop})"), || log::info!("vrapi_GetSystemPropertyInt({prop}) -> {v}"));
    v
}

extern "C" fn get_system_property_float(_java: *const Java, prop: i32) -> f32 {
    let v = match prop {
        4 => REFRESH_HZ,
        7 | 8 => FOV_DEGREES,
        _ => 0.0,
    };
    once(&format!("vrapi_GetSystemPropertyFloat({prop})"), || log::info!("vrapi_GetSystemPropertyFloat({prop}) -> {v}"));
    v
}

extern "C" fn get_system_property_string(_java: *const Java, prop: i32) -> *const c_char {
    once(&format!("vrapi_GetSystemPropertyString({prop})"), || log::info!("vrapi_GetSystemPropertyString({prop})"));
    c"".as_ptr()
}

extern "C" fn get_system_status_int(_java: *const Java, status: i32) -> i32 {
    let v = match status {
        1 => 1, // MOUNTED
        _ => 0,
    };
    once(&format!("vrapi_GetSystemStatusInt({status})"), || log::info!("vrapi_GetSystemStatusInt({status}) -> {v}"));
    v
}

extern "C" fn get_system_status_float(_java: *const Java, status: i32) -> f32 {
    once(&format!("vrapi_GetSystemStatusFloat({status})"), || log::info!("vrapi_GetSystemStatusFloat({status})"));
    0.0
}

extern "C" fn get_property_int(_ovr: *mut c_void, prop: i32) -> i32 {
    once(&format!("vrapi_GetPropertyInt({prop})"), || log::info!("vrapi_GetPropertyInt({prop})"));
    0
}

/// What `vrapi_EnterVrMode` hands back: an opaque handle the app passes to later calls.
struct Mobile {
    _entered_at: f64,
}

extern "C" fn enter_vr_mode(parms: *const ModeParms) -> *mut c_void {
    if let Some(p) = unsafe { parms.as_ref() } {
        log::info!(
            "vrapi_EnterVrMode: flags 0x{:x}, display 0x{:x}, window 0x{:x}, share context 0x{:x}",
            p.flags, p.display, p.window_surface, p.share_context
        );
    }
    Box::into_raw(Box::new(Mobile { _entered_at: now_seconds() })) as *mut c_void
}

extern "C" fn leave_vr_mode(ovr: *mut c_void) {
    log::info!("vrapi_LeaveVrMode");
    if !ovr.is_null() {
        drop(unsafe { Box::from_raw(ovr as *mut Mobile) });
    }
}

extern "C" fn get_predicted_display_time(_ovr: *mut c_void, _frame_index: i64) -> f64 {
    now_seconds() + 1.0 / REFRESH_HZ as f64
}

fn head_pose(time: f64) -> RigidBodyPosef {
    RigidBodyPosef {
        pose: Posef { orientation: Quatf { x: 0.0, y: 0.0, z: 0.0, w: 1.0 }, position: Vector3f::default() },
        angular_velocity: Vector3f::default(),
        linear_velocity: Vector3f::default(),
        angular_acceleration: Vector3f::default(),
        linear_acceleration: Vector3f::default(),
        _pad: 0,
        time_in_seconds: time,
        prediction_in_seconds: 0.0,
    }
}

/// Projection with an infinite far plane, as VrApi's `ovrMatrix4f_CreateProjectionFov` makes it.
fn projection(fov_degrees: f32) -> Matrix4f {
    let t = (fov_degrees.to_radians() * 0.5).tan();
    let (half_w, half_h) = (NEAR_Z * t, NEAR_Z * t);
    Matrix4f {
        m: [
            [NEAR_Z / half_w, 0.0, 0.0, 0.0],
            [0.0, NEAR_Z / half_h, 0.0, 0.0],
            [0.0, 0.0, -1.0, -2.0 * NEAR_Z],
            [0.0, 0.0, -1.0, 0.0],
        ],
    }
}

/// View matrix of an eye at `eye_x` along the (identity) head's X axis.
fn view(eye_x: f32) -> Matrix4f {
    Matrix4f {
        m: [[1.0, 0.0, 0.0, -eye_x], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]],
    }
}

/// `ovrTracking2` is returned by value; on AArch64 that means through the x8 result pointer.
extern "C" fn get_predicted_tracking2(_ovr: *mut c_void, time: f64) -> Tracking2 {
    let p = projection(FOV_DEGREES);
    Tracking2 {
        status: TRACKING_ORIENTATION | TRACKING_POSITION | TRACKING_HMD_CONNECTED,
        _pad: 0,
        head_pose: head_pose(time),
        eye: [
            EyeMatrices { projection: p, view: view(-IPD_METERS * 0.5) },
            EyeMatrices { projection: p, view: view(IPD_METERS * 0.5) },
        ],
    }
}

extern "C" fn get_predicted_tracking(_ovr: *mut c_void, time: f64) -> Tracking {
    Tracking { status: TRACKING_ORIENTATION | TRACKING_POSITION | TRACKING_HMD_CONNECTED, _pad: 0, head_pose: head_pose(time) }
}

// ---- Not yet implemented: log the call ----

static CALLS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

/// Runs `f` the first time `key` is seen.
fn once(key: &str, f: impl FnOnce()) {
    let mut calls = CALLS.lock().unwrap();
    let n = calls.get_or_insert_with(HashMap::new).entry(key.to_string()).or_insert(0);
    *n += 1;
    if *n == 1 {
        f();
    }
}

fn trace(name: &str, args: [u64; 6]) {
    let mut calls = CALLS.lock().unwrap();
    let n = calls.get_or_insert_with(HashMap::new).entry(name.to_string()).or_insert(0);
    *n += 1;
    // The first few calls in full, then a count now and then.
    if *n <= 3 {
        log::info!(
            "{name}(0x{:x}, 0x{:x}, 0x{:x}, 0x{:x}, 0x{:x}, 0x{:x}) [not implemented]",
            args[0], args[1], args[2], args[3], args[4], args[5]
        );
    } else if n.is_power_of_two() {
        log::info!("{name}: {n} calls");
    }
}

macro_rules! logged {
    ($($name:ident),* $(,)?) => {
        $(
            #[allow(non_snake_case)]
            extern "C" fn $name(a: u64, b: u64, c: u64, d: u64, e: u64, f: u64) -> u64 {
                trace(stringify!($name), [a, b, c, d, e, f]);
                0
            }
        )*
        fn logged_functions() -> Vec<(&'static str, usize)> {
            vec![$((stringify!($name), $name as *const () as usize)),*]
        }
    };
}

// Every function the VrApi loader stub asks for, apart from those implemented above.
logged!(
    ovr_GetLocalPreferenceValueForKey, ovr_SetLocalPreferenceValueForKey,
    vrapi_AnchorKeyboardOverlay, vrapi_BeginCaptureSection, vrapi_BeginFrame,
    vrapi_BodyConfigBodyTracking, vrapi_BodyGetPose, vrapi_BodyGetSkeleton, vrapi_BodyGetState,
    vrapi_BodyOverridePoseInputs, vrapi_BodySetOffsetPoseInputs, vrapi_CaptureScalar,
    vrapi_CloseKeyboardOverlay, vrapi_CreateAndroidSurfaceSwapChain, vrapi_CreateAndroidSurfaceSwapChain2,
    vrapi_CreateAndroidSurfaceSwapChain3, vrapi_CreateSystemVulkan, vrapi_CreateTextureSwapChain,
    vrapi_CreateTextureSwapChain2, vrapi_CreateTextureSwapChain3, vrapi_CreateTextureSwapChain4,
    vrapi_CreateTextureSwapChainCrossProcess, vrapi_DestroySystemVulkan, vrapi_DestroyTextureSwapChain,
    vrapi_EndCaptureSection, vrapi_EnumerateInputDevices, vrapi_EnumerateSupportedTrackedObjectTypes,
    vrapi_EnumerateSupportedTrackedObjectTypes_V1, vrapi_GetBoundaryGeometry,
    vrapi_GetBoundaryOrientedBoundingBox, vrapi_GetBoundaryTriggerState, vrapi_GetBoundaryVisible,
    vrapi_GetCurrentInputState, vrapi_GetCurrentInputState2, vrapi_GetDeviceExtensionsVulkan,
    vrapi_GetFrameMetric, vrapi_GetHandMesh, vrapi_GetHandPose, vrapi_GetHandSkeleton,
    vrapi_GetHmdColorDesc, vrapi_GetInputDeviceCapabilities, vrapi_GetInputTrackingState,
    vrapi_GetInstanceExtensionsVulkan, vrapi_GetSystemPropertyFloatArray,
    vrapi_GetSystemPropertyInt64Array, vrapi_GetTextureSwapChainAndroidSurface,
    vrapi_GetTextureSwapChainBufferFoveationVulkan, vrapi_GetTextureSwapChainBufferVulkan,
    vrapi_GetTextureSwapChainHandle, vrapi_GetTextureSwapChainLength,
    vrapi_GetTextureSwapChainSamplerState, vrapi_GetTrackingSpace, vrapi_GetTrackingTransform,
    vrapi_LocateTrackingSpace, vrapi_PollEvent, vrapi_RecenterInputPose, vrapi_RecenterPose,
    vrapi_RequestBoundaryVisible, vrapi_ReturnToHome, vrapi_SendTrexTestCommand, vrapi_SetAADTLutData,
    vrapi_SetAndroidSurfaceParameters, vrapi_SetClientColorDesc, vrapi_SetClockLevels,
    vrapi_SetDisplayRefreshRate, vrapi_SetExtraLatencyMode, vrapi_SetHapticVibrationBuffer,
    vrapi_SetHapticVibrationSimple, vrapi_SetPerfThread, vrapi_SetPropertyFloat, vrapi_SetPropertyInt,
    vrapi_SetRemoteEmulation, vrapi_SetTextureSwapChainHandle, vrapi_SetTextureSwapChainSamplerState,
    vrapi_SetTrackingSpace, vrapi_SetTrackingTransform, vrapi_ShowFatalError, vrapi_ShowKeyboardOverlay,
    vrapi_ShowSystemUI, vrapi_ShowSystemUIWithExtra, vrapi_StartTrackingObjectType,
    vrapi_StartTrackingObjectType_V1, vrapi_StopTrackingObjectType, vrapi_StopTrackingObjectType_V1,
    vrapi_SubmitFrame, vrapi_SubmitFrame2, vrapi_TestPointIsInBoundary, vrapi_UpdateFoveation,
    vrapi_UpdateHmdInfo, vrapi_WaitFrame,
);

/// For a name nothing else answers: still non-null, so initialization can go on.
extern "C" fn unknown(a: u64, b: u64, c: u64, d: u64, e: u64, f: u64) -> u64 {
    trace("(unknown function)", [a, b, c, d, e, f]);
    0
}

fn implemented() -> Vec<(&'static str, usize)> {
    vec![
        ("vrapi_GetVersionString", get_version_string as *const () as usize),
        ("vrapi_GetTimeInSeconds", get_time_in_seconds as *const () as usize),
        ("vrapi_Initialize", initialize as *const () as usize),
        ("vrapi_Shutdown", shutdown as *const () as usize),
        ("vrapi_GetSystemPropertyInt", get_system_property_int as *const () as usize),
        ("vrapi_GetSystemPropertyFloat", get_system_property_float as *const () as usize),
        ("vrapi_GetSystemPropertyString", get_system_property_string as *const () as usize),
        ("vrapi_GetSystemStatusInt", get_system_status_int as *const () as usize),
        ("vrapi_GetSystemStatusFloat", get_system_status_float as *const () as usize),
        ("vrapi_GetPropertyInt", get_property_int as *const () as usize),
        ("vrapi_EnterVrMode", enter_vr_mode as *const () as usize),
        ("vrapi_LeaveVrMode", leave_vr_mode as *const () as usize),
        ("vrapi_GetPredictedDisplayTime", get_predicted_display_time as *const () as usize),
        ("vrapi_GetPredictedTracking2", get_predicted_tracking2 as *const () as usize),
        ("vrapi_GetPredictedTracking", get_predicted_tracking as *const () as usize),
    ]
}

/// The driver's entry point: the address of the function called `name`.
pub extern "C" fn lookup(name: *const c_char) -> *const c_void {
    if name.is_null() {
        return std::ptr::null();
    }
    let name = unsafe { CStr::from_ptr(name) }.to_string_lossy();
    if let Some(&(_, f)) = implemented().iter().find(|(n, _)| *n == name) {
        return f as *const c_void;
    }
    if let Some(&(_, f)) = logged_functions().iter().find(|(n, _)| *n == name) {
        return f as *const c_void;
    }
    log::warn!("VrApi lookup of {name}: not a known function");
    unknown as *const c_void
}
