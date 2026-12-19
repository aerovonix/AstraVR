//! The few EGL / GLES calls the runtime makes inside the app's process: swapchain images
//! are `AHardwareBuffer`s (so AstraVR can read them from its own process) wrapped as the
//! app's GL textures, and each released image gets a native fence that AstraVR waits on.

use astravr_xrproto::ahb;
use std::ffi::{c_char, c_void, CStr};
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::OnceLock;

pub type EGLDisplay = *mut c_void;
pub type EGLContext = *mut c_void;
pub type EGLSurface = *mut c_void;
pub type EGLConfig = *mut c_void;
pub type EGLImage = *mut c_void;
pub type EGLSync = *mut c_void;
type EGLint = i32;
type EGLBoolean = u32;

const EGL_NONE: EGLint = 0x3038;
const EGL_DRAW: EGLint = 0x3059;
const EGL_READ: EGLint = 0x305A;
const EGL_EXTENSIONS: EGLint = 0x3055;
const EGL_WIDTH: EGLint = 0x3057;
const EGL_HEIGHT: EGLint = 0x3056;
const EGL_CONTEXT_CLIENT_VERSION: EGLint = 0x3098;
const EGL_NATIVE_BUFFER_ANDROID: u32 = 0x3140;
const EGL_IMAGE_PRESERVED_KHR: EGLint = 0x30D2;
const EGL_GL_COLORSPACE_KHR: EGLint = 0x309D;
const EGL_GL_COLORSPACE_SRGB_KHR: EGLint = 0x3089;
const EGL_SYNC_NATIVE_FENCE_ANDROID: u32 = 0x3144;
const EGL_NO_NATIVE_FENCE_FD_ANDROID: EGLint = -1;
const EGL_TRUE: EGLBoolean = 1;

pub const GL_TEXTURE_2D: u32 = 0x0DE1;
const GL_TEXTURE_BINDING_2D: u32 = 0x8069;
const GL_TEXTURE_MIN_FILTER: u32 = 0x2801;
const GL_TEXTURE_MAG_FILTER: u32 = 0x2800;
const GL_TEXTURE_WRAP_S: u32 = 0x2802;
const GL_TEXTURE_WRAP_T: u32 = 0x2803;
const GL_LINEAR: i32 = 0x2601;
const GL_CLAMP_TO_EDGE: i32 = 0x812F;

pub const GL_RGBA8: i64 = 0x8058;
pub const GL_SRGB8_ALPHA8: i64 = 0x8C43;

#[link(name = "EGL")]
extern "C" {
    fn eglGetCurrentContext() -> EGLContext;
    fn eglGetCurrentDisplay() -> EGLDisplay;
    fn eglGetCurrentSurface(readdraw: EGLint) -> EGLSurface;
    fn eglMakeCurrent(dpy: EGLDisplay, draw: EGLSurface, read: EGLSurface, ctx: EGLContext) -> EGLBoolean;
    fn eglCreateContext(dpy: EGLDisplay, config: EGLConfig, share: EGLContext, attribs: *const EGLint) -> EGLContext;
    fn eglDestroyContext(dpy: EGLDisplay, ctx: EGLContext) -> EGLBoolean;
    fn eglCreatePbufferSurface(dpy: EGLDisplay, config: EGLConfig, attribs: *const EGLint) -> EGLSurface;
    fn eglDestroySurface(dpy: EGLDisplay, surface: EGLSurface) -> EGLBoolean;
    fn eglGetProcAddress(name: *const c_char) -> *const c_void;
    fn eglQueryString(dpy: EGLDisplay, name: EGLint) -> *const c_char;
    fn eglGetError() -> EGLint;
}

#[link(name = "GLESv3")]
extern "C" {
    fn glGenTextures(n: i32, textures: *mut u32);
    fn glDeleteTextures(n: i32, textures: *const u32);
    fn glBindTexture(target: u32, texture: u32);
    fn glTexParameteri(target: u32, pname: u32, param: i32);
    fn glGetIntegerv(pname: u32, data: *mut i32);
    fn glFlush();
    fn glFinish();
}

type GetClientBuffer = unsafe extern "C" fn(*const ahb::AHardwareBuffer) -> *mut c_void;
type CreateImage = unsafe extern "C" fn(EGLDisplay, EGLContext, u32, *mut c_void, *const EGLint) -> EGLImage;
type DestroyImage = unsafe extern "C" fn(EGLDisplay, EGLImage) -> EGLBoolean;
type TargetTexture = unsafe extern "C" fn(u32, EGLImage);
type CreateSync = unsafe extern "C" fn(EGLDisplay, u32, *const EGLint) -> EGLSync;
type DestroySync = unsafe extern "C" fn(EGLDisplay, EGLSync) -> EGLBoolean;
type DupFence = unsafe extern "C" fn(EGLDisplay, EGLSync) -> EGLint;

