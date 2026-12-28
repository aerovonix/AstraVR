//! AstraVR host: runs on the Android tablet and acts as an ALVR streamer.
//!
//! The stock ALVR client on the headset connects to it exactly as it would to
//! SteamVR on a PC. Frames are rendered with GLES straight into the hardware
//! encoder's input surface (MediaCodec), so nothing is copied through the CPU.

mod ambience;
mod android;
mod audio;
mod egl;
mod encoder;
mod gfx;
mod launcher;
mod math;
mod models;
mod net;
mod scene;
mod session;
mod typing;
mod ui;
mod windows;
mod xr;

use alvr_common::{glam::Vec3, Fov, Pose, HAND_LEFT_ID, HAND_RIGHT_ID, HEAD_ID};
use alvr_server_core::{ServerCoreContext, ServerCoreEvent};
use android_activity::{
    input::{InputEvent, MotionAction},
    AndroidApp, InputStatus, MainEvent, PollEvent, WindowManagerFlags,
};
use log::{error, info, warn};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

/// State shared between the ALVR event thread and the render thread.
#[derive(Default)]
pub struct Shared {
    pub connected: bool,
    pub views: Option<([Pose; 2], [Fov; 2])>,
    pub idr_requested: bool,
    pub buttons: std::collections::HashMap<u64, f32>,
    pub battery: Option<f32>,
    pub hand_battery: [Option<f32>; 2],
}

