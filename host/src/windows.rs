//! Ordinary Android apps in floating VR windows.
//!
//! The window helper (host/java/dev/astravr/host/wm/Helper.java, started over adb as the
//! shell user) creates a trusted virtual display per window and launches the app there.
//! The display renders straight into a Surface from an AImageReader owned here; each new
//! frame's AHardwareBuffer is bound to a GL external texture through an EGLImage, so app
//! pixels never touch the CPU. Laser input is sent back as touches, scrolls and keys.

use crate::audio::Sfx;
use crate::{
    launcher::{self, BarPart, KeyAction, KeyboardState, VoiceUi},
    models,
    typing::{SpellAnswer, Typing, VoiceEvent},
    ui,
};
use alvr_common::{
    glam::{Mat4, Quat, Vec2, Vec3},
    Pose,
};
use android_activity::AndroidApp;
use glow::HasContext;
use jni::{
    objects::{GlobalRef, JClass, JObject, JValue},
    JNIEnv, JavaVM,
};
use ndk::{
    hardware_buffer::HardwareBufferUsage,
    media::image_reader::{AcquireResult, Image, ImageFormat, ImageReader},
    native_window::NativeWindow,
};
use std::{
    ffi::c_void,
    sync::Arc,
    time::{Duration, Instant},
};

/// Virtual display size: a landscape tablet layout (1024 x 640 dp at 200 dpi).
pub const DISPLAY_W: i32 = 1280;
pub const DISPLAY_H: i32 = 800;
pub const DISPLAY_DPI: i32 = 200;
/// Window width in the world, in metres.
const WIDTH_M: f32 = 1.5;
/// Window scale in the world: a 1280-pixel-wide display is WIDTH_M wide.
const M_PER_PX: f32 = WIDTH_M / DISPLAY_W as f32;
/// Display sizes a window may take, in pixels.
const MIN_PX: i32 = 360;
const MAX_PX: i32 = 2560;
/// Side of the square resize grip zone at a resizable window's bottom-right corner.
const GRIP_M: f32 = 0.09;
const OPEN_DISTANCE: f32 = 1.35;
const BAR_GAP_M: f32 = 0.03;

const TEXTURE_EXTERNAL_OES: u32 = 0x8D65;
const EGL_NATIVE_BUFFER_ANDROID: u32 = 0x3140;
const EGL_IMAGE_PRESERVED_KHR: i32 = 0x30D2;
const EGL_NONE: i32 = 0x3038;
const KEYCODE_BACK: i32 = 4;
const ACTION_DOWN: i32 = 0;
const ACTION_UP: i32 = 1;
const ACTION_MOVE: i32 = 2;
const KEYCODE_DEL: i32 = 67;
const KEYCODE_ENTER: i32 = 66;
const KEYCODE_DPAD_LEFT: i32 = 21;
const KEYCODE_DPAD_RIGHT: i32 = 22;
/// VR keyboard width in meters (until resized while dragging), its limits, and its tilt back
/// from upright (radians) where it sits under what it types into.
const KB_WIDTH_M: f32 = 0.82;
const KB_WIDTH_RANGE: (f32, f32) = (0.45, 1.6);
const KB_TILT: f32 = 0.5;

// ---------------------------------------------------------------- JNI bridge (dev.astravr.host.Wm)

struct Bridge {
    vm: JavaVM,
    class: GlobalRef,
    activity: GlobalRef,
}

/// What an activity's manifest asks for (see Wm.layout).
#[derive(Clone, Copy, Default, Debug)]
struct Layout {
    size: (i32, i32),
    orientation: i32,
    resizable: bool,
    min: (i32, i32),
}

impl Layout {
    /// The display size to open the app at.
    fn display_size(&self) -> (i32, i32) {
        let (mut w, mut h) = if self.orientation == 2 { (DISPLAY_H, DISPLAY_W) } else { (DISPLAY_W, DISPLAY_H) };
        if self.size.0 > 0 {
            w = self.size.0;
        }
        if self.size.1 > 0 {
            h = self.size.1;
        }
        clamp_size(w.max(self.min.0), h.max(self.min.1))
    }
}

fn clamp_size(w: i32, h: i32) -> (i32, i32) {
    (w.clamp(MIN_PX, MAX_PX) & !1, h.clamp(MIN_PX, MAX_PX) & !1)
}

impl Bridge {
    fn new(app: &AndroidApp) -> jni::errors::Result<Self> {
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) }?;
        let (class, activity) = {
            let mut env = vm.attach_current_thread_permanently()?;
            // App classes are only visible through the activity's class loader.
            let act = unsafe { JObject::from_raw(app.activity_as_ptr() as jni::sys::jobject) };
            let class = env.with_local_frame(8, |env| -> jni::errors::Result<GlobalRef> {
                let loader = env.call_method(&act, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?.l()?;
                let name = env.new_string("dev.astravr.host.Wm")?;
                let cls = env
                    .call_method(&loader, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;", &[(&name).into()])?
                    .l()?;
                env.new_global_ref(cls)
            })?;
            (class, env.new_global_ref(&act)?)
        };
        Ok(Self { vm, class, activity })
    }

    fn call<T>(&self, f: impl FnOnce(&mut JNIEnv, &JClass) -> jni::errors::Result<T>) -> Option<T> {
        let mut env = self.vm.attach_current_thread_permanently().ok()?;
        let cls: &JClass = self.class.as_obj().into();
        let r = env.with_local_frame(8, |env| f(env, cls));
        match r {
            Ok(v) => Some(v),
            Err(e) => {
                if env.exception_check().unwrap_or(false) {
                    env.exception_describe().ok();
                    env.exception_clear().ok();
                }
                log::warn!("window helper call failed: {e}");
                None
            }
        }
    }

    fn ready(&self) -> bool {
        self.call(|env, c| env.call_static_method(c, "ready", "()Z", &[])?.z()).unwrap_or(false)
    }

    fn layout(&self, pkg: &str, activity: &str) -> Layout {
        let act = self.activity.clone();
        self.call(|env, c| {
            let p = env.new_string(pkg)?;
            let a = env.new_string(activity)?;
            let arr = env
                .call_static_method(
                    c,
                    "layout",
                    "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;I)[I",
                    &[act.as_obj().into(), (&p).into(), (&a).into(), DISPLAY_DPI.into()],
                )?
                .l()?;
            let arr: jni::objects::JIntArray = arr.into();
            let mut v = [0i32; 6];
            env.get_int_array_region(&arr, 0, &mut v)?;
            Ok(Layout { size: (v[0], v[1]), orientation: v[2], resizable: v[3] != 0, min: (v[4], v[5]) })
        })
        .unwrap_or(Layout { resizable: true, ..Default::default() })
    }

    fn resize(&self, display: i32, size: (i32, i32), window: &NativeWindow) -> bool {
        self.call(|env, c| {
            let surface = unsafe { JObject::from_raw(window.to_surface(env.get_raw() as *mut _) as jni::sys::jobject) };
            env.call_static_method(
                c,
                "resize",
                "(IIIILandroid/view/Surface;)Z",
                &[display.into(), size.0.into(), size.1.into(), DISPLAY_DPI.into(), (&surface).into()],
            )?
            .z()
        })
        .unwrap_or(false)
    }

    fn open(&self, pkg: &str, activity: &str, size: (i32, i32), window: &NativeWindow) -> i32 {
        self.call(|env, c| {
            let surface = unsafe { JObject::from_raw(window.to_surface(env.get_raw() as *mut _) as jni::sys::jobject) };
            let p = env.new_string(pkg)?;
            let a = env.new_string(activity)?;
            env.call_static_method(
                c,
                "open",
                "(Ljava/lang/String;Ljava/lang/String;IIIZLandroid/view/Surface;)I",
                &[
                    (&p).into(),
                    (&a).into(),
                    size.0.into(),
                    size.1.into(),
                    DISPLAY_DPI.into(),
                    JValue::Bool(0),
                    (&surface).into(),
                ],
            )?
            .i()
        })
        .unwrap_or(-1)
    }

    fn touch(&self, display: i32, action: i32, p: Vec2) {
        self.call(|env, c| {
            env.call_static_method(c, "touch", "(IIFF)V", &[display.into(), action.into(), p.x.into(), p.y.into()])
                .map(|_| ())
        });
    }

    fn scroll(&self, display: i32, p: Vec2, v: f32) {
        self.call(|env, c| {
            env.call_static_method(c, "scroll", "(IFFF)V", &[display.into(), p.x.into(), p.y.into(), v.into()])
                .map(|_| ())
        });
    }

    fn key(&self, display: i32, code: i32) {
        self.call(|env, c| env.call_static_method(c, "key", "(II)V", &[display.into(), code.into()]).map(|_| ()));
    }

    fn audio(&self, port: u16, token: &str) -> bool {
        self.call(|env, c| {
            let t = env.new_string(token)?;
            env.call_static_method(c, "audio", "(ILjava/lang/String;)Z", &[(port as i32).into(), (&t).into()])?.z()
        })
        .unwrap_or(false)
    }

    fn audio_stop(&self) {
        self.call(|env, c| env.call_static_method(c, "audioStop", "()V", &[]).map(|_| ()));
    }

    fn text(&self, display: i32, s: &str) {
        self.call(|env, c| {
            let t = env.new_string(s)?;
            env.call_static_method(c, "text", "(ILjava/lang/String;)V", &[display.into(), (&t).into()]).map(|_| ())
        });
    }

    fn close(&self, display: i32) {
        self.call(|env, c| env.call_static_method(c, "close", "(I)V", &[display.into()]).map(|_| ()));
    }

    fn launch(&self, display: i32, pkg: &str, activity: &str) {
        self.call(|env, c| {
            let p = env.new_string(pkg)?;
            let a = env.new_string(activity)?;
            env.call_static_method(c, "launch", "(ILjava/lang/String;Ljava/lang/String;)V", &[display.into(), (&p).into(), (&a).into()])
                .map(|_| ())
        });
    }
}

