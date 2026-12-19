//! The link between AstraVR's OpenXR runtime and AstraVR.
//!
//! An OpenXR app loads the runtime library (`libastravr_openxr.so`) into its own process.
//! The runtime asks AstraVR's content provider for a connection and gets one end of a
//! `SOCK_SEQPACKET` socket pair; AstraVR keeps the other. Over it:
//!
//! - the runtime sends what the app renders: swapchain images as `AHardwareBuffer`s (sent
//!   once, when the swapchain is made), then per frame which image of which swapchain goes
//!   where, with a native fence per image that signals when the app's GPU work on it is done;
//! - AstraVR sends one [`Tick`] per headset frame (the head and controller poses the app
//!   should render with, input, and timing), and gives images back with [`Release`] once
//!   it has finished reading them.
//!
//! Both ends are the same build on the same device, so messages are plain `repr(C)`
//! structs copied as bytes. Every message starts with its `kind`.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

/// Bumped whenever a message changes shape; both ends refuse a mismatch.
pub const VERSION: u32 = 3;
/// Layers per frame AstraVR composites (apps rarely use more than a handful).
pub const MAX_LAYERS: usize = 8;
/// File descriptors per message: one fence per image a frame uses, at most two per layer.
pub const MAX_FDS: usize = 2 * MAX_LAYERS;
/// Largest message, with room to spare.
pub const MAX_MESSAGE: usize = 4096;

/// Orientation as x, y, z, w; position in metres. Poses are in AstraVR's tracking space
/// (the headset's floor-level stage space) unless a layer says it is head-locked.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub orientation: [f32; 4],
    pub position: [f32; 3],
}

impl Pose {
    pub const IDENTITY: Self = Self { orientation: [0.0, 0.0, 0.0, 1.0], position: [0.0; 3] };
}

impl Default for Pose {
    fn default() -> Self {
        Self::IDENTITY
    }
}

/// Field of view as angles in radians (left and down are negative).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Fov {
    pub left: f32,
    pub right: f32,
    pub up: f32,
    pub down: f32,
}

pub mod kind {
    // Runtime -> AstraVR
    pub const HELLO: u32 = 1;
    pub const SWAPCHAIN: u32 = 2;
    pub const SWAPCHAIN_DESTROY: u32 = 3;
    pub const SESSION: u32 = 4;
    pub const FRAME: u32 = 5;
    pub const HAPTIC: u32 = 6;
    pub const SWAPCHAIN_IMAGE: u32 = 7;
    // AstraVR -> runtime
    pub const WELCOME: u32 = 101;
    pub const TICK: u32 = 102;
    pub const RELEASE: u32 = 103;
    pub const CONTROL: u32 = 104;
}

/// A message: a `repr(C)` struct of plain numbers whose first field is its `kind`.
///
/// # Safety
/// Implementors must be `repr(C)`, contain no pointers or padding-sensitive invariants, and
/// be valid for any bit pattern.
pub unsafe trait Message: Copy + 'static {
    const KIND: u32;

    fn as_bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self as *const Self as *const u8, std::mem::size_of::<Self>()) }
    }

    /// The message in `bytes`, if it is this kind and long enough.
    fn read(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < std::mem::size_of::<Self>() || kind_of(bytes) != Some(Self::KIND) {
            return None;
        }
        Some(unsafe { std::ptr::read_unaligned(bytes.as_ptr() as *const Self) })
    }
}

pub fn kind_of(bytes: &[u8]) -> Option<u32> {
    Some(u32::from_ne_bytes(bytes.get(..4)?.try_into().ok()?))
}

fn name_bytes(s: &str) -> [u8; 64] {
    let mut out = [0u8; 64];
    let b = s.as_bytes();
    let n = b.len().min(63);
    out[..n].copy_from_slice(&b[..n]);
    out
}

/// First message from the runtime.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Hello {
    pub kind: u32,
    pub version: u32,
    pub pid: i32,
    pub _pad: u32,
    /// The app's name as it gave it to `xrCreateInstance`.
    pub name: [u8; 64],
}
unsafe impl Message for Hello {
    const KIND: u32 = kind::HELLO;
}
impl Hello {
    pub fn new(name: &str) -> Self {
        Self { kind: kind::HELLO, version: VERSION, pid: std::process::id() as i32, _pad: 0, name: name_bytes(name) }
    }
    pub fn name(&self) -> String {
        let end = self.name.iter().position(|&b| b == 0).unwrap_or(64);
        String::from_utf8_lossy(&self.name[..end]).into_owned()
    }
}

