//! astra_probe: a headless fake headset for testing the AstraVR host.
//!
//! It runs ALVR's real client core (the same protocol code as the Quest app), sends head
//! tracking at the headset's refresh rate, and checks what comes back:
//!   * did the stream start, and with what resolution/codec
//!   * how many video frames arrived, and at what rate
//!   * whether each frame's timestamp is one this client actually sent (pose matching)
//! It also writes the raw elementary stream so frames can be decoded with ffmpeg.
//!
//! usage: astra_probe [seconds=20] [out.h264]

use alvr_client_core::{ClientCapabilities, ClientCoreContext, ClientCoreEvent};
use alvr_common::{
    glam::{Quat, UVec2, Vec3},
    DeviceMotion, Fov, Pose, ViewParams, HEAD_ID,
};
use alvr_packets::FaceData;
use std::{
    collections::HashSet,
    fs::File,
    io::Write,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Default)]
struct Stats {
    frames: u64,
    bytes: u64,
    matched: u64,
    first_frame: Option<Instant>,
    last_frame: Option<Instant>,
    sent: HashSet<Duration>,
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let args: Vec<String> = std::env::args().collect();
    let seconds: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(20);
    let out_path = args.get(2).cloned().unwrap_or_else(|| "probe.h264".into());

    // Quest 1-like capabilities: 1440x1600 per eye, 72 Hz, no foveation.
    let caps = ClientCapabilities {
        default_view_resolution: UVec2::new(1440, 1600),
        refresh_rates: vec![72.0],
        foveated_encoding: false,
        encoder_high_profile: true,
        encoder_10_bits: false,
        encoder_av1: false,
        prefer_10bit: false,
        prefer_full_range: false,
        preferred_encoding_gamma: 1.0,
        prefer_hdr: false,
    };
    let ctx = Arc::new(ClientCoreContext::new(caps));
    let stats = Arc::new(Mutex::new(Stats::default()));
    let file = Arc::new(Mutex::new(File::create(&out_path).expect("create output")));

    ctx.resume();
    println!("probe: waiting for an AstraVR host to connect (listening like a headset)...");

    let streaming = Arc::new(AtomicBool::new(false));
    let start = Instant::now();
    let mut tracking: Option<thread::JoinHandle<()>> = None;
    let mut stream_started_at = None;
    let mut have_decoder = false;

    while start.elapsed() < Duration::from_secs(seconds) || stream_started_at.is_none() {
        while let Some(event) = ctx.poll_event() {
            match event {
                ClientCoreEvent::UpdateHudMessage(m) => {
                    if !m.trim().is_empty() {
                        println!("probe hud: {}", m.lines().next().unwrap_or(""));
                    }
                }
                ClientCoreEvent::StreamingStarted(cfg) => {
                    let n = &cfg.negotiated_config;
                    println!(
                        "probe: STREAMING STARTED view {}x{} @ {} Hz",
                        n.view_resolution.x, n.view_resolution.y, n.refresh_rate_hint
                    );
                    stream_started_at = Some(Instant::now());
                    streaming.store(true, Ordering::SeqCst);
                    let (c, st, s) = (Arc::clone(&ctx), Arc::clone(&streaming), Arc::clone(&stats));
                    let fps = n.refresh_rate_hint;
                    tracking = Some(thread::spawn(move || tracking_thread(c, st, s, fps)));
                }
                ClientCoreEvent::DecoderConfig { codec, config_nal } => {
                    if have_decoder {
                        continue; // later configs are repeats until reconnection
                    }
                    have_decoder = true;
                    println!("probe: decoder config {codec:?}, {} bytes", config_nal.len());
                    file.lock().unwrap().write_all(&config_nal).ok();
                    // Like the Quest client: the decoder (and its input callback) only exists
                    // after the config arrives. Until then the client core rejects frames and
                    // keeps asking for an IDR, which is what makes the server send the config.
                    install_decoder_callback(&ctx, &stats, &file);
                }
                ClientCoreEvent::StreamingStopped => {
                    println!("probe: streaming stopped");
                    streaming.store(false, Ordering::SeqCst);
                }
                _ => {}
            }
        }
        if stream_started_at.is_none() && start.elapsed() > Duration::from_secs(seconds * 3) {
            println!("probe: FAIL no host connected");
            std::process::exit(2);
        }
        if let Some(t) = stream_started_at {
            if t.elapsed() > Duration::from_secs(seconds) {
                break;
            }
        }
        thread::sleep(Duration::from_millis(5));
    }

