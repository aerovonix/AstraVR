//! OpenXR apps on the tablet, through AstraVR's OpenXR runtime (`openxr/`).
//!
//! The runtime, loaded inside an app, connects through `XrBroker` (Java). Each connection
//! gets a reader thread; the render thread owns everything GL: the apps' swapchain images
//! (imported from their `AHardwareBuffer`s) and the frames they submit.
//!
//! Every headset frame AstraVR sends each app a tick (head and controller poses, buttons)
//! and draws the newest finished frame of the app in front. Its projection views become
//! quads spanning each eye's field of view, placed at the pose the app rendered from, so a
//! frame that arrives late is still correct for the current head rotation (timewarp). Quad
//! layers are drawn as quads. AstraVR's own interface goes on top.

use crate::windows::EglFns;
use alvr_common::{
    glam::{EulerRot, Mat4, Quat, Vec3},
    DeviceMotion, Fov, Pose,
};
use android_activity::AndroidApp;
use astravr_xrproto::{self as proto, ahb, Message};
use glow::HasContext;
use jni::{
    objects::{GlobalRef, JClass, JObject, JString},
    JavaVM,
};
use std::{
    collections::HashMap,
    ffi::c_void,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::{mpsc, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

/// Distance of the quads that projection views are drawn on. Far, so a head movement
/// between the app's render and display reprojects like a rotation only (as timewarp does).
const VIEW_DISTANCE: f32 = 50.0;
const EGL_NATIVE_BUFFER_ANDROID: u32 = 0x3140;
const EGL_IMAGE_PRESERVED_KHR: i32 = 0x30D2;
const EGL_NONE: i32 = 0x3038;

/// What apps are told about the headset when they connect.
#[derive(Clone, Copy)]
pub struct Headset {
    pub eye_size: (u32, u32),
    pub hz: f32,
    pub fovs: [Fov; 2],
    pub eyes: [Pose; 2],
}

impl Default for Headset {
    /// A Quest 2 at its default resolution, until a headset connects.
    fn default() -> Self {
        let fov = Fov { left: -0.87, right: 0.73, up: 0.84, down: -0.91 };
        let eye = |x: f32| Pose { orientation: Quat::IDENTITY, position: Vec3::new(x, 0.0, 0.0) };
        Self {
            eye_size: (1832, 1920),
            hz: 72.0,
            fovs: [fov, Fov { left: -fov.right, right: -fov.left, ..fov }],
            eyes: [eye(-0.032), eye(0.032)],
        }
    }
}

/// One layer to draw, in the order given.
pub struct Layer {
    pub texture: glow::Texture,
    /// Part of the texture: x, y, width, height in 0..1, GL orientation (v up).
    pub uv: [f32; 4],
    /// Maps the unit square (z = 0) to where the layer is, in tracking space.
    pub model: Mat4,
    /// Bit 0: left eye, bit 1: right eye.
    pub eyes: u8,
    pub blend: Blend,
    /// The texture holds sRGB-encoded color (else linear).
    pub srgb: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Blend {
    Opaque,
    Premultiplied,
    Straight,
}

/// Things the main loop acts on.
pub enum Notice {
    Connected { package: String, name: String },
    Closed { package: String },
    Haptic { hand: usize, amplitude: f32, frequency: f32, duration: Duration },
}

struct Ahb(*mut ahb::AHardwareBuffer);
unsafe impl Send for Ahb {}
impl Drop for Ahb {
    fn drop(&mut self) {
        unsafe { ahb::AHardwareBuffer_release(self.0) };
    }
}

enum Event {
    Connected { id: u32, socket: Arc<OwnedFd>, package: String, name: String },
    Swapchain { id: u32, sc: proto::Swapchain, buffers: Vec<Ahb> },
    SwapchainDestroy { id: u32, sc: u32 },
    /// One more image of a Surface swapchain.
    SwapchainImage { id: u32, sc: u32, image: u32, buffer: Ahb },
    Session { id: u32, running: bool },
    Frame { id: u32, frame: Box<proto::Frame>, fences: Vec<OwnedFd> },
    Haptic { id: u32, h: proto::Haptic },
    Closed { id: u32 },
}

struct Image {
    _buffer: Ahb,
    egl_image: *mut c_void,
    texture: glow::Texture,
}

struct Swapchain {
    size: (u32, u32),
    srgb: bool,
    images: Vec<Image>,
    /// Rows run top first (an Android Surface), unlike GL images.
    top_down: bool,
}

struct Client {
    id: u32,
    socket: Arc<OwnedFd>,
    package: String,
    name: String,
    running: bool,
    swapchains: HashMap<u32, Swapchain>,
    /// The frame being shown.
    shown: Option<Box<proto::Frame>>,
    /// The newest frame, until the app's GPU work for it is done.
    next: Option<(Box<proto::Frame>, Vec<OwnedFd>)>,
    /// How many of `shown` / `next` use each (swapchain, image).
    refs: HashMap<(u32, u32), u32>,
    frames: u64,
    /// Hands the controllers on to SteamVR (DroidDeck): gets ALVR's own controller pose,
    /// which ALVR shapes for SteamVR's controller models, instead of Meta's grip pose.
    steamvr: bool,
}

impl Client {
    fn images(frame: &proto::Frame) -> impl Iterator<Item = (u32, u32)> + '_ {
        frame.layers[..(frame.layer_count as usize).min(proto::MAX_LAYERS)].iter().flat_map(|l| {
            let n = if l.kind == proto::layer::PROJECTION { 2 } else { 1 };
            l.images[..n].iter().map(|i| (i.swapchain, i.image))
        })
    }

    fn hold(&mut self, frame: &proto::Frame) {
        for k in Self::images(frame) {
            *self.refs.entry(k).or_default() += 1;
        }
    }

    /// Drops a frame's hold on its images; returns those no frame uses any more.
    fn unhold(&mut self, frame: &proto::Frame) -> Vec<(u32, u32)> {
        let mut free = Vec::new();
        for k in Self::images(frame) {
            if let Some(n) = self.refs.get_mut(&k) {
                *n -= 1;
                if *n == 0 {
                    self.refs.remove(&k);
                    free.push(k);
                }
            }
        }
        free
    }

    fn release(&self, images: &[(u32, u32)]) {
        for &(swapchain, image) in images {
            if self.swapchains.contains_key(&swapchain) {
                let m = proto::Release { kind: proto::kind::RELEASE, swapchain, image, _pad: 0 };
                // Never block the render thread on an app; a full socket means it is gone.
                proto::send(self.socket.as_raw_fd(), m.as_bytes(), &[], true).ok();
            }
        }
    }
}

/// Grip pose from the pose ALVR reports for a controller.
#[derive(Clone, Copy)]
struct GripFix {
    /// ALVR's server-side controller offset, inverted, per hand.
    server: [Pose; 2],
    /// The ALVR client's own offset (Quest), inverted, per hand.
    client: [Pose; 2],
    /// A hand-tuned extra for apps that drive SteamVR, from `grip.txt` in AstraVR's files
    /// folder: "pitch_degrees up_metres forward_metres", the same for both hands.
    tune: Pose,
}

impl GripFix {
    fn load(files: Option<&std::path::Path>) -> Self {
        let tune = files
            .and_then(|d| std::fs::read_to_string(d.join("grip.txt")).ok())
            .map(|t| {
                let n: Vec<f32> = t.split_whitespace().filter_map(|w| w.parse().ok()).collect();
                let at = |i: usize| n.get(i).copied().unwrap_or(0.0);
                Pose {
                    orientation: Quat::from_rotation_x(at(0).to_radians()),
                    position: Vec3::new(0.0, at(1), -at(2)),
                }
            })
            .unwrap_or_default();
        let s = alvr_server_core::settings();
        let deg = std::f32::consts::PI / 180.0;
        let server = match s.headset.controllers.as_option() {
            Some(c) => {
                let (t, r) = (c.left_controller_position_offset, c.left_controller_rotation_offset);
                let left = Pose {
                    orientation: Quat::from_euler(EulerRot::XYZ, r[0] * deg, r[1] * deg, r[2] * deg),
                    position: Vec3::new(t[0], t[1], t[2]),
                };
                let right = Pose {
                    orientation: Quat::from_euler(EulerRot::XYZ, r[0] * deg, -r[1] * deg, -r[2] * deg),
                    position: Vec3::new(-t[0], t[1], t[2]),
                };
                [left.inverse(), right.inverse()]
            }
            None => [Pose::default(); 2],
        };
        // The ALVR client's per-headset correction of Meta's grip pose (from its
        // get_controller_offset): undone so apps get the grip pose Meta's runtime gives them.
        let quest1 = alvr_server_core::client_list()
            .iter()
            .any(|(_, c)| c.display_name == "Quest 1" && matches!(c.connection_state, alvr_common::ConnectionState::Streaming));
        let (x, pitch) = if quest1 { (0.013, 20.0) } else { (0.005, 15.0) };
        let quest = |x: f32| Pose { orientation: Quat::from_rotation_x(-pitch * deg), position: Vec3::new(x, -0.005, 0.0) }.inverse();
        Self { server, client: [quest(-x), quest(x)], tune }
    }

    /// The grip pose an app gets: Meta's (ALVR's corrections undone), or for an app that
    /// drives SteamVR, ALVR's own (plus any tuning).
    fn grip(&self, hand: usize, alvr: Pose, steamvr: bool) -> Pose {
        if steamvr {
            alvr * self.tune
        } else {
            alvr * self.server[hand] * self.client[hand]
        }
    }
}

pub struct Xr {
    rx: mpsc::Receiver<Event>,
    headset: Arc<Mutex<Headset>>,
    clients: Vec<Client>,
    egl: Option<EglFns>,
    /// Images no frame uses, per app, to release once the GPU has finished drawing with them.
    retiring: Vec<(glow::Fence, Vec<(u32, Vec<(u32, u32)>)>)>,
    seq: u64,
    grip: GripFix,
    grip_loaded: Instant,
    /// AstraVR's external files folder (for `grip.txt`).
    files: Option<std::path::PathBuf>,
}

impl Xr {
    pub fn new(app: &AndroidApp, egl: &crate::egl::Egl) -> Self {
        let (tx, rx) = mpsc::channel();
        let headset = Arc::new(Mutex::new(Headset::default()));
        match broker_class(app) {
            Ok((vm, class)) => {
                let h = Arc::clone(&headset);
                thread::Builder::new()
                    .name("xr-accept".into())
                    .spawn(move || accept_loop(vm, class, tx, h))
                    .ok();
            }
            Err(e) => log::warn!("OpenXR apps unavailable: {e}"),
        }
        Self {
            rx,
            headset,
            clients: Vec::new(),
            egl: EglFns::load(egl),
            retiring: Vec::new(),
            seq: 0,
            grip: GripFix::load(app.external_data_path().as_deref()),
            grip_loaded: Instant::now(),
            files: app.external_data_path(),
        }
    }

    pub fn set_headset(&self, h: Headset) {
        *self.headset.lock().unwrap() = h;
    }

    /// The app whose frames are shown: the newest running one.
    fn front(&self) -> Option<&Client> {
        self.clients.iter().rev().find(|c| c.running)
    }

    /// An app is in front and has drawn something.
    pub fn showing(&self) -> bool {
        self.front().is_some_and(|c| c.shown.is_some())
    }

    /// An app is running a session (it may not have drawn anything yet).
    pub fn active(&self) -> bool {
        self.front().is_some()
    }

    pub fn front_package(&self) -> Option<&str> {
        self.front().map(|c| c.package.as_str())
    }

    /// Tells every app about the coming headset frame. `focused`: the app in front gets
    /// input (AstraVR's launcher is not open over it).
    pub fn tick(&mut self, head: &DeviceMotion, hands: &[Option<DeviceMotion>; 2], buttons: &HashMap<u64, f32>, focused: bool, period: Duration) {
        if self.clients.is_empty() {
            return;
        }
        if self.grip_loaded.elapsed() > Duration::from_secs(1) {
            let tune = self.grip.tune;
            self.grip = GripFix::load(self.files.as_deref());
            if (self.grip.tune.orientation, self.grip.tune.position) != (tune.orientation, tune.position) {
                log::info!("grip.txt: SteamVR controller pose tuned by {:?}", self.grip.tune);
            }
            self.grip_loaded = Instant::now();
        }
        self.seq += 1;
        let front = self.front().map(|c| c.id);
        let period_ns = period.as_nanos() as i64;
        let mut t = proto::Tick {
            kind: proto::kind::TICK,
            state: 0,
            seq: self.seq,
            // The app renders for the frame after the one being composed now.
            display_time: now_ns() + 2 * period_ns,
            period_ns,
            // The poses are the ones the frame being composed now is drawn with; asked about
            // a later time (as the app does, for `display_time`), the runtime moves them on.
            pose_time: now_ns(),
            head: wire(&head.pose),
            head_velocity: velocity(head, head.pose.position),
            hands: [0, 1].map(|h| hand_state(h, hands[h], buttons, &self.grip, false)),
        };
        let steamvr_hands = [0, 1].map(|h| hand_state(h, hands[h], buttons, &self.grip, true));
        let meta_hands = t.hands;
        for c in &self.clients {
            t.hands = if c.steamvr { steamvr_hands } else { meta_hands };
            t.state = if Some(c.id) == front {
                proto::state::VISIBLE | if focused { proto::state::FOCUSED } else { 0 }
            } else {
                0
            };
            proto::send(c.socket.as_raw_fd(), t.as_bytes(), &[], true).ok();
        }
    }

    /// Takes in what the apps sent. Call on the render thread, with AstraVR's GL context
    /// current, before drawing.
    pub fn poll(&mut self, gl: &glow::Context) -> Vec<Notice> {
        let mut notices = Vec::new();
        // Images the GPU is done with go back to their apps.
        let mut i = 0;
        while i < self.retiring.len() {
            let done = unsafe { gl.client_wait_sync(self.retiring[i].0, 0, 0) };
            if done == glow::ALREADY_SIGNALED || done == glow::CONDITION_SATISFIED {
                let (fence, retired) = self.retiring.swap_remove(i);
                unsafe { gl.delete_sync(fence) };
                for (id, images) in retired {
                    if let Some(c) = self.clients.iter().find(|c| c.id == id) {
                        c.release(&images);
                    }
                }
            } else {
                i += 1;
            }
        }
        while let Ok(e) = self.rx.try_recv() {
            match e {
                Event::Connected { id, socket, package, name } => {
                    log::info!("OpenXR app connected: {name} ({package})");
                    notices.push(Notice::Connected { package: package.clone(), name: name.clone() });
                    let steamvr = name.contains("DroidDeck") || package.starts_with("com.droiddeck");
                    if steamvr {
                        log::info!("{name} drives SteamVR: it gets ALVR's SteamVR controller pose");
                    }
                    self.clients.push(Client {
                        id,
                        steamvr,
                        socket,
                        package,
                        name,
                        running: false,
                        swapchains: HashMap::new(),
                        shown: None,
                        next: None,
                        refs: HashMap::new(),
                        frames: 0,
                    });
                }
                Event::Swapchain { id, sc, buffers } => {
                    let Some(c) = self.clients.iter_mut().find(|c| c.id == id) else { continue };
                    match import(gl, self.egl.as_ref(), buffers) {
                        Ok(images) => {
                            log::info!("{}: swapchain {} ({}x{}, {} images)", c.name, sc.id, sc.width, sc.height, images.len());
                            if let Some(old) = c.swapchains.insert(
                                sc.id,
                                Swapchain {
                                    size: (sc.width, sc.height),
                                    srgb: sc.stored_srgb != 0,
                                    images,
                                    top_down: sc.flags & proto::swapchain::SURFACE != 0,
                                },
                            ) {
                                destroy(gl, self.egl.as_ref(), old);
                            }
                        }
                        Err(e) => log::warn!("{}: swapchain {}: {e}", c.name, sc.id),
                    }
                }
                Event::SwapchainDestroy { id, sc } => {
                    let Some(c) = self.clients.iter_mut().find(|c| c.id == id) else { continue };
                    // Frames that still use it go too.
                    let uses = |f: &proto::Frame| Client::images(f).any(|(s, _)| s == sc);
                    if c.shown.as_deref().is_some_and(uses) {
                        let f = c.shown.take().unwrap();
                        let free = c.unhold(&f);
                        c.release(&free);
                    }
                    if c.next.as_ref().is_some_and(|(f, _)| uses(f)) {
                        let (f, _) = c.next.take().unwrap();
                        let free = c.unhold(&f);
                        c.release(&free);
                    }
                    if let Some(s) = c.swapchains.remove(&sc) {
                        destroy(gl, self.egl.as_ref(), s);
                    }
                }
                Event::Session { id, running } => {
                    if let Some(c) = self.clients.iter_mut().find(|c| c.id == id) {
                        log::info!("{}: session {}", c.name, if running { "running" } else { "stopped" });
                        c.running = running;
                        if !running {
                            if let Some(f) = c.shown.take() {
                                let free = c.unhold(&f);
                                c.release(&free);
                            }
                        }
                    }
                }
                Event::Frame { id, frame, fences } => {
                    let Some(c) = self.clients.iter_mut().find(|c| c.id == id) else { continue };
                    if !valid(c, &frame, fences.len()) {
                        log::warn!("{}: dropped a malformed frame", c.name);
                        continue;
                    }
                    c.hold(&frame);
                    // A newer frame supersedes one still waiting: that one was never drawn.
                    if let Some((old, _)) = c.next.replace((frame, fences)) {
                        let free = c.unhold(&old);
                        c.release(&free);
                    }
                }
                Event::SwapchainImage { id, sc, image, buffer } => {
                    let Some(c) = self.clients.iter_mut().find(|c| c.id == id) else { continue };
                    let Some(chain) = c.swapchains.get_mut(&sc) else { continue };
                    // Images come in order; anything else is a confused app, ignored.
                    if image as usize != chain.images.len() {
                        log::warn!("{}: surface swapchain {sc}: image {image} out of order", c.name);
                        continue;
                    }
                    match import(gl, self.egl.as_ref(), vec![buffer]) {
                        Ok(mut v) => {
                            chain.images.append(&mut v);
                            if image == 0 {
                                log::info!("{}: surface swapchain {sc} drew its first frame", c.name);
                            }
                        }
                        Err(e) => log::warn!("{}: surface swapchain {sc}: {e}", c.name),
                    }
                }
                Event::Haptic { id, h } => {
                    if self.front().is_some_and(|c| c.id == id) && h.hand < 2 {
                        notices.push(Notice::Haptic {
                            hand: h.hand as usize,
                            amplitude: h.amplitude,
                            frequency: h.frequency,
                            duration: Duration::from_nanos(h.duration_ns.max(0) as u64),
                        });
                    }
                }
                Event::Closed { id } => {
                    let Some(i) = self.clients.iter().position(|c| c.id == id) else { continue };
                    let c = self.clients.remove(i);
                    log::info!("OpenXR app disconnected: {} ({} frames)", c.name, c.frames);
                    notices.push(Notice::Closed { package: c.package.clone() });
                    // Its images may still be read by drawing in flight: GL keeps deleted
                    // textures alive until then.
                    for (_, s) in c.swapchains {
                        destroy(gl, self.egl.as_ref(), s);
                    }
                }
            }
        }
        // A waiting frame is shown once the app's GPU has finished it.
        let mut retired: Vec<(u32, Vec<(u32, u32)>)> = Vec::new();
        for c in &mut self.clients {
            let ready = c.next.as_ref().is_some_and(|(_, fences)| fences.iter().all(signaled));
            if !ready {
                continue;
            }
            let (frame, _) = c.next.take().unwrap();
            c.frames += 1;
            if c.frames == 1 {
                log::info!("{}: first frame", c.name);
            }
            if let Some(old) = c.shown.replace(frame) {
                let free = c.unhold(&old);
                if !free.is_empty() {
                    retired.push((c.id, free));
                }
            }
        }
        if !retired.is_empty() {
            // Everything drawn so far, including the last use of these images, is before
            // this fence.
            if let Ok(fence) = unsafe { gl.fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0) } {
                self.retiring.push((fence, retired));
            } else {
                unsafe { gl.finish() };
                for (id, images) in retired {
                    if let Some(c) = self.clients.iter().find(|c| c.id == id) {
                        c.release(&images);
                    }
                }
            }
        }
        notices
    }

    /// With no headset there is nothing to show: frames go straight back.
    pub fn discard(&mut self) {
        for c in &mut self.clients {
            for f in [c.shown.take(), c.next.take().map(|(f, _)| f)].into_iter().flatten() {
                let free = c.unhold(&f);
                c.release(&free);
            }
        }
    }

    /// The front app's layers, for a frame shown with the head at `head`.
    pub fn layers(&self, head: &Pose) -> Vec<Layer> {
        let Some(c) = self.front() else { return Vec::new() };
        let Some(f) = c.shown.as_deref() else { return Vec::new() };
        let mut out = Vec::new();
        for l in &f.layers[..(f.layer_count as usize).min(proto::MAX_LAYERS)] {
            let blend = if l.flags & proto::layer::ALPHA == 0 {
                Blend::Opaque
            } else if l.flags & proto::layer::UNPREMULTIPLIED != 0 {
                Blend::Straight
            } else {
                Blend::Premultiplied
            };
            let sample = |img: &proto::LayerImage| -> Option<(glow::Texture, [f32; 4], bool)> {
                let sc = c.swapchains.get(&img.swapchain)?;
                let texture = sc.images.get(img.image as usize)?.texture;
                let (w, h) = (sc.size.0 as f32, sc.size.1 as f32);
                let r = img.rect;
                let (x, y, rw, rh) = (r[0] as f32 / w, r[1] as f32 / h, r[2] as f32 / w, r[3] as f32 / h);
                // The layer's bottom edge samples the rect's bottom row: for top-first rows,
                // that is the far end of the rect.
                let uv = if sc.top_down { [x, y + rh, rw, -rh] } else { [x, y, rw, rh] };
                Some((texture, uv, sc.srgb))
            };
            match l.kind {
                proto::layer::PROJECTION => {
                    for eye in 0..2 {
                        let Some((texture, uv, srgb)) = sample(&l.images[eye]) else { continue };
                        let f = l.fovs[eye];
                        let (tl, tr, tu, td) = (f.left.tan(), f.right.tan(), f.up.tan(), f.down.tan());
                        let d = VIEW_DISTANCE;
                        let model = crate::math::pose_matrix(&unwire(&l.poses[eye]))
                            * Mat4::from_translation(Vec3::new(tl * d, td * d, -d))
                            * Mat4::from_scale(Vec3::new((tr - tl) * d, (tu - td) * d, 1.0));
                        out.push(Layer { texture, uv, model, eyes: 1 << eye, blend, srgb });
                    }
                }
                proto::layer::QUAD => {
                    let Some((texture, uv, srgb)) = sample(&l.images[0]) else { continue };
                    let mut pose = unwire(&l.poses[0]);
                    if l.flags & proto::layer::HEAD_LOCKED != 0 {
                        pose = *head * pose;
                    }
                    let model = crate::math::pose_matrix(&pose)
                        * Mat4::from_translation(Vec3::new(-l.size[0] / 2.0, -l.size[1] / 2.0, 0.0))
                        * Mat4::from_scale(Vec3::new(l.size[0], l.size[1], 1.0));
                    let eyes = match l.eye {
                        1 => 1,
                        2 => 2,
                        _ => 3,
                    };
                    out.push(Layer { texture, uv, model, eyes, blend, srgb });
                }
                _ => {}
            }
        }
        out
    }
}

/// A frame refers only to images that exist, with fence indices in range.
fn valid(c: &Client, f: &proto::Frame, fences: usize) -> bool {
    if f.layer_count as usize > proto::MAX_LAYERS {
        return false;
    }
    f.layers[..f.layer_count as usize].iter().all(|l| {
        let n = if l.kind == proto::layer::PROJECTION { 2 } else { 1 };
        l.images[..n].iter().all(|i| {
            c.swapchains.get(&i.swapchain).is_some_and(|s| (i.image as usize) < s.images.len())
                && (i.fence < 0 || (i.fence as usize) < fences)
                && i.rect[2] > 0
                && i.rect[3] > 0
        })
    })
}

fn signaled(fd: &OwnedFd) -> bool {
    let mut p = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    unsafe { libc::poll(&mut p, 1, 0) == 1 }
}

fn import(gl: &glow::Context, egl: Option<&EglFns>, buffers: Vec<Ahb>) -> Result<Vec<Image>, String> {
    let f = egl.ok_or("no EGLImage support")?;
    let mut out = Vec::new();
    for b in buffers {
        let attribs = [EGL_IMAGE_PRESERVED_KHR, 1, EGL_NONE];
        let egl_image = unsafe {
            let cb = (f.get_client_buffer)(b.0 as *const c_void);
            (f.create_image)(f.display, std::ptr::null_mut(), EGL_NATIVE_BUFFER_ANDROID, cb, attribs.as_ptr())
        };
        if egl_image.is_null() {
            for i in out {
                destroy_image(gl, f, i);
            }
            return Err("eglCreateImageKHR failed".into());
        }
        let texture = unsafe {
            let t = gl.create_texture().map_err(|e| e.to_string())?;
            gl.bind_texture(glow::TEXTURE_2D, Some(t));
            (f.target_texture)(glow::TEXTURE_2D, egl_image);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            gl.bind_texture(glow::TEXTURE_2D, None);
            t
        };
        out.push(Image { _buffer: b, egl_image, texture });
    }
    Ok(out)
}

fn destroy_image(gl: &glow::Context, f: &EglFns, i: Image) {
    unsafe {
        gl.delete_texture(i.texture);
        (f.destroy_image)(f.display, i.egl_image);
    }
}

fn destroy(gl: &glow::Context, egl: Option<&EglFns>, s: Swapchain) {
    if let Some(f) = egl {
        for i in s.images {
            destroy_image(gl, f, i);
        }
    }
}

fn now_ns() -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as i64 * 1_000_000_000 + ts.tv_nsec as i64
}