struct Procs {
    get_client_buffer: GetClientBuffer,
    create_image: CreateImage,
    destroy_image: DestroyImage,
    target_texture: TargetTexture,
    create_sync: Option<CreateSync>,
    destroy_sync: Option<DestroySync>,
    dup_fence: Option<DupFence>,
}

fn procs() -> Option<&'static Procs> {
    static PROCS: OnceLock<Option<Procs>> = OnceLock::new();
    PROCS
        .get_or_init(|| unsafe {
            let get = |n: &CStr| {
                let p = eglGetProcAddress(n.as_ptr());
                (!p.is_null()).then_some(p)
            };
            Some(Procs {
                get_client_buffer: std::mem::transmute::<*const c_void, GetClientBuffer>(get(c"eglGetNativeClientBufferANDROID")?),
                create_image: std::mem::transmute::<*const c_void, CreateImage>(get(c"eglCreateImageKHR")?),
                destroy_image: std::mem::transmute::<*const c_void, DestroyImage>(get(c"eglDestroyImageKHR")?),
                target_texture: std::mem::transmute::<*const c_void, TargetTexture>(get(c"glEGLImageTargetTexture2DOES")?),
                create_sync: get(c"eglCreateSyncKHR").map(|p| std::mem::transmute::<*const c_void, CreateSync>(p)),
                destroy_sync: get(c"eglDestroySyncKHR").map(|p| std::mem::transmute::<*const c_void, DestroySync>(p)),
                dup_fence: get(c"eglDupNativeFenceFDANDROID").map(|p| std::mem::transmute::<*const c_void, DupFence>(p)),
            })
        })
        .as_ref()
}

/// The app's graphics binding from `XrGraphicsBindingOpenGLESAndroidKHR`.
#[derive(Clone, Copy)]
pub struct Binding {
    pub display: EGLDisplay,
    pub config: EGLConfig,
    pub context: EGLContext,
}
unsafe impl Send for Binding {}
unsafe impl Sync for Binding {}

/// Something to make current when the app calls us with its context not current on the
/// calling thread: a context in the app's share group (so textures made in it are the
/// app's), with a 1x1 pbuffer.
pub struct Helper {
    display: EGLDisplay,
    context: EGLContext,
    surface: EGLSurface,
}
unsafe impl Send for Helper {}

impl Helper {
    pub fn new(b: &Binding) -> Option<Self> {
        unsafe {
            let attribs = [EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE];
            let context = eglCreateContext(b.display, b.config, b.context, attribs.as_ptr());
            if context.is_null() {
                log::warn!("shared helper context: eglCreateContext failed (0x{:x})", eglGetError());
                return None;
            }
            let size = [EGL_WIDTH, 1, EGL_HEIGHT, 1, EGL_NONE];
            // Null (surfaceless) if the app's config has no pbuffer support.
            let surface = eglCreatePbufferSurface(b.display, b.config, size.as_ptr());
            Some(Self { display: b.display, context, surface })
        }
    }

    pub fn destroy(self) {
        unsafe {
            if !self.surface.is_null() {
                eglDestroySurface(self.display, self.surface);
            }
            eglDestroyContext(self.display, self.context);
        }
    }
}

