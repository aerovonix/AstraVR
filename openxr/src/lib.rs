//! AstraVR's OpenXR runtime.
//!
//! The Khronos loader in an OpenXR app asks the runtime broker (AstraVR's
//! `org.khronos.openxr.runtime_broker` provider) for the active runtime, dlopens this
//! library from AstraVR's native library directory, and calls
//! [`xrNegotiateLoaderRuntimeInterface`]. From then on the app's OpenXR calls land here, in
//! the app's own process. The app renders with OpenGL ES into swapchain images that are
//! `AHardwareBuffer`s; AstraVR (another process) composites them into the stream it sends to
//! the headset, and sends back head and controller poses and input (see `conn`).
//!
//! Supported: OpenGL ES 3 apps, one stereo view configuration, VIEW / LOCAL / STAGE spaces,
//! projection and quad layers, the Oculus Touch and Khronos simple controller profiles.

use openxr_sys as xr;
use std::ffi::{c_char, CStr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once};

mod api;
mod conn;
mod gl;
mod input;
mod math;
mod surface;

pub(crate) const RUNTIME_NAME: &str = "AstraVR";
pub(crate) const RUNTIME_VERSION: (u16, u16, u32) = (0, 1, 0);

pub(crate) fn init_logging() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        android_logger::init_once(
            android_logger::Config::default().with_tag("AstraVR-XR").with_max_level(log::LevelFilter::Info),
        );
    });
}

/// Runs an entry point's body, turning a panic into `XR_ERROR_RUNTIME_FAILURE` rather than
/// unwinding into the app.
pub(crate) fn guard(name: &str, f: impl FnOnce() -> xr::Result) -> xr::Result {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(e) => {
            let msg = e.downcast_ref::<String>().map(|s| s.as_str()).or_else(|| e.downcast_ref::<&str>().copied());
            log::error!("{name} panicked: {}", msg.unwrap_or("?"));
            xr::Result::ERROR_RUNTIME_FAILURE
        }
    }
}

/// Live objects of one handle type. Handles are unique across all types.
pub(crate) struct Registry<T> {
    items: Mutex<Vec<(u64, Arc<T>)>>,
}

static NEXT_HANDLE: AtomicU64 = AtomicU64::new(1);

impl<T> Registry<T> {
    pub const fn new() -> Self {
        Self { items: Mutex::new(Vec::new()) }
    }

    pub fn insert(&self, make: impl FnOnce(u64) -> T) -> (u64, Arc<T>) {
        let h = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
        let item = Arc::new(make(h));
        self.items.lock().unwrap().push((h, Arc::clone(&item)));
        (h, item)
    }

    pub fn get(&self, h: u64) -> Option<Arc<T>> {
        self.items.lock().unwrap().iter().find(|(k, _)| *k == h).map(|(_, v)| Arc::clone(v))
    }

    pub fn remove(&self, h: u64) -> Option<Arc<T>> {
        let mut items = self.items.lock().unwrap();
        let i = items.iter().position(|(k, _)| *k == h)?;
        Some(items.swap_remove(i).1)
    }

    pub fn any(&self, mut pred: impl FnMut(&T) -> bool) -> bool {
        self.items.lock().unwrap().iter().any(|(_, v)| pred(v))
    }

    pub fn remove_where(&self, mut pred: impl FnMut(&T) -> bool) -> Vec<Arc<T>> {
        let mut items = self.items.lock().unwrap();
        let mut out = Vec::new();
        items.retain(|(_, v)| {
            if pred(v) {
                out.push(Arc::clone(v));
                false
            } else {
                true
            }
        });
        out
    }
}

/// The two-call idiom: report how many items there are, and fill them if the caller's
/// array is large enough. `fill` writes item `i` into the caller's element (keeping the
/// caller's `ty` and `next` where the element has them).
pub(crate) unsafe fn enumerate<T>(capacity: u32, count_out: *mut u32, out: *mut T, n: usize, mut fill: impl FnMut(usize, &mut T)) -> xr::Result {
    if count_out.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    *count_out = n as u32;
    if capacity == 0 {
        return xr::Result::SUCCESS;
    }
    if (capacity as usize) < n {
        return xr::Result::ERROR_SIZE_INSUFFICIENT;
    }
    if out.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    for i in 0..n {
        fill(i, &mut *out.add(i));
    }
    xr::Result::SUCCESS
}

/// Copies `s` into a fixed C string field, truncating.
pub(crate) fn write_str(dst: &mut [c_char], s: &str) {
    let n = s.len().min(dst.len().saturating_sub(1));
    for (d, b) in dst.iter_mut().zip(s.as_bytes()[..n].iter()) {
        *d = *b as c_char;
    }
    if !dst.is_empty() {
        dst[n] = 0;
    }
}