// ---------------------------------------------------------------- EGLImage import

type GetClientBufferFn = unsafe extern "C" fn(*const c_void) -> *mut c_void;
type CreateImageFn = unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *mut c_void, *const i32) -> *mut c_void;
type DestroyImageFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32;
type TargetTextureFn = unsafe extern "C" fn(u32, *mut c_void);

pub(crate) struct EglFns {
    pub display: *mut c_void,
    pub get_client_buffer: GetClientBufferFn,
    pub create_image: CreateImageFn,
    pub destroy_image: DestroyImageFn,
    pub target_texture: TargetTextureFn,
}

impl EglFns {
    pub fn load(egl: &crate::egl::Egl) -> Option<Self> {
        let get = |n: &str| egl.api.get_proc_address(n).map(|f| f as *const c_void);
        unsafe {
            Some(Self {
                display: egl.display.as_ptr(),
                get_client_buffer: std::mem::transmute::<*const c_void, GetClientBufferFn>(get("eglGetNativeClientBufferANDROID")?),
                create_image: std::mem::transmute::<*const c_void, CreateImageFn>(get("eglCreateImageKHR")?),
                destroy_image: std::mem::transmute::<*const c_void, DestroyImageFn>(get("eglDestroyImageKHR")?),
                target_texture: std::mem::transmute::<*const c_void, TargetTextureFn>(get("glEGLImageTargetTexture2DOES")?),
            })
        }
    }
}

// ---------------------------------------------------------------- windows

pub struct AppWindow {
    pub id: u32,
    pub label: String,
    pub package: String,
    /// The activity it was opened with, and when.
    pub activity: String,
    pub opened: Instant,
    display: i32,
    reader: ImageReader,
    _surface: NativeWindow,
    current: Option<(Image, *mut c_void)>,
    texture: glow::Texture,
    pub frames: u64,
    pub panel: ui::Panel,
    pub minimized: bool,
    bar_tex: glow::Texture,
    bar_fb: glow::Framebuffer,
    /// What the bar texture currently shows: (hover, grabbing, focused).
    bar_shown: Option<(Option<BarPart>, bool, bool)>,
    hover: Option<BarPart>,
    /// Display size in pixels.
    pub size: (i32, i32),
    resizable: bool,
    min: (i32, i32),
    grip_hover: bool,
}

impl AppWindow {
    /// The bar under the window, as a panel of its own.
    pub fn bar(&self) -> ui::Panel {
        let w = self.panel.width * 0.42;
        let h = w * launcher::WBAR.y / launcher::WBAR.x;
        let dy = -(self.panel.height / 2.0 + BAR_GAP_M + h / 2.0);
        ui::Panel { pose: self.panel.pose * Mat4::from_translation(Vec3::new(0.0, dy, 0.0)), width: w, height: h, radius: 0.0 }
    }

    /// The resize grip zone, centered on the bottom-right corner (resizable apps only).
    fn grip(&self) -> Option<ui::Panel> {
        self.resizable.then(|| ui::Panel {
            pose: self.panel.edge_frame(-self.panel.height / 2.0) * Mat4::from_translation(Vec3::new(0.0, 0.0, 0.002)),
            width: GRIP_M,
            height: GRIP_M,
            radius: 0.0,
        })
    }
}

/// What a laser is pointing at.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Target {
    Launcher,
    Content(u32),
    Bar(u32, BarPart),
    /// The resize grip of a window.
    Resize(u32),
    /// The VR keyboard.
    Keyboard,
}

/// Where the VR keyboard's keys go.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum KbTarget {
    Window(u32),
    Launcher,
}

/// The VR keyboard while it is shown.
struct Keyboard {
    target: KbTarget,
    st: KeyboardState,
    /// The state the texture shows.
    shown: Option<KeyboardState>,
    flash_until: Option<Instant>,
    /// Backspace held: when it next repeats.
    repeat_at: Option<Instant>,
    last_shift: Option<Instant>,
    panel: ui::Panel,
    /// Being moved by the laser.
    drag: Option<KbDrag>,
    /// Where it sits relative to what it types into, chosen when it opened (facing the head
    /// then), unless the user has moved it.
    rest: Option<Mat4>,
    /// The word being typed (as sent), for suggestions and autocorrect. Cleared when the
    /// cursor may have moved, since what surrounds it is unknown.
    word: String,
    /// The spell checker's answer about `word`.
    answer: Option<SpellAnswer>,
    /// The last autocorrection (as typed, as fixed, the separator after it), which a
    /// backspace right after undoes.
    last_fix: Option<(String, String, String)>,
    /// A word the user put back after autocorrect: left alone from then on.
    keep: Option<String>,
    /// The last thing typed ended inside a word (voice text then needs a space first).
    after_word: bool,
    /// Voice typing is listening: since when, and the headset mic sample count then.
    listening: bool,
    /// The latest words heard, in case the final result comes back empty.
    heard: String,
    listen_check: Option<(Instant, u64)>,
    note_until: Option<Instant>,
}

impl Keyboard {
    /// Before a separator: the autocorrection to make, as (backspaces, replacement), and
    /// remembers it so a backspace can undo it. (0, "") when the word stands.
    fn autocorrect(&mut self, sep: &str) -> (usize, String) {
        self.last_fix = None;
        let word = std::mem::take(&mut self.word);
        let answer = self.answer.take();
        if word.chars().count() < 2 || self.keep.as_deref() == Some(word.as_str()) {
            return (0, String::new());
        }
        let Some(a) = answer.filter(|a| a.word == word) else { return (0, String::new()) };
        let Some(fix) = a.autocorrection().filter(|f| *f != word) else { return (0, String::new()) };
        // Keep the typed word's capital.
        let fix: String = if word.chars().next().is_some_and(char::is_uppercase) {
            let mut c = fix.chars();
            c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
        } else {
            fix.to_string()
        };
        self.last_fix = Some((word.clone(), fix.clone(), sep.to_string()));
        (word.chars().count(), fix)
    }

    /// The strip from the spell checker's answer about the word being typed.
    fn refresh_suggestions(&mut self) {
        let mut slots: [Option<String>; 3] = [None, None, None];
        let mut auto = None;
        if let Some(a) = self.answer.as_ref().filter(|a| a.word == self.word && !self.word.is_empty()) {
            if !a.suggestions.is_empty() {
                slots[0] = Some(self.word.clone());
                slots[1] = a.suggestions.first().cloned();
                slots[2] = a.suggestions.get(1).cloned();
                if a.autocorrection().is_some() && self.keep.as_deref() != Some(self.word.as_str()) {
                    auto = Some(1);
                }
            }
        }
        self.st.suggestions = slots;
        self.st.autocorrect = auto;
    }
}

struct KbDrag {
    distance: f32,
    /// From the laser's point to the keyboard's center, turned with the laser's heading (so
    /// the keyboard sweeps around the user with it, staying whole rather than pivoting on
    /// the grip).
    offset: Vec3,
}

/// A rotation about the vertical axis to `dir`'s heading.
fn heading(dir: Vec3) -> Quat {
    Quat::from_rotation_y(f32::atan2(-dir.x, -dir.z))
}