/// AstraVR's answer to [`Hello`]: the display the app renders for.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Welcome {
    pub kind: u32,
    pub version: u32,
    /// Per-eye image size the app should render at.
    pub eye_width: u32,
    pub eye_height: u32,
    pub refresh_hz: f32,
    pub _pad: u32,
    pub fov: [Fov; 2],
    /// Each eye relative to the head.
    pub eyes: [Pose; 2],
}
unsafe impl Message for Welcome {
    const KIND: u32 = kind::WELCOME;
}

/// A new swapchain. The runtime sends its images right after, one
/// `AHardwareBuffer_sendHandleToUnixSocket` message each.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Swapchain {
    pub kind: u32,
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub images: u32,
    /// The pixels hold sRGB-encoded values (an sRGB swapchain the app could write through
    /// an sRGB view). Otherwise they are linear and AstraVR encodes them.
    pub stored_srgb: u32,
    /// [`swapchain`] flags.
    pub flags: u32,
    pub _pad: u32,
}
unsafe impl Message for Swapchain {
    const KIND: u32 = kind::SWAPCHAIN;
}

pub mod swapchain {
    /// An Android Surface the app draws into (`XR_KHR_android_surface_swapchain`): it
    /// starts with no images, which arrive one [`SwapchainImage`](super::SwapchainImage) at a
    /// time as the Surface's buffers first come up, and rows run top to bottom.
    pub const SURFACE: u32 = 1;
}

/// One more image of a Surface swapchain, as image number `image` (the next one); its buffer
/// follows in one `AHardwareBuffer_sendHandleToUnixSocket` message.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SwapchainImage {
    pub kind: u32,
    pub swapchain: u32,
    pub image: u32,
    pub _pad: u32,
}
unsafe impl Message for SwapchainImage {
    const KIND: u32 = kind::SWAPCHAIN_IMAGE;
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SwapchainDestroy {
    pub kind: u32,
    pub id: u32,
}
unsafe impl Message for SwapchainDestroy {
    const KIND: u32 = kind::SWAPCHAIN_DESTROY;
}

/// The app began (`running` = 1) or ended its session.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Session {
    pub kind: u32,
    pub running: u32,
}
unsafe impl Message for Session {
    const KIND: u32 = kind::SESSION;
}

/// One image a layer shows: which swapchain, which of its images, the part of it, and the
/// index in the message's file descriptors of the fence to wait on before reading it
/// (-1: none, the image was already complete).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct LayerImage {
    pub swapchain: u32,
    pub image: u32,
    /// x, y, width, height in pixels, origin at the bottom left (GL convention).
    pub rect: [i32; 4],
    pub fence: i32,
    pub _pad: u32,
}

pub mod layer {
    pub const PROJECTION: u32 = 1;
    pub const QUAD: u32 = 2;
    /// Blend with the image's alpha.
    pub const ALPHA: u32 = 1;
    /// Color is not premultiplied by alpha.
    pub const UNPREMULTIPLIED: u32 = 2;
    /// The quad's pose is relative to the head, not the stage.
    pub const HEAD_LOCKED: u32 = 4;
    /// The quad's image is stored top row first.
    pub const FLIP_Y: u32 = 8;
}

/// A composition layer. Projection: `images`, `poses` and `fovs` per eye. Quad: `images[0]`
/// shown at `poses[0]` as a `size` rectangle (metres), for the eyes in `eye` (0 both, 1 left,
/// 2 right).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Layer {
    pub kind: u32,
    pub flags: u32,
    pub eye: u32,
    pub _pad: u32,
    pub images: [LayerImage; 2],
    pub poses: [Pose; 2],
    pub fovs: [Fov; 2],
    pub size: [f32; 2],
}

