//! EGL: one GLES 3 context shared by the tablet screen and the encoder surface.

use alvr_common::anyhow::{anyhow, Context, Result};
use khronos_egl as egl;
use ndk::native_window::NativeWindow;
use std::ffi::c_void;

const EGL_RECORDABLE_ANDROID: egl::Int = 0x3142;

type PresentationTimeFn =
    unsafe extern "system" fn(egl::EGLDisplay, egl::EGLSurface, i64) -> egl::Boolean;

pub struct Egl {
    pub api: egl::Instance<egl::Static>,
    pub display: egl::Display,
    pub config: egl::Config,
    pub context: egl::Context,
    /// 1x1 pbuffer so the context can be current with no window and no encoder
    /// (None: the driver supports surfaceless contexts instead).
    pbuffer: Option<egl::Surface>,
    window: Option<(egl::Surface, NativeWindow)>,
    presentation_time: Option<PresentationTimeFn>,
}

impl Egl {
    pub fn new() -> Result<Self> {
        let api = egl::Instance::new(egl::Static);
        let display = unsafe { api.get_display(egl::DEFAULT_DISPLAY) }
            .ok_or_else(|| anyhow!("no EGL display"))?;
        api.initialize(display)?;
        api.bind_api(egl::OPENGL_ES_API)?;

        // Prefer a recordable config (required for MediaCodec input surfaces), then relax.
        let base = [
            egl::RED_SIZE, 8, egl::GREEN_SIZE, 8, egl::BLUE_SIZE, 8, egl::ALPHA_SIZE, 8,
            egl::RENDERABLE_TYPE, egl::OPENGL_ES3_BIT,
        ];
        let candidates: [&[egl::Int]; 3] = [
            &[egl::SURFACE_TYPE, egl::WINDOW_BIT | egl::PBUFFER_BIT, EGL_RECORDABLE_ANDROID, 1],
            &[egl::SURFACE_TYPE, egl::WINDOW_BIT, EGL_RECORDABLE_ANDROID, 1],
            &[egl::SURFACE_TYPE, egl::WINDOW_BIT],
        ];
        let mut config = None;
        for extra in candidates {
            let mut attribs = base.to_vec();
            attribs.extend_from_slice(extra);
            attribs.push(egl::NONE);
            if let Some(c) = api.choose_first_config(display, &attribs)? {
                log::info!("EGL config: {:?}", extra);
                config = Some(c);
                break;
            }
        }
        let config = config.ok_or_else(|| anyhow!("no RGBA8 ES3 EGL config"))?;
        let context = api
            .create_context(display, config, None, &[egl::CONTEXT_CLIENT_VERSION, 3, egl::NONE])
            .context("eglCreateContext ES3")?;
        // A 1x1 pbuffer lets the context be current with no window and no encoder.
        // Some drivers (and the emulator) lack pbuffer+recordable configs; then use a
        // pbuffer from a separate compatible config, or surfaceless as a last resort.
        let pbuffer = api
            .create_pbuffer_surface(display, config, &[egl::WIDTH, 1, egl::HEIGHT, 1, egl::NONE])
            .ok();
        match pbuffer {
            Some(p) => api.make_current(display, Some(p), Some(p), Some(context))?,
            None => api.make_current(display, None, None, Some(context)).context("surfaceless make_current")?,
        }

        let presentation_time = api
            .get_proc_address("eglPresentationTimeANDROID")
            .map(|f| unsafe { std::mem::transmute::<extern "system" fn(), PresentationTimeFn>(f) });
        if presentation_time.is_none() {
            log::warn!("eglPresentationTimeANDROID missing; frame timestamps cannot be passed to the encoder");
        }

        Ok(Self { api, display, config, context, pbuffer, window: None, presentation_time })
    }

    pub fn load_gl(&self) -> glow::Context {
        let lib = unsafe { libc::dlopen(c"libGLESv3.so".as_ptr(), libc::RTLD_NOW) };
        unsafe {
            glow::Context::from_loader_function_cstr(|name| {
                let p = if lib.is_null() { std::ptr::null_mut() } else { libc::dlsym(lib, name.as_ptr()) };
                if !p.is_null() {
                    return p as *const c_void;
                }
                self.api
                    .get_proc_address(name.to_str().unwrap_or(""))
                    .map_or(std::ptr::null(), |f| f as *const c_void)
            })
        }
    }

    pub fn create_surface(&self, window: &NativeWindow) -> Result<egl::Surface> {
        unsafe {
            self.api.create_window_surface(
                self.display,
                self.config,
                window.ptr().as_ptr() as egl::NativeWindowType,
                None,
            )
        }
        .context("eglCreateWindowSurface")
    }

    pub fn destroy_surface(&self, surface: egl::Surface) {
        self.make_current_pbuffer();
        self.api.destroy_surface(self.display, surface).ok();
    }

    pub fn set_window(&mut self, window: &NativeWindow) {
        self.drop_window();
        match self.create_surface(window) {
            Ok(s) => self.window = Some((s, window.clone())),
            Err(e) => log::error!("window surface: {e:#}"),
        }
    }

    pub fn drop_window(&mut self) {
        if let Some((s, _)) = self.window.take() {
            self.destroy_surface(s);
        }
    }

    /// Makes the tablet screen current. Returns its size, or None with no window.
    pub fn make_current_window(&self) -> Option<(i32, i32)> {
        let (surface, win) = self.window.as_ref()?;
        self.api
            .make_current(self.display, Some(*surface), Some(*surface), Some(self.context))
            .ok()?;
        self.api.swap_interval(self.display, 0).ok();
        Some((win.width(), win.height()))
    }

    pub fn swap_window(&self) {
        if let Some((s, _)) = &self.window {
            self.api.swap_buffers(self.display, *s).ok();
        }
    }

    pub fn make_current(&self, surface: egl::Surface) -> Result<()> {
        self.api
            .make_current(self.display, Some(surface), Some(surface), Some(self.context))?;
        self.api.swap_interval(self.display, 0).ok();
        Ok(())
    }

    pub fn make_current_pbuffer(&self) {
        self.api
            .make_current(self.display, self.pbuffer, self.pbuffer, Some(self.context))
            .ok();
    }

    /// Stamps the next swap on `surface` with a timestamp the encoder carries through.
    pub fn set_presentation_time(&self, surface: egl::Surface, nanos: i64) {
        if let Some(f) = self.presentation_time {
            unsafe { f(self.display.as_ptr(), surface.as_ptr(), nanos) };
        }
    }

    pub fn swap(&self, surface: egl::Surface) -> Result<()> {
        self.api.swap_buffers(self.display, surface).context("eglSwapBuffers")
    }
}