fn wire(p: &Pose) -> proto::Pose {
    let q = p.orientation;
    proto::Pose { orientation: [q.x, q.y, q.z, q.w], position: p.position.to_array() }
}

/// The velocity of the point `at` (in tracking space) carried along with a tracked device.
/// ALVR keeps angular velocity in the device's own frame; apps want it about the tracking
/// space's axes. Linear velocity is ALVR's point's, plus the turn's sweep out to `at`.
fn velocity(m: &DeviceMotion, at: Vec3) -> proto::Velocity {
    let w = m.pose.orientation * m.angular_velocity;
    let v = m.linear_velocity + w.cross(at - m.pose.position);
    proto::Velocity { linear: v.to_array(), angular: w.to_array() }
}

fn unwire(p: &proto::Pose) -> Pose {
    let [x, y, z, w] = p.orientation;
    Pose { orientation: Quat::from_xyzw(x, y, z, w).normalize(), position: Vec3::from_array(p.position) }
}

fn hand_state(h: usize, motion: Option<DeviceMotion>, buttons: &HashMap<u64, f32>, fix: &GripFix, steamvr: bool) -> proto::Hand {
    use alvr_common::*;
    use proto::button as b;
    let get = |id: u64| buttons.get(&id).copied().unwrap_or(0.0);
    let ids = if h == 0 {
        [
            (*LEFT_X_CLICK_ID, b::PRIMARY),
            (*LEFT_Y_CLICK_ID, b::SECONDARY),
            (*LEFT_X_TOUCH_ID, b::PRIMARY_TOUCH),
            (*LEFT_Y_TOUCH_ID, b::SECONDARY_TOUCH),
            (*LEFT_MENU_CLICK_ID, b::MENU),
            (*LEFT_THUMBSTICK_CLICK_ID, b::STICK),
            (*LEFT_THUMBSTICK_TOUCH_ID, b::STICK_TOUCH),
            (*LEFT_TRIGGER_TOUCH_ID, b::TRIGGER_TOUCH),
            (*LEFT_THUMBREST_TOUCH_ID, b::THUMBREST_TOUCH),
        ]
    } else {
        [
            (*RIGHT_A_CLICK_ID, b::PRIMARY),
            (*RIGHT_B_CLICK_ID, b::SECONDARY),
            (*RIGHT_A_TOUCH_ID, b::PRIMARY_TOUCH),
            (*RIGHT_B_TOUCH_ID, b::SECONDARY_TOUCH),
            (*RIGHT_SYSTEM_CLICK_ID, b::SYSTEM),
            (*RIGHT_THUMBSTICK_CLICK_ID, b::STICK),
            (*RIGHT_THUMBSTICK_TOUCH_ID, b::STICK_TOUCH),
            (*RIGHT_TRIGGER_TOUCH_ID, b::TRIGGER_TOUCH),
            (*RIGHT_THUMBREST_TOUCH_ID, b::THUMBREST_TOUCH),
        ]
    };
    let (trig, sq, sx, sy) = if h == 0 {
        (*LEFT_TRIGGER_VALUE_ID, *LEFT_SQUEEZE_VALUE_ID, *LEFT_THUMBSTICK_X_ID, *LEFT_THUMBSTICK_Y_ID)
    } else {
        (*RIGHT_TRIGGER_VALUE_ID, *RIGHT_SQUEEZE_VALUE_ID, *RIGHT_THUMBSTICK_X_ID, *RIGHT_THUMBSTICK_Y_ID)
    };
    let mut buttons_mask = 0;
    for (id, bit) in ids {
        if get(id) > 0.5 {
            buttons_mask |= bit;
        }
    }
    let (flags, grip, aim, grip_velocity, aim_velocity) = match motion {
        Some(m) => {
            let p = m.pose;
            // AstraVR's own pointer ray starts at the controller's tip along the reported
            // pose; apps get the same ray as their aim pose.
            let aim = Pose { orientation: p.orientation, position: p.position + p.orientation * crate::models::controller_layout(0.0).tip };
            let grip = fix.grip(h, p, steamvr);
            (proto::hand::ACTIVE, wire(&grip), wire(&aim), velocity(&m, grip.position), velocity(&m, aim.position))
        }
        None => (0, proto::Pose::IDENTITY, proto::Pose::IDENTITY, Default::default(), Default::default()),
    };
    proto::Hand {
        flags,
        buttons: buttons_mask,
        trigger: get(trig),
        squeeze: get(sq),
        stick: [get(sx), get(sy)],
        grip,
        aim,
        grip_velocity,
        aim_velocity,
    }
}