/// What the app submitted in `xrEndFrame`. The fences ride along as file descriptors.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    pub kind: u32,
    pub layer_count: u32,
    /// The [`Tick::seq`] the app's `xrWaitFrame` returned for this frame.
    pub tick: u64,
    pub display_time: i64,
    pub layers: [Layer; MAX_LAYERS],
}
unsafe impl Message for Frame {
    const KIND: u32 = kind::FRAME;
}
impl Default for Frame {
    fn default() -> Self {
        Self { kind: kind::FRAME, layer_count: 0, tick: 0, display_time: 0, layers: [Layer::default(); MAX_LAYERS] }
    }
}

/// A controller vibration (`duration_ns` 0: stop).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Haptic {
    pub kind: u32,
    pub hand: u32,
    pub amplitude: f32,
    pub frequency: f32,
    pub duration_ns: i64,
}
unsafe impl Message for Haptic {
    const KIND: u32 = kind::HAPTIC;
}

pub mod button {
    /// X on the left controller, A on the right.
    pub const PRIMARY: u32 = 1 << 0;
    /// Y on the left controller, B on the right.
    pub const SECONDARY: u32 = 1 << 1;
    pub const PRIMARY_TOUCH: u32 = 1 << 2;
    pub const SECONDARY_TOUCH: u32 = 1 << 3;
    /// The left controller's menu button.
    pub const MENU: u32 = 1 << 4;
    /// The right controller's system button.
    pub const SYSTEM: u32 = 1 << 5;
    pub const STICK: u32 = 1 << 6;
    pub const STICK_TOUCH: u32 = 1 << 7;
    pub const TRIGGER_TOUCH: u32 = 1 << 8;
    pub const THUMBREST_TOUCH: u32 = 1 << 9;
}

pub mod hand {
    /// The controller is tracked.
    pub const ACTIVE: u32 = 1;
}

/// How fast something moves, in AstraVR's tracking space: metres and radians (about the
/// tracking space's axes) per second.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Velocity {
    pub linear: [f32; 3],
    pub angular: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Hand {
    pub flags: u32,
    pub buttons: u32,
    pub trigger: f32,
    pub squeeze: f32,
    pub stick: [f32; 2],
    pub grip: Pose,
    pub aim: Pose,
    pub grip_velocity: Velocity,
    pub aim_velocity: Velocity,
}

pub mod state {
    /// The app's images are being shown.
    pub const VISIBLE: u32 = 1;
    /// ... and it has the controllers (AstraVR's own menu is not over it).
    pub const FOCUSED: u32 = 2;
}

/// One headset frame: what the app should render for and when it will be shown.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Tick {
    pub kind: u32,
    pub state: u32,
    pub seq: u64,
    /// When the frame will be shown, in `CLOCK_MONOTONIC` nanoseconds (OpenXR's `XrTime`).
    pub display_time: i64,
    pub period_ns: i64,
    /// When the poses below hold (`CLOCK_MONOTONIC` ns): the runtime moves them along their
    /// velocities to whatever time the app asks about.
    pub pose_time: i64,
    pub head: Pose,
    pub head_velocity: Velocity,
    pub hands: [Hand; 2],
}
unsafe impl Message for Tick {
    const KIND: u32 = kind::TICK;
}

/// AstraVR is done with an image; the app may draw into it again.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Release {
    pub kind: u32,
    pub swapchain: u32,
    pub image: u32,
    pub _pad: u32,
}
unsafe impl Message for Release {
    const KIND: u32 = kind::RELEASE;
}

