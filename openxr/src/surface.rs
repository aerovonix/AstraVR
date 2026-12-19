//! `XR_KHR_android_surface_swapchain`: an Android Surface the app draws into (views, a
//! Canvas, video) instead of GL images.
//!
//! The Surface belongs to an `AImageReader` in the app's own process. At each `xrEndFrame`
//! that uses the swapchain, the newest image the reader holds goes to AstraVR like any
//! swapchain image; its buffer is passed once, the first time it comes around, and the image
//! goes back to the app's Surface once AstraVR has released it.

use crate::conn::Conn;
use astravr_xrproto::ahb::AHardwareBuffer;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::raw::c_int;

#[repr(C)]
pub struct AImageReader {
    _private: [u8; 0],
}
#[repr(C)]
pub struct AImage {
    _private: [u8; 0],
}
#[repr(C)]
pub struct ANativeWindow {
    _private: [u8; 0],
}

const AIMAGE_FORMAT_RGBA_8888: i32 = 1;
const AMEDIA_OK: i32 = 0;
/// Images the reader lends out at once: the newest one, up to two AstraVR may still be
/// drawing with, and room for the app to keep drawing meanwhile.
const MAX_IMAGES: i32 = 5;

#[link(name = "mediandk")]
extern "C" {
    fn AImageReader_newWithUsage(width: i32, height: i32, format: i32, usage: u64, max_images: i32, reader: *mut *mut AImageReader) -> i32;
    fn AImageReader_getWindow(reader: *mut AImageReader, window: *mut *mut ANativeWindow) -> i32;
    fn AImageReader_acquireLatestImageAsync(reader: *mut AImageReader, image: *mut *mut AImage, fence: *mut c_int) -> i32;
    fn AImageReader_delete(reader: *mut AImageReader);
    fn AImage_getHardwareBuffer(image: *const AImage, buffer: *mut *mut AHardwareBuffer) -> i32;
    fn AImage_delete(image: *mut AImage);
}

#[link(name = "android")]
extern "C" {
    fn ANativeWindow_toSurface(env: *mut jni::sys::JNIEnv, window: *mut ANativeWindow) -> jni::sys::jobject;
}

#[link(name = "nativewindow")]
extern "C" {
    fn AHardwareBuffer_getId(buffer: *const AHardwareBuffer, out: *mut u64) -> c_int;
}

pub struct Surface {
    reader: *mut AImageReader,
    /// Buffer ids by image number: the buffers AstraVR has been given.
    buffers: Vec<u64>,
    /// The image the app's newest frame shows.
    current: Option<(u32, *mut AImage)>,
    /// Older images, kept until AstraVR gives them back.
    retired: Vec<(u32, *mut AImage)>,
}

// The reader and its images are only touched under the swapchain's mutex.
unsafe impl Send for Surface {}

impl Surface {
    /// A reader for `width` x `height`, and the Java Surface that feeds it: a local
    /// reference in the calling thread's JNI frame, for the app to keep (a global ref).
    pub fn new(vm: *mut jni::sys::JavaVM, width: u32, height: u32) -> Result<(Surface, jni::sys::jobject), String> {
        if vm.is_null() {
            return Err("no JavaVM from the app".into());
        }
        let mut reader = std::ptr::null_mut();
        let usage = astravr_xrproto::ahb::USAGE_GPU_SAMPLED_IMAGE;
        let r = unsafe { AImageReader_newWithUsage(width as i32, height as i32, AIMAGE_FORMAT_RGBA_8888, usage, MAX_IMAGES, &mut reader) };
        if r != AMEDIA_OK || reader.is_null() {
            return Err(format!("AImageReader_newWithUsage: {r}"));
        }
        let surface = Surface { reader, buffers: Vec::new(), current: None, retired: Vec::new() };
        let mut window = std::ptr::null_mut();
        let r = unsafe { AImageReader_getWindow(reader, &mut window) };
        if r != AMEDIA_OK || window.is_null() {
            return Err(format!("AImageReader_getWindow: {r}"));
        }
        let vm = unsafe { jni::JavaVM::from_raw(vm) }.map_err(|e| e.to_string())?;
        // Apps call this from a Java thread; a native one is attached for good.
        let env = match vm.get_env() {
            Ok(env) => env,
            Err(_) => vm.attach_current_thread_permanently().map_err(|e| e.to_string())?,
        };
        let obj = unsafe { ANativeWindow_toSurface(env.get_raw(), window) };
        if obj.is_null() {
            return Err("ANativeWindow_toSurface failed".into());
        }
        Ok((surface, obj))
    }

    /// The image to show for swapchain `id` this frame, with the fence the app's drawing
    /// into it signals (only the first time it is shown): the newest one the app has
    /// finished, or the one shown before when there is nothing newer. None until the app
    /// has drawn anything.
    pub fn latest(&mut self, conn: &Conn, id: u32) -> Option<(u32, Option<OwnedFd>)> {
        // Images AstraVR is done with go back to the app's Surface.
        {
            let st = conn.state();
            let held = st.held.get(&id);
            self.retired.retain(|(i, img)| {
                let in_use = !st.closed && held.and_then(|h| h.get(*i as usize)).copied().unwrap_or(false);
                if !in_use {
                    unsafe { AImage_delete(*img) };
                }
                in_use
            });
        }
        let mut img = std::ptr::null_mut();
        let mut fence: c_int = -1;
        let r = unsafe { AImageReader_acquireLatestImageAsync(self.reader, &mut img, &mut fence) };
        // Nothing new (or all images still lent out): show the last one again.
        if r != AMEDIA_OK || img.is_null() {
            return self.current.map(|(i, _)| (i, None));
        }
        let fence = (fence >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fence) });
        let mut buffer = std::ptr::null_mut();
        let mut buffer_id = 0u64;
        let ok = unsafe { AImage_getHardwareBuffer(img, &mut buffer) } == AMEDIA_OK
            && !buffer.is_null()
            && unsafe { AHardwareBuffer_getId(buffer, &mut buffer_id) } == 0;
        if !ok {
            unsafe { AImage_delete(img) };
            return self.current.map(|(i, _)| (i, None));
        }
        let index = match self.buffers.iter().position(|b| *b == buffer_id) {
            Some(i) => i as u32,
            None => {
                let i = self.buffers.len() as u32;
                if !conn.send_swapchain_image(id, i, buffer) {
                    unsafe { AImage_delete(img) };
                    return self.current.map(|(i, _)| (i, None));
                }
                self.buffers.push(buffer_id);
                i
            }
        };
        if let Some(old) = self.current.replace((index, img)) {
            self.retired.push(old);
        }
        Some((index, fence))
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            for (_, img) in self.current.take().into_iter().chain(self.retired.drain(..)) {
                AImage_delete(img);
            }
            AImageReader_delete(self.reader);
        }
    }
}
