//! Instance, system, session, spaces, views, swapchains and the frame loop.

use crate::conn::Conn;
use crate::math::Pose;
use crate::{enumerate, gl, guard, input, read_str, write_str, Registry};
use astravr_xrproto as proto;
use openxr_sys as xr;
use std::collections::VecDeque;
use std::ffi::{c_char, c_void, CStr};
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub static INSTANCES: Registry<Instance> = Registry::new();
pub static SESSIONS: Registry<Session> = Registry::new();
pub static SPACES: Registry<Space> = Registry::new();
pub static SWAPCHAINS: Registry<Swapchain> = Registry::new();

/// The one system: the headset AstraVR streams to.
pub const SYSTEM_ID: u64 = 1;
const IMAGES_PER_SWAPCHAIN: usize = 3;
/// How long `xrWaitFrame` waits for AstraVR's next frame before pacing the app itself
/// (no headset connected, or AstraVR busy).
const TICK_WAIT: Duration = Duration::from_millis(100);

pub struct Ext;
impl Ext {
    pub const ANDROID: u32 = 1;
    pub const OPENGL_ES: u32 = 2;
    pub const TIMESPEC: u32 = 4;
    pub const PERFORMANCE: u32 = 8;
    pub const LOADER_INIT: u32 = 16;
    pub const SURFACE: u32 = 32;
}

const EXTENSIONS: &[(&str, u32, u32)] = &[
    ("XR_KHR_android_create_instance", Ext::ANDROID, 3),
    ("XR_KHR_opengl_es_enable", Ext::OPENGL_ES, 10),
    ("XR_KHR_convert_timespec_time", Ext::TIMESPEC, 1),
    ("XR_EXT_performance_settings", Ext::PERFORMANCE, 4),
    ("XR_KHR_loader_init", Ext::LOADER_INIT, 2),
    ("XR_KHR_loader_init_android", Ext::LOADER_INIT, 1),
    ("XR_KHR_android_surface_swapchain", Ext::SURFACE, 4),
];

/// The JavaVM and Context from `xrInitializeLoaderKHR`, for apps that give none at
/// instance creation.
static LOADER_INIT: Mutex<Option<(usize, usize)>> = Mutex::new(None);

pub fn now_ns() -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as i64 * 1_000_000_000 + ts.tv_nsec as i64
}

pub enum Event {
    State { session: u64, state: xr::SessionState, time: i64 },
    ProfileChanged { session: u64 },
    LossPending,
}

pub struct Instance {
    pub handle: u64,
    pub app_name: String,
    exts: u32,
    pub conn: Arc<Conn>,
    pub events: Mutex<VecDeque<Event>>,
    pub paths: input::Paths,
    /// Suggested bindings per interaction profile path: (action handle, binding path).
    pub suggested: Mutex<Vec<(u64, Vec<(u64, u64)>)>>,
    pub session: Mutex<Option<u64>>,
    loss_reported: std::sync::atomic::AtomicBool,
    /// The app's JavaVM, for handing it Java objects (a Surface swapchain's Surface).
    pub vm: usize,
}

impl Instance {
    pub fn has_extension(&self, e: u32) -> bool {
        self.exts & e != 0
    }

    pub fn push(&self, e: Event) {
        self.events.lock().unwrap().push_back(e);
    }
}

pub struct Session {
    pub handle: u64,
    pub instance: Arc<Instance>,
    pub binding: gl::Binding,
    pub helper: Mutex<Option<gl::Helper>>,
    pub inner: Mutex<SessionInner>,
}

pub struct SessionInner {
    pub state: xr::SessionState,
    pub running: bool,
    pub exit_requested: bool,
    /// The frame `xrWaitFrame` returned, until `xrBeginFrame`.
    waited: Option<proto::Tick>,
    /// The frame between `xrBeginFrame` and `xrEndFrame`.
    began: Option<proto::Tick>,
    last_seq: u64,
    last_display: i64,
    /// LOCAL space's origin in stage space: where the head was, level, when first known.
    pub local: Option<Pose>,
    pub input: input::SessionInput,
    next_swapchain: u32,
}

pub enum SpaceKind {
    Reference(xr::ReferenceSpaceType),
    Action { action: Arc<input::Action>, subaction: u64 },
}

pub struct Space {
    pub handle: u64,
    pub session: u64,
    pub kind: SpaceKind,
    pub offset: Pose,
}

pub struct Swapchain {
    pub handle: u64,
    pub session: u64,
    pub id: u32,
    pub width: u32,
    pub height: u32,
    textures: Vec<u32>,
    images: Mutex<Vec<gl::Image>>,
    st: Mutex<SwapState>,
    /// For a Surface swapchain (`XR_KHR_android_surface_swapchain`), its image reader; it
    /// then has no GL images.
    surface: Option<Mutex<crate::surface::Surface>>,
}

struct SwapState {
    acquired: VecDeque<u32>,
    next: u32,
    waited: Option<u32>,
    last_released: Option<u32>,
    /// Per image: the fence for its last release, until it goes to AstraVR with a frame.
    fences: Vec<Option<OwnedFd>>,
}

unsafe fn find_in_chain(mut next: *const c_void, ty: xr::StructureType) -> *const xr::BaseInStructure {
    while !next.is_null() {
        let s = next as *const xr::BaseInStructure;
        if (*s).ty == ty {
            return s;
        }
        next = (*s).next as *const c_void;
    }
    std::ptr::null()
}

fn instance(h: xr::Instance) -> Result<Arc<Instance>, xr::Result> {
    INSTANCES.get(h.into_raw()).ok_or(xr::Result::ERROR_HANDLE_INVALID)
}

pub fn session(h: xr::Session) -> Result<Arc<Session>, xr::Result> {
    SESSIONS.get(h.into_raw()).ok_or(xr::Result::ERROR_HANDLE_INVALID)
}

macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
}

// ---------------------------------------------------------------- loader, instance

pub unsafe fn initialize_loader(info: *const xr::LoaderInitInfoBaseHeaderKHR) -> xr::Result {
    if info.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    if (*info).ty == xr::StructureType::LOADER_INIT_INFO_ANDROID_KHR {
        let a = &*(info as *const xr::LoaderInitInfoAndroidKHR);
        *LOADER_INIT.lock().unwrap() = Some((a.application_vm as usize, a.application_context as usize));
    }
    xr::Result::SUCCESS
}

pub unsafe extern "system" fn enumerate_api_layer_properties(
    capacity: u32,
    count: *mut u32,
    out: *mut xr::ApiLayerProperties,
) -> xr::Result {
    enumerate(capacity, count, out, 0, |_, _| {})
}

pub unsafe extern "system" fn enumerate_instance_extension_properties(
    layer: *const c_char,
    capacity: u32,
    count: *mut u32,
    out: *mut xr::ExtensionProperties,
) -> xr::Result {
    if !layer.is_null() {
        return xr::Result::ERROR_API_LAYER_NOT_PRESENT;
    }
    enumerate(capacity, count, out, EXTENSIONS.len(), |i, e| {
        write_str(&mut e.extension_name, EXTENSIONS[i].0);
        e.extension_version = EXTENSIONS[i].2;
    })
}

