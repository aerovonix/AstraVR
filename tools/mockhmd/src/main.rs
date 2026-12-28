//! A headset with no hardware: an ALVR client that AstraVR streams to, for testing in the
//! Android emulator.
//!
//! usage: astravr_mockhmd [seconds]
//!   (env ALVR_CLIENT_CONFIG: where the client keeps its hostname; set it to a scratch file)
//!
//! The emulator's AstraVR connects out to it at 10.0.2.2 (the host): put
//! "<hostname> 10.0.2.2" in AstraVR's clients.txt, where <hostname> is printed at start.
//!
//! Motion is scripted so composition can be checked:
//! - The head sits at 1.6 m and turns slowly left and right (±25°, 8 s period).
//! - Both controllers hang in front, tracked; the right trigger is pulled for one second
//!   every six.
//! - The left menu button is held for one second every 20 s, from 10 s in (long enough to
//!   open AstraVR's launcher over an OpenXR app, if one is in front).
//!
//! It counts video packets and haptic pulses, and prints a summary every 5 s.

use alvr_client_core::{ClientCapabilities, ClientCoreContext, ClientCoreEvent};
use alvr_common::{
    glam::{Quat, UVec2, Vec3},
    DeviceMotion, Fov, Pose, ViewParams, HAND_LEFT_ID, HAND_RIGHT_ID, HEAD_ID,
};
use alvr_packets::{ButtonEntry, ButtonValue, FaceData};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

static VIDEO_PACKETS: AtomicU64 = AtomicU64::new(0);
static VIDEO_BYTES: AtomicU64 = AtomicU64::new(0);
static HAPTICS: AtomicU64 = AtomicU64::new(0);

/// A Quest 2-like eye: 64 mm IPD, slightly asymmetric field of view.
fn views() -> [ViewParams; 2] {
    let fov = |outer: f32, inner: f32| (outer, inner);
    let (lo, li) = fov(-0.87, 0.73);
    [
        ViewParams {
            pose: Pose { orientation: Quat::IDENTITY, position: Vec3::new(-0.032, 0.0, 0.0) },
            fov: Fov { left: lo, right: li, up: 0.84, down: -0.91 },
        },
        ViewParams {
            pose: Pose { orientation: Quat::IDENTITY, position: Vec3::new(0.032, 0.0, 0.0) },
            fov: Fov { left: -li, right: -lo, up: 0.84, down: -0.91 },
        },
    ]
}

fn still(pose: Pose) -> DeviceMotion {
    DeviceMotion { pose, linear_velocity: Vec3::ZERO, angular_velocity: Vec3::ZERO }
}