#[no_mangle]
fn android_main(app: AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("AstraVR")
            // alvr_events logs the whole session JSON on every change.
            .with_filter(android_logger::FilterBuilder::new().parse("info,alvr_events=warn").build()),
    );
    std::panic::set_hook(Box::new(|p| error!("PANIC: {p}")));

    // Android can bring the activity back in a process that already ran it (relaunched
    // while the old one was finishing). ALVR is set up once per process, so start clean.
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        warn!("AstraVR started a second time in the same process: restarting it fresh");
        android::restart(&app);
        return;
    }

    info!("AstraVR host starting");
    app.set_window_flags(WindowManagerFlags::KEEP_SCREEN_ON, WindowManagerFlags::empty());

    // Wi-Fi multicast lock: Android drops mDNS/broadcast packets without it, and that
    // is how the ALVR client announces itself.
    let _multicast = net::acquire_multicast_lock(&app);

    let data_dir = app
        .internal_data_path()
        .expect("no internal data path");
    session::prepare(&data_dir);

    let (core, events) = ServerCoreContext::new();
    let core = Arc::new(core);
    session::apply_defaults();
    let external = app.external_data_path();
    let prefs = session::load_prefs(external.as_deref());
    session::apply_prefs(&prefs);
    session::load_manual_clients(app.external_data_path().as_deref());
    session::load_overrides(app.external_data_path().as_deref());
    info!("ALVR session ready:\n{}", session::summary());
    core.start_connection();
    android::start_stream_service(&app);
    info!("Waiting for an ALVR client on the LAN (web API on port 8082)");

    let shared = Arc::new(Mutex::new(Shared::default()));
    let (tracking_tx, tracking_rx) = mpsc::channel::<Duration>();
    spawn_event_thread(events, Arc::clone(&shared), tracking_tx);

    let assets = app.asset_manager();
    let mut gfx: Option<gfx::Gfx> = None;
    let mut stream: Option<encoder::Stream> = None;
    let start = Instant::now();
    let mut preview_yaw = 0.0f32;
    let mut drag_x: Option<f32> = None;
    let mut quit = false;
    let window_changed = AtomicBool::new(false);
    let mut frames = 0u64;
    let mut last_report = Instant::now();
    let mut work_ms = [0f32; 4];
    let mut ui_ms = [0f32; 4]; // ui total, ui max, window update total, window update max
    let mut next_frame_at = Instant::now();
    let mut pending_ts: Option<Duration> = None;
    let mut diag = [0u32; 4]; // tracking samples, skipped (no views), skipped (no head pose), superseded
    let apps = android::load_apps_async(&app);
    let mut launcher: Option<launcher::Launcher> = None;
    let mut panel = ui::Panel::new(2.1, launcher::SIZE.x / launcher::SIZE.y);
    let mut panel_visible = true;
    let mut active_hand = 1usize;
    let mut input = ui::InputTracker::default();
    let mut needs_recenter = true;
    let mut status = launcher::Status::default();
    let mut battery_polled: Option<Instant> = None;
    let mut headsets_polled: Option<Instant> = None;
    // The window helper: when it went missing, and when Shizuku was last asked to start it.
    let mut helper_missing: Option<Instant> = None;
    let mut helper_asked: Option<Instant> = None;
    let mut was_panel_visible = false;
    let mut saved_settings = launcher::Settings::default();
    let mut settings_checked = Instant::now();
    let mut was_hovering = false;
    let mut last_head: Option<Pose> = None;
    // While the window bar is grabbed: distance along the laser, and the grab point in
    // panel space.
    let mut grab: Option<(f32, Vec3)> = None;
    let mut wins: Option<windows::Windows> = None;
    // OpenXR apps (through AstraVR's runtime), and the windows they were launched in.
    let mut xr: Option<xr::Xr> = None;
    let mut xr_windows = XrWindows::default();
    // The encoder is being replaced mid-session: keep the user's view as it was.
    let mut encoder_restart = false;
    // While an OpenXR app is in front, the left menu button pressed twice quickly brings
    // AstraVR up over it (or hands the view back): when it was last pressed.
    let mut last_menu: Option<Instant> = None;
    let mut tablet = TabletUi::default();
    let mut immersive_due = true;
    // Test hook ("shot" in open.txt): save the next left-eye frame as a PNG.
    let mut shot_due = false;
    let sound = {
        let read = |name: &std::ffi::CStr| -> Option<Vec<u8>> {
            let mut a = app.asset_manager().open(name)?;
            let mut v = Vec::new();
            std::io::Read::read_to_end(&mut a, &mut v).ok()?;
            Some(v)
        };
        // The menu theme, unless the user has put their own `menu_music.ogg` (Ogg Vorbis) in
        // the app's files folder; the wind plays under either.
        let own = external.as_deref().and_then(|d| std::fs::read(d.join("menu_music.ogg")).ok());
        if own.is_some() {
            info!("playing menu_music.ogg from the app's files folder");
        }
        // The blips are tuned to the built-in theme (D major pentatonic): only with it.
        let blips = if own.is_some() {
            Vec::new()
        } else {
            ambience::KINDS
                .iter()
                .flat_map(|k| ambience::NOTES.iter().map(move |n| format!("audio/blips/{k}_{n}.ogg")))
                .map(|p| std::ffi::CString::new(p).ok().and_then(|p| read(&p)))
                .collect()
        };
        let music = own.or_else(|| read(c"audio/menu_loop.ogg"));
        let loops: Vec<(Vec<u8>, f32)> = [(music, 0.55), (read(c"audio/wind_loop.ogg"), 0.25)]
            .into_iter()
            .filter_map(|(b, g)| b.map(|b| (b, g)))
            .collect();
        let clips = audio::Sfx::ALL.iter().map(|s| read(s.asset())).collect();
        match audio::start(loops, clips, blips) {
            Ok(a) => Some(a),
            Err(e) => {
                warn!("audio mixer: {e}");
                None
            }
        }
    };

    while !quit {
        let timeout = if stream.is_some() { Duration::ZERO } else { Duration::from_millis(14) };
        app.poll_events(Some(timeout), |event| {
            if let PollEvent::Main(main) = event {
                match main {
                    MainEvent::InitWindow { .. } | MainEvent::WindowResized { .. } => {
                        window_changed.store(true, Ordering::Relaxed);
                        immersive_due = true;
                    }
                    MainEvent::TerminateWindow { .. } => {
                        if let Some(g) = &mut gfx {
                            g.egl.drop_window();
                        }
                    }
                    MainEvent::GainedFocus => immersive_due = true,
                    MainEvent::Destroy => quit = true,
                    _ => {}
                }
            }
        });

        // Touch: a tap shows the launcher on the tablet (tap outside it to hide it again);
        // with it hidden, dragging turns the idle preview.
        if let Ok(mut iter) = app.input_events_iter() {
            let screen = gfx.as_ref().map(|g| g.screen).unwrap_or((0, 0));
            while iter.next(|ev| {
                if let InputEvent::MotionEvent(m) = ev {
                    let (x, y) = (m.pointer_at_index(0).x(), m.pointer_at_index(0).y());
                    match m.action() {
                        MotionAction::Down => {
                            if !tablet.touch_down(x, y, screen) {
                                drag_x = Some(x);
                            }
                        }
                        MotionAction::Move => {
                            tablet.touch_move(x, y);
                            if let Some(px) = drag_x {
                                preview_yaw += (x - px) * 0.004;
                                drag_x = Some(x);
                            }
                        }
                        MotionAction::Up | MotionAction::Cancel => {
                            tablet.touch_up();
                            drag_x = None;
                        }
                        _ => {}
                    }
                }
                InputStatus::Handled
            }) {}
        }
        tablet.expire();
        if immersive_due {
            immersive_due = false;
            android::immersive(&app);
        }

        // Lazily create GL once; it does not need a window (encoder surfaces work without one).
        if gfx.is_none() {
            match gfx::Gfx::new(&assets) {
                Ok(g) => gfx = Some(g),
                Err(e) => {
                    error!("GL init failed: {e:#}");
                    thread::sleep(Duration::from_secs(1));
                    continue;
                }
            }
        }
        let g = gfx.as_mut().unwrap();
        // The Harbor's textures make way for an OpenXR app and come back after it.
        g.set_environment(!xr.as_ref().is_some_and(|x| x.active()), &assets);
        if launcher.is_none() {
            if let Err(e) = g.make_thumbnail(30.0) {
                warn!("launcher thumbnail: {e:#}");
            }
            status.gpu = g.renderer.clone();
            status.device_model = android::device_model(&app);
            for (i, c) in session::Codec::ALL.iter().enumerate() {
                status.enc_max_mbps[i] = android::encoder_max_bitrate(&app, c.mime()) / 1_000_000;
            }
            info!("encoders: top bitrate H.264 {} / HEVC {} / AV1 {} Mbps (0 = none)", status.enc_max_mbps[0], status.enc_max_mbps[1], status.enc_max_mbps[2]);
            let settings = launcher::Settings::load(external.as_deref());
            saved_settings = settings.clone();
            launcher = Some(launcher::Launcher::new(Arc::clone(&apps), g.thumb, prefs, settings));
            match windows::Windows::new(&app, g) {
                Ok(w) => {
                    // The headset's mic feeds voice typing on the keyboard.
                    alvr_server_core::set_microphone_sink(w.mic_sink());
                    wins = Some(w);
                }
                Err(e) => warn!("VR windows unavailable: {e}"),
            }
            xr = Some(xr::Xr::new(&app, &g.egl));
        }
        let ui_l = launcher.as_mut().unwrap();
        // Save launcher settings a moment after they change (sliders change every frame).
        if settings_checked.elapsed() > Duration::from_secs(1) {
            settings_checked = Instant::now();
            if ui_l.settings != saved_settings {
                ui_l.settings.save(external.as_deref());
                saved_settings = ui_l.settings.clone();
            }
        }
        // Headset list and the connected headset's capabilities, for the launcher.
        if headsets_polled.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
            status.headsets = session::headsets();
            let headset = session::connected_headset();
            // What the encoders can deliver for this headset, worked out when it changes.
            let key = |h: &Option<alvr_server_core::HeadsetInfo>| h.as_ref().map(|h| (h.default_view_resolution, h.refresh_rates.iter().map(|r| r.to_bits()).collect::<Vec<_>>()));
            if key(&headset) != key(&status.headset) {
                status.enc_max_scale.clear();
                if let Some(h) = headset.as_ref().filter(|h| h.default_view_resolution.0 > 0) {
                    for (i, c) in session::Codec::ALL.iter().enumerate() {
                        for &hz in &h.refresh_rates {
                            let s = android::encoder_max_scale(&app, c.mime(), h.default_view_resolution, hz);
                            status.enc_max_scale.push((i, hz, s));
                        }
                    }
                    info!("encoder limits for {:?}: {:?}", h.default_view_resolution, status.enc_max_scale);
                }
            }
            status.headset = headset;
            headsets_polled = Some(Instant::now());
            // Missing for 4 s (it reconnects within 2 s if it's running): ask Shizuku to start
            // it, at most every 20 s.
            if wins.as_mut().is_some_and(|w| w.ready()) {
                helper_missing = None;
                status.helper_note.clear();
            } else if wins.is_some() {
                let since = *helper_missing.get_or_insert_with(Instant::now);
                if since.elapsed() > Duration::from_secs(4) && helper_asked.is_none_or(|t| t.elapsed() > Duration::from_secs(20)) {
                    info!("window helper not connected; asking Shizuku to start it");
                    android::start_helper(&app);
                    helper_asked = Some(Instant::now());
                }
                let note = android::helper_state(&app);
                if note != status.helper_note {
                    info!("window helper: {}", if note.is_empty() { "(no news)" } else { &note });
                    status.helper_note = note;
                }
            }
        }
        if battery_polled.is_none_or(|t| t.elapsed() > Duration::from_secs(30)) {
            status.tablet_battery = android::tablet_battery(&app);
            battery_polled = Some(Instant::now());
        }
        if window_changed.swap(false, Ordering::Relaxed) {
            if let Some(win) = app.native_window() {
                g.egl.set_window(&win);
            }
        }

        let connected = shared.lock().unwrap().connected;
        let scene_time = start.elapsed().as_secs_f32();

        // A dead encoder (its media process crashed) is replaced without dropping the client.
        if stream.as_ref().is_some_and(|s| s.failed()) {
            if let Some(s) = stream.take() {
                s.stop(g);
            }
            encoder_restart = true;
        }
        // Start or stop the encoder to follow the client's connection state.
        if connected && stream.is_none() {
            status.link = session::link_kind();
            match encoder::Stream::start(&core, g) {
                Ok(s) => stream = Some(s),
                Err(e) => {
                    error!("Could not start the stream: {e:#}");
                    thread::sleep(Duration::from_millis(500));
                }
            }
            // Drop any tracking samples that queued up before the encoder existed.
            while tracking_rx.try_recv().is_ok() {}
            pending_ts = None;
            next_frame_at = Instant::now();
            if !std::mem::take(&mut encoder_restart) {
                needs_recenter = true;
                panel_visible = true;
            } else if let Some(s) = &stream {
                s.request_idr();
            }
        } else if !connected && stream.is_some() {
            if let Some(s) = stream.take() {
                s.stop(g);
            }
        }

        if let Some(w) = &mut wins {
            w.set_curve(if ui_l.settings.curved_windows { 1.8 } else { 0.0 });
        }
        if let (Some(w), Some(a)) = (&mut wins, &sound) {
            w.sync_audio(stream.is_some(), a.port, &a.token);
        }
        if let Some(a) = &sound {
            a.env_on.store(ui_l.settings.env_sound, Ordering::Relaxed);
            a.sfx_on.store(ui_l.settings.ui_sounds, Ordering::Relaxed);
            // The Harbor's music and ambience fade out while an app window is showing, and
            // stay off while an OpenXR app runs, even with AstraVR's launcher open over it.
            let window_open = wins.as_ref().is_some_and(|w| w.list.iter().any(|x| !x.minimized));
            let xr_active = xr.as_ref().is_some_and(|x| x.active());
            a.harbor.store(ui_l.settings.scene == ui::Scene::Harbor && !window_open && !xr_active, Ordering::Relaxed);
            a.set_env_volume(ui_l.settings.env_volume);
        }

        if let Some(s) = &mut stream {
            if last_report.elapsed() > Duration::from_secs(5) {
                let secs = last_report.elapsed().as_secs_f32();
                status.fps = frames as f32 / secs;
                if frames > 0 {
                    status.frame_ms = work_ms[0] / frames as f32;
                }
                info!(
                    "stream: {:.1} fps rendered | tracking {:.1}/s ({} superseded by newer) | skipped: no views {}, no head pose {}, encoder backed up {} | {} kbps target",
                    frames as f32 / secs, diag[0] as f32 / secs, diag[3], diag[1], diag[2], s.skipped, s.bitrate_bps / 1000
                );
                s.skipped = 0;
                if frames > 0 {
                    info!(
                        "frame work: render+submit avg {:.2} ms (max {:.2}), with mirror avg {:.2} ms (max {:.2})",
                        work_ms[0] / frames as f32, work_ms[1], work_ms[2] / frames as f32, work_ms[3]
                    );
                }
                if frames > 0 {
                    info!(
                        "ui work: avg {:.2} ms (max {:.2}), of which window frames avg {:.2} ms (max {:.2})",
                        ui_ms[0] / frames as f32, ui_ms[1], ui_ms[2] / frames as f32, ui_ms[3]
                    );
                }
                ui_ms = [0.0; 4];
                work_ms = [0.0; 4];
                frames = 0;
                diag = [0; 4];
                last_report = Instant::now();
            }
            // Pace frames to the headset's refresh rate. The client sends tracking several
            // times per display frame; each frame uses the newest sample, and must echo that
            // sample's timestamp so the client can match it to the pose it predicted.
            loop {
                let wait = next_frame_at.saturating_duration_since(Instant::now());
                match tracking_rx.recv_timeout(wait) {
                    Ok(ts) => {
                        diag[0] += 1;
                        if pending_ts.replace(ts).is_some() {
                            diag[3] += 1;
                        }
                    }
                    Err(_) => break, // reached the frame deadline (or channel empty at it)
                }
            }
            let Some(target_ts) = pending_ts.take() else {
                // No pose yet: wait for the next one rather than spinning.
                if let Ok(ts) = tracking_rx.recv_timeout(Duration::from_millis(4)) {
                    diag[0] += 1;
                    pending_ts = Some(ts);
                }
                continue;
            };
            let now = Instant::now();
            next_frame_at = (next_frame_at + s.frame_interval).max(now + s.frame_interval / 2);

            let (views, idr, buttons) = {
                let mut sh = shared.lock().unwrap();
                let idr = std::mem::take(&mut sh.idr_requested);
                status.headset_battery = sh.battery;
                status.hand_battery = sh.hand_battery;
                (sh.views, idr, sh.buttons.clone())
            };
            let Some((eye_poses, fovs)) = views else {
                diag[1] += 1;
                continue;
            };
            let Some(head) = core.get_device_motion(*HEAD_ID, target_ts) else {
                diag[2] += 1;
                continue;
            };
            // With velocities, for OpenXR apps; AstraVR itself uses the poses.
            let motions = [*HAND_LEFT_ID, *HAND_RIGHT_ID].map(|id| core.get_device_motion(id, target_ts));
            let hands = motions.map(|m| m.map(|m| m.pose));

            if idr {
                s.request_idr();
            }
            if let Some(p) = core.get_dynamic_encoder_params() {
                s.set_bitrate(p.bitrate_bps);
            }

            // ---- launcher panel
            let dist = ui_l.settings.panel_distance;
            if needs_recenter {
                panel.recenter(&head.pose, dist);
                needs_recenter = false;
            }
            let hand_input = input.update(&buttons);
            // The headset's own recenter (hold the Oculus button) moves the tracking origin;
            // follow it so the panel lands in front of the user again.
            if let Some(prev) = last_head {
                let jump = (head.pose.position - prev.position).length();
                let turn = (head.pose.orientation * prev.orientation.inverse()).to_axis_angle().1.abs();
                if jump > 0.3 || (turn > 0.6 && turn < std::f32::consts::TAU - 0.6) {
                    info!("tracking origin moved ({jump:.2} m, {:.0}°): recentering the panel", turn.to_degrees());
                    panel.recenter(&head.pose, dist);
                    // App windows keep their arrangement around the user.
                    let t = math::pose_matrix(&head.pose) * math::pose_matrix(&prev).inverse();
                    if let Some(w) = &mut wins {
                        for win in &mut w.list {
                            win.panel.pose = t * win.panel.pose;
                        }
                    }
                }
            }
            last_head = Some(head.pose);
            // With an OpenXR app in front the menu button is the app's (SteamVR's dashboard),
            // so AstraVR takes only a double press, either way; both presses still reach the
            // app. Otherwise one press opens and closes the launcher.
            let app_front = xr.as_ref().is_some_and(|x| x.showing());
            let app_had_input = app_front && !panel_visible;
            let toggle = if app_front {
                let mut double = false;
                if hand_input[0].menu_pressed {
                    match last_menu.take() {
                        Some(t) if t.elapsed() < Duration::from_millis(400) => double = true,
                        _ => last_menu = Some(Instant::now()),
                    }
                }
                double
            } else {
                last_menu = None;
                hand_input[0].menu_pressed
            };
            if toggle {
                panel_visible = !panel_visible;
                if panel_visible && ui_l.settings.recenter_on_open {
                    panel.recenter(&head.pose, dist);
                }
            }
            // The app sees input only while nothing of AstraVR's is open over it.
            let app_input = app_front && !panel_visible;
            if let Some(x) = &mut xr {
                x.set_headset(xr::Headset {
                    eye_size: (s.eye_target().width as u32 / 2, s.eye_target().height as u32),
                    hz: 1.0 / s.frame_interval.as_secs_f32(),
                    fovs,
                    eyes: eye_poses,
                });
                // The app keeps focus for the frame of the second press, so it sees that press
                // too (and closes whatever the first one opened).
                let focused = (!panel_visible || (toggle && app_had_input))
                    && wins.as_ref().is_none_or(|w| w.keyboard_target().is_none());
                x.tick(&head, &motions, &buttons, focused, s.frame_interval);
            }
            // From here on, for AstraVR's own pointing: the lasers' poses (apps above got the
            // controllers' own).
            let hands = hands.map(|h| h.map(ui::aim));
            let ui_start = Instant::now();
            // What each laser points at: the nearest of the launcher, app windows and bars.
            let mut targets: [Option<(windows::Target, ui::Hit)>; 2] = [None, None];
            for h in 0..2 {
                let Some(p) = &hands[h] else { continue };
                if app_input {
                    continue;
                }
                let tip = p.position + p.orientation * models::controller_layout(0.0).tip;
                let dir = p.orientation * Vec3::NEG_Z;
                let mut best = wins.as_ref().and_then(|w| w.hit(tip, dir));
                // The launcher is drawn over everything while it is open, so it takes the
                // laser first, whatever is nearer.
                if panel_visible {
                    if let Some(hit) = panel.hit(tip, dir) {
                        best = Some((windows::Target::Launcher, hit, 0.0));
                    }
                }
                targets[h] = best.map(|(t, hit, _)| (t, hit));
            }
            // The hand that last pulled its trigger on something drives the pointer.
            let busy = grab.is_some() || wins.as_ref().is_some_and(|w| w.grabbing());
            if !busy {
                for h in 0..2 {
                    if targets[h].is_some() && (hand_input[h].trigger_pressed || hand_input[h].primary_pressed) {
                        active_hand = h;
                    }
                }
                if targets[active_hand].is_none() {
                    if let Some(h) = (0..2).find(|&h| targets[h].is_some()) {
                        active_hand = h;
                    }
                }
            }
            let inp = hand_input[active_hand];
            let at = targets[active_hand].as_ref();
            let on_launcher = matches!(at, Some((windows::Target::Launcher, _)));
            let mut tick = false;
            if let Some(a) = &sound {
                let f = head.pose.orientation * -Vec3::Z;
                a.set_head_yaw(f.x.atan2(-f.z));
            }
            // Interface sounds lean towards where the laser points.
            let pan = at.map_or(0.0, |(_, h)| {
                let d = (h.point - head.pose.position).normalize_or_zero();
                d.dot(head.pose.orientation * Vec3::X) * 0.8
            });
            let play = |s: audio::Sfx| {
                if let Some(a) = &sound {
                    a.play(s, pan);
                }
            };
            if panel_visible != was_panel_visible {
                play(if panel_visible { audio::Sfx::Open } else { audio::Sfx::Close });
                was_panel_visible = panel_visible;
            }

            status.wm_ready = wins.as_mut().is_some_and(|w| w.ready());
            status.windows = wins.as_ref().map(|w| w.infos()).unwrap_or_default();
            if let Some(w) = &mut wins {
                // New windows open beside the launcher rather than under it.
                w.set_launcher_anchor(panel_visible.then(|| (panel.pose, panel.height)));
            }
            if let Some(w) = &mut wins {
                let o = w.input(at.map(|(t, h)| (*t, h)), &inp, hands[active_hand].as_ref(), &head.pose);
                tick |= o.tick;
                if let Some(s) = o.sound {
                    play(s);
                }
            }

            // Dev hook: a file "open.txt" in the app's external files dir, for testing over adb:
            // "package/activity" opens that app as if picked in the launcher; "menu" toggles
            // the launcher; "shot" saves the headset's left eye to shot.png; "mic" presses
            // the keyboard's voice typing key.
            if frames % 90 == 0 {
                if let Some(dir) = external.as_deref() {
                    let f = dir.join("open.txt");
                    if let Ok(t) = std::fs::read_to_string(&f) {
                        std::fs::remove_file(&f).ok();
                        if t.trim() == "shot" {
                            shot_due = true;
                        } else if t.trim() == "menu" {
                            panel_visible = !panel_visible;
                            if panel_visible {
                                panel.recenter(&head.pose, ui_l.settings.panel_distance);
                            }
                        } else if t.trim() == "buzz" {
                            ui_l.push_command(launcher::Command::TestHaptics);
                        } else if t.trim() == "kb" {
                            if let Some(w) = &mut wins {
                                let f = w.focused;
                                w.show_keyboard(f.map(windows::KbTarget::Window));
                            }
                        } else if t.trim() == "mic" {
                            if let Some(w) = &mut wins {
                                w.debug_mic();
                            }
                        } else if let Some(text) = t.trim().strip_prefix("type:") {
                            if let Some(w) = &mut wins {
                                w.debug_type(text);
                            }
                        } else if let Some((package, activity)) = t.trim().split_once('/') {
                            ui_l.push_command(launcher::Command::LaunchApp {
                                package: package.into(),
                                activity: activity.into(),
                                label: package.rsplit('.').next().unwrap_or(package).into(),
                            });
                        }
                    }
                }
            }
            if panel_visible || tablet.visible || ui_l.has_commands() {
                let pointer = tablet.pointer(g.screen).unwrap_or(launcher::PointerInput {
                    uv: at.filter(|_| on_launcher).map(|(_, h)| (h.uv.x, h.uv.y)),
                    trigger: inp.trigger,
                    click: inp.primary_pressed && on_launcher,
                    back: inp.secondary_pressed && on_launcher,
                    scroll: if on_launcher { inp.stick_y } else { 0.0 },
                    touch: false,
                });
                status.connected = true;
                status.eye_size = (s.eye_target().width as u32 / 2, s.eye_target().height as u32);
                status.hz = 1.0 / s.frame_interval.as_secs_f32();
                status.bitrate_mbps = s.bitrate_bps as f32 / 1e6;
                status.encoder = s.encoder_name.clone();
                status.hands_tracked = [motions[0].is_some(), motions[1].is_some()];
                status.ipd_mm = (eye_poses[1].position - eye_poses[0].position).length() * 1000.0;
                status.fov_deg = (
                    (fovs[0].right - fovs[0].left).to_degrees(),
                    (fovs[0].up - fovs[0].down).to_degrees(),
                );
                if let Some(out) = ui_l.frame(&pointer, &status) {
                    g.paint_panel(out);
                }
                // Move the panel while its bar is held: the grab point stays on the laser,
                // the thumbstick pushes it away or pulls it in, and it keeps facing the user.
                if ui_l.grabbing {
                    if let Some(hp) = hands[active_hand] {
                        let tip = hp.position + hp.orientation * models::controller_layout(0.0).tip;
                        let dir = hp.orientation * Vec3::NEG_Z;
                        if grab.is_none() {
                            if let Some((_, h)) = at.filter(|_| on_launcher) {
                                let local = panel.pose.inverse().transform_point3(h.point);
                                grab = Some(((h.point - tip).length(), local));
                            }
                        }
                        if let Some((d, local)) = &mut grab {
                            *d = (*d + inp.stick_y * 0.02).clamp(0.6, 4.0);
                            let target = tip + dir * *d;
                            panel.place_grabbed(target, *local, head.pose.position);
                        }
                    }
                } else {
                    grab = None;
                }
                let hovering = ui_l.hovering_clickable && on_launcher;
                let clicked = hovering && (inp.trigger_pressed || inp.primary_pressed);
                tick |= (hovering && !was_hovering) || clicked;
                if clicked {
                    play(audio::Sfx::Press);
                } else if hovering && !was_hovering {
                    play(audio::Sfx::Hover);
                }
                for s in ui_l.take_sounds() {
                    play(s);
                }
                was_hovering = hovering;
                for cmd in ui_l.take_commands() {
                    match cmd {
                        launcher::Command::SetScene(sc) => ui_l.settings.scene = sc,
                        launcher::Command::Recenter => panel.recenter(&head.pose, ui_l.settings.panel_distance),
                        launcher::Command::Hide => panel_visible = false,
                        launcher::Command::ApplyStream(p) => {
                            session::save_prefs(external.as_deref(), &p);
                            session::apply_prefs(&p);
                            alvr_server_core::disconnect_clients();
                        }
                        launcher::Command::Headset(a) => {
                            session::headset_action(a);
                            headsets_polled = None;
                        }
                        launcher::Command::SavePrefs(p) => {
                            session::save_prefs(external.as_deref(), &p);
                            session::apply_prefs(&p);
                        }
                        launcher::Command::TestHaptics => {
                            info!("haptics test: 300 ms at full strength on both controllers");
                            for id in [*HAND_LEFT_ID, *HAND_RIGHT_ID] {
                                core.send_haptics(alvr_packets::Haptics {
                                    device_id: id,
                                    duration: Duration::from_millis(300),
                                    frequency: 0.0,
                                    amplitude: 1.0,
                                });
                            }
                        }
                        launcher::Command::Restart => android::restart(&app),
                        launcher::Command::FocusWindow(id) => {
                            if let Some(w) = &mut wins {
                                w.focus(id, &head.pose);
                            }
                        }
                        launcher::Command::MinimizeWindow(id) => {
                            if let Some(w) = &mut wins {
                                w.minimize(id);
                            }
                        }
                        launcher::Command::CloseWindow(id) => {
                            if let Some(w) = &mut wins {
                                w.close(id);
                            }
                        }
                        launcher::Command::LaunchApp { package, activity, label } => {
                            info!("launching {label} ({package}/{activity})");
                            let wm_ready = wins.as_mut().is_some_and(|w| w.ready());
                            let in_vr = match wins.as_mut() {
                                Some(w) if wm_ready => match w.open(&package, &activity, &label, &head.pose) {
                                    Ok(()) => true,
                                    Err(e) => {
                                        warn!("could not open {label} in VR: {e}");
                                        false
                                    }
                                },
                                _ => false,
                            };
                            // The launcher stays open; the window opens beside it.
                            if !in_vr {
                                if let Err(e) = android::launch_app(&app, &package, &activity) {
                                    warn!("could not launch {package}: {e}");
                                }
                            }
                        }
                    }
                }
            } else {
                was_hovering = false;
            }
            let upd_start = Instant::now();
            if let Some(w) = &mut wins {
                w.update();
            }
            let upd = upd_start.elapsed().as_secs_f32() * 1000.0;
            let uim = ui_start.elapsed().as_secs_f32() * 1000.0;
            ui_ms[0] += uim;
            ui_ms[1] = ui_ms[1].max(uim);
            ui_ms[2] += upd;
            ui_ms[3] = ui_ms[3].max(upd);
            if tick && ui_l.settings.haptics {
                core.send_haptics(alvr_packets::Haptics {
                    device_id: if active_hand == 0 { *HAND_LEFT_ID } else { *HAND_RIGHT_ID },
                    // Short or weak pulses barely register on older Touch controllers.
                    duration: Duration::from_millis(28),
                    frequency: 0.0,
                    amplitude: 0.75,
                });
            }
            let visual = |h: usize| {
                use alvr_common::*;
                let (trig, sq, a, b, st) = if h == 0 {
                    (*LEFT_TRIGGER_VALUE_ID, *LEFT_SQUEEZE_VALUE_ID, *LEFT_X_CLICK_ID, *LEFT_Y_CLICK_ID, *LEFT_THUMBSTICK_CLICK_ID)
                } else {
                    (*RIGHT_TRIGGER_VALUE_ID, *RIGHT_SQUEEZE_VALUE_ID, *RIGHT_A_CLICK_ID, *RIGHT_B_CLICK_ID, *RIGHT_THUMBSTICK_CLICK_ID)
                };
                let get = |id: u64| buttons.get(&id).copied().unwrap_or(0.0);
                gfx::ControllerVisual {
                    trigger: get(trig),
                    squeeze: get(sq),
                    primary: get(a) > 0.5,
                    secondary: get(b) > 0.5,
                    stick: get(st) > 0.5,
                }
            };

            let xr_layers = match &mut xr {
                Some(x) => {
                    // An app taking over the view gets the controllers: the launcher steps
                    // back (a double press of the menu button brings it up again).
                    if xr_windows.handle(x.poll(&g.gl), &mut wins, &core) {
                        panel_visible = false;
                    }
                    x.layers(&head.pose)
                }
                None => Vec::new(),
            };
            // While the app has the view, it draws its own controllers and AstraVR's windows
            // step aside; they come back with the launcher.
            let app_view = !xr_layers.is_empty() && !panel_visible;
            let frame = gfx::StereoFrame {
                head: head.pose,
                eyes: eye_poses,
                fovs,
                hands: if app_view { [None, None] } else { hands },
                xr: xr_layers,
                ui: gfx::UiFrame {
                    scene: ui_l.settings.scene,
                    panel: panel_visible.then(|| panel.model_matrix()),
                    hits: [targets[0].as_ref().map(|t| t.1.point), targets[1].as_ref().map(|t| t.1.point)],
                    active_hand,
                    controllers: [visual(0), visual(1)],
                    windows: if app_view { Vec::new() } else { wins.as_ref().map(|w| w.draw_list()).unwrap_or_default() },
                    keyboard: if app_view { None } else { wins.as_ref().and_then(|w| w.keyboard_draw()) },
                },
            };
            let work_start = Instant::now();
            if let Err(e) = s.render_and_submit(g, &frame, scene_time, target_ts) {
                warn!("Frame failed: {e:#}");
            }
            if std::mem::take(&mut shot_due) {
                if let Some(dir) = external.as_deref() {
                    match s.eye_target().save_left_eye(&g.gl, &dir.join("shot.png")) {
                        Ok(()) => info!("saved the left eye to shot.png"),
                        Err(e) => warn!("shot: {e:#}"),
                    }
                }
            }
            core.report_composed(target_ts, Duration::ZERO);
            core.report_present(target_ts, Duration::ZERO);

            frames += 1;

            let submit_ms = work_start.elapsed().as_secs_f32() * 1000.0;
            // Mirror the left eye on the tablet screen at a lower rate.
            if frames % 2 == 0 {
                let r = tablet.rect(g.screen);
                g.present_spectator(&frame, scene_time, r);
            }
            let total_ms = work_start.elapsed().as_secs_f32() * 1000.0;
            status.frame_hist.push_back(submit_ms);
            if status.frame_hist.len() > 450 {
                status.frame_hist.pop_front();
            }
            work_ms[0] += submit_ms;
            work_ms[1] = work_ms[1].max(submit_ms);
            work_ms[2] += total_ms;
            work_ms[3] = work_ms[3].max(total_ms);
        } else {
            // No headset: OpenXR apps' frames have nowhere to go, so they go straight back.
            if let Some(x) = &mut xr {
                xr_windows.handle(x.poll(&g.gl), &mut wins, &core);
                x.discard();
            }
            // Idle: show the launcher environment on the tablet with a slow orbit camera.
            // The launcher can be used from the tablet even with no headset connected.
            if let Some(pointer) = tablet.pointer(g.screen) {
                status.connected = connected;
                status.wm_ready = wins.as_mut().is_some_and(|w| w.ready());
                if let Some(out) = ui_l.frame(&pointer, &status) {
                    g.paint_panel(out);
                }
                for cmd in ui_l.take_commands() {
                    match cmd {
                        launcher::Command::SetScene(sc) => ui_l.settings.scene = sc,
                        launcher::Command::Hide => tablet.visible = false,
                        launcher::Command::ApplyStream(p) => {
                            session::save_prefs(external.as_deref(), &p);
                            session::apply_prefs(&p);
                        }
                        launcher::Command::Headset(a) => {
                            session::headset_action(a);
                            headsets_polled = None;
                        }
                        launcher::Command::SavePrefs(p) => {
                            session::save_prefs(external.as_deref(), &p);
                            session::apply_prefs(&p);
                        }
                        launcher::Command::Restart => android::restart(&app),
                        launcher::Command::LaunchApp { package, activity, label } => {
                            info!("launching {label} on the tablet");
                            if let Err(e) = android::launch_app(&app, &package, &activity) {
                                warn!("launch {package}: {e}");
                            }
                        }
                        _ => {}
                    }
                }
            }
            let r = tablet.rect(g.screen);
            g.present_preview(scene_time, preview_yaw + scene_time * 0.03, r);
        }
    }

    info!("AstraVR host exiting");
    if let Some(s) = stream.take() {
        if let Some(g) = &mut gfx {
            s.stop(g);
        }
    }
}