/// A fixed C string field as a Rust string.
pub(crate) fn read_str(src: &[c_char]) -> String {
    let end = src.iter().position(|&c| c == 0).unwrap_or(src.len());
    let bytes: Vec<u8> = src[..end].iter().map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Called by the loader right after it dlopens us.
///
/// # Safety
/// Pointers from the loader.
#[no_mangle]
pub unsafe extern "system" fn xrNegotiateLoaderRuntimeInterface(
    loader: *const xr::loader::XrNegotiateLoaderInfo,
    request: *mut xr::loader::XrNegotiateRuntimeRequest,
) -> xr::Result {
    init_logging();
    if loader.is_null() || request.is_null() {
        return xr::Result::ERROR_INITIALIZATION_FAILED;
    }
    let l = &*loader;
    let r = &mut *request;
    if l.ty != xr::loader::XrNegotiateLoaderInfo::TYPE
        || l.struct_version != xr::loader::XrNegotiateLoaderInfo::VERSION
        || l.struct_size != std::mem::size_of::<xr::loader::XrNegotiateLoaderInfo>()
        || r.ty != xr::loader::XrNegotiateRuntimeRequest::TYPE
        || r.struct_version != xr::loader::XrNegotiateRuntimeRequest::VERSION
        || r.struct_size != std::mem::size_of::<xr::loader::XrNegotiateRuntimeRequest>()
    {
        log::error!("loader negotiation: unexpected structure versions");
        return xr::Result::ERROR_INITIALIZATION_FAILED;
    }
    if l.min_interface_version > xr::loader::CURRENT_LOADER_RUNTIME_VERSION
        || l.max_interface_version < xr::loader::CURRENT_LOADER_RUNTIME_VERSION
    {
        log::error!("loader negotiation: interface versions {}..{} unsupported", l.min_interface_version, l.max_interface_version);
        return xr::Result::ERROR_INITIALIZATION_FAILED;
    }
    r.runtime_interface_version = xr::loader::CURRENT_LOADER_RUNTIME_VERSION;
    r.runtime_api_version = xr::CURRENT_API_VERSION;
    r.get_instance_proc_addr = Some(get_instance_proc_addr);
    log::info!("AstraVR OpenXR runtime loaded into pid {}", std::process::id());
    xr::Result::SUCCESS
}

/// XR_KHR_loader_init: the loader forwards the app's call before negotiating.
///
/// # Safety
/// Pointer from the loader.
#[no_mangle]
pub unsafe extern "system" fn xrInitializeLoaderKHR(info: *const xr::LoaderInitInfoBaseHeaderKHR) -> xr::Result {
    init_logging();
    api::initialize_loader(info)
}

macro_rules! functions {
    ($name:expr, $out:expr, $inst:expr, { $($ext:expr => [$($fname:literal => $f:path),* $(,)?]),* $(,)? }) => {{
        $(
            $(
                if $name == $fname.as_bytes() {
                    if let Some(required) = $ext {
                        let enabled = $inst.as_ref().map_or(false, |i: &Arc<api::Instance>| i.has_extension(required));
                        if !enabled {
                            *$out = None;
                            return xr::Result::ERROR_FUNCTION_UNSUPPORTED;
                        }
                    }
                    *$out = Some(std::mem::transmute::<*const (), xr::pfn::VoidFunction>($f as *const ()));
                    return xr::Result::SUCCESS;
                }
            )*
        )*
    }};
}

/// The runtime's `xrGetInstanceProcAddr`.
///
/// # Safety
/// Pointers from the loader or app.
pub unsafe extern "system" fn get_instance_proc_addr(
    instance: xr::Instance,
    name: *const c_char,
    function: *mut Option<xr::pfn::VoidFunction>,
) -> xr::Result {
    if name.is_null() || function.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let name = CStr::from_ptr(name).to_bytes();
    // Callable with no instance.
    let pre: &[(&str, *const ())] = &[
        ("xrEnumerateInstanceExtensionProperties", api::enumerate_instance_extension_properties as *const ()),
        ("xrEnumerateApiLayerProperties", api::enumerate_api_layer_properties as *const ()),
        ("xrCreateInstance", api::create_instance as *const ()),
        ("xrInitializeLoaderKHR", xrInitializeLoaderKHR as *const ()),
    ];
    for (n, f) in pre {
        if name == n.as_bytes() {
            *function = Some(std::mem::transmute::<*const (), xr::pfn::VoidFunction>(*f));
            return xr::Result::SUCCESS;
        }
    }
    let inst = if instance == xr::Instance::NULL {
        *function = None;
        return xr::Result::ERROR_HANDLE_INVALID;
    } else {
        match api::INSTANCES.get(instance.into_raw()) {
            Some(i) => Some(i),
            None => {
                *function = None;
                return xr::Result::ERROR_HANDLE_INVALID;
            }
        }
    };
    let ext_gles = Some(api::Ext::OPENGL_ES);
    let ext_time = Some(api::Ext::TIMESPEC);
    let ext_perf = Some(api::Ext::PERFORMANCE);
    let ext_surface = Some(api::Ext::SURFACE);
    let core: Option<u32> = None;
    functions!(name, function, inst, {
        core => [
            "xrGetInstanceProcAddr" => get_instance_proc_addr,
            "xrDestroyInstance" => api::destroy_instance,
            "xrGetInstanceProperties" => api::get_instance_properties,
            "xrPollEvent" => api::poll_event,
            "xrResultToString" => api::result_to_string,
            "xrStructureTypeToString" => api::structure_type_to_string,
            "xrGetSystem" => api::get_system,
            "xrGetSystemProperties" => api::get_system_properties,
            "xrEnumerateEnvironmentBlendModes" => api::enumerate_environment_blend_modes,
            "xrCreateSession" => api::create_session,
            "xrDestroySession" => api::destroy_session,
            "xrEnumerateReferenceSpaces" => api::enumerate_reference_spaces,
            "xrCreateReferenceSpace" => api::create_reference_space,
            "xrGetReferenceSpaceBoundsRect" => api::get_reference_space_bounds_rect,
            "xrCreateActionSpace" => api::create_action_space,
            "xrLocateSpace" => api::locate_space,
            "xrDestroySpace" => api::destroy_space,
            "xrEnumerateViewConfigurations" => api::enumerate_view_configurations,
            "xrGetViewConfigurationProperties" => api::get_view_configuration_properties,
            "xrEnumerateViewConfigurationViews" => api::enumerate_view_configuration_views,
            "xrEnumerateSwapchainFormats" => api::enumerate_swapchain_formats,
            "xrCreateSwapchain" => api::create_swapchain,
            "xrDestroySwapchain" => api::destroy_swapchain,
            "xrEnumerateSwapchainImages" => api::enumerate_swapchain_images,
            "xrAcquireSwapchainImage" => api::acquire_swapchain_image,
            "xrWaitSwapchainImage" => api::wait_swapchain_image,
            "xrReleaseSwapchainImage" => api::release_swapchain_image,
            "xrBeginSession" => api::begin_session,
            "xrEndSession" => api::end_session,
            "xrRequestExitSession" => api::request_exit_session,
            "xrWaitFrame" => api::wait_frame,
            "xrBeginFrame" => api::begin_frame,
            "xrEndFrame" => api::end_frame,
            "xrLocateViews" => api::locate_views,
            "xrStringToPath" => input::string_to_path,
            "xrPathToString" => input::path_to_string,
            "xrCreateActionSet" => input::create_action_set,
            "xrDestroyActionSet" => input::destroy_action_set,
            "xrCreateAction" => input::create_action,
            "xrDestroyAction" => input::destroy_action,
            "xrSuggestInteractionProfileBindings" => input::suggest_interaction_profile_bindings,
            "xrAttachSessionActionSets" => input::attach_session_action_sets,
            "xrGetCurrentInteractionProfile" => input::get_current_interaction_profile,
            "xrGetActionStateBoolean" => input::get_action_state_boolean,
            "xrGetActionStateFloat" => input::get_action_state_float,
            "xrGetActionStateVector2f" => input::get_action_state_vector2f,
            "xrGetActionStatePose" => input::get_action_state_pose,
            "xrSyncActions" => input::sync_actions,
            "xrEnumerateBoundSourcesForAction" => input::enumerate_bound_sources_for_action,
            "xrGetInputSourceLocalizedName" => input::get_input_source_localized_name,
            "xrApplyHapticFeedback" => input::apply_haptic_feedback,
            "xrStopHapticFeedback" => input::stop_haptic_feedback,
        ],
        ext_gles => [
            "xrGetOpenGLESGraphicsRequirementsKHR" => api::get_opengles_graphics_requirements,
        ],
        ext_time => [
            "xrConvertTimespecTimeToTimeKHR" => api::convert_timespec_time_to_time,
            "xrConvertTimeToTimespecTimeKHR" => api::convert_time_to_timespec_time,
        ],
        ext_perf => [
            "xrPerfSettingsSetPerformanceLevelEXT" => api::perf_settings_set_performance_level,
        ],
        ext_surface => [
            "xrCreateSwapchainAndroidSurfaceKHR" => api::create_swapchain_android_surface,
        ],
    });
    *function = None;
    xr::Result::ERROR_FUNCTION_UNSUPPORTED
}