pub unsafe extern "system" fn create_instance(info: *const xr::InstanceCreateInfo, out: *mut xr::Instance) -> xr::Result {
    crate::init_logging();
    guard("xrCreateInstance", || {
        if info.is_null() || out.is_null() || (*info).ty != xr::StructureType::INSTANCE_CREATE_INFO {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        let info = &*info;
        let version = info.application_info.api_version;
        if version.major() != 1 || version.minor() > 0 {
            log::warn!("app asked for OpenXR {}.{}; this runtime implements 1.0", version.major(), version.minor());
            return xr::Result::ERROR_API_VERSION_UNSUPPORTED;
        }
        let mut exts = 0u32;
        for i in 0..info.enabled_extension_count as usize {
            let name = CStr::from_ptr(*info.enabled_extension_names.add(i)).to_string_lossy();
            match EXTENSIONS.iter().find(|e| e.0 == name) {
                Some(e) => exts |= e.1,
                None => {
                    log::warn!("app asked for unsupported extension {name}");
                    return xr::Result::ERROR_EXTENSION_NOT_PRESENT;
                }
            }
        }
        let app_name = read_str(&info.application_info.application_name);
        let android = find_in_chain(info.next, xr::StructureType::INSTANCE_CREATE_INFO_ANDROID_KHR) as *const xr::InstanceCreateInfoAndroidKHR;
        let (vm, ctx) = if android.is_null() {
            match *LOADER_INIT.lock().unwrap() {
                Some((vm, ctx)) => (vm as *mut c_void, ctx as *mut c_void),
                None => (std::ptr::null_mut(), std::ptr::null_mut()),
            }
        } else {
            ((*android).application_vm, (*android).application_activity)
        };
        let conn = match Conn::connect(vm as *mut jni::sys::JavaVM, ctx as jni::sys::jobject, &app_name) {
            Ok(c) => Arc::new(c),
            Err(e) => {
                log::error!("xrCreateInstance for {app_name}: {e}");
                return xr::Result::ERROR_RUNTIME_FAILURE;
            }
        };
        {
            let conn = Arc::clone(&conn);
            std::thread::Builder::new().name("astravr-xr".into()).spawn(move || conn.read_loop()).ok();
        }
        let w = &conn.welcome;
        log::info!(
            "instance for \"{app_name}\": headset {}x{} per eye at {:.0} Hz, extensions 0x{exts:x}",
            w.eye_width, w.eye_height, w.refresh_hz
        );
        let (h, _) = INSTANCES.insert(|handle| Instance {
            handle,
            app_name,
            exts,
            conn,
            events: Mutex::new(VecDeque::new()),
            paths: input::Paths::default(),
            suggested: Mutex::new(Vec::new()),
            session: Mutex::new(None),
            loss_reported: std::sync::atomic::AtomicBool::new(false),
            vm: vm as usize,
        });
        *out = xr::Instance::from_raw(h);
        xr::Result::SUCCESS
    })
}

pub unsafe extern "system" fn destroy_instance(h: xr::Instance) -> xr::Result {
    guard("xrDestroyInstance", || {
        let Some(inst) = INSTANCES.remove(h.into_raw()) else { return xr::Result::ERROR_HANDLE_INVALID };
        if let Some(s) = *inst.session.lock().unwrap() {
            destroy_session(xr::Session::from_raw(s));
        }
        input::forget_instance(inst.handle);
        log::info!("instance for \"{}\" destroyed", inst.app_name);
        // The reader thread holds the connection until the socket closes.
        inst.conn.shutdown();
        xr::Result::SUCCESS
    })
}

pub unsafe extern "system" fn get_instance_properties(h: xr::Instance, out: *mut xr::InstanceProperties) -> xr::Result {
    let _ = tri!(instance(h));
    if out.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let (a, b, c) = crate::RUNTIME_VERSION;
    (*out).runtime_version = xr::Version::new(a, b, c);
    write_str(&mut (*out).runtime_name, crate::RUNTIME_NAME);
    xr::Result::SUCCESS
}

/// Turns what AstraVR told us (exit, gone) into session state changes.
fn housekeeping(inst: &Instance) {
    let (exit, closed) = {
        let st = inst.conn.state();
        (st.exit_requested, st.closed)
    };
    if closed && !inst.loss_reported.swap(true, std::sync::atomic::Ordering::Relaxed) {
        if let Some(h) = *inst.session.lock().unwrap() {
            if let Some(s) = SESSIONS.get(h) {
                let mut inner = s.inner.lock().unwrap();
                inner.state = xr::SessionState::LOSS_PENDING;
                inst.push(Event::State { session: h, state: xr::SessionState::LOSS_PENDING, time: now_ns() });
            }
        }
        inst.push(Event::LossPending);
    }
    if exit {
        if let Some(h) = *inst.session.lock().unwrap() {
            if let Some(s) = SESSIONS.get(h) {
                let mut inner = s.inner.lock().unwrap();
                if inner.running && !inner.exit_requested {
                    log::info!("AstraVR asked the app to exit");
                    inner.exit_requested = true;
                    step_down_to_stopping(inst, h, &mut inner);
                }
            }
        }
    }
}

pub unsafe extern "system" fn poll_event(h: xr::Instance, out: *mut xr::EventDataBuffer) -> xr::Result {
    guard("xrPollEvent", || {
        let inst = tri!(instance(h));
        if out.is_null() {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        housekeeping(&inst);
        let Some(e) = inst.events.lock().unwrap().pop_front() else { return xr::Result::EVENT_UNAVAILABLE };
        let buf = out as *mut u8;
        match e {
            Event::State { session, state, time } => {
                let ev = xr::EventDataSessionStateChanged {
                    ty: xr::StructureType::EVENT_DATA_SESSION_STATE_CHANGED,
                    next: std::ptr::null(),
                    session: xr::Session::from_raw(session),
                    state,
                    time: xr::Time::from_nanos(time),
                };
                std::ptr::write_unaligned(buf as *mut xr::EventDataSessionStateChanged, ev);
            }
            Event::ProfileChanged { session } => {
                let ev = xr::EventDataInteractionProfileChanged {
                    ty: xr::StructureType::EVENT_DATA_INTERACTION_PROFILE_CHANGED,
                    next: std::ptr::null(),
                    session: xr::Session::from_raw(session),
                };
                std::ptr::write_unaligned(buf as *mut xr::EventDataInteractionProfileChanged, ev);
            }
            Event::LossPending => {
                let ev = xr::EventDataInstanceLossPending {
                    ty: xr::StructureType::EVENT_DATA_INSTANCE_LOSS_PENDING,
                    next: std::ptr::null(),
                    loss_time: xr::Time::from_nanos(now_ns()),
                };
                std::ptr::write_unaligned(buf as *mut xr::EventDataInstanceLossPending, ev);
            }
        }
        xr::Result::SUCCESS
    })
}

fn result_name(r: xr::Result) -> String {
    let s = format!("{r:?}");
    if s.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
        format!("XR_{s}")
    } else if r.into_raw() >= 0 {
        format!("XR_UNKNOWN_SUCCESS_{}", r.into_raw())
    } else {
        format!("XR_UNKNOWN_FAILURE_{}", r.into_raw())
    }
}

pub unsafe extern "system" fn result_to_string(h: xr::Instance, value: xr::Result, buffer: *mut c_char) -> xr::Result {
    let _ = tri!(instance(h));
    if buffer.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    write_str(std::slice::from_raw_parts_mut(buffer, xr::MAX_RESULT_STRING_SIZE), &result_name(value));
    xr::Result::SUCCESS
}

pub unsafe extern "system" fn structure_type_to_string(h: xr::Instance, value: xr::StructureType, buffer: *mut c_char) -> xr::Result {
    let _ = tri!(instance(h));
    if buffer.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let s = format!("{value:?}");
    let s = if s.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
        format!("XR_TYPE_{s}")
    } else {
        format!("XR_UNKNOWN_STRUCTURE_TYPE_{}", value.into_raw())
    };
    write_str(std::slice::from_raw_parts_mut(buffer, xr::MAX_STRUCTURE_NAME_SIZE), &s);
    xr::Result::SUCCESS
}

// ---------------------------------------------------------------- system

