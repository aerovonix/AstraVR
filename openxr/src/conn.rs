//! The runtime's link to AstraVR (see `astravr_xrproto`).
//!
//! The app's process asks AstraVR's content provider (`content://dev.astravr.host.xr`) for
//! a connection and gets a socket. A reader thread keeps the newest [`Tick`]s, which
//! images AstraVR still holds, and whether it asked the app to exit.

use astravr_xrproto::{self as proto, ahb, Message};
use jni::objects::{JObject, JValue};
use jni::JavaVM;
use std::collections::{HashMap, VecDeque};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

const AUTHORITY_URI: &str = "content://dev.astravr.host.xr/connect";
/// Ticks kept for looking up poses at past and future times.
const HISTORY: usize = 48;

#[derive(Default)]
pub struct State {
    pub ticks: VecDeque<proto::Tick>,
    /// Per swapchain id, per image: AstraVR has it (submitted, not released yet).
    pub held: HashMap<u32, Vec<bool>>,
    pub exit_requested: bool,
    pub closed: bool,
}

pub struct Conn {
    socket: OwnedFd,
    /// Serializes sends: a swapchain and its buffers must arrive together.
    send_lock: Mutex<()>,
    pub welcome: proto::Welcome,
    state: Mutex<State>,
    pub changed: Condvar,
}

impl Conn {
    /// Connects through the provider, with the app's JavaVM and a Context of the app.
    pub fn connect(vm: *mut jni::sys::JavaVM, context: jni::sys::jobject, app_name: &str) -> Result<Conn, String> {
        let socket = open_socket(vm, context)?;
        let fd = socket.as_raw_fd();
        if !proto::is_seqpacket(fd) {
            return Err("AstraVR's connection is not a SOCK_SEQPACKET socket (AstraVR too old?)".into());
        }
        set_timeout(fd, Some(Duration::from_secs(3)));
        proto::send_message(fd, &proto::Hello::new(app_name), &[]).map_err(|e| format!("hello: {e}"))?;
        let mut buf = vec![0u8; proto::MAX_MESSAGE];
        let (n, _) = proto::recv(fd, &mut buf).map_err(|e| format!("no answer from AstraVR: {e}"))?;
        let welcome = proto::Welcome::read(&buf[..n]).ok_or("AstraVR answered with something else")?;
        if welcome.version != proto::VERSION {
            return Err(format!("AstraVR speaks protocol {} but this runtime {}; update both", welcome.version, proto::VERSION));
        }
        set_timeout(fd, None);
        Ok(Conn { socket, send_lock: Mutex::new(()), welcome, state: Mutex::new(State::default()), changed: Condvar::new() })
    }

    /// Reads AstraVR's messages until the socket closes. Runs on its own thread.
    pub fn read_loop(&self) {
        let fd = self.socket.as_raw_fd();
        let mut buf = vec![0u8; proto::MAX_MESSAGE];
        loop {
            let n = match proto::recv(fd, &mut buf) {
                Ok((0, _)) | Err(_) => break,
                Ok((n, _)) => n,
            };
            let bytes = &buf[..n];
            let mut st = self.state.lock().unwrap();
            match proto::kind_of(bytes) {
                Some(proto::kind::TICK) => {
                    if let Some(t) = proto::Tick::read(bytes) {
                        if st.ticks.len() >= HISTORY {
                            st.ticks.pop_front();
                        }
                        st.ticks.push_back(t);
                    }
                }
                Some(proto::kind::RELEASE) => {
                    if let Some(r) = proto::Release::read(bytes) {
                        if let Some(slot) = st.held.get_mut(&r.swapchain).and_then(|h| h.get_mut(r.image as usize)) {
                            *slot = false;
                        }
                    }
                }
                Some(proto::kind::CONTROL) => {
                    if proto::Control::read(bytes).is_some_and(|c| c.what == proto::control::EXIT) {
                        st.exit_requested = true;
                    }
                }
                _ => {}
            }
            drop(st);
            self.changed.notify_all();
        }
        log::warn!("AstraVR closed the connection");
        self.state.lock().unwrap().closed = true;
        self.changed.notify_all();
    }