/// The VR windows of apps showing their own (OpenXR) view: hidden meanwhile. Afterwards a
/// window the app was already open in comes back (DroidDeck, with Steam in it, after
/// SteamVR); one opened just to launch the view closes a moment after the app disconnects
/// (unless it reconnects, as some apps do on resume).
#[derive(Default)]
struct XrWindows {
    /// (package, window, comes back afterwards)
    hidden: Vec<(String, u32, bool)>,
    /// (package, window, since, its frame count then)
    closing: Vec<(String, u32, Instant, u64)>,
}

impl XrWindows {
    /// Returns whether an app started showing its own view.
    fn handle(&mut self, notices: Vec<xr::Notice>, wins: &mut Option<windows::Windows>, core: &ServerCoreContext) -> bool {
        let mut connected = false;
        for n in notices {
            match n {
                xr::Notice::Connected { package, .. } => {
                    connected = true;
                    self.closing.retain(|(p, id, _, _)| {
                        if *p == package {
                            self.hidden.push((package.clone(), *id, false));
                            false
                        } else {
                            true
                        }
                    });
                    if let Some(w) = wins {
                        for win in w.list.iter_mut().filter(|x| x.package == package && !x.minimized) {
                            // Opened moments ago: opened for this view.
                            let restore = win.opened.elapsed() > Duration::from_secs(8);
                            info!("{package} shows its own view: hiding its window");
                            win.minimized = true;
                            self.hidden.push((package.clone(), win.id, restore));
                        }
                    }
                }
                xr::Notice::Closed { package } => {
                    let now = Instant::now();
                    let frames = |id: u32| wins.as_ref().and_then(|w| w.list.iter().find(|x| x.id == id)).map_or(0, |x| x.frames);
                    let mut back = Vec::new();
                    self.hidden.retain(|(p, id, restore)| {
                        if *p != package {
                            return true;
                        }
                        if *restore {
                            back.push(*id);
                        } else {
                            self.closing.push((package.clone(), *id, now, frames(*id)));
                        }
                        false
                    });
                    if let Some(w) = wins {
                        for win in w.list.iter_mut().filter(|x| back.contains(&x.id)) {
                            info!("{package} closed its view: showing its window again");
                            win.minimized = false;
                        }
                    }
                }
                xr::Notice::Haptic { hand, amplitude, frequency, duration } => {
                    core.send_haptics(alvr_packets::Haptics {
                        device_id: if hand == 0 { *HAND_LEFT_ID } else { *HAND_RIGHT_ID },
                        duration,
                        frequency,
                        amplitude,
                    });
                }
            }
        }
        let due: Vec<(u32, u64)> = self
            .closing
            .iter()
            .filter(|c| c.2.elapsed() > Duration::from_secs(3))
            .map(|c| (c.1, c.3))
            .collect();
        self.closing.retain(|c| c.2.elapsed() <= Duration::from_secs(3));
        if let Some(w) = wins {
            for (id, frames0) in due {
                let Some(win) = w.list.iter_mut().find(|x| x.id == id) else { continue };
                // Still drawing: something else of the app's lives on that display (its task
                // moved there with the view), so it stays, as a window again.
                if win.frames > frames0 + 2 {
                    info!("window {id}: still in use after the view closed; showing it");
                    win.minimized = false;
                } else {
                    w.close(id);
                }
            }
        }
        connected
    }
}