fn tracking(context: Arc<ClientCoreContext>, streaming: Arc<AtomicBool>, fps: f32) {
    let origin = Instant::now();
    context.send_view_params(views());
    let mut deadline = Instant::now();
    let mut trigger_was = false;
    let mut menu_was = false;
    while streaming.load(Ordering::Relaxed) {
        let t = origin.elapsed().as_secs_f32();
        let yaw = (t * std::f32::consts::TAU / 8.0).sin() * 25f32.to_radians();
        let head = Pose { orientation: Quat::from_rotation_y(yaw), position: Vec3::new(0.0, 1.6, 0.0) };
        let hand = |x: f32| Pose {
            orientation: Quat::from_rotation_x(-0.3),
            position: Vec3::new(x, 1.2, -0.35),
        };
        context.send_tracking(
            origin.elapsed(),
            vec![
                (*HEAD_ID, still(head)),
                (*HAND_LEFT_ID, still(hand(-0.2))),
                (*HAND_RIGHT_ID, still(hand(0.2))),
            ],
            [None, None],
            FaceData { eye_gazes: [None, None], fb_face_expression: None, htc_eye_expression: None, htc_lip_expression: None },
        );
        let trigger = t % 6.0 > 5.0;
        let menu = t > 10.0 && (t - 10.0) % 20.0 < 1.0;
        if trigger != trigger_was || menu != menu_was {
            if trigger != trigger_was {
                println!("[{t:5.1}s] right trigger {}", if trigger { "pulled" } else { "released" });
            }
            if menu != menu_was {
                println!("[{t:5.1}s] left menu {}", if menu { "held" } else { "released" });
            }
            context.send_buttons(vec![
                ButtonEntry { path_id: *alvr_common::RIGHT_TRIGGER_VALUE_ID, value: ButtonValue::Scalar(if trigger { 1.0 } else { 0.0 }) },
                ButtonEntry { path_id: *alvr_common::RIGHT_TRIGGER_TOUCH_ID, value: ButtonValue::Binary(trigger) },
                ButtonEntry { path_id: *alvr_common::LEFT_MENU_CLICK_ID, value: ButtonValue::Binary(menu) },
            ]);
            trigger_was = trigger;
            menu_was = menu;
        }
        // Like a real client: several tracking samples per display frame.
        deadline += Duration::from_secs_f32(1.0 / fps / 3.0);
        thread::sleep(deadline.saturating_duration_since(Instant::now()));
    }
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let seconds: u64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(120);

    let context = Arc::new(ClientCoreContext::new(ClientCapabilities {
        // Small, so the emulator's software encoder keeps up.
        default_view_resolution: UVec2::new(960, 1008),
        refresh_rates: vec![72.0],
        foveated_encoding: false,
        encoder_high_profile: false,
        encoder_10_bits: false,
        encoder_av1: false,
        prefer_10bit: false,
        prefer_full_range: false,
        preferred_encoding_gamma: 1.0,
        prefer_hdr: false,
    }));
    context.set_decoder_input_callback(Box::new(|_ts, nal| {
        VIDEO_PACKETS.fetch_add(1, Ordering::Relaxed);
        VIDEO_BYTES.fetch_add(nal.len() as u64, Ordering::Relaxed);
        true
    }));
    context.resume();

    let streaming = Arc::new(AtomicBool::new(false));
    let mut tracker: Option<thread::JoinHandle<()>> = None;
    let start = Instant::now();
    let mut last_report = Instant::now();
    let mut frame_ts = Duration::ZERO;
    let mut fps = 72.0;
    while start.elapsed() < Duration::from_secs(seconds) {
        while let Some(event) = context.poll_event() {
            match event {
                ClientCoreEvent::UpdateHudMessage(m) => {
                    println!("hud: {}", m.replace('\n', " | "));
                }
                ClientCoreEvent::StreamingStarted(config) => {
                    let c = &config.negotiated_config;
                    fps = c.refresh_rate_hint;
                    println!("streaming started: {}x{} per eye at {} Hz", c.view_resolution.x, c.view_resolution.y, fps);
                    streaming.store(true, Ordering::Relaxed);
                    let (ctx, st) = (Arc::clone(&context), Arc::clone(&streaming));
                    tracker = Some(thread::spawn(move || tracking(ctx, st, fps)));
                }
                ClientCoreEvent::StreamingStopped => {
                    println!("streaming stopped");
                    streaming.store(false, Ordering::Relaxed);
                    if let Some(t) = tracker.take() {
                        t.join().ok();
                    }
                }
                ClientCoreEvent::DecoderConfig { codec, config_nal } => {
                    println!("decoder config: {codec:?}, {} bytes", config_nal.len());
                }
                ClientCoreEvent::Haptics { device_id, duration, amplitude, .. } => {
                    HAPTICS.fetch_add(1, Ordering::Relaxed);
                    let hand = if device_id == *HAND_LEFT_ID { "left" } else if device_id == *HAND_RIGHT_ID { "right" } else { "?" };
                    println!("haptics: {hand}, {} ms at {amplitude:.2}", duration.as_millis());
                }
                ClientCoreEvent::RealTimeConfig(_) => {}
            }
        }
        // Pretend to compose and present each frame, as a headset's compositor would.
        if streaming.load(Ordering::Relaxed) {
            frame_ts += Duration::from_secs_f32(1.0 / fps);
            context.report_compositor_start(frame_ts);
            context.report_submit(frame_ts, Duration::ZERO);
        }
        if last_report.elapsed() > Duration::from_secs(5) {
            last_report = Instant::now();
            println!(
                "[{:5.1}s] video packets {} ({} KB), haptic pulses {}",
                start.elapsed().as_secs_f32(),
                VIDEO_PACKETS.load(Ordering::Relaxed),
                VIDEO_BYTES.load(Ordering::Relaxed) / 1024,
                HAPTICS.load(Ordering::Relaxed)
            );
        }
        thread::sleep(Duration::from_secs_f32(1.0 / fps));
    }
    streaming.store(false, Ordering::Relaxed);
    if let Some(t) = tracker.take() {
        t.join().ok();
    }
    context.pause();
    println!(
        "done: video packets {}, haptic pulses {}",
        VIDEO_PACKETS.load(Ordering::Relaxed),
        HAPTICS.load(Ordering::Relaxed)
    );
}