/// GL and egui resources for the keyboard (made once).
struct KeyboardGfx {
    ctx: egui::Context,
    painter: egui_glow::Painter,
    tex: glow::Texture,
    fb: glow::Framebuffer,
}

pub struct WindowDraw {
    pub model: Mat4,
    pub texture: glow::Texture,
    pub ready: bool,
    pub texel: [f32; 2],
    pub bar_model: Mat4,
    pub bar_texture: glow::Texture,
    /// Resize grip: the window's bottom-right corner, its right and up axes (unit), and
    /// whether it is hovered or held.
    pub grip: Option<(Vec3, Vec3, Vec3, bool)>,
    /// Curvature (see ui::Panel): angle spanned and radius; 0 when flat.
    pub arc: f32,
    pub radius: f32,
    /// Surface size in meters.
    pub size_m: (f32, f32),
}

#[derive(Default)]
pub struct Output {
    /// A light haptic tick for the pointing hand.
    pub tick: bool,
    /// An interface sound to play where the pointer is.
    pub sound: Option<crate::audio::Sfx>,
}

struct Touch {
    window: u32,
    display: i32,
    at: Vec2,
    last: Vec2,
    locked: bool,
}

struct Grab {
    window: u32,
    distance: f32,
    local: Vec3,
}

/// Dragging a window's corner: the window resizes around its center.
struct Resize {
    window: u32,
    /// The window as it was when the drag began; its surface is the drag surface.
    start: ui::Panel,
    /// Where the grip was taken relative to the corner, in surface units (meters along
    /// the surface, meters up), so it doesn't jump.
    offset: Vec2,
}

pub struct Windows {
    bridge: Option<Bridge>,
    egl: Option<EglFns>,
    gl: Arc<glow::Context>,
    chrome_ctx: egui::Context,
    chrome: egui_glow::Painter,
    pub list: Vec<AppWindow>,
    next_id: u32,
    pub focused: Option<u32>,
    ready: bool,
    ready_checked: Option<Instant>,
    trigger_down: bool,
    smoothed: Option<(u32, Vec2)>,
    touch: Option<Touch>,
    grab: Option<Grab>,
    resize: Option<Resize>,
    /// Curvature radius for windows (0 = flat).
    radius: f32,
    kb: Option<Keyboard>,
    kb_gfx: Option<KeyboardGfx>,
    /// Where the launcher panel is, for a keyboard typing into it.
    launcher_anchor: Option<(Mat4, f32)>,
    /// Keyboard width (m), kept when it is resized.
    kb_width: f32,
    /// Where the keyboard was moved to, relative to what it types into: for windows, and for
    /// the launcher. Used the next time it opens too.
    kb_offset: [Option<Mat4>; 2],
    /// Spelling suggestions and voice typing.
    typing: Option<Typing>,
    /// The head's position at the last input, for facing the keyboard.
    head: Option<Vec3>,
    /// Keys typed into the launcher, taken by the main loop.
    pub launcher_keys: Vec<KeyAction>,
    last_target: Option<Target>,
    scroll_acc: f32,
    /// App audio capture has been requested from the current helper connection.
    audio_on: bool,
}

impl Windows {
    pub fn new(app: &AndroidApp, gfx: &crate::gfx::Gfx) -> anyhow_lite::Result<Self> {
        let bridge = match Bridge::new(app) {
            Ok(b) => Some(b),
            Err(e) => {
                log::warn!("window bridge unavailable: {e}");
                None
            }
        };
        let egl = EglFns::load(&gfx.egl);
        if egl.is_none() {
            log::warn!("EGLImage import functions missing; VR windows are disabled");
        }
        let chrome = egui_glow::Painter::new(Arc::clone(&gfx.gl), "", None, false).map_err(|e| format!("bar painter: {e}"))?;
        Ok(Self {
            bridge,
            egl,
            gl: Arc::clone(&gfx.gl),
            chrome_ctx: launcher::bar_context(),
            chrome,
            list: Vec::new(),
            next_id: 1,
            focused: None,
            ready: false,
            ready_checked: None,
            trigger_down: false,
            smoothed: None,
            touch: None,
            grab: None,
            resize: None,
            radius: 0.0,
            kb: None,
            kb_gfx: None,
            launcher_anchor: None,
            kb_width: KB_WIDTH_M,
            kb_offset: [None, None],
            typing: Typing::new(app),
            head: None,
            launcher_keys: Vec::new(),
            last_target: None,
            scroll_acc: 0.0,
            audio_on: false,
        })
    }