pub mod control {
    /// AstraVR asks the app to end its session.
    pub const EXIT: u32 = 1;
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Control {
    pub kind: u32,
    pub what: u32,
}
unsafe impl Message for Control {
    const KIND: u32 = kind::CONTROL;
}

/// Sends one message, with file descriptors attached (they stay owned by the caller).
pub fn send(socket: RawFd, bytes: &[u8], fds: &[RawFd], nonblocking: bool) -> io::Result<()> {
    assert!(fds.len() <= MAX_FDS);
    let mut iov = libc::iovec { iov_base: bytes.as_ptr() as *mut libc::c_void, iov_len: bytes.len() };
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    let space = unsafe { libc::CMSG_SPACE((MAX_FDS * std::mem::size_of::<RawFd>()) as u32) } as usize;
    let mut control = vec![0u8; space];
    if !fds.is_empty() {
        let len = std::mem::size_of_val(fds);
        msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = unsafe { libc::CMSG_SPACE(len as u32) } as _;
        unsafe {
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(len as u32) as _;
            std::ptr::copy_nonoverlapping(fds.as_ptr() as *const u8, libc::CMSG_DATA(cmsg), len);
        }
    }
    let flags = libc::MSG_NOSIGNAL | if nonblocking { libc::MSG_DONTWAIT } else { 0 };
    loop {
        let n = unsafe { libc::sendmsg(socket, &msg, flags) };
        if n >= 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

pub fn send_message<M: Message>(socket: RawFd, m: &M, fds: &[RawFd]) -> io::Result<()> {
    send(socket, m.as_bytes(), fds, false)
}

/// Receives one message into `buf`; returns its length (0: the other end closed) and any
/// file descriptors that came with it.
pub fn recv(socket: RawFd, buf: &mut [u8]) -> io::Result<(usize, Vec<OwnedFd>)> {
    let mut iov = libc::iovec { iov_base: buf.as_mut_ptr() as *mut libc::c_void, iov_len: buf.len() };
    let space = unsafe { libc::CMSG_SPACE((MAX_FDS * std::mem::size_of::<RawFd>()) as u32) } as usize;
    let mut control = vec![0u8; space];
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
    msg.msg_controllen = space as _;
    let n = loop {
        let n = unsafe { libc::recvmsg(socket, &mut msg, libc::MSG_CMSG_CLOEXEC) };
        if n >= 0 {
            break n as usize;
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    };
    let mut fds = Vec::new();
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let data = libc::CMSG_DATA(cmsg);
                let count = ((*cmsg).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / std::mem::size_of::<RawFd>();
                for i in 0..count {
                    let fd = std::ptr::read_unaligned((data as *const RawFd).add(i));
                    fds.push(OwnedFd::from_raw_fd(fd));
                }
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }
    if msg.msg_flags & libc::MSG_TRUNC != 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "message larger than the buffer"));
    }
    Ok((n, fds))
}

/// The protocol needs message boundaries: both ends check they have a SOCK_SEQPACKET socket.
pub fn is_seqpacket(socket: RawFd) -> bool {
    let mut ty: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    let r = unsafe { libc::getsockopt(socket, libc::SOL_SOCKET, libc::SO_TYPE, &mut ty as *mut _ as *mut libc::c_void, &mut len) };
    r == 0 && ty == libc::SOCK_SEQPACKET
}

/// The peer's credentials (pid, uid) of a Unix socket.
pub fn peer(socket: &impl AsRawFd) -> Option<(i32, u32)> {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let r = unsafe {
        libc::getsockopt(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, &mut cred as *mut _ as *mut libc::c_void, &mut len)
    };
    (r == 0).then_some((cred.pid, cred.uid))
}

/// `AHardwareBuffer` from the NDK (libnativewindow).
#[allow(non_camel_case_types)]
pub mod ahb {
    use std::os::raw::c_int;

    #[repr(C)]
    pub struct AHardwareBuffer {
        _private: [u8; 0],
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default, Debug)]
    pub struct AHardwareBuffer_Desc {
        pub width: u32,
        pub height: u32,
        pub layers: u32,
        pub format: u32,
        pub usage: u64,
        pub stride: u32,
        pub rfu0: u32,
        pub rfu1: u64,
    }

    pub const FORMAT_R8G8B8A8_UNORM: u32 = 1;
    pub const USAGE_GPU_SAMPLED_IMAGE: u64 = 1 << 8;
    pub const USAGE_GPU_COLOR_OUTPUT: u64 = 1 << 9;

    #[cfg(target_os = "android")]
    #[link(name = "nativewindow")]
    extern "C" {
        pub fn AHardwareBuffer_allocate(desc: *const AHardwareBuffer_Desc, out: *mut *mut AHardwareBuffer) -> c_int;
        pub fn AHardwareBuffer_release(buffer: *mut AHardwareBuffer);
        pub fn AHardwareBuffer_describe(buffer: *const AHardwareBuffer, out: *mut AHardwareBuffer_Desc);
        pub fn AHardwareBuffer_sendHandleToUnixSocket(buffer: *const AHardwareBuffer, socket: c_int) -> c_int;
        pub fn AHardwareBuffer_recvHandleFromUnixSocket(socket: c_int, out: *mut *mut AHardwareBuffer) -> c_int;
    }
}