    /// Ends the connection (the reader thread then exits).
    pub fn shutdown(&self) {
        unsafe { libc::shutdown(self.socket.as_raw_fd(), libc::SHUT_RDWR) };
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub fn wait<'a>(&self, guard: MutexGuard<'a, State>, timeout: Duration) -> MutexGuard<'a, State> {
        self.changed.wait_timeout(guard, timeout).unwrap().0
    }

    pub fn send<M: Message>(&self, m: &M, fds: &[RawFd]) -> bool {
        let _g = self.send_lock.lock().unwrap();
        match proto::send_message(self.socket.as_raw_fd(), m, fds) {
            Ok(()) => true,
            Err(e) => {
                log::warn!("sending to AstraVR: {e}");
                false
            }
        }
    }

    /// Announces a swapchain and passes its buffers.
    pub fn send_swapchain(&self, m: &proto::Swapchain, buffers: &[*mut ahb::AHardwareBuffer]) -> bool {
        let _g = self.send_lock.lock().unwrap();
        let fd = self.socket.as_raw_fd();
        if let Err(e) = proto::send_message(fd, m, &[]) {
            log::warn!("sending a swapchain to AstraVR: {e}");
            return false;
        }
        for &b in buffers {
            let r = unsafe { ahb::AHardwareBuffer_sendHandleToUnixSocket(b, fd) };
            if r != 0 {
                log::warn!("AHardwareBuffer_sendHandleToUnixSocket: {r}");
                return false;
            }
        }
        self.state().held.insert(m.id, vec![false; buffers.len()]);
        true
    }

    /// Passes one more image of a Surface swapchain (see `proto::SwapchainImage`).
    pub fn send_swapchain_image(&self, swapchain: u32, image: u32, buffer: *const ahb::AHardwareBuffer) -> bool {
        let _g = self.send_lock.lock().unwrap();
        let fd = self.socket.as_raw_fd();
        let m = proto::SwapchainImage { kind: proto::kind::SWAPCHAIN_IMAGE, swapchain, image, _pad: 0 };
        if let Err(e) = proto::send_message(fd, &m, &[]) {
            log::warn!("sending a surface image to AstraVR: {e}");
            return false;
        }
        let r = unsafe { ahb::AHardwareBuffer_sendHandleToUnixSocket(buffer, fd) };
        if r != 0 {
            log::warn!("AHardwareBuffer_sendHandleToUnixSocket: {r}");
            return false;
        }
        let mut st = self.state();
        let held = st.held.entry(swapchain).or_default();
        if held.len() <= image as usize {
            held.resize(image as usize + 1, false);
        }
        true
    }
}

fn set_timeout(fd: RawFd, t: Option<Duration>) {
    let tv = t.map_or(libc::timeval { tv_sec: 0, tv_usec: 0 }, |t| libc::timeval {
        tv_sec: t.as_secs() as _,
        tv_usec: t.subsec_micros() as _,
    });
    unsafe {
        libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_RCVTIMEO, &tv as *const _ as *const libc::c_void, std::mem::size_of::<libc::timeval>() as u32);
    }
}

/// `context.getContentResolver().openFileDescriptor(uri, "rw").detachFd()`.
fn open_socket(vm: *mut jni::sys::JavaVM, context: jni::sys::jobject) -> Result<OwnedFd, String> {
    if vm.is_null() || context.is_null() {
        return Err("the app gave no JavaVM or Context (XrInstanceCreateInfoAndroidKHR)".into());
    }
    let vm = unsafe { JavaVM::from_raw(vm) }.map_err(|e| e.to_string())?;
    let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;
    let context = unsafe { JObject::from_raw(context) };
    let result = (|| -> jni::errors::Result<i32> {
        let resolver = env
            .call_method(&context, "getContentResolver", "()Landroid/content/ContentResolver;", &[])?
            .l()?;
        let uri_str = env.new_string(AUTHORITY_URI)?;
        let uri = env
            .call_static_method("android/net/Uri", "parse", "(Ljava/lang/String;)Landroid/net/Uri;", &[JValue::Object(&uri_str)])?
            .l()?;
        let mode = env.new_string("rw")?;
        let pfd = env
            .call_method(
                &resolver,
                "openFileDescriptor",
                "(Landroid/net/Uri;Ljava/lang/String;)Landroid/os/ParcelFileDescriptor;",
                &[JValue::Object(&uri), JValue::Object(&mode)],
            )?
            .l()?;
        if pfd.is_null() {
            return Ok(-1);
        }
        env.call_method(&pfd, "detachFd", "()I", &[])?.i()
    })();
    // The caller owns `context`; don't let JObject's drop (a no-op for raw) touch it.
    std::mem::forget(context);
    let pending = env.exception_check().unwrap_or(false);
    if pending {
        let _ = env.exception_describe();
        let _ = env.exception_clear();
    }
    match result {
        Ok(fd) if fd >= 0 => Ok(unsafe { OwnedFd::from_raw_fd(fd) }),
        Ok(_) => Err("AstraVR gave no connection".into()),
        Err(_) if pending => Err("AstraVR is not running (open it, then try again)".into()),
        Err(e) => Err(format!("asking AstraVR for a connection: {e}")),
    }
}