fn spawn_event_thread(
    events: mpsc::Receiver<ServerCoreEvent>,
    shared: Arc<Mutex<Shared>>,
    tracking_tx: mpsc::Sender<Duration>,
) {
    thread::Builder::new()
        .name("alvr-events".into())
        .spawn(move || {
            while let Ok(event) = events.recv() {
                match event {
                    ServerCoreEvent::ClientConnected => {
                        info!("Client connected: {}", session::stream_summary());
                        shared.lock().unwrap().connected = true;
                    }
                    ServerCoreEvent::ClientDisconnected => {
                        info!("Client disconnected");
                        let mut sh = shared.lock().unwrap();
                        sh.connected = false;
                        sh.views = None;
                    }
                    ServerCoreEvent::ViewsConfig(cfg) => {
                        info!("Views config: fov {:?}", cfg.fov);
                        shared.lock().unwrap().views = Some((cfg.local_view_transforms, cfg.fov));
                    }
                    ServerCoreEvent::Tracking { sample_timestamp } => {
                        tracking_tx.send(sample_timestamp).ok();
                    }
                    ServerCoreEvent::RequestIDR => shared.lock().unwrap().idr_requested = true,
                    ServerCoreEvent::Buttons(entries) => {
                        let mut sh = shared.lock().unwrap();
                        for e in entries {
                            let v = match e.value {
                                alvr_packets::ButtonValue::Binary(b) => b as u8 as f32,
                                alvr_packets::ButtonValue::Scalar(s) => s,
                            };
                            sh.buttons.insert(e.path_id, v);
                        }
                    }
                    ServerCoreEvent::Battery(b) => {
                        let mut sh = shared.lock().unwrap();
                        if b.device_id == *HEAD_ID {
                            sh.battery = Some(b.gauge_value);
                        } else if b.device_id == *HAND_LEFT_ID {
                            sh.hand_battery[0] = Some(b.gauge_value);
                        } else if b.device_id == *HAND_RIGHT_ID {
                            sh.hand_battery[1] = Some(b.gauge_value);
                        }
                    }
                    ServerCoreEvent::PlayspaceSync(_) => {}
                    ServerCoreEvent::ShutdownPending | ServerCoreEvent::RestartPending => {
                        warn!("Core asked for a restart/shutdown; the host keeps running and re-handshakes");
                    }
                    _ => {}
                }
            }
            info!("ALVR event channel closed");
        })
        .unwrap();
}