    streaming.store(false, Ordering::SeqCst);
    if let Some(t) = tracking {
        t.join().ok();
    }
    let s = stats.lock().unwrap();
    let span = match (s.first_frame, s.last_frame) {
        (Some(a), Some(b)) => (b - a).as_secs_f32().max(0.001),
        _ => 0.0,
    };
    println!("---- probe summary ----");
    println!("frames received : {}", s.frames);
    if s.frames > 1 {
        println!("frame rate      : {:.1} fps", s.frames as f32 / span);
        println!("bitrate         : {:.1} Mbps", s.bytes as f32 * 8.0 / span / 1e6);
    }
    println!(
        "pose-matched    : {} of {} ({:.0}%)",
        s.matched,
        s.frames,
        100.0 * s.matched as f32 / s.frames.max(1) as f32
    );
    println!("raw stream      : {out_path}");
    std::process::exit(if s.frames > 0 && s.matched * 10 >= s.frames * 9 { 0 } else { 1 });
}

fn install_decoder_callback(ctx: &Arc<ClientCoreContext>, stats: &Arc<Mutex<Stats>>, file: &Arc<Mutex<File>>) {
        let (stats, file, ctx2) = (Arc::clone(stats), Arc::clone(file), Arc::downgrade(ctx));
        ctx.set_decoder_input_callback(Box::new(move |ts, nal| {
            let mut s = stats.lock().unwrap();
            let now = Instant::now();
            s.first_frame.get_or_insert(now);
            s.last_frame = Some(now);
            s.frames += 1;
            s.bytes += nal.len() as u64;
            if s.sent.contains(&ts) {
                s.matched += 1;
            }
            file.lock().unwrap().write_all(nal).ok();
            if let Some(c) = ctx2.upgrade() {
                c.report_frame_decoded(ts);
                c.report_compositor_start(ts);
                c.report_submit(ts, Duration::ZERO);
            }
            true
        }));
    }

fn tracking_thread(ctx: Arc<ClientCoreContext>, streaming: Arc<AtomicBool>, stats: Arc<Mutex<Stats>>, fps: f32) {
    let origin = Instant::now();
    // Quest 1-ish symmetric-ish FOV and 64 mm IPD.
    let fov = Fov { left: -0.87, right: 0.79, up: 0.87, down: -0.94 };
    let views = [
        ViewParams { pose: Pose { orientation: Quat::IDENTITY, position: Vec3::new(-0.032, 0.0, 0.0) }, fov },
        ViewParams {
            pose: Pose { orientation: Quat::IDENTITY, position: Vec3::new(0.032, 0.0, 0.0) },
            fov: Fov { left: -fov.right, right: -fov.left, ..fov },
        },
    ];
    ctx.send_view_params(views);
    let mut deadline = Instant::now();
    while streaming.load(Ordering::SeqCst) {
        let t = origin.elapsed();
        // Look around slowly: a full turn every 40 s, gentle nod.
        let yaw = t.as_secs_f32() * std::f32::consts::TAU / 40.0;
        let pitch = (t.as_secs_f32() * 0.5).sin() * 0.15 + 0.1;
        let pose = Pose {
            orientation: Quat::from_rotation_y(yaw) * Quat::from_rotation_x(pitch),
            position: Vec3::new(0.0, 1.6, 0.0),
        };
        stats.lock().unwrap().sent.insert(t);
        ctx.send_tracking(
            t,
            vec![(*HEAD_ID, DeviceMotion { pose, linear_velocity: Vec3::ZERO, angular_velocity: Vec3::ZERO })],
            [None, None],
            FaceData { eye_gazes: [None, None], fb_face_expression: None, htc_eye_expression: None, htc_lip_expression: None },
        );
        deadline += Duration::from_secs_f32(1.0 / fps);
        precise_sleep_until(deadline);
    }
}

/// Windows' sleep granularity is ~15.6 ms, too coarse for 72 Hz (13.9 ms): sleep most of
/// the way, then spin.
fn precise_sleep_until(deadline: Instant) {
    let now = Instant::now();
    if deadline > now + Duration::from_millis(17) {
        thread::sleep(deadline - now - Duration::from_millis(16));
    }
    while Instant::now() < deadline {
        thread::yield_now();
    }
}