pub unsafe extern "system" fn get_system(h: xr::Instance, info: *const xr::SystemGetInfo, out: *mut xr::SystemId) -> xr::Result {
    let _ = tri!(instance(h));
    if info.is_null() || out.is_null() || (*info).ty != xr::StructureType::SYSTEM_GET_INFO {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    if (*info).form_factor != xr::FormFactor::HEAD_MOUNTED_DISPLAY {
        return xr::Result::ERROR_FORM_FACTOR_UNSUPPORTED;
    }
    *out = xr::SystemId::from_raw(SYSTEM_ID);
    xr::Result::SUCCESS
}

fn check_system(s: xr::SystemId) -> Result<(), xr::Result> {
    if s.into_raw() == SYSTEM_ID {
        Ok(())
    } else {
        Err(xr::Result::ERROR_SYSTEM_INVALID)
    }
}

pub unsafe extern "system" fn get_system_properties(h: xr::Instance, system: xr::SystemId, out: *mut xr::SystemProperties) -> xr::Result {
    let _ = tri!(instance(h));
    tri!(check_system(system));
    if out.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let p = &mut *out;
    p.system_id = system;
    p.vendor_id = 0;
    write_str(&mut p.system_name, "AstraVR (streamed headset)");
    p.graphics_properties.max_swapchain_image_width = 4096;
    p.graphics_properties.max_swapchain_image_height = 4096;
    p.graphics_properties.max_layer_count = proto::MAX_LAYERS as u32;
    p.tracking_properties.orientation_tracking = xr::TRUE;
    p.tracking_properties.position_tracking = xr::TRUE;
    xr::Result::SUCCESS
}

pub unsafe extern "system" fn enumerate_environment_blend_modes(
    h: xr::Instance,
    system: xr::SystemId,
    view_type: xr::ViewConfigurationType,
    capacity: u32,
    count: *mut u32,
    out: *mut xr::EnvironmentBlendMode,
) -> xr::Result {
    let _ = tri!(instance(h));
    tri!(check_system(system));
    if view_type != xr::ViewConfigurationType::PRIMARY_STEREO {
        return xr::Result::ERROR_VIEW_CONFIGURATION_TYPE_UNSUPPORTED;
    }
    enumerate(capacity, count, out, 1, |_, m| *m = xr::EnvironmentBlendMode::OPAQUE)
}

pub unsafe extern "system" fn enumerate_view_configurations(
    h: xr::Instance,
    system: xr::SystemId,
    capacity: u32,
    count: *mut u32,
    out: *mut xr::ViewConfigurationType,
) -> xr::Result {
    let _ = tri!(instance(h));
    tri!(check_system(system));
    enumerate(capacity, count, out, 1, |_, v| *v = xr::ViewConfigurationType::PRIMARY_STEREO)
}

pub unsafe extern "system" fn get_view_configuration_properties(
    h: xr::Instance,
    system: xr::SystemId,
    view_type: xr::ViewConfigurationType,
    out: *mut xr::ViewConfigurationProperties,
) -> xr::Result {
    let _ = tri!(instance(h));
    tri!(check_system(system));
    if view_type != xr::ViewConfigurationType::PRIMARY_STEREO {
        return xr::Result::ERROR_VIEW_CONFIGURATION_TYPE_UNSUPPORTED;
    }
    if out.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    (*out).view_configuration_type = view_type;
    (*out).fov_mutable = xr::FALSE;
    xr::Result::SUCCESS
}

pub unsafe extern "system" fn enumerate_view_configuration_views(
    h: xr::Instance,
    system: xr::SystemId,
    view_type: xr::ViewConfigurationType,
    capacity: u32,
    count: *mut u32,
    out: *mut xr::ViewConfigurationView,
) -> xr::Result {
    let inst = tri!(instance(h));
    tri!(check_system(system));
    if view_type != xr::ViewConfigurationType::PRIMARY_STEREO {
        return xr::Result::ERROR_VIEW_CONFIGURATION_TYPE_UNSUPPORTED;
    }
    let w = inst.conn.welcome;
    enumerate(capacity, count, out, 2, |_, v| {
        v.recommended_image_rect_width = w.eye_width;
        v.recommended_image_rect_height = w.eye_height;
        v.max_image_rect_width = 4096;
        v.max_image_rect_height = 4096;
        v.recommended_swapchain_sample_count = 1;
        v.max_swapchain_sample_count = 1;
    })
}

pub unsafe extern "system" fn get_opengles_graphics_requirements(
    h: xr::Instance,
    system: xr::SystemId,
    out: *mut xr::GraphicsRequirementsOpenGLESKHR,
) -> xr::Result {
    let _ = tri!(instance(h));
    tri!(check_system(system));
    if out.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    (*out).min_api_version_supported = xr::Version::new(3, 0, 0);
    (*out).max_api_version_supported = xr::Version::new(3, 2, 0);
    xr::Result::SUCCESS
}

// ---------------------------------------------------------------- session

fn push_state(inst: &Instance, h: u64, inner: &mut SessionInner, s: xr::SessionState) {
    if inner.state != s {
        inner.state = s;
        inst.push(Event::State { session: h, state: s, time: now_ns() });
    }
}

/// FOCUSED -> VISIBLE -> SYNCHRONIZED -> STOPPING, one event per step.
fn step_down_to_stopping(inst: &Instance, h: u64, inner: &mut SessionInner) {
    if inner.state == xr::SessionState::FOCUSED {
        push_state(inst, h, inner, xr::SessionState::VISIBLE);
    }
    if inner.state == xr::SessionState::VISIBLE {
        push_state(inst, h, inner, xr::SessionState::SYNCHRONIZED);
    }
    if inner.state == xr::SessionState::SYNCHRONIZED || inner.state == xr::SessionState::READY {
        push_state(inst, h, inner, xr::SessionState::STOPPING);
    }
}

/// Moves a running session between SYNCHRONIZED, VISIBLE and FOCUSED to match what
/// AstraVR says, one step at a time.
fn follow_host_state(inst: &Instance, h: u64, inner: &mut SessionInner, host: u32) {
    use xr::SessionState as S;
    if !inner.running || inner.exit_requested {
        return;
    }
    let rank = |s: S| match s {
        S::SYNCHRONIZED => 0,
        S::VISIBLE => 1,
        S::FOCUSED => 2,
        _ => -1,
    };
    let want = if host & proto::state::FOCUSED != 0 {
        2
    } else if host & proto::state::VISIBLE != 0 {
        1
    } else {
        0
    };
    let mut cur = rank(inner.state);
    if cur < 0 {
        return;
    }
    while cur != want {
        cur += if want > cur { 1 } else { -1 };
        let s = [S::SYNCHRONIZED, S::VISIBLE, S::FOCUSED][cur as usize];
        push_state(inst, h, inner, s);
    }
}

pub unsafe extern "system" fn create_session(h: xr::Instance, info: *const xr::SessionCreateInfo, out: *mut xr::Session) -> xr::Result {
    guard("xrCreateSession", || {
        let inst = tri!(instance(h));
        if info.is_null() || out.is_null() || (*info).ty != xr::StructureType::SESSION_CREATE_INFO {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        tri!(check_system((*info).system_id));
        if !inst.has_extension(Ext::OPENGL_ES) {
            return xr::Result::ERROR_GRAPHICS_DEVICE_INVALID;
        }
        let b = find_in_chain((*info).next, xr::StructureType::GRAPHICS_BINDING_OPENGL_ES_ANDROID_KHR)
            as *const xr::GraphicsBindingOpenGLESAndroidKHR;
        if b.is_null() || (*b).display.is_null() || (*b).context.is_null() {
            log::error!("xrCreateSession: no OpenGL ES graphics binding");
            return xr::Result::ERROR_GRAPHICS_DEVICE_INVALID;
        }
        let mut slot = inst.session.lock().unwrap();
        if slot.is_some() {
            return xr::Result::ERROR_LIMIT_REACHED;
        }
        let binding = gl::Binding { display: (*b).display, config: (*b).config, context: (*b).context };
        let (sh, _) = SESSIONS.insert(|handle| Session {
            handle,
            instance: Arc::clone(&inst),
            binding,
            helper: Mutex::new(None),
            inner: Mutex::new(SessionInner {
                state: xr::SessionState::UNKNOWN,
                running: false,
                exit_requested: false,
                waited: None,
                began: None,
                last_seq: 0,
                last_display: 0,
                local: None,
                input: input::SessionInput::default(),
                next_swapchain: 1,
            }),
        });
        *slot = Some(sh);
        drop(slot);
        let s = SESSIONS.get(sh).unwrap();
        {
            let mut inner = s.inner.lock().unwrap();
            push_state(&inst, sh, &mut inner, xr::SessionState::IDLE);
            push_state(&inst, sh, &mut inner, xr::SessionState::READY);
        }
        *out = xr::Session::from_raw(sh);
        log::info!("session created");
        xr::Result::SUCCESS
    })
}

pub unsafe extern "system" fn destroy_session(h: xr::Session) -> xr::Result {
    guard("xrDestroySession", || {
        let Some(s) = SESSIONS.remove(h.into_raw()) else { return xr::Result::ERROR_HANDLE_INVALID };
        let sh = s.handle;
        for sc in SWAPCHAINS.remove_where(|c| c.session == sh) {
            drop_swapchain(&s, &sc);
        }
        SPACES.remove_where(|sp| sp.session == sh);
        if s.inner.lock().unwrap().running {
            s.instance.conn.send(&proto::Session { kind: proto::kind::SESSION, running: 0 }, &[]);
        }
        *s.instance.session.lock().unwrap() = None;
        if let Some(helper) = s.helper.lock().unwrap().take() {
            helper.destroy();
        }
        log::info!("session destroyed");
        xr::Result::SUCCESS
    })
}

pub unsafe extern "system" fn begin_session(h: xr::Session, info: *const xr::SessionBeginInfo) -> xr::Result {
    guard("xrBeginSession", || {
        let s = tri!(session(h));
        if info.is_null() || (*info).ty != xr::StructureType::SESSION_BEGIN_INFO {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        if (*info).primary_view_configuration_type != xr::ViewConfigurationType::PRIMARY_STEREO {
            return xr::Result::ERROR_VIEW_CONFIGURATION_TYPE_UNSUPPORTED;
        }
        let mut inner = s.inner.lock().unwrap();
        if inner.running {
            return xr::Result::ERROR_SESSION_RUNNING;
        }
        if inner.state != xr::SessionState::READY {
            return xr::Result::ERROR_SESSION_NOT_READY;
        }
        inner.running = true;
        s.instance.conn.send(&proto::Session { kind: proto::kind::SESSION, running: 1 }, &[]);
        log::info!("session running");
        xr::Result::SUCCESS
    })
}

pub unsafe extern "system" fn end_session(h: xr::Session) -> xr::Result {
    guard("xrEndSession", || {
        let s = tri!(session(h));
        let mut inner = s.inner.lock().unwrap();
        if !inner.running {
            return xr::Result::ERROR_SESSION_NOT_RUNNING;
        }
        if inner.state != xr::SessionState::STOPPING {
            return xr::Result::ERROR_SESSION_NOT_STOPPING;
        }
        inner.running = false;
        inner.waited = None;
        inner.began = None;
        s.instance.conn.send(&proto::Session { kind: proto::kind::SESSION, running: 0 }, &[]);
        let inst = &s.instance;
        push_state(inst, s.handle, &mut inner, xr::SessionState::IDLE);
        if inner.exit_requested {
            push_state(inst, s.handle, &mut inner, xr::SessionState::EXITING);
        } else {
            push_state(inst, s.handle, &mut inner, xr::SessionState::READY);
        }
        log::info!("session ended");
        xr::Result::SUCCESS
    })
}

pub unsafe extern "system" fn request_exit_session(h: xr::Session) -> xr::Result {
    guard("xrRequestExitSession", || {
        let s = tri!(session(h));
        let mut inner = s.inner.lock().unwrap();
        if !inner.running {
            return xr::Result::ERROR_SESSION_NOT_RUNNING;
        }
        inner.exit_requested = true;
        step_down_to_stopping(&s.instance, s.handle, &mut inner);
        xr::Result::SUCCESS
    })
}

pub unsafe extern "system" fn perf_settings_set_performance_level(
    h: xr::Session,
    _domain: xr::PerfSettingsDomainEXT,
    _level: xr::PerfSettingsLevelEXT,
) -> xr::Result {
    // The tablet runs the app; AstraVR leaves its clocks to Android.
    let _ = tri!(session(h));
    xr::Result::SUCCESS
}

// ---------------------------------------------------------------- time

pub unsafe extern "system" fn convert_timespec_time_to_time(h: xr::Instance, ts: *const libc::timespec, out: *mut xr::Time) -> xr::Result {
    let _ = tri!(instance(h));
    if ts.is_null() || out.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    *out = xr::Time::from_nanos((*ts).tv_sec as i64 * 1_000_000_000 + (*ts).tv_nsec as i64);
    xr::Result::SUCCESS
}

pub unsafe extern "system" fn convert_time_to_timespec_time(h: xr::Instance, t: xr::Time, out: *mut libc::timespec) -> xr::Result {
    let _ = tri!(instance(h));
    if out.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    if t.as_nanos() <= 0 {
        return xr::Result::ERROR_TIME_INVALID;
    }
    (*out).tv_sec = (t.as_nanos() / 1_000_000_000) as _;
    (*out).tv_nsec = (t.as_nanos() % 1_000_000_000) as _;
    xr::Result::SUCCESS
}

// ---------------------------------------------------------------- spaces

/// The tick whose display time is nearest `t` (the newest if `t` is 0).
/// The headset frame nearest time `t`, with its poses moved along their velocities to `t`,
/// so what the app renders for a frame matches where things will be when it is shown.
pub fn tick_at(ticks: &VecDeque<proto::Tick>, t: i64) -> Option<proto::Tick> {
    if t <= 0 {
        return ticks.back().copied();
    }
    let mut k = ticks.iter().min_by_key(|k| (k.display_time - t).unsigned_abs()).copied()?;
    if k.pose_time > 0 {
        // Far guesses go wrong faster than they help: at most 100 ms ahead.
        let dt = ((t - k.pose_time) as f32 * 1e-9).clamp(-0.05, 0.1);
        k.head = advance(&k.head, &k.head_velocity, dt);
        for h in &mut k.hands {
            h.grip = advance(&h.grip, &h.grip_velocity, dt);
            h.aim = advance(&h.aim, &h.aim_velocity, dt);
        }
        k.pose_time = t;
    }
    Some(k)
}

/// A pose moved along its velocity for `dt` seconds.
fn advance(p: &proto::Pose, v: &proto::Velocity, dt: f32) -> proto::Pose {
    let w = v.angular;
    let rate = (w[0] * w[0] + w[1] * w[1] + w[2] * w[2]).sqrt();
    let mut q = p.orientation;
    if rate > 1e-6 {
        let (s, c) = (rate * dt * 0.5).sin_cos();
        let turn = [w[0] / rate * s, w[1] / rate * s, w[2] / rate * s, c];
        q = crate::math::normalize(crate::math::mul(turn, q));
    }
    let l = v.linear;
    proto::Pose { orientation: q, position: [p.position[0] + l[0] * dt, p.position[1] + l[1] * dt, p.position[2] + l[2] * dt] }
}

/// How fast a space moves, in stage space; None when unknown.
fn space_velocity(space: &Space, inner: &mut SessionInner, tick: Option<&proto::Tick>) -> Option<(Pose, proto::Velocity)> {
    let (base, v) = match &space.kind {
        SpaceKind::Reference(t) => match *t {
            xr::ReferenceSpaceType::STAGE | xr::ReferenceSpaceType::LOCAL => (space_pose(space, inner, tick)?, proto::Velocity::default()),
            xr::ReferenceSpaceType::VIEW => {
                let t = tick?;
                (Pose::from_wire(&t.head), t.head_velocity)
            }
            _ => return None,
        },
        SpaceKind::Action { action, subaction } => input::action_motion(action, *subaction, inner, tick)?,
    };
    // The space's origin sits `offset` away from what is tracked; turning sweeps it along.
    let arm = crate::math::rotate(base.q, space.offset.p);
    let w = v.angular;
    let sweep = [w[1] * arm[2] - w[2] * arm[1], w[2] * arm[0] - w[0] * arm[2], w[0] * arm[1] - w[1] * arm[0]];
    let linear = [v.linear[0] + sweep[0], v.linear[1] + sweep[1], v.linear[2] + sweep[2]];
    Some((base.compose(&space.offset), proto::Velocity { linear, angular: w }))
}

/// LOCAL's origin: the first known head pose, level.
fn local_origin(inner: &mut SessionInner, tick: Option<&proto::Tick>) -> Pose {
    if let Some(p) = inner.local {
        return p;
    }
    match tick {
        Some(t) => {
            let p = Pose::from_wire(&t.head).yaw_only();
            inner.local = Some(p);
            p
        }
        None => Pose { q: [0.0, 0.0, 0.0, 1.0], p: [0.0, 1.6, 0.0] },
    }
}

/// A space's pose in stage space at a tick, if it is tracked.
pub fn space_pose(space: &Space, inner: &mut SessionInner, tick: Option<&proto::Tick>) -> Option<Pose> {
    let base = match &space.kind {
        SpaceKind::Reference(t) => match *t {
            xr::ReferenceSpaceType::STAGE => Some(Pose::IDENTITY),
            xr::ReferenceSpaceType::LOCAL => Some(local_origin(inner, tick)),
            xr::ReferenceSpaceType::VIEW => tick.map(|t| Pose::from_wire(&t.head)),
            _ => None,
        },
        SpaceKind::Action { action, subaction } => input::action_pose(action, *subaction, inner, tick),
    }?;
    Some(base.compose(&space.offset))
}

const REFERENCE_SPACES: [xr::ReferenceSpaceType; 3] =
    [xr::ReferenceSpaceType::VIEW, xr::ReferenceSpaceType::LOCAL, xr::ReferenceSpaceType::STAGE];

pub unsafe extern "system" fn enumerate_reference_spaces(
    h: xr::Session,
    capacity: u32,
    count: *mut u32,
    out: *mut xr::ReferenceSpaceType,
) -> xr::Result {
    let _ = tri!(session(h));
    enumerate(capacity, count, out, REFERENCE_SPACES.len(), |i, t| *t = REFERENCE_SPACES[i])
}

pub unsafe extern "system" fn create_reference_space(
    h: xr::Session,
    info: *const xr::ReferenceSpaceCreateInfo,
    out: *mut xr::Space,
) -> xr::Result {
    guard("xrCreateReferenceSpace", || {
        let s = tri!(session(h));
        if info.is_null() || out.is_null() || (*info).ty != xr::StructureType::REFERENCE_SPACE_CREATE_INFO {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        let t = (*info).reference_space_type;
        if !REFERENCE_SPACES.contains(&t) {
            return xr::Result::ERROR_REFERENCE_SPACE_UNSUPPORTED;
        }
        let offset = Pose::from_xr(&(*info).pose_in_reference_space);
        let (sp, _) = SPACES.insert(|handle| Space { handle, session: s.handle, kind: SpaceKind::Reference(t), offset });
        *out = xr::Space::from_raw(sp);
        xr::Result::SUCCESS
    })
}

pub unsafe extern "system" fn get_reference_space_bounds_rect(
    h: xr::Session,
    t: xr::ReferenceSpaceType,
    out: *mut xr::Extent2Df,
) -> xr::Result {
    let _ = tri!(session(h));
    if !REFERENCE_SPACES.contains(&t) {
        return xr::Result::ERROR_REFERENCE_SPACE_UNSUPPORTED;
    }
    if out.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // AstraVR does not know the headset's guardian.
    (*out).width = 0.0;
    (*out).height = 0.0;
    xr::Result::SPACE_BOUNDS_UNAVAILABLE
}

pub unsafe extern "system" fn create_action_space(
    h: xr::Session,
    info: *const xr::ActionSpaceCreateInfo,
    out: *mut xr::Space,
) -> xr::Result {
    guard("xrCreateActionSpace", || {
        let s = tri!(session(h));
        if info.is_null() || out.is_null() || (*info).ty != xr::StructureType::ACTION_SPACE_CREATE_INFO {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        let action = tri!(input::action((*info).action));
        if action.ty != xr::ActionType::POSE_INPUT {
            return xr::Result::ERROR_ACTION_TYPE_MISMATCH;
        }
        let sub = (*info).subaction_path.into_raw();
        if sub != 0 && !action.subactions.contains(&sub) {
            return xr::Result::ERROR_PATH_UNSUPPORTED;
        }
        let offset = Pose::from_xr(&(*info).pose_in_action_space);
        let (sp, _) = SPACES.insert(|handle| Space { handle, session: s.handle, kind: SpaceKind::Action { action, subaction: sub }, offset });
        *out = xr::Space::from_raw(sp);
        xr::Result::SUCCESS
    })
}

pub unsafe extern "system" fn destroy_space(h: xr::Space) -> xr::Result {
    match SPACES.remove(h.into_raw()) {
        Some(_) => xr::Result::SUCCESS,
        None => xr::Result::ERROR_HANDLE_INVALID,
    }
}

const TRACKED: u64 = 0xF; // orientation/position valid + tracked

pub unsafe extern "system" fn locate_space(h: xr::Space, base: xr::Space, time: xr::Time, out: *mut xr::SpaceLocation) -> xr::Result {
    guard("xrLocateSpace", || {
        let Some(space) = SPACES.get(h.into_raw()) else { return xr::Result::ERROR_HANDLE_INVALID };
        let Some(base) = SPACES.get(base.into_raw()) else { return xr::Result::ERROR_HANDLE_INVALID };
        if out.is_null() {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        if time.as_nanos() <= 0 {
            return xr::Result::ERROR_TIME_INVALID;
        }
        let s = tri!(SESSIONS.get(space.session).ok_or(xr::Result::ERROR_HANDLE_INVALID));
        let tick = tick_at(&s.instance.conn.state().ticks, time.as_nanos());
        let mut inner = s.inner.lock().unwrap();
        let o = &mut *out;
        // Velocities, relative to a base that stays put (STAGE, LOCAL); none otherwise.
        let v = find_in_chain(o.next as *const c_void, xr::StructureType::SPACE_VELOCITY) as *mut xr::SpaceVelocity;
        if !v.is_null() {
            (*v).velocity_flags = xr::SpaceVelocityFlags::EMPTY;
            let still = matches!(base.kind, SpaceKind::Reference(xr::ReferenceSpaceType::STAGE | xr::ReferenceSpaceType::LOCAL));
            if still {
                if let (Some((_, vel)), Some(b)) = (space_velocity(&space, &mut inner, tick.as_ref()), space_pose(&base, &mut inner, tick.as_ref())) {
                    let inv = crate::math::conj(b.q);
                    let [x, y, z] = crate::math::rotate(inv, vel.linear);
                    let [ax, ay, az] = crate::math::rotate(inv, vel.angular);
                    (*v).linear_velocity = xr::Vector3f { x, y, z };
                    (*v).angular_velocity = xr::Vector3f { x: ax, y: ay, z: az };
                    (*v).velocity_flags = xr::SpaceVelocityFlags::LINEAR_VALID | xr::SpaceVelocityFlags::ANGULAR_VALID;
                }
            }
        }
        match (space_pose(&space, &mut inner, tick.as_ref()), space_pose(&base, &mut inner, tick.as_ref())) {
            (Some(a), Some(b)) => {
                o.pose = b.inverse().compose(&a).to_xr();
                o.location_flags = xr::SpaceLocationFlags::from_raw(TRACKED);
            }
            _ => {
                o.pose = Pose::IDENTITY.to_xr();
                o.location_flags = xr::SpaceLocationFlags::EMPTY;
            }
        }
        xr::Result::SUCCESS
    })
}

pub unsafe extern "system" fn locate_views(
    h: xr::Session,
    info: *const xr::ViewLocateInfo,
    state: *mut xr::ViewState,
    capacity: u32,
    count: *mut u32,
    out: *mut xr::View,
) -> xr::Result {
    guard("xrLocateViews", || {
        let s = tri!(session(h));
        if info.is_null() || state.is_null() || (*info).ty != xr::StructureType::VIEW_LOCATE_INFO {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        if (*info).view_configuration_type != xr::ViewConfigurationType::PRIMARY_STEREO {
            return xr::Result::ERROR_VIEW_CONFIGURATION_TYPE_UNSUPPORTED;
        }
        if (*info).display_time.as_nanos() <= 0 {
            return xr::Result::ERROR_TIME_INVALID;
        }
        let Some(space) = SPACES.get((*info).space.into_raw()) else { return xr::Result::ERROR_HANDLE_INVALID };
        let w = s.instance.conn.welcome;
        let tick = tick_at(&s.instance.conn.state().ticks, (*info).display_time.as_nanos());
        let mut inner = s.inner.lock().unwrap();
        let base = space_pose(&space, &mut inner, tick.as_ref());
        let head = tick.map(|t| Pose::from_wire(&t.head));
        let located = match (base, head) {
            (Some(b), Some(hd)) => Some((b.inverse(), hd)),
            _ => None,
        };
        (*state).view_state_flags = xr::ViewStateFlags::from_raw(if located.is_some() { TRACKED } else { 0 });
        enumerate(capacity, count, out, 2, |i, v| {
            let f = w.fov[i];
            v.fov = xr::Fovf { angle_left: f.left, angle_right: f.right, angle_up: f.up, angle_down: f.down };
            v.pose = match located {
                Some((inv, hd)) => inv.compose(&hd.compose(&Pose::from_wire(&w.eyes[i]))).to_xr(),
                None => Pose::IDENTITY.to_xr(),
            };
        })
    })
}

// ---------------------------------------------------------------- swapchains

const FORMATS: [i64; 2] = [gl::GL_SRGB8_ALPHA8, gl::GL_RGBA8];

pub unsafe extern "system" fn enumerate_swapchain_formats(h: xr::Session, capacity: u32, count: *mut u32, out: *mut i64) -> xr::Result {
    let _ = tri!(session(h));
    enumerate(capacity, count, out, FORMATS.len(), |i, f| *f = FORMATS[i])
}

pub unsafe extern "system" fn create_swapchain(h: xr::Session, info: *const xr::SwapchainCreateInfo, out: *mut xr::Swapchain) -> xr::Result {
    guard("xrCreateSwapchain", || {
        let s = tri!(session(h));
        if info.is_null() || out.is_null() || (*info).ty != xr::StructureType::SWAPCHAIN_CREATE_INFO {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        let i = &*info;
        if !FORMATS.contains(&i.format) {
            return xr::Result::ERROR_SWAPCHAIN_FORMAT_UNSUPPORTED;
        }
        if i.width == 0 || i.height == 0 || i.width > 4096 || i.height > 4096 || i.face_count != 1 || i.array_size != 1 || i.mip_count != 1 {
            log::warn!("swapchain {}x{} faces {} layers {} mips {} unsupported", i.width, i.height, i.face_count, i.array_size, i.mip_count);
            return xr::Result::ERROR_FEATURE_UNSUPPORTED;
        }
        if i.sample_count > 1 {
            return xr::Result::ERROR_FEATURE_UNSUPPORTED;
        }
        let created = {
            let mut helper = s.helper.lock().unwrap();
            gl::with_context(&s.binding, &mut helper, || gl::create_images(&s.binding, i.width, i.height, i.format, IMAGES_PER_SWAPCHAIN))
        };
        let (images, stored_srgb) = match created {
            Some(Ok(v)) => v,
            Some(Err(e)) => {
                log::error!("xrCreateSwapchain: {e}");
                return xr::Result::ERROR_RUNTIME_FAILURE;
            }
            None => return xr::Result::ERROR_GRAPHICS_DEVICE_INVALID,
        };
        let id = {
            let mut inner = s.inner.lock().unwrap();
            let id = inner.next_swapchain;
            inner.next_swapchain += 1;
            id
        };
        let msg = proto::Swapchain {
            kind: proto::kind::SWAPCHAIN,
            id,
            width: i.width,
            height: i.height,
            images: images.len() as u32,
            stored_srgb: stored_srgb as u32,
            flags: 0,
            _pad: 0,
        };
        let buffers: Vec<_> = images.iter().map(|im| im.buffer).collect();
        if !s.instance.conn.send_swapchain(&msg, &buffers) {
            gl::destroy_images(&s.binding, images);
            return xr::Result::ERROR_RUNTIME_FAILURE;
        }
        let textures = images.iter().map(|im| im.texture).collect();
        let n = images.len();
        let (sc, _) = SWAPCHAINS.insert(|handle| Swapchain {
            handle,
            session: s.handle,
            id,
            width: i.width,
            height: i.height,
            textures,
            images: Mutex::new(images),
            st: Mutex::new(SwapState {
                acquired: VecDeque::new(),
                next: 0,
                waited: None,
                last_released: None,
                fences: (0..n).map(|_| None).collect(),
            }),
            surface: None,
        });
        log::info!("swapchain {id}: {}x{} format 0x{:x}{}", i.width, i.height, i.format, if stored_srgb { " (sRGB view)" } else { "" });
        *out = xr::Swapchain::from_raw(sc);
        xr::Result::SUCCESS
    })
}

/// `xrCreateSwapchainAndroidSurfaceKHR`: a swapchain fed by an Android Surface the app draws
/// into; AstraVR shows the newest frame drawn into it.
pub unsafe extern "system" fn create_swapchain_android_surface(
    h: xr::Session,
    info: *const xr::SwapchainCreateInfo,
    out: *mut xr::Swapchain,
    surface_out: *mut *mut c_void,
) -> xr::Result {
    guard("xrCreateSwapchainAndroidSurfaceKHR", || {
        let s = tri!(session(h));
        if info.is_null() || out.is_null() || surface_out.is_null() || (*info).ty != xr::StructureType::SWAPCHAIN_CREATE_INFO {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        let i = &*info;
        if i.width == 0 || i.height == 0 || i.width > 4096 || i.height > 4096 {
            return xr::Result::ERROR_FEATURE_UNSUPPORTED;
        }
        let (surface, obj) = match crate::surface::Surface::new(s.instance.vm as *mut jni::sys::JavaVM, i.width, i.height) {
            Ok(v) => v,
            Err(e) => {
                log::error!("xrCreateSwapchainAndroidSurfaceKHR: {e}");
                return xr::Result::ERROR_RUNTIME_FAILURE;
            }
        };
        let id = {
            let mut inner = s.inner.lock().unwrap();
            let id = inner.next_swapchain;
            inner.next_swapchain += 1;
            id
        };
        // Android draws sRGB-encoded 8-bit color, rows top first.
        let msg = proto::Swapchain {
            kind: proto::kind::SWAPCHAIN,
            id,
            width: i.width,
            height: i.height,
            images: 0,
            stored_srgb: 1,
            flags: proto::swapchain::SURFACE,
            _pad: 0,
        };
        if !s.instance.conn.send_swapchain(&msg, &[]) {
            return xr::Result::ERROR_RUNTIME_FAILURE;
        }
        let (sc, _) = SWAPCHAINS.insert(|handle| Swapchain {
            handle,
            session: s.handle,
            id,
            width: i.width,
            height: i.height,
            textures: Vec::new(),
            images: Mutex::new(Vec::new()),
            st: Mutex::new(SwapState {
                acquired: VecDeque::new(),
                next: 0,
                waited: None,
                last_released: None,
                fences: Vec::new(),
            }),
            surface: Some(Mutex::new(surface)),
        });
        log::info!("swapchain {id}: {}x{} Android Surface", i.width, i.height);
        *out = xr::Swapchain::from_raw(sc);
        *surface_out = obj as *mut c_void;
        xr::Result::SUCCESS
    })
}

fn drop_swapchain(s: &Session, sc: &Swapchain) {
    s.instance.conn.send(&proto::SwapchainDestroy { kind: proto::kind::SWAPCHAIN_DESTROY, id: sc.id }, &[]);
    s.instance.conn.state().held.remove(&sc.id);
    let images = std::mem::take(&mut *sc.images.lock().unwrap());
    gl::destroy_images(&s.binding, images);
}

pub unsafe extern "system" fn destroy_swapchain(h: xr::Swapchain) -> xr::Result {
    guard("xrDestroySwapchain", || {
        let Some(sc) = SWAPCHAINS.remove(h.into_raw()) else { return xr::Result::ERROR_HANDLE_INVALID };
        if let Some(s) = SESSIONS.get(sc.session) {
            drop_swapchain(&s, &sc);
        }
        xr::Result::SUCCESS
    })
}

pub unsafe extern "system" fn enumerate_swapchain_images(
    h: xr::Swapchain,
    capacity: u32,
    count: *mut u32,
    out: *mut xr::SwapchainImageBaseHeader,
) -> xr::Result {
    let Some(sc) = SWAPCHAINS.get(h.into_raw()) else { return xr::Result::ERROR_HANDLE_INVALID };
    let out = out as *mut xr::SwapchainImageOpenGLESKHR;
    if capacity > 0 && !out.is_null() && (*out).ty != xr::StructureType::SWAPCHAIN_IMAGE_OPENGL_ES_KHR {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    enumerate(capacity, count, out, sc.textures.len(), |i, im| im.image = sc.textures[i])
}

pub unsafe extern "system" fn acquire_swapchain_image(
    h: xr::Swapchain,
    _info: *const xr::SwapchainImageAcquireInfo,
    index: *mut u32,
) -> xr::Result {
    let Some(sc) = SWAPCHAINS.get(h.into_raw()) else { return xr::Result::ERROR_HANDLE_INVALID };
    if index.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let mut st = sc.st.lock().unwrap();
    let n = sc.textures.len() as u32;
    if st.acquired.len() as u32 >= n {
        return xr::Result::ERROR_CALL_ORDER_INVALID;
    }
    let i = st.next;
    st.next = (i + 1) % n;
    st.acquired.push_back(i);
    *index = i;
    xr::Result::SUCCESS
}

pub unsafe extern "system" fn wait_swapchain_image(h: xr::Swapchain, info: *const xr::SwapchainImageWaitInfo) -> xr::Result {
    guard("xrWaitSwapchainImage", || {
        let Some(sc) = SWAPCHAINS.get(h.into_raw()) else { return xr::Result::ERROR_HANDLE_INVALID };
        if info.is_null() {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        let i = {
            let st = sc.st.lock().unwrap();
            if st.waited.is_some() {
                return xr::Result::ERROR_CALL_ORDER_INVALID;
            }
            match st.acquired.front() {
                Some(&i) => i,
                None => return xr::Result::ERROR_CALL_ORDER_INVALID,
            }
        };
        let Some(s) = SESSIONS.get(sc.session) else { return xr::Result::ERROR_HANDLE_INVALID };
        let timeout = (*info).timeout.as_nanos();
        let deadline = (timeout >= 0 && timeout < i64::MAX).then(|| Instant::now() + Duration::from_nanos(timeout as u64));
        let conn = &s.instance.conn;
        let mut st = conn.state();
        loop {
            let held = !st.closed && st.held.get(&sc.id).and_then(|h| h.get(i as usize)).copied().unwrap_or(false);
            if !held {
                break;
            }
            let wait = match deadline {
                Some(d) => match d.checked_duration_since(Instant::now()) {
                    Some(left) if !left.is_zero() => left,
                    _ => return xr::Result::TIMEOUT_EXPIRED,
                },
                None => Duration::from_millis(500),
            };
            st = conn.wait(st, wait);
        }
        drop(st);
        sc.st.lock().unwrap().waited = Some(i);
        xr::Result::SUCCESS
    })
}

pub unsafe extern "system" fn release_swapchain_image(h: xr::Swapchain, _info: *const xr::SwapchainImageReleaseInfo) -> xr::Result {
    guard("xrReleaseSwapchainImage", || {
        let Some(sc) = SWAPCHAINS.get(h.into_raw()) else { return xr::Result::ERROR_HANDLE_INVALID };
        let mut st = sc.st.lock().unwrap();
        let Some(i) = st.waited.take() else { return xr::Result::ERROR_CALL_ORDER_INVALID };
        st.acquired.pop_front();
        // The app's drawing into the image is queued on its context: fence it, so
        // AstraVR reads the image only once the GPU has finished it.
        st.fences[i as usize] = gl::fence_now();
        st.last_released = Some(i);
        xr::Result::SUCCESS
    })
}

// ---------------------------------------------------------------- frames

pub unsafe extern "system" fn wait_frame(h: xr::Session, _info: *const xr::FrameWaitInfo, out: *mut xr::FrameState) -> xr::Result {
    guard("xrWaitFrame", || {
        let s = tri!(session(h));
        if out.is_null() {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        let last = {
            let inner = s.inner.lock().unwrap();
            if !inner.running {
                return xr::Result::ERROR_SESSION_NOT_RUNNING;
            }
            inner.last_seq
        };
        let conn = &s.instance.conn;
        let period = (1e9 / conn.welcome.refresh_hz.max(1.0) as f64) as i64;
        // Wait for AstraVR's next frame; without one (no headset streaming), pace the app
        // slowly so it stays alive but idle.
        let deadline = Instant::now() + TICK_WAIT;
        let tick = {
            let mut st = conn.state();
            loop {
                if let Some(t) = st.ticks.back().filter(|t| t.seq > last) {
                    break Some(*t);
                }
                if st.closed {
                    break None;
                }
                match deadline.checked_duration_since(Instant::now()) {
                    Some(left) if !left.is_zero() => st = conn.wait(st, left),
                    _ => break None,
                }
            }
        };
        housekeeping(&s.instance);
        let mut inner = s.inner.lock().unwrap();
        let inst = &s.instance;
        let t = match tick {
            Some(t) => {
                inner.last_seq = t.seq;
                t
            }
            None => {
                // Keep display times increasing; seq 0 tells AstraVR there was no tick.
                let mut t = conn.state().ticks.back().copied().unwrap_or(proto::Tick {
                    kind: proto::kind::TICK,
                    state: proto::state::VISIBLE | proto::state::FOCUSED,
                    seq: 0,
                    display_time: 0,
                    period_ns: period,
                    pose_time: 0,
                    head: proto::Pose { orientation: [0.0, 0.0, 0.0, 1.0], position: [0.0, 1.6, 0.0] },
                    head_velocity: Default::default(),
                    hands: Default::default(),
                });
                t.seq = 0;
                t.display_time = (inner.last_display + period).max(now_ns() + period);
                t
            }
        };
        inner.last_display = inner.last_display.max(t.display_time);
        if inner.state == xr::SessionState::READY && !inner.exit_requested {
            push_state(inst, s.handle, &mut inner, xr::SessionState::SYNCHRONIZED);
        }
        follow_host_state(inst, s.handle, &mut inner, t.state);
        let visible = matches!(inner.state, xr::SessionState::VISIBLE | xr::SessionState::FOCUSED);
        inner.waited = Some(t);
        let o = &mut *out;
        o.predicted_display_time = xr::Time::from_nanos(t.display_time);
        o.predicted_display_period = xr::Duration::from_nanos(t.period_ns.max(1));
        o.should_render = visible.into();
        xr::Result::SUCCESS
    })
}

pub unsafe extern "system" fn begin_frame(h: xr::Session, _info: *const xr::FrameBeginInfo) -> xr::Result {
    let s = tri!(session(h));
    let mut inner = s.inner.lock().unwrap();
    if !inner.running {
        return xr::Result::ERROR_SESSION_NOT_RUNNING;
    }
    let Some(t) = inner.waited.take() else { return xr::Result::ERROR_CALL_ORDER_INVALID };
    let discarded = inner.began.replace(t).is_some();
    if discarded {
        xr::Result::FRAME_DISCARDED
    } else {
        xr::Result::SUCCESS
    }
}

fn wire_fov(f: &xr::Fovf) -> proto::Fov {
    proto::Fov { left: f.angle_left, right: f.angle_right, up: f.angle_up, down: f.angle_down }
}

/// One layer's image: the swapchain's last released image and its fence.
/// The image a layer shows, or None for a Surface swapchain the app has not drawn into
/// yet (the layer is left out).
fn layer_image(
    s: &Session,
    sub: &xr::SwapchainSubImage,
    fds: &mut Vec<OwnedFd>,
    used: &mut Vec<(u32, u32)>,
) -> Result<Option<proto::LayerImage>, xr::Result> {
    let sc = SWAPCHAINS.get(sub.swapchain.into_raw()).ok_or(xr::Result::ERROR_HANDLE_INVALID)?;
    if sc.session != s.handle {
        return Err(xr::Result::ERROR_HANDLE_INVALID);
    }
    let r = sub.image_rect;
    if r.extent.width <= 0 || r.extent.height <= 0 || r.offset.x < 0 || r.offset.y < 0
        || (r.offset.x + r.extent.width) as u32 > sc.width || (r.offset.y + r.extent.height) as u32 > sc.height
    {
        return Err(xr::Result::ERROR_SWAPCHAIN_RECT_INVALID);
    }
    if let Some(surface) = &sc.surface {
        let Some((image, fence)) = surface.lock().unwrap().latest(&s.instance.conn, sc.id) else { return Ok(None) };
        let fence = match fence {
            Some(f) => {
                fds.push(f);
                fds.len() as i32 - 1
            }
            None => -1,
        };
        used.push((sc.id, image));
        return Ok(Some(proto::LayerImage {
            swapchain: sc.id,
            image,
            rect: [r.offset.x, r.offset.y, r.extent.width, r.extent.height],
            fence,
            _pad: 0,
        }));
    }
    let mut st = sc.st.lock().unwrap();
    let image = st.last_released.ok_or(xr::Result::ERROR_LAYER_INVALID)?;
    let fence = match st.fences[image as usize].take() {
        Some(f) => {
            fds.push(f);
            fds.len() as i32 - 1
        }
        None => -1,
    };
    used.push((sc.id, image));
    Ok(Some(proto::LayerImage {
        swapchain: sc.id,
        image,
        rect: [r.offset.x, r.offset.y, r.extent.width, r.extent.height],
        fence,
        _pad: 0,
    }))
}

fn layer_flags(f: xr::CompositionLayerFlags) -> u32 {
    let mut out = 0;
    if f.contains(xr::CompositionLayerFlags::BLEND_TEXTURE_SOURCE_ALPHA) {
        out |= proto::layer::ALPHA;
    }
    if f.contains(xr::CompositionLayerFlags::UNPREMULTIPLIED_ALPHA) {
        out |= proto::layer::UNPREMULTIPLIED;
    }
    out
}

pub unsafe extern "system" fn end_frame(h: xr::Session, info: *const xr::FrameEndInfo) -> xr::Result {
    guard("xrEndFrame", || {
        let s = tri!(session(h));
        if info.is_null() || (*info).ty != xr::StructureType::FRAME_END_INFO {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        let info = &*info;
        let tick = {
            let mut inner = s.inner.lock().unwrap();
            if !inner.running {
                return xr::Result::ERROR_SESSION_NOT_RUNNING;
            }
            match inner.began.take() {
                Some(t) => t,
                None => return xr::Result::ERROR_CALL_ORDER_INVALID,
            }
        };
        if info.display_time.as_nanos() <= 0 {
            return xr::Result::ERROR_TIME_INVALID;
        }
        if info.environment_blend_mode != xr::EnvironmentBlendMode::OPAQUE {
            return xr::Result::ERROR_ENVIRONMENT_BLEND_MODE_UNSUPPORTED;
        }
        if info.layer_count as usize > proto::MAX_LAYERS {
            return xr::Result::ERROR_LAYER_LIMIT_EXCEEDED;
        }
        let mut frame = proto::Frame { tick: tick.seq, display_time: info.display_time.as_nanos(), ..Default::default() };
        let mut fds: Vec<OwnedFd> = Vec::new();
        let mut used = Vec::new();
        let ticks = s.instance.conn.state().ticks.clone();
        let at = tick_at(&ticks, info.display_time.as_nanos());
        'layers: for li in 0..info.layer_count as usize {
            let header = *info.layers.add(li);
            if header.is_null() {
                return xr::Result::ERROR_LAYER_INVALID;
            }
            let mut out = proto::Layer::default();
            match (*header).ty {
                xr::StructureType::COMPOSITION_LAYER_PROJECTION => {
                    let l = &*(header as *const xr::CompositionLayerProjection);
                    if l.view_count != 2 || l.views.is_null() {
                        return xr::Result::ERROR_VALIDATION_FAILURE;
                    }
                    let Some(space) = SPACES.get(l.space.into_raw()) else { return xr::Result::ERROR_HANDLE_INVALID };
                    let base = {
                        let mut inner = s.inner.lock().unwrap();
                        space_pose(&space, &mut inner, at.as_ref())
                    };
                    let Some(base) = base else { continue };
                    out.kind = proto::layer::PROJECTION;
                    out.flags = layer_flags(l.layer_flags);
                    for eye in 0..2 {
                        let v = &*l.views.add(eye);
                        let Some(img) = tri!(layer_image(&s, &v.sub_image, &mut fds, &mut used)) else { continue 'layers };
                        out.images[eye] = img;
                        out.poses[eye] = base.compose(&Pose::from_xr(&v.pose)).to_wire();
                        out.fovs[eye] = wire_fov(&v.fov);
                    }
                }
                xr::StructureType::COMPOSITION_LAYER_QUAD => {
                    let l = &*(header as *const xr::CompositionLayerQuad);
                    let Some(space) = SPACES.get(l.space.into_raw()) else { return xr::Result::ERROR_HANDLE_INVALID };
                    out.kind = proto::layer::QUAD;
                    out.flags = layer_flags(l.layer_flags);
                    out.eye = match l.eye_visibility {
                        xr::EyeVisibility::LEFT => 1,
                        xr::EyeVisibility::RIGHT => 2,
                        _ => 0,
                    };
                    let quad = Pose::from_xr(&l.pose);
                    // Head-locked quads stay relative to the head; AstraVR applies the
                    // head pose it draws the frame with.
                    let pose = match &space.kind {
                        SpaceKind::Reference(xr::ReferenceSpaceType::VIEW) => {
                            out.flags |= proto::layer::HEAD_LOCKED;
                            Some(space.offset.compose(&quad))
                        }
                        _ => {
                            let mut inner = s.inner.lock().unwrap();
                            space_pose(&space, &mut inner, at.as_ref()).map(|b| b.compose(&quad))
                        }
                    };
                    let Some(pose) = pose else { continue };
                    let Some(img) = tri!(layer_image(&s, &l.sub_image, &mut fds, &mut used)) else { continue };
                    out.images[0] = img;
                    out.poses[0] = pose.to_wire();
                    out.size = [l.size.width, l.size.height];
                }
                _ => {
                    // Cylinders, equirects and the rest are not offered; skip rather than fail.
                    continue;
                }
            }
            frame.layers[frame.layer_count as usize] = out;
            frame.layer_count += 1;
        }
        // Mark what AstraVR now holds before sending, so a quick release is not lost.
        {
            let mut st = s.instance.conn.state();
            for (id, image) in &used {
                if let Some(slot) = st.held.get_mut(id).and_then(|h| h.get_mut(*image as usize)) {
                    *slot = true;
                }
            }
        }
        let raw: Vec<_> = fds.iter().map(|f| f.as_raw_fd()).collect();
        if !s.instance.conn.send(&frame, &raw) {
            let mut st = s.instance.conn.state();
            for (id, image) in &used {
                if let Some(slot) = st.held.get_mut(id).and_then(|h| h.get_mut(*image as usize)) {
                    *slot = false;
                }
            }
        }
        xr::Result::SUCCESS
    })
}