// ---------------------------------------------------------------- connections

fn broker_class(app: &AndroidApp) -> jni::errors::Result<(JavaVM, GlobalRef)> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) }?;
    let class = {
        let mut env = vm.attach_current_thread()?;
        let act = unsafe { JObject::from_raw(app.activity_as_ptr() as jni::sys::jobject) };
        env.with_local_frame(8, |env| -> jni::errors::Result<GlobalRef> {
            let loader = env.call_method(&act, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?.l()?;
            let name = env.new_string("dev.astravr.host.XrBroker")?;
            let cls = env.call_method(&loader, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;", &[(&name).into()])?.l()?;
            env.new_global_ref(cls)
        })?
    };
    Ok((vm, class))
}

fn accept_loop(vm: JavaVM, class: GlobalRef, tx: mpsc::Sender<Event>, headset: Arc<Mutex<Headset>>) {
    let Ok(mut env) = vm.attach_current_thread_permanently() else { return };
    let cls: &JClass = class.as_obj().into();
    if env.call_static_method(cls, "listen", "(Z)V", &[true.into()]).is_err() {
        env.exception_clear().ok();
        log::warn!("XrBroker.listen failed: OpenXR apps unavailable");
        return;
    }
    log::info!("OpenXR runtime ready for apps");
    let mut next_id = 1;
    loop {
        let r = env.with_local_frame(4, |env| -> jni::errors::Result<Option<String>> {
            let s = env.call_static_method(cls, "next", "(I)Ljava/lang/String;", &[1000.into()])?.l()?;
            if s.is_null() {
                return Ok(None);
            }
            Ok(Some(env.get_string(&JString::from(s))?.into()))
        });
        let line = match r {
            Ok(Some(l)) => l,
            Ok(None) => continue,
            Err(e) => {
                env.exception_clear().ok();
                log::warn!("XrBroker.next: {e}");
                thread::sleep(Duration::from_secs(1));
                continue;
            }
        };
        let mut parts = line.splitn(3, ' ');
        let (Some(Ok(fd)), Some(_uid), Some(package)) = (parts.next().map(str::parse::<i32>), parts.next(), parts.next()) else {
            log::warn!("XrBroker: bad connection record");
            continue;
        };
        let socket = unsafe { OwnedFd::from_raw_fd(fd) };
        let id = next_id;
        next_id += 1;
        let (tx, h, package) = (tx.clone(), Arc::clone(&headset), package.to_owned());
        thread::Builder::new()
            .name(format!("xr-app-{id}"))
            .spawn(move || serve(id, socket, package, tx, h))
            .ok();
    }
}

fn set_timeout(fd: i32, t: Option<Duration>) {
    let tv = t.map_or(libc::timeval { tv_sec: 0, tv_usec: 0 }, |t| libc::timeval {
        tv_sec: t.as_secs() as _,
        tv_usec: t.subsec_micros() as _,
    });
    unsafe {
        libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_RCVTIMEO, &tv as *const _ as *const c_void, std::mem::size_of::<libc::timeval>() as _);
    }
}