    /// Whether the window helper is connected (checked once a second).
    pub fn ready(&mut self) -> bool {
        if self.ready_checked.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
            let was = self.ready;
            self.ready = self.egl.is_some() && self.bridge.as_ref().is_some_and(|b| b.ready());
            self.ready_checked = Some(Instant::now());
            if !self.ready {
                self.audio_on = false;
            }
            if was && !self.ready && !self.list.is_empty() {
                log::warn!("window helper went away; closing {} window(s)", self.list.len());
                for id in self.list.iter().map(|w| w.id).collect::<Vec<_>>() {
                    self.close(id);
                }
            }
        }
        self.ready
    }

    /// Routes app audio to the headset while streaming (the helper takes it off the tablet
    /// speakers), and gives it back to the tablet otherwise.
    pub fn sync_audio(&mut self, streaming: bool, port: u16, token: &str) {
        let want = streaming && self.ready();
        if want == self.audio_on {
            return;
        }
        let Some(b) = &self.bridge else { return };
        if want {
            self.audio_on = b.audio(port, token);
        } else {
            b.audio_stop();
            self.audio_on = false;
        }
    }

    pub fn infos(&self) -> Vec<launcher::WindowInfo> {
        self.list
            .iter()
            .map(|w| launcher::WindowInfo {
                id: w.id,
                label: w.label.clone(),
                package: w.package.clone(),
                minimized: w.minimized,
                focused: self.focused == Some(w.id),
            })
            .collect()
    }

    /// Opens `package` in a new window in front of `head`.
    pub fn open(&mut self, package: &str, activity: &str, label: &str, head: &Pose) -> Result<(), String> {
        // An app runs in one place: bring its window back rather than opening a second
        // (which Android would leave empty, delivering the launch to the first). Another of
        // its activities (DroidDeck's SteamVR view, say) starts in that window too, so its
        // task stays where it is: a new display would drag the whole task, and whatever runs
        // in it (Steam), along.
        if let Some(w) = self.list.iter().find(|w| w.package == package) {
            let (id, display) = (w.id, w.display);
            if !activity.is_empty() && w.activity != activity {
                log::info!("window {id}: starting {activity} in it");
                if let Some(b) = &self.bridge {
                    b.launch(display, package, activity);
                }
            }
            self.focus(id, head);
            return Ok(());
        }
        let bridge = self.bridge.as_ref().ok_or("no window bridge")?;
        let layout = bridge.layout(package, activity);
        let size = layout.display_size();
        let reader = new_reader(size)?;
        let surface = reader.window().map_err(|e| format!("reader window: {e}"))?;
        let display = bridge.open(package, activity, size, &surface);
        if display < 0 {
            return Err("the window helper could not create a display".into());
        }
        let gl = &self.gl;
        let (texture, bar_tex, bar_fb) = unsafe {
            let texture = gl.create_texture()?;
            gl.bind_texture(TEXTURE_EXTERNAL_OES, Some(texture));
            gl.tex_parameter_i32(TEXTURE_EXTERNAL_OES, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(TEXTURE_EXTERNAL_OES, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(TEXTURE_EXTERNAL_OES, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(TEXTURE_EXTERNAL_OES, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            let bar_tex = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(bar_tex));
            let levels = (launcher::WBAR_TEX_W as f32).log2().floor() as i32 + 1;
            gl.tex_storage_2d(glow::TEXTURE_2D, levels, glow::RGBA8, launcher::WBAR_TEX_W as i32, launcher::WBAR_TEX_H as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR_MIPMAP_LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            let bar_fb = gl.create_framebuffer()?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(bar_fb));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(bar_tex), 0);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            (texture, bar_tex, bar_fb)
        };
        let mut panel = ui::Panel::new(size.0 as f32 * M_PER_PX, size.0 as f32 / size.1 as f32);
        panel.radius = self.radius;
        self.place_new(&mut panel, head);
        let id = self.next_id;
        self.next_id += 1;
        log::info!(
            "window {id}: {label} on display {display}, {}x{}{}",
            size.0,
            size.1,
            if layout.resizable { ", resizable" } else { "" }
        );
        self.list.push(AppWindow {
            id,
            label: label.to_string(),
            package: package.to_string(),
            activity: activity.to_string(),
            opened: Instant::now(),
            display,
            reader,
            _surface: surface,
            current: None,
            texture,
            frames: 0,
            panel,
            minimized: false,
            bar_tex,
            bar_fb,
            bar_shown: None,
            hover: None,
            size,
            resizable: layout.resizable,
            min: clamp_size(layout.min.0, layout.min.1),
            grip_hover: false,
        });
        self.focused = Some(id);
        Ok(())
    }

    /// In front of the user, turning left or right if another window, or the launcher
    /// (which stays open over everything), is already there.
    fn place_new(&self, panel: &mut ui::Panel, head: &Pose) {
        let yaw_to = |p: Vec3| {
            let d = p - head.position;
            f32::atan2(d.x, d.z)
        };
        let launcher_yaw = self.launcher_anchor.map(|(pose, _)| yaw_to(pose.w_axis.truncate()));
        for k in [0.0f32, 1.0, -1.0, 2.0, -2.0] {
            let turned = Pose { orientation: Quat::from_rotation_y(k * 0.85) * head.orientation, position: head.position };
            panel.recenter(&turned, OPEN_DISTANCE);
            let at = panel.pose.w_axis.truncate();
            let free = self
                .list
                .iter()
                .filter(|w| !w.minimized)
                .all(|w| (w.panel.pose.w_axis.truncate() - at).length() > 0.7);
            let apart = |a: f32, b: f32| {
                let d = (a - b).rem_euclid(std::f32::consts::TAU);
                d.min(std::f32::consts::TAU - d)
            };
            let clear_of_launcher = launcher_yaw.is_none_or(|ly| apart(ly, yaw_to(at)) > 0.7);
            if free && clear_of_launcher {
                return;
            }
        }
    }

    /// Brings a window back (from minimized, or from wherever it was) in front of the user.
    pub fn focus(&mut self, id: u32, head: &Pose) {
        let Some(i) = self.list.iter().position(|w| w.id == id) else { return };
        let mut panel = std::mem::replace(&mut self.list[i].panel, ui::Panel::new(1.0, 1.0));
        self.list[i].minimized = true; // excluded from the overlap test while it is placed
        self.place_new(&mut panel, head);
        let w = &mut self.list[i];
        w.panel = panel;
        w.minimized = false;
        self.focused = Some(id);
    }

    /// Puts a window away (the dock brings it back).
    pub fn minimize(&mut self, id: u32) {
        if let Some(w) = self.list.iter_mut().find(|w| w.id == id) {
            w.minimized = true;
            if self.kb.as_ref().is_some_and(|k| k.target == KbTarget::Window(id)) {
                self.close_keyboard();
            }
        }
    }

    pub fn close(&mut self, id: u32) {
        let Some(i) = self.list.iter().position(|w| w.id == id) else { return };
        let w = self.list.remove(i);
        if let Some(b) = &self.bridge {
            b.close(w.display);
        }
        unsafe {
            if let (Some((_img, ei)), Some(f)) = (w.current, &self.egl) {
                (f.destroy_image)(f.display, ei);
            }
            self.gl.delete_texture(w.texture);
            self.gl.delete_texture(w.bar_tex);
            self.gl.delete_framebuffer(w.bar_fb);
        }
        if self.focused == Some(id) {
            self.focused = self.list.last().map(|w| w.id);
        }
        if self.touch.as_ref().is_some_and(|t| t.window == id) {
            self.touch = None;
        }
        if self.grab.as_ref().is_some_and(|g| g.window == id) {
            self.grab = None;
        }
        if self.resize.as_ref().is_some_and(|r| r.window == id) {
            self.resize = None;
        }
        log::info!("window {id} closed");
    }

    /// Picks up new app frames and repaints window bars that changed. Call once per frame.
    pub fn update(&mut self) {
        self.place_keyboard();
        self.update_typing();
        let Some(f) = &self.egl else { return };
        let gl = &self.gl;
        for w in &mut self.list {
            if let Ok(AcquireResult::Image(img)) = w.reader.acquire_latest_image() {
                let Ok(hb) = img.hardware_buffer() else { continue };
                let attribs = [EGL_IMAGE_PRESERVED_KHR, 1, EGL_NONE];
                let image = unsafe {
                    let cb = (f.get_client_buffer)(hb.as_ptr() as *const c_void);
                    (f.create_image)(f.display, std::ptr::null_mut(), EGL_NATIVE_BUFFER_ANDROID, cb, attribs.as_ptr())
                };
                if image.is_null() {
                    log::warn!("window {}: eglCreateImageKHR failed", w.id);
                    continue;
                }
                unsafe {
                    gl.bind_texture(TEXTURE_EXTERNAL_OES, Some(w.texture));
                    (f.target_texture)(TEXTURE_EXTERNAL_OES, image);
                }
                if let Some((old, old_image)) = w.current.replace((img, image)) {
                    unsafe { (f.destroy_image)(f.display, old_image) };
                    drop(old);
                }
                if w.frames == 0 {
                    log::info!("window {}: first frame", w.id);
                }
                w.frames += 1;
            }
        }
        // Keyboard: repaint when its state changes.
        if let (Some(kb), Some(g)) = (&mut self.kb, &mut self.kb_gfx) {
            if kb.flash_until.is_some_and(|t| Instant::now() >= t) {
                kb.st.flash = None;
                kb.flash_until = None;
            }
            if kb.shown.as_ref() != Some(&kb.st) {
                let out = launcher::paint_keyboard(&g.ctx, &kb.st);
                let mut delta = out.textures_delta;
                unsafe {
                    gl.bind_framebuffer(glow::FRAMEBUFFER, Some(g.fb));
                    gl.viewport(0, 0, launcher::KB_TEX_W as i32, launcher::KB_TEX_H as i32);
                    gl.disable(glow::SCISSOR_TEST);
                    gl.clear_color(0.0, 0.0, 0.0, 0.0);
                    gl.clear(glow::COLOR_BUFFER_BIT);
                }
                g.painter.paint_and_update_textures([launcher::KB_TEX_W, launcher::KB_TEX_H], out.pixels_per_point, &out.primitives, &mut delta);
                unsafe {
                    gl.disable(glow::SCISSOR_TEST);
                    gl.bind_texture(glow::TEXTURE_2D, Some(g.tex));
                    gl.generate_mipmap(glow::TEXTURE_2D);
                    gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                }
                kb.shown = Some(kb.st.clone());
            }
        }
        // Window bars: repaint only when what they show changes.
        let grabbing = self.grab.as_ref().map(|g| g.window);
        for w in &mut self.list {
            let state = (w.hover, grabbing == Some(w.id), self.focused == Some(w.id));
            if w.bar_shown == Some(state) {
                continue;
            }
            let out = launcher::paint_bar(&self.chrome_ctx, &w.label, state.0, state.1, state.2);
            let mut delta = out.textures_delta;
            unsafe {
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(w.bar_fb));
                gl.viewport(0, 0, launcher::WBAR_TEX_W as i32, launcher::WBAR_TEX_H as i32);
                gl.disable(glow::SCISSOR_TEST);
                gl.clear_color(0.0, 0.0, 0.0, 0.0);
                gl.clear(glow::COLOR_BUFFER_BIT);
            }
            self.chrome.paint_and_update_textures(
                [launcher::WBAR_TEX_W, launcher::WBAR_TEX_H],
                out.pixels_per_point,
                &out.primitives,
                &mut delta,
            );
            unsafe {
                gl.disable(glow::SCISSOR_TEST);
                gl.bind_texture(glow::TEXTURE_2D, Some(w.bar_tex));
                gl.generate_mipmap(glow::TEXTURE_2D);
                gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            }
            w.bar_shown = Some(state);
        }
    }

    pub fn draw_list(&self) -> Vec<WindowDraw> {
        self.list
            .iter()
            .filter(|w| !w.minimized)
            .map(|w| WindowDraw {
                model: w.panel.model_matrix(),
                texture: w.texture,
                ready: w.current.is_some(),
                texel: [1.0 / w.size.0 as f32, 1.0 / w.size.1 as f32],
                bar_model: w.bar().model_matrix(),
                bar_texture: w.bar_tex,
                grip: w.resizable.then(|| {
                    let f = w.panel.edge_frame(-w.panel.height / 2.0);
                    let corner = f.transform_point3(Vec3::new(0.0, 0.0, 0.003));
                    let held = self.resize.as_ref().is_some_and(|r| r.window == w.id);
                    (corner, f.transform_vector3(Vec3::X), f.transform_vector3(Vec3::Y), w.grip_hover || held)
                }),
                arc: w.panel.arc(),
                radius: w.panel.radius,
                size_m: (w.panel.width, w.panel.height),
            })
            .collect()
    }

    /// The nearest window part along a ray, with its distance.
    pub fn hit(&self, origin: Vec3, dir: Vec3) -> Option<(Target, ui::Hit, f32)> {
        let mut best: Option<(Target, ui::Hit, f32)> = None;
        if let Some(kb) = &self.kb {
            if let Some(h) = kb.panel.hit(origin, dir) {
                let d = (h.point - origin).length();
                best = Some((Target::Keyboard, h, d));
            }
        }
        for w in self.list.iter().filter(|w| !w.minimized) {
            // The grip overlaps the content's corner and wins over it.
            if let Some(h) = w.grip().and_then(|g| g.hit(origin, dir)) {
                let d = (h.point - origin).length() - 0.001;
                if best.as_ref().is_none_or(|b| d < b.2) {
                    best = Some((Target::Resize(w.id), h, d));
                }
                continue;
            }
            let content = w.panel.hit(origin, dir).map(|h| (Target::Content(w.id), h));
            let bar = w.bar().hit(origin, dir).map(|h| (Target::Bar(w.id, BarPart::at(h.uv.x)), h));
            for (t, h) in content.into_iter().chain(bar) {
                let d = (h.point - origin).length();
                if best.as_ref().is_none_or(|b| d < b.2) {
                    best = Some((t, h, d));
                }
            }
        }
        best
    }

    /// Shows the keyboard typing into `target` (or hides it with None).
    pub fn show_keyboard(&mut self, target: Option<KbTarget>) {
        match target {
            None => self.close_keyboard(),
            Some(t) if self.kb.as_ref().is_some_and(|k| k.target == t) => {}
            Some(t) => {
                if self.kb_gfx.is_none() {
                    match self.make_kb_gfx() {
                        Ok(g) => self.kb_gfx = Some(g),
                        Err(e) => {
                            log::warn!("keyboard: {e}");
                            return;
                        }
                    }
                }
                self.close_keyboard();
                let h = self.kb_width * launcher::KB.y / launcher::KB.x;
                self.kb = Some(Keyboard {
                    target: t,
                    st: KeyboardState::default(),
                    shown: None,
                    flash_until: None,
                    repeat_at: None,
                    last_shift: None,
                    panel: ui::Panel { pose: Mat4::IDENTITY, width: self.kb_width, height: h, radius: 0.0 },
                    drag: None,
                    rest: None,
                    word: String::new(),
                    answer: None,
                    last_fix: None,
                    keep: None,
                    after_word: false,
                    listening: false,
                    heard: String::new(),
                    listen_check: None,
                    note_until: None,
                });
                self.place_keyboard();
            }
        }
    }

    /// Presses keyboard keys for a string (testing over adb).
    pub fn debug_type(&mut self, s: &str) {
        for c in s.chars() {
            let action = match c {
                '\n' => KeyAction::Enter,
                ' ' => KeyAction::Space,
                '<' => KeyAction::Backspace,
                c => KeyAction::Char(c),
            };
            self.press_key(action);
        }
    }

    /// Presses the keyboard's voice typing key, on a keyboard for the launcher if none is up
    /// (testing over adb).
    pub fn debug_mic(&mut self) {
        if self.kb.is_none() {
            self.show_keyboard(Some(KbTarget::Launcher));
        }
        self.press_key(KeyAction::Mic);
    }

    pub fn keyboard_target(&self) -> Option<KbTarget> {
        self.kb.as_ref().map(|k| k.target)
    }

    /// The launcher panel's pose and height, so a keyboard for it can sit underneath.
    pub fn set_launcher_anchor(&mut self, anchor: Option<(Mat4, f32)>) {
        self.launcher_anchor = anchor;
    }

    fn make_kb_gfx(&self) -> Result<KeyboardGfx, String> {
        let gl = &self.gl;
        let painter = egui_glow::Painter::new(Arc::clone(gl), "", None, false).map_err(|e| format!("painter: {e}"))?;
        unsafe {
            let tex = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            let levels = (launcher::KB_TEX_W as f32).log2().floor() as i32 + 1;
            gl.tex_storage_2d(glow::TEXTURE_2D, levels, glow::RGBA8, launcher::KB_TEX_W as i32, launcher::KB_TEX_H as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR_MIPMAP_LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            let fb = gl.create_framebuffer()?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fb));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(tex), 0);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            Ok(KeyboardGfx { ctx: launcher::bar_context(), painter, tex, fb })
        }
    }

    /// The pose of what the keyboard types into, and how far below its center the keyboard
    /// goes by default.
    fn kb_anchor(&self, target: KbTarget) -> Option<(Mat4, f32)> {
        match target {
            KbTarget::Window(id) => {
                let w = self.list.iter().find(|w| w.id == id && !w.minimized)?;
                Some((w.panel.pose, w.panel.height / 2.0 + BAR_GAP_M + w.bar().height + 0.035))
            }
            KbTarget::Launcher => self.launcher_anchor.map(|(pose, h)| (pose, h / 2.0 + 0.11)),
        }
    }

    fn kb_slot(target: KbTarget) -> usize {
        match target {
            KbTarget::Window(_) => 0,
            KbTarget::Launcher => 1,
        }
    }

    /// Puts the keyboard under whatever it types into, tilted back like a laptop's, or where
    /// the user moved it (relative to that, so it follows a moved window).
    fn place_keyboard(&mut self) {
        let Some(target) = self.kb.as_ref().map(|k| k.target) else { return };
        let Some((anchor, below)) = self.kb_anchor(target) else {
            self.close_keyboard();
            return;
        };
        let offset = self.kb_offset[Self::kb_slot(target)];
        let head = self.head;
        let Some(kb) = &mut self.kb else { return };
        if kb.drag.is_some() {
            return;
        }
        let h = kb.panel.height;
        if kb.rest.is_none() {
            // Just under what it types into, turned to face the head (so it reads square on
            // whatever the window's height); a laptop-like tilt until the head is known.
            kb.rest = Some(match head {
                Some(eye) => {
                    let p = anchor.transform_point3(Vec3::new(0.0, -below - h / 2.0, 0.08));
                    anchor.inverse() * Mat4::from_translation(p) * Mat4::from_quat(ui::facing(p, eye))
                }
                None => {
                    Mat4::from_translation(Vec3::new(0.0, -below, 0.06))
                        * Mat4::from_rotation_x(-KB_TILT)
                        * Mat4::from_translation(Vec3::new(0.0, -h / 2.0, 0.0))
                }
            });
        }
        kb.panel.pose = anchor * offset.or(kb.rest).unwrap_or(Mat4::IDENTITY);
    }

    /// Hides the keyboard, dropping any voice typing in progress.
    fn close_keyboard(&mut self) {
        if self.kb.as_ref().is_some_and(|k| k.listening) {
            if let Some(t) = &self.typing {
                t.voice_cancel();
            }
        }
        self.kb = None;
    }

    /// For alvr_server_core::set_microphone_sink.
    pub fn mic_sink(&self) -> Option<alvr_server_core::MicrophoneSink> {
        self.typing.as_ref().map(|t| t.mic_sink())
    }

    /// Takes the spell checker's and recognizer's answers. Call once per frame.
    fn update_typing(&mut self) {
        let Some(t) = &self.typing else { return };
        let Some(kb) = &mut self.kb else {
            while t.poll_spell().is_some() {}
            while t.poll_voice().is_some() {}
            return;
        };
        while let Some(a) = t.poll_spell() {
            if a.word == kb.word {
                kb.answer = Some(a);
            }
        }
        kb.refresh_suggestions();
        if kb.note_until.is_some_and(|u| Instant::now() >= u) {
            kb.note_until = None;
            if matches!(kb.st.voice, VoiceUi::Note(_)) {
                kb.st.voice = VoiceUi::Off;
            }
        }
        // No audio from the headset a moment after the mic key: say so rather than wait.
        if let Some((since, n0)) = kb.listen_check {
            if !kb.listening {
                kb.listen_check = None;
            } else if t.mic_heard() > n0 {
                kb.listen_check = None;
            } else if since.elapsed() > Duration::from_millis(2500) {
                log::info!("voice typing: no audio from the headset's mic");
                t.voice_cancel();
                kb.listening = false;
                kb.listen_check = None;
                kb.st.voice = VoiceUi::Note("No sound from the headset's mic".into());
                kb.note_until = Some(Instant::now() + Duration::from_secs(4));
            }
        }
        let mut commit: Option<String> = None;
        while let Some(ev) = t.poll_voice() {
            match ev {
                VoiceEvent::Ready => {}
                VoiceEvent::Partial(text) => {
                    if !text.trim().is_empty() {
                        kb.heard = text.clone();
                    }
                    if matches!(kb.st.voice, VoiceUi::Listening(_)) {
                        kb.st.voice = VoiceUi::Listening(text);
                    }
                }
                VoiceEvent::SpeechEnd => t.voice_end_audio(),
                VoiceEvent::Final(text) => {
                    kb.listening = false;
                    kb.st.voice = VoiceUi::Off;
                    let text = if text.trim().is_empty() { std::mem::take(&mut kb.heard) } else { text };
                    if !text.trim().is_empty() {
                        commit = Some(text.trim().to_string());
                    }
                }
                VoiceEvent::Error(code) => {
                    kb.listening = false;
                    let msg = match code {
                        6 | 7 => "Didn't catch that",
                        9 => "Allow the microphone on your tablet, then try again",
                        2 | 4 | 11 => "Speech service unreachable",
                        12 | 13 => "Language not supported",
                        _ => "Voice typing stopped",
                    };
                    log::info!("voice typing: recognizer error {code}");
                    kb.st.voice = VoiceUi::Note(msg.into());
                    kb.note_until = Some(Instant::now() + Duration::from_secs(if code == 9 { 6 } else { 3 }));
                }
                VoiceEvent::End => {
                    kb.listening = false;
                    if matches!(kb.st.voice, VoiceUi::Listening(_)) {
                        kb.st.voice = VoiceUi::Off;
                    }
                }
            }
        }
        if let Some(text) = commit {
            let text = if kb.after_word { format!(" {text}") } else { text };
            kb.after_word = text.chars().last().is_some_and(|c| c.is_alphanumeric());
            kb.word.clear();
            kb.answer = None;
            kb.last_fix = None;
            let target = kb.target;
            log::info!("voice typing: typing {} chars into {target:?}", text.chars().count());
            self.emit(target, 0, &text, None);
        }
    }

    /// Sends to what the keyboard types into: `deletes` backspaces, then `text`, then `key`.
    fn emit(&mut self, target: KbTarget, deletes: usize, text: &str, key: Option<i32>) {
        match target {
            KbTarget::Launcher => {
                self.launcher_keys.extend(std::iter::repeat_n(KeyAction::Backspace, deletes));
                self.launcher_keys.extend(text.chars().map(|c| match c {
                    ' ' => KeyAction::Space,
                    '\n' => KeyAction::Enter,
                    c => KeyAction::Char(c),
                }));
                if let Some(k) = key {
                    self.launcher_keys.push(match k {
                        KEYCODE_DEL => KeyAction::Backspace,
                        KEYCODE_ENTER => KeyAction::Enter,
                        KEYCODE_DPAD_LEFT => KeyAction::Left,
                        _ => KeyAction::Right,
                    });
                }
            }
            KbTarget::Window(id) => {
                let display = self.list.iter().find(|w| w.id == id).map(|w| w.display);
                if let (Some(d), Some(b)) = (display, &self.bridge) {
                    for _ in 0..deletes {
                        b.key(d, KEYCODE_DEL);
                    }
                    if !text.is_empty() {
                        b.text(d, text);
                    }
                    if let Some(k) = key {
                        b.key(d, k);
                    }
                }
            }
        }
    }

    /// The keyboard to draw: model matrix and texture.
    pub fn keyboard_draw(&self) -> Option<(Mat4, glow::Texture)> {
        let kb = self.kb.as_ref()?;
        let g = self.kb_gfx.as_ref()?;
        kb.shown.is_some().then(|| (kb.panel.model_matrix(), g.tex))
    }

    fn key_at(uv: Vec2, st: &KeyboardState) -> Option<usize> {
        let p = egui::pos2(uv.x * launcher::KB.x, uv.y * launcher::KB.y);
        launcher::keyboard_keys(st).iter().position(|k| k.rect.expand(3.0).contains(p))
    }

    /// Carries out a key: text or key codes to the target, or a keyboard mode change.
    fn press_key(&mut self, action: KeyAction) {
        let Some(kb) = &mut self.kb else { return };
        let target = kb.target;
        // (backspaces, text, key code) to send.
        let mut out: Option<(usize, String, Option<i32>)> = None;
        match action {
            KeyAction::Char(c) => {
                let up = kb.st.shift || kb.st.caps;
                let typed: String = if up { c.to_uppercase().collect() } else { c.to_string() };
                kb.st.shift = false;
                kb.last_fix = None;
                if c.is_alphanumeric() || c == '\'' {
                    kb.word.push_str(&typed);
                    kb.after_word = true;
                    out = Some((0, typed, None));
                } else {
                    // Punctuation ends the word: correct it first.
                    let (del, fixed) = kb.autocorrect(&typed);
                    out = Some((del, fixed + &typed, None));
                    kb.after_word = false;
                }
            }
            KeyAction::Space => {
                let (del, fixed) = kb.autocorrect(" ");
                out = Some((del, fixed + " ", None));
                kb.after_word = false;
            }
            KeyAction::Enter => {
                let (del, fixed) = kb.autocorrect("\n");
                out = Some((del, fixed, Some(KEYCODE_ENTER)));
                // Not undoable across the new line.
                kb.last_fix = None;
                kb.after_word = false;
            }
            KeyAction::Backspace => match kb.last_fix.take() {
                // Right after an autocorrection: put back what was typed, and keep it.
                Some((typed, fixed, sep)) if kb.word.is_empty() => {
                    let del = fixed.chars().count() + sep.chars().count();
                    out = Some((del, typed.clone(), None));
                    kb.keep = Some(typed.clone());
                    kb.word = typed;
                    kb.answer = None;
                    kb.after_word = true;
                }
                _ => {
                    kb.word.pop();
                    kb.answer = None;
                    kb.after_word = !kb.word.is_empty();
                    out = Some((0, String::new(), Some(KEYCODE_DEL)));
                }
            },
            KeyAction::Left | KeyAction::Right => {
                // The cursor moves somewhere unknown: the word being typed is over.
                kb.word.clear();
                kb.answer = None;
                kb.last_fix = None;
                kb.after_word = false;
                out = Some((0, String::new(), Some(if action == KeyAction::Left { KEYCODE_DPAD_LEFT } else { KEYCODE_DPAD_RIGHT })));
            }
            KeyAction::Suggest(slot) => {
                if let Some(pick) = kb.st.suggestions.get(slot).cloned().flatten() {
                    let typed = std::mem::take(&mut kb.word);
                    if slot == 0 {
                        // The word as typed: keep it.
                        out = Some((0, " ".into(), None));
                    } else {
                        let del = typed.chars().count();
                        kb.last_fix = Some((typed, pick.clone(), " ".into()));
                        out = Some((del, pick + " ", None));
                    }
                    kb.answer = None;
                    kb.after_word = false;
                }
            }
            KeyAction::Mic => {
                if kb.listening {
                    // Done talking: the result comes back, and is typed, shortly.
                    kb.listening = false;
                    if let Some(t) = &self.typing {
                        t.voice_stop();
                    }
                } else if self.typing.as_ref().is_some_and(|t| t.voice_available() && t.voice_start()) {
                    kb.listening = true;
                    kb.heard.clear();
                    kb.listen_check = self.typing.as_ref().map(|t| (Instant::now(), t.mic_heard()));
                    kb.note_until = None;
                    kb.st.voice = VoiceUi::Listening(String::new());
                } else {
                    kb.st.voice = VoiceUi::Note("Voice typing isn't available".into());
                    kb.note_until = Some(Instant::now() + Duration::from_secs(3));
                }
            }
            KeyAction::Shift => {
                let double = kb.last_shift.is_some_and(|t| t.elapsed() < Duration::from_millis(400));
                if kb.st.caps {
                    kb.st.caps = false;
                    kb.st.shift = false;
                } else if double {
                    kb.st.caps = true;
                    kb.st.shift = false;
                } else {
                    kb.st.shift = !kb.st.shift;
                }
                kb.last_shift = Some(Instant::now());
            }
            KeyAction::Symbols => kb.st.symbols = true,
            KeyAction::Letters => kb.st.symbols = false,
            KeyAction::Move => {}
            KeyAction::Hide => {
                self.close_keyboard();
                return;
            }
        }
        let word = kb.word.clone();
        kb.refresh_suggestions();
        if !word.is_empty() && kb.answer.is_none() {
            if let Some(t) = &self.typing {
                t.check(&word);
            }
        }
        if let Some((del, text, key)) = out {
            self.emit(target, del, &text, key);
        }
    }

    /// Bends every window around a cylinder of this radius (0 = flat).
    pub fn set_curve(&mut self, radius: f32) {
        if self.radius == radius || self.resize.is_some() {
            return;
        }
        self.radius = radius;
        for w in &mut self.list {
            w.panel.radius = radius;
        }
    }

    pub fn grabbing(&self) -> bool {
        self.grab.is_some() || self.resize.is_some() || self.kb.as_ref().is_some_and(|k| k.drag.is_some())
    }

    /// Gives a window's display a new size (after a corner drag): a new image reader of
    /// that size, and the display moved onto it.
    fn apply_size(&mut self, id: u32, size: (i32, i32)) {
        let Some(i) = self.list.iter().position(|w| w.id == id) else { return };
        if self.list[i].size == size {
            return;
        }
        let (reader, surface) = match new_reader(size).and_then(|r| {
            let s = r.window().map_err(|e| format!("reader window: {e}"))?;
            Ok((r, s))
        }) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("window {id}: resize: {e}");
                return;
            }
        };
        let Some(b) = &self.bridge else { return };
        if !b.resize(self.list[i].display, size, &surface) {
            log::warn!("window {id}: the helper could not resize its display");
            return;
        }
        let w = &mut self.list[i];
        // Images belong to their reader: release the shown one before the old reader goes.
        if let (Some((img, ei)), Some(f)) = (w.current.take(), &self.egl) {
            unsafe { (f.destroy_image)(f.display, ei) };
            drop(img);
        }
        w._surface = surface;
        w.reader = reader;
        w.size = size;
        log::info!("window {id}: resized to {}x{}", size.0, size.1);
    }

    /// Drives the windows from the pointing hand. `target` is what its laser hits (any
    /// target, so a press that leaves a window is released properly).
    pub fn input(
        &mut self,
        target: Option<(Target, &ui::Hit)>,
        inp: &ui::HandInput,
        hand: Option<&Pose>,
        head: &Pose,
    ) -> Output {
        let mut out = Output::default();
        self.head = Some(head.position);
        let was_down = self.trigger_down;
        self.trigger_down = if was_down { inp.trigger > 0.35 } else { inp.trigger > 0.55 };
        let pressed = self.trigger_down && !was_down;
        let released = !self.trigger_down && was_down;

        // Moving a window by its bar.
        if let Some(g) = &mut self.grab {
            if released || hand.is_none() {
                self.grab = None;
                out.sound = Some(Sfx::Drop);
            } else if let (Some(hp), Some(w)) = (hand, self.list.iter_mut().find(|w| w.id == g.window)) {
                let tip = hp.position + hp.orientation * models::controller_layout(0.0).tip;
                let dir = hp.orientation * Vec3::NEG_Z;
                g.distance = (g.distance + inp.stick_y * 0.02).clamp(0.5, 4.0);
                w.panel.place_grabbed(tip + dir * g.distance, g.local, head.position);
                return out;
            }
        }

        // Moving the keyboard by its grip (or frame): it follows the laser at a set distance,
        // facing the head; the stick pushes it away / pulls it in (up / down) and makes it
        // bigger / smaller (right / left).
        if self.kb.as_ref().is_some_and(|k| k.drag.is_some()) {
            let anchor = self.kb.as_ref().and_then(|k| self.kb_anchor(k.target));
            let kb = self.kb.as_mut().unwrap();
            if released || hand.is_none() {
                kb.drag = None;
                kb.st.dragging = false;
                if let Some((a, _)) = anchor {
                    self.kb_offset[Self::kb_slot(kb.target)] = Some(a.inverse() * kb.panel.pose);
                }
                out.sound = Some(Sfx::Drop);
                return out;
            }
            if let (Some(hp), Some(d)) = (hand, kb.drag.as_mut()) {
                let tip = hp.position + hp.orientation * models::controller_layout(0.0).tip;
                let dir = hp.orientation * Vec3::NEG_Z;
                d.distance = (d.distance + inp.stick_y * 0.02).clamp(0.3, 3.0);
                if inp.stick_x.abs() > 0.2 {
                    let w = (self.kb_width * (1.0 + inp.stick_x * 0.012)).clamp(KB_WIDTH_RANGE.0, KB_WIDTH_RANGE.1);
                    // Grows about the grabbed point.
                    d.offset *= w / self.kb_width;
                    self.kb_width = w;
                    kb.panel.width = w;
                    kb.panel.height = w * launcher::KB.y / launcher::KB.x;
                }
                let center = tip + dir * d.distance + heading(dir) * d.offset;
                let rot = ui::facing(center, head.position);
                kb.panel.pose = Mat4::from_translation(center) * Mat4::from_quat(rot);
            }
            return out;
        }

        // Resizing by the corner grip: the window grows or shrinks around its center (it
        // stays where it is), the grip follows the laser on the window's surface, and the
        // app gets the new size on release.
        if let Some(r) = &self.resize {
            let id = r.window;
            let mut done = released || hand.is_none();
            if let (Some(hp), Some(w)) = (hand, self.list.iter_mut().find(|w| w.id == id)) {
                let tip = hp.position + hp.orientation * models::controller_layout(0.0).tip;
                let st = &r.start;
                let inv = st.pose.inverse();
                let o = inv.transform_point3(tip);
                let d = inv.transform_vector3(hp.orientation * Vec3::NEG_Z);
                if let Some((s, y, _)) = st.surface_hit_local(o, d) {
                    // The corner's distance from the center, along the surface and down.
                    let along = if st.radius > 0.0 { s * st.radius } else { s } - r.offset.x;
                    let down = r.offset.y - y;
                    let min_w = w.min.0 as f32 * M_PER_PX;
                    let min_h = w.min.1 as f32 * M_PER_PX;
                    let max = MAX_PX as f32 * M_PER_PX;
                    w.panel.width = (2.0 * along).clamp(min_w, max);
                    w.panel.height = (2.0 * down).clamp(min_h, max);
                    w.panel.pose = st.pose;
                }
            } else {
                done = true;
            }
            if !done {
                return out;
            }
            self.resize = None;
            if let Some(w) = self.list.iter().find(|w| w.id == id) {
                let size = clamp_size(
                    (w.panel.width / M_PER_PX).round() as i32,
                    (w.panel.height / M_PER_PX).round() as i32,
                );
                self.apply_size(id, size);
            }
            out.tick = true;
            out.sound = Some(Sfx::Drop);
            return out;
        }
        let grip_hover = match target {
            Some((Target::Resize(id), _)) => Some(id),
            _ => None,
        };
        for w in &mut self.list {
            let h = grip_hover == Some(w.id);
            if h && !w.grip_hover {
                out.tick = true;
                out.sound = Some(Sfx::Hover);
            }
            w.grip_hover = h;
        }
        if let Some((Target::Resize(id), h)) = target {
            if pressed {
                if let (Some(w), Some(hp)) = (self.list.iter().find(|w| w.id == id), hand) {
                    let tip = hp.position + hp.orientation * models::controller_layout(0.0).tip;
                    let inv = w.panel.pose.inverse();
                    let hit = w.panel.surface_hit_local(inv.transform_point3(tip), inv.transform_vector3(h.point - tip));
                    // Where the grip was taken relative to the corner (right edge, bottom).
                    let offset = hit.map_or(Vec2::ZERO, |(s, y, _)| {
                        let along = if w.panel.radius > 0.0 { s * w.panel.radius } else { s };
                        Vec2::new(along - w.panel.width / 2.0, y + w.panel.height / 2.0)
                    });
                    self.resize = Some(Resize {
                        window: id,
                        start: ui::Panel { pose: w.panel.pose, width: w.panel.width, height: w.panel.height, radius: w.panel.radius },
                        offset,
                    });
                    self.focused = Some(id);
                    out.tick = true;
                    out.sound = Some(Sfx::Grab);
                }
            }
        }

        // The VR keyboard: hover lights a key, the trigger (or A / X) presses it, and a held
        // backspace repeats.
        let kb_key = match (target, &self.kb) {
            (Some((Target::Keyboard, h)), Some(kb)) => Self::key_at(h.uv, &kb.st),
            _ => None,
        };
        if let Some(kb) = &mut self.kb {
            if kb.st.hover != kb_key {
                if kb_key.is_some() {
                    out.tick = true;
                }
                kb.st.hover = kb_key;
            }
            if !self.trigger_down {
                kb.repeat_at = None;
            }
        }
        // The grip, or the frame between keys, picks the keyboard up.
        if let (Some((Target::Keyboard, h)), Some(hp)) = (target, hand) {
            let on_grip = kb_key.is_some_and(|i| self.kb.as_ref().is_some_and(|kb| launcher::keyboard_keys(&kb.st)[i].action == KeyAction::Move));
            if pressed && (on_grip || kb_key.is_none()) {
                if let Some(kb) = &mut self.kb {
                    let tip = hp.position + hp.orientation * models::controller_layout(0.0).tip;
                    let dir = hp.orientation * Vec3::NEG_Z;
                    let center = kb.panel.pose.w_axis.truncate();
                    let offset = heading(dir).inverse() * (center - h.point);
                    kb.drag = Some(KbDrag { distance: (h.point - tip).length(), offset });
                    kb.st.dragging = true;
                    out.tick = true;
                    out.sound = Some(Sfx::Grab);
                    return out;
                }
            }
        }
        if let (Some(i), Some(kb)) = (kb_key, self.kb.as_ref()) {
            let action = launcher::keyboard_keys(&kb.st)[i].action;
            let repeat = kb.repeat_at.is_some_and(|t| Instant::now() >= t) && self.trigger_down;
            if (pressed || inp.primary_pressed || repeat) && action != KeyAction::Move {
                if let Some(kb) = &mut self.kb {
                    kb.st.flash = Some(i);
                    kb.flash_until = Some(Instant::now() + Duration::from_millis(110));
                    kb.repeat_at = (action == KeyAction::Backspace && self.trigger_down).then(|| {
                        Instant::now() + Duration::from_millis(if repeat { 60 } else { 450 })
                    });
                }
                out.tick = true;
                out.sound = Some(match action {
                    KeyAction::Backspace => Sfx::KeyDelete,
                    KeyAction::Enter => Sfx::KeyEnter,
                    KeyAction::Char(_) | KeyAction::Space | KeyAction::Left | KeyAction::Right | KeyAction::Suggest(_) => Sfx::Key,
                    _ => Sfx::KeyAlt,
                });
                self.press_key(action);
            }
        }

        // Bar hover state (for highlighting), and a tick when it changes to a new part.
        let hover = match target {
            Some((Target::Bar(id, part), _)) => Some((id, part)),
            _ => None,
        };
        for w in &mut self.list {
            let h = hover.filter(|(id, _)| *id == w.id).map(|(_, p)| p);
            if h != w.hover {
                if h.is_some() {
                    out.tick = true;
                    out.sound.get_or_insert(Sfx::Hover);
                }
                w.hover = h;
            }
        }

        // Laser position on the window under it, smoothed once per frame.
        let content_pos = match target {
            Some((Target::Content(id), h)) => {
                let size = self.list.iter().find(|w| w.id == id).map_or((DISPLAY_W, DISPLAY_H), |w| w.size);
                Some((id, self.smooth(id, h.uv, size)))
            }
            _ => None,
        };

        // An ongoing touch follows the laser until release; leaving the window lifts it.
        if let Some(window) = self.touch.as_ref().map(|t| t.window) {
            let pos = content_pos.filter(|(id, _)| *id == window).map(|(_, p)| p);
            let bridge = self.bridge.as_ref();
            let t = self.touch.as_mut().unwrap();
            match pos {
                Some(p) if self.trigger_down => {
                    if t.locked && p.distance(t.at) > 0.018 * DISPLAY_W as f32 {
                        t.locked = false;
                    }
                    let to = if t.locked { t.at } else { p };
                    if to.distance(t.last) > 0.5 {
                        if let Some(b) = bridge {
                            b.touch(t.display, ACTION_MOVE, to);
                        }
                        t.last = to;
                    }
                }
                _ => {
                    if let Some(b) = bridge {
                        b.touch(t.display, ACTION_UP, t.last);
                    }
                    self.touch = None;
                }
            }
        }

        match target {
            Some((Target::Content(id), _)) => {
                let p = content_pos.map(|(_, p)| p).unwrap_or_default();
                let display = self.list.iter().find(|w| w.id == id).map(|w| w.display);
                if let (Some(display), Some(b)) = (display, &self.bridge) {
                    if pressed && self.touch.is_none() {
                        b.touch(display, ACTION_DOWN, p);
                        self.touch = Some(Touch { window: id, display, at: p, last: p, locked: true });
                        self.focused = Some(id);
                    }
                    if inp.primary_pressed && self.touch.is_none() {
                        b.touch(display, ACTION_DOWN, p);
                        b.touch(display, ACTION_UP, p);
                        self.focused = Some(id);
                    }
                    if inp.secondary_pressed {
                        b.key(display, KEYCODE_BACK);
                    }
                    // Thumbstick scrolls; quadratic so small tilts are fine-grained.
                    if inp.stick_y.abs() > 0.2 && self.touch.is_none() {
                        self.scroll_acc += inp.stick_y * inp.stick_y.abs() * 0.22;
                        if self.scroll_acc.abs() >= 0.1 {
                            b.scroll(display, p, self.scroll_acc);
                            self.scroll_acc = 0.0;
                        }
                    }
                }
            }
            Some((Target::Bar(id, part), h)) => {
                self.smoothed = None;
                if pressed {
                    out.tick = true;
                    out.sound = Some(match part {
                        BarPart::Back => Sfx::Back,
                        BarPart::Close => Sfx::Close,
                        BarPart::Minimize => Sfx::Release,
                        BarPart::Grab => Sfx::Grab,
                        _ => Sfx::Press,
                    });
                    let display = self.list.iter().find(|w| w.id == id).map(|w| w.display);
                    match part {
                        BarPart::Back => {
                            if let (Some(d), Some(b)) = (display, &self.bridge) {
                                b.key(d, KEYCODE_BACK);
                            }
                        }
                        BarPart::Keyboard => {
                            let on = self.kb.as_ref().is_some_and(|k| k.target == KbTarget::Window(id));
                            self.show_keyboard(if on { None } else { Some(KbTarget::Window(id)) });
                        }
                        BarPart::Minimize => {
                            if let Some(w) = self.list.iter_mut().find(|w| w.id == id) {
                                w.minimized = true;
                                w.hover = None;
                            }
                        }
                        BarPart::Close => self.close(id),
                        BarPart::Grab => {
                            if let (Some(hp), Some(w)) = (hand, self.list.iter().find(|w| w.id == id)) {
                                let tip = hp.position + hp.orientation * models::controller_layout(0.0).tip;
                                let local = w.panel.pose.inverse().transform_point3(h.point);
                                self.grab = Some(Grab { window: id, distance: (h.point - tip).length(), local });
                            }
                        }
                    }
                    self.focused = Some(id);
                }
            }
            Some((Target::Launcher, _)) | Some((Target::Resize(_), _)) | Some((Target::Keyboard, _)) => self.smoothed = None,
            None => {
                self.smoothed = None;
                // B / Y pointing at nothing: back in the focused window.
                if inp.secondary_pressed {
                    if let (Some(id), Some(b)) = (self.focused, &self.bridge) {
                        if let Some(w) = self.list.iter().find(|w| w.id == id && !w.minimized) {
                            b.key(w.display, KEYCODE_BACK);
                        }
                    }
                }
            }
        }
        if !matches!(target, Some((Target::Content(_), _))) {
            self.scroll_acc = 0.0;
        }
        if self.last_target.map(|t| std::mem::discriminant(&t)) != target.map(|(t, _)| std::mem::discriminant(&t))
            && matches!(target, Some((Target::Content(_), _)))
        {
            out.tick = true;
        }
        self.last_target = target.map(|(t, _)| t);
        out
    }

    /// Laser position on a window in display pixels, low-pass filtered against hand tremor.
    fn smooth(&mut self, id: u32, uv: Vec2, size: (i32, i32)) -> Vec2 {
        let p = Vec2::new(uv.x * size.0 as f32, uv.y * size.1 as f32);
        let s = match self.smoothed {
            Some((sid, prev)) if sid == id => {
                let a = (prev.distance(p) / (0.035 * DISPLAY_W as f32)).clamp(0.18, 1.0);
                prev + (p - prev) * a
            }
            _ => p,
        };
        self.smoothed = Some((id, s));
        s
    }
}

/// Tiny error plumbing for constructors here (GL and painter errors are strings).
pub mod anyhow_lite {
    pub type Result<T> = std::result::Result<T, String>;
}

fn new_reader(size: (i32, i32)) -> Result<ImageReader, String> {
    ImageReader::new_with_usage(size.0, size.1, ImageFormat::RGBA_8888, HardwareBufferUsage::GPU_SAMPLED_IMAGE, 4)
        .map_err(|e| format!("image reader: {e}"))
}