/// The launcher on the tablet's own screen: hidden until tapped, so the screen stays clean
/// for recording. Hides again on a tap outside it or after a while untouched.
#[derive(Default)]
struct TabletUi {
    visible: bool,
    finger: Option<(f32, f32)>,
    /// Last finger position, kept after lift so the release lands where the finger was.
    last: Option<(f32, f32)>,
    /// The touch that opened the panel (or closed it) is not passed on as a press.
    swallow: bool,
    touched: Option<Instant>,
}

impl TabletUi {
    const HIDE_AFTER: Duration = Duration::from_secs(12);
    /// The tablet drives the launcher for this long after its last touch.
    const HOLD: Duration = Duration::from_millis(1500);

    fn rect(&self, screen: (i32, i32)) -> Option<[f32; 4]> {
        (self.visible && screen.0 > 0).then(|| gfx::tablet_panel_rect(screen.0 as f32, screen.1 as f32))
    }

    /// Returns true when the touch belongs to the tablet launcher.
    fn touch_down(&mut self, x: f32, y: f32, screen: (i32, i32)) -> bool {
        self.touched = Some(Instant::now());
        if !self.visible {
            self.visible = true;
            self.swallow = true;
            return true;
        }
        let Some(r) = self.rect(screen) else { return false };
        if x < r[0] || y < r[1] || x > r[0] + r[2] || y > r[1] + r[3] {
            self.visible = false;
            self.swallow = true;
            return true;
        }
        self.swallow = false;
        self.finger = Some((x, y));
        self.last = Some((x, y));
        true
    }

    fn touch_move(&mut self, x: f32, y: f32) {
        if self.finger.is_some() {
            self.finger = Some((x, y));
            self.last = Some((x, y));
            self.touched = Some(Instant::now());
        }
    }

    fn touch_up(&mut self) {
        self.finger = None;
        self.swallow = false;
        self.touched = Some(Instant::now());
    }

    fn expire(&mut self) {
        if self.visible && self.finger.is_none() && self.touched.is_some_and(|t| t.elapsed() > Self::HIDE_AFTER) {
            self.visible = false;
        }
    }

    /// Launcher input from the finger, while the tablet is the one in use.
    fn pointer(&self, screen: (i32, i32)) -> Option<launcher::PointerInput> {
        let r = self.rect(screen)?;
        if self.finger.is_none() && self.touched.is_none_or(|t| t.elapsed() > Self::HOLD) {
            return None;
        }
        let uv = self.last.map(|(x, y)| ((x - r[0]) / r[2], (y - r[1]) / r[3]));
        Some(launcher::PointerInput {
            uv,
            trigger: if self.finger.is_some() && !self.swallow { 1.0 } else { 0.0 },
            click: false,
            back: false,
            scroll: 0.0,
            touch: true,
        })
    }
}