/// Reads one app's messages until it disconnects.
fn serve(id: u32, socket: OwnedFd, package: String, tx: mpsc::Sender<Event>, headset: Arc<Mutex<Headset>>) {
    let fd = socket.as_raw_fd();
    if !proto::is_seqpacket(fd) {
        log::warn!("{package}: connection is not a SOCK_SEQPACKET socket");
        return;
    }
    let mut buf = vec![0u8; proto::MAX_MESSAGE];
    set_timeout(fd, Some(Duration::from_secs(3)));
    let hello = match proto::recv(fd, &mut buf) {
        Ok((n, _)) if n > 0 => proto::Hello::read(&buf[..n]),
        _ => None,
    };
    let Some(hello) = hello else {
        log::warn!("{package}: no hello from the OpenXR runtime");
        return;
    };
    if hello.version != proto::VERSION {
        log::warn!("{package}: OpenXR runtime protocol {} (AstraVR speaks {})", hello.version, proto::VERSION);
        return;
    }
    let h = *headset.lock().unwrap();
    let fov = |f: &Fov| proto::Fov { left: f.left, right: f.right, up: f.up, down: f.down };
    let welcome = proto::Welcome {
        kind: proto::kind::WELCOME,
        version: proto::VERSION,
        eye_width: h.eye_size.0,
        eye_height: h.eye_size.1,
        refresh_hz: h.hz,
        _pad: 0,
        fov: [fov(&h.fovs[0]), fov(&h.fovs[1])],
        eyes: [wire(&h.eyes[0]), wire(&h.eyes[1])],
    };
    if proto::send_message(fd, &welcome, &[]).is_err() {
        return;
    }
    set_timeout(fd, None);
    let socket = Arc::new(socket);
    let name = match hello.name() {
        n if n.is_empty() => package.clone(),
        n => n,
    };
    if tx.send(Event::Connected { id, socket: Arc::clone(&socket), package: package.clone(), name }).is_err() {
        return;
    }
    'read: loop {
        let (n, fds) = match proto::recv(fd, &mut buf) {
            Ok((0, _)) => break,
            Ok(x) => x,
            Err(e) => {
                log::warn!("{package}: {e}");
                break;
            }
        };
        let bytes = &buf[..n];
        let event = match proto::kind_of(bytes) {
            Some(proto::kind::SWAPCHAIN) => {
                let Some(sc) = proto::Swapchain::read(bytes) else { break };
                let surface = sc.flags & proto::swapchain::SURFACE != 0;
                if (sc.images == 0 && !surface) || sc.images > 8 || sc.width == 0 || sc.height == 0 || sc.width > 8192 || sc.height > 8192 {
                    log::warn!("{package}: bad swapchain {}x{} x{}", sc.width, sc.height, sc.images);
                    break;
                }
                let mut buffers = Vec::new();
                for _ in 0..sc.images {
                    let mut b = std::ptr::null_mut();
                    let r = unsafe { ahb::AHardwareBuffer_recvHandleFromUnixSocket(fd, &mut b) };
                    if r != 0 || b.is_null() {
                        log::warn!("{package}: could not receive a swapchain image ({r})");
                        break 'read;
                    }
                    buffers.push(Ahb(b));
                }
                Event::Swapchain { id, sc, buffers }
            }
            Some(proto::kind::SWAPCHAIN_IMAGE) => {
                let Some(m) = proto::SwapchainImage::read(bytes) else { break };
                let mut b = std::ptr::null_mut();
                let r = unsafe { ahb::AHardwareBuffer_recvHandleFromUnixSocket(fd, &mut b) };
                if r != 0 || b.is_null() {
                    log::warn!("{package}: could not receive a surface image ({r})");
                    break;
                }
                Event::SwapchainImage { id, sc: m.swapchain, image: m.image, buffer: Ahb(b) }
            }
            Some(proto::kind::SWAPCHAIN_DESTROY) => {
                let Some(m) = proto::SwapchainDestroy::read(bytes) else { break };
                Event::SwapchainDestroy { id, sc: m.id }
            }
            Some(proto::kind::SESSION) => {
                let Some(m) = proto::Session::read(bytes) else { break };
                Event::Session { id, running: m.running != 0 }
            }
            Some(proto::kind::FRAME) => {
                let Some(m) = proto::Frame::read(bytes) else { break };
                Event::Frame { id, frame: Box::new(m), fences: fds }
            }
            Some(proto::kind::HAPTIC) => {
                let Some(m) = proto::Haptic::read(bytes) else { break };
                Event::Haptic { id, h: m }
            }
            other => {
                log::warn!("{package}: unknown message {other:?}");
                break;
            }
        };
        if tx.send(event).is_err() {
            return;
        }
    }
    tx.send(Event::Closed { id }).ok();
}