/// Runs `f` with a context of the app's share group current: the app's own if it is
/// current here, else `helper` (made on first use), restoring whatever was current.
pub fn with_context<R>(b: &Binding, helper: &mut Option<Helper>, f: impl FnOnce() -> R) -> Option<R> {
    unsafe {
        let current = eglGetCurrentContext();
        if current == b.context {
            return Some(f());
        }
        if helper.is_none() {
            *helper = Helper::new(b);
        }
        let h = helper.as_ref()?;
        let saved = (eglGetCurrentDisplay(), eglGetCurrentSurface(EGL_DRAW), eglGetCurrentSurface(EGL_READ), current);
        if eglMakeCurrent(h.display, h.surface, h.surface, h.context) != EGL_TRUE {
            log::warn!("could not make the helper context current (0x{:x})", eglGetError());
            return None;
        }
        let r = f();
        // Finish so the app sees the result as soon as it uses the objects.
        glFinish();
        if saved.0.is_null() {
            eglMakeCurrent(h.display, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
        } else {
            eglMakeCurrent(saved.0, saved.1, saved.2, saved.3);
        }
        Some(r)
    }
}

fn has_extension(display: EGLDisplay, name: &str) -> bool {
    unsafe {
        let s = eglQueryString(display, EGL_EXTENSIONS);
        !s.is_null() && CStr::from_ptr(s).to_string_lossy().split(' ').any(|e| e == name)
    }
}

/// One swapchain image.
pub struct Image {
    pub buffer: *mut ahb::AHardwareBuffer,
    pub egl_image: EGLImage,
    pub texture: u32,
}
unsafe impl Send for Image {}
unsafe impl Sync for Image {}

/// Allocates `count` images, and wraps them as textures. Must run with a context of the
/// app's share group current (see [`with_context`]). Returns the images and whether they
/// hold sRGB-encoded values (an sRGB swapchain whose textures could be given an sRGB view).
pub fn create_images(b: &Binding, width: u32, height: u32, format: i64, count: usize) -> Result<(Vec<Image>, bool), String> {
    let p = procs().ok_or("this driver lacks the EGL Android buffer extensions")?;
    let want_srgb = format == GL_SRGB8_ALPHA8;
    let srgb_view = want_srgb && has_extension(b.display, "EGL_EXT_image_gl_colorspace");
    let mut images = Vec::with_capacity(count);
    let mut stored_srgb = srgb_view;
    unsafe {
        let mut saved = 0i32;
        glGetIntegerv(GL_TEXTURE_BINDING_2D, &mut saved);
        for _ in 0..count {
            let desc = ahb::AHardwareBuffer_Desc {
                width,
                height,
                layers: 1,
                format: ahb::FORMAT_R8G8B8A8_UNORM,
                usage: ahb::USAGE_GPU_SAMPLED_IMAGE | ahb::USAGE_GPU_COLOR_OUTPUT,
                ..Default::default()
            };
            let mut buffer = std::ptr::null_mut();
            if ahb::AHardwareBuffer_allocate(&desc, &mut buffer) != 0 || buffer.is_null() {
                destroy_images(b, images);
                return Err(format!("AHardwareBuffer_allocate {width}x{height} failed"));
            }
            let client = (p.get_client_buffer)(buffer);
            let mut image = std::ptr::null_mut();
            if stored_srgb {
                let attribs = [EGL_IMAGE_PRESERVED_KHR, 1, EGL_GL_COLORSPACE_KHR, EGL_GL_COLORSPACE_SRGB_KHR, EGL_NONE];
                image = (p.create_image)(b.display, std::ptr::null_mut(), EGL_NATIVE_BUFFER_ANDROID, client, attribs.as_ptr());
                if image.is_null() {
                    log::info!("no sRGB view of Android buffers here; AstraVR will encode instead");
                    stored_srgb = false;
                }
            }
            if image.is_null() {
                let attribs = [EGL_IMAGE_PRESERVED_KHR, 1, EGL_NONE];
                image = (p.create_image)(b.display, std::ptr::null_mut(), EGL_NATIVE_BUFFER_ANDROID, client, attribs.as_ptr());
            }
            if image.is_null() {
                ahb::AHardwareBuffer_release(buffer);
                destroy_images(b, images);
                return Err(format!("eglCreateImageKHR failed (0x{:x})", eglGetError()));
            }
            let mut texture = 0u32;
            glGenTextures(1, &mut texture);
            glBindTexture(GL_TEXTURE_2D, texture);
            (p.target_texture)(GL_TEXTURE_2D, image);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            images.push(Image { buffer, egl_image: image, texture });
        }
        glBindTexture(GL_TEXTURE_2D, saved as u32);
    }
    // A linear swapchain is linear whatever the view; an sRGB one is linear only if it
    // fell back to a plain view.
    Ok((images, want_srgb && stored_srgb))
}

/// Frees images. GL names are deleted only if a context of the share group is current;
/// otherwise they leak with the context, which the app is about to destroy anyway.
pub fn destroy_images(b: &Binding, images: Vec<Image>) {
    let Some(p) = procs() else { return };
    unsafe {
        let gl_current = !eglGetCurrentContext().is_null();
        for i in images {
            if gl_current && i.texture != 0 {
                glDeleteTextures(1, &i.texture);
            }
            (p.destroy_image)(b.display, i.egl_image);
            ahb::AHardwareBuffer_release(i.buffer);
        }
    }
}

/// A native fence that signals when the GPU has done everything submitted so far on the
/// current context, or `None` if there is no context or the driver can't make one (then
/// the work is finished here instead, so the image is complete when we return).
pub fn fence_now() -> Option<OwnedFd> {
    unsafe {
        let display = eglGetCurrentDisplay();
        if display.is_null() || eglGetCurrentContext().is_null() {
            return None;
        }
        let p = procs()?;
        if let (Some(create), Some(destroy), Some(dup)) = (p.create_sync, p.destroy_sync, p.dup_fence) {
            let attribs = [EGL_NONE];
            let sync = create(display, EGL_SYNC_NATIVE_FENCE_ANDROID, attribs.as_ptr());
            if !sync.is_null() {
                // The fence's fd exists only once the commands before it are flushed.
                glFlush();
                let fd = dup(display, sync);
                destroy(display, sync);
                if fd != EGL_NO_NATIVE_FENCE_FD_ANDROID && fd >= 0 {
                    return Some(OwnedFd::from_raw_fd(fd));
                }
            }
        }
        glFinish();
        None
    }
}
