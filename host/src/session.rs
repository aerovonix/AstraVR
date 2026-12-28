//! ALVR session setup for a host that has no desktop dashboard.

use alvr_packets::{parse_path, PathValuePair};
use log::{info, warn};
use serde_json::{json, Value};
use std::path::Path;

pub fn prepare(data_dir: &Path) {
    // On Android, ALVR's Layout keeps everything (session.json, logs) in one folder.
    alvr_server_core::initialize_environment(alvr_filesystem::Layout::new(data_dir));
    info!("ALVR data folder: {}", data_dir.display());
}

/// Settings this host needs regardless of the user's stream choices. Each is applied on
/// its own so one bad path does not block the others.
pub fn apply_defaults() {
    let values: &[(&str, Value)] = &[
        // Headsets announce themselves on the LAN; whether they may stream is the user's
        // call (see `StreamPrefs::auto_trust` and the headset list).
        ("session_settings.connection.client_discovery.enabled", json!(true)),
        // The scene is rendered without foveation, so the client must not defoveate.
        ("session_settings.video.foveated_encoding.enabled", json!(false)),
        // Game audio: AstraVR pushes its own mix (environment + captured app audio).
        ("session_settings.audio.game_audio.enabled", json!(true)),
        // The headset's mic, for voice typing on the VR keyboard. ALVR picks this up at
        // connection time, so it stays on; AstraVR drops the audio unless voice typing is
        // listening (see typing::Voice).
        ("session_settings.audio.microphone.enabled", json!(true)),
    ];
    for (path, value) in values {
        let pair = PathValuePair { path: parse_path(path), value: value.clone() };
        match alvr_server_core::set_session_values(vec![pair]) {
            Ok(()) => info!("set {path} = {value}"),
            Err(e) => warn!("could not set {path}: {e}"),
        }
    }
}

pub fn summary() -> String {
    let s = alvr_server_core::settings();
    format!(
        "codec {:?}, fps {}, auto-trust {}, foveation {}",
        s.video.preferred_codec,
        s.video.preferred_fps,
        s.connection.client_discovery.as_option().is_some_and(|d| d.auto_trust_clients),
        s.video.foveated_encoding.enabled(),
    )
}

pub fn stream_summary() -> String {
    let c = alvr_server_core::openvr_config();
    format!(
        "{}x{} per eye @ {} Hz, codec {}, h264 profile {}",
        c.eye_resolution_width, c.eye_resolution_height, c.refresh_rate, c.codec, c.h264_profile
    )
}

/// Imports `clients.txt` (lines of `name ip`, or `forget name`) from the app's external files
/// folder, for setting up headsets over adb. ALVR keeps the list from then on, so the file is
/// moved to `clients.imported.txt` once read: a headset forgotten in the launcher must not come
/// back on the next start.
pub fn load_manual_clients(dir: Option<&Path>) {
    let Some(dir) = dir else { return };
    let path = dir.join("clients.txt");
    let Ok(text) = std::fs::read_to_string(&path) else { return };
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let mut parts = line.split_whitespace();
        let (Some(name), Some(ip)) = (parts.next(), parts.next()) else { continue };
        // "forget <hostname>": drop a known headset.
        if name == "forget" {
            alvr_server_core::update_client(ip.to_string(), alvr_packets::ClientListAction::RemoveEntry);
            info!("forgot headset {ip}");
            continue;
        }
        match ip.parse::<std::net::IpAddr>() {
            Ok(ip) => {
                alvr_server_core::add_manual_client(name.to_string(), vec![ip]);
                info!("manual headset {name} at {ip}");
            }
            Err(_) => warn!("clients.txt: bad IP {ip:?}"),
        }
    }
    // Kept for reference, appended to what earlier imports left (never overwritten).
    let done = dir.join("clients.imported.txt");
    let mut all = std::fs::read_to_string(&done).unwrap_or_default();
    if !all.is_empty() && !all.ends_with('\n') {
        all.push('\n');
    }
    all.push_str(&text);
    if let Err(e) = std::fs::write(&done, all).and_then(|()| std::fs::remove_file(&path)) {
        warn!("could not move clients.txt to clients.imported.txt after import: {e}");
    }
}

/// Applies `settings.txt` from the app's external files folder: lines of
/// `session_settings.some.path = <json>`, e.g.
/// `session_settings.connection.stream_protocol.variant = "Tcp"`.
pub fn load_overrides(dir: Option<&Path>) {
    let Some(dir) = dir else { return };
    let Ok(text) = std::fs::read_to_string(dir.join("settings.txt")) else { return };
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let Some((path, value)) = line.split_once('=') else { continue };
        let (path, value) = (path.trim(), value.trim());
        let value: Value = serde_json::from_str(value).unwrap_or_else(|_| json!(value));
        let pair = PathValuePair { path: parse_path(path), value: value.clone() };
        match alvr_server_core::set_session_values(vec![pair]) {
            Ok(()) => info!("settings.txt: {path} = {value}"),
            Err(e) => warn!("settings.txt: could not set {path}: {e}"),
        }
    }
}

// ---------------------------------------------------------------- stream preferences

/// Stream quality choices made in the launcher, kept in `stream.json` next to the other
/// config files. They change the stream's shape, so they apply on the next connection.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct StreamPrefs {
    /// Multiple of the headset's recommended per-eye resolution (0.5 to 2.0).
    pub scale: f32,
    pub codec: Codec,
    pub bitrate_mbps: u32,
    /// Preferred refresh rate; ALVR uses the closest one the headset offers.
    pub fps: f32,
    /// TCP for the video stream instead of UDP: steadier on weak Wi-Fi, needed through adb.
    pub tcp: bool,
    /// Port of the stream socket (the control port is fixed at 9943 by the protocol).
    pub stream_port: u16,
    /// Let any headset on the network stream without being allowed first.
    pub auto_trust: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Codec {
    H264,
    Hevc,
    Av1,
}

impl Codec {
    pub const ALL: [Codec; 3] = [Codec::H264, Codec::Hevc, Codec::Av1];
    pub fn label(self) -> &'static str {
        match self {
            Codec::H264 => "H.264",
            Codec::Hevc => "HEVC",
            Codec::Av1 => "AV1",
        }
    }
    /// The MediaCodec type the encoder is created for.
    pub fn mime(self) -> &'static str {
        match self {
            Codec::H264 => "video/avc",
            Codec::Hevc => "video/hevc",
            Codec::Av1 => "video/av01",
        }
    }
    fn alvr(self) -> &'static str {
        match self {
            Codec::H264 => "H264",
            Codec::Hevc => "Hevc",
            Codec::Av1 => "AV1",
        }
    }
    fn parse(s: &str) -> Option<Codec> {
        Codec::ALL.into_iter().find(|c| c.alvr().eq_ignore_ascii_case(s))
    }
}

impl Default for StreamPrefs {
    fn default() -> Self {
        // The headset's own recommended resolution, in H.264 (every headset decodes it); the
        // Stream page raises or lowers it to suit the headset and the network.
        Self { scale: 1.0, codec: Codec::H264, bitrate_mbps: 100, fps: 90.0, tcp: true, stream_port: 9944, auto_trust: false }
    }
}

fn prefs_path(dir: &Path) -> std::path::PathBuf {
    dir.join("stream.json")
}

pub fn load_prefs(dir: Option<&Path>) -> StreamPrefs {
    let d = StreamPrefs::default();
    let Some(text) = dir.and_then(|d| std::fs::read_to_string(prefs_path(d)).ok()) else { return d };
    let Ok(v) = serde_json::from_str::<Value>(&text) else { return d };
    // `hevc: bool` is the older form of `codec`.
    let codec = v["codec"].as_str().and_then(Codec::parse).unwrap_or(match v["hevc"].as_bool() {
        Some(true) => Codec::Hevc,
        Some(false) => Codec::H264,
        None => d.codec,
    });
    StreamPrefs {
        scale: v["scale"].as_f64().map_or(d.scale, |x| x as f32).clamp(0.5, 2.0),
        codec,
        bitrate_mbps: v["bitrate_mbps"].as_u64().map_or(d.bitrate_mbps, |x| x as u32).clamp(5, 500),
        fps: v["fps"].as_f64().map_or(d.fps, |x| x as f32),
        tcp: v["tcp"].as_bool().unwrap_or(d.tcp),
        stream_port: v["stream_port"].as_u64().and_then(|p| u16::try_from(p).ok()).filter(|p| *p >= 1024).unwrap_or(d.stream_port),
        auto_trust: v["auto_trust"].as_bool().unwrap_or(d.auto_trust),
    }
}

pub fn save_prefs(dir: Option<&Path>, p: &StreamPrefs) {
    let Some(dir) = dir else { return };
    let v = json!({
        "scale": p.scale, "codec": p.codec.alvr(), "bitrate_mbps": p.bitrate_mbps, "fps": p.fps,
        "tcp": p.tcp, "stream_port": p.stream_port, "auto_trust": p.auto_trust,
    });
    if let Err(e) = std::fs::write(prefs_path(dir), serde_json::to_string_pretty(&v).unwrap()) {
        warn!("could not save stream.json: {e}");
    }
}

pub fn apply_prefs(p: &StreamPrefs) {
    let values = [
        ("session_settings.video.preferred_codec.variant", json!(p.codec.alvr())),
        ("session_settings.video.transcoding_view_resolution.variant", json!("Scale")),
        ("session_settings.video.transcoding_view_resolution.Scale", json!(p.scale)),
        ("session_settings.video.emulated_headset_view_resolution.variant", json!("Scale")),
        ("session_settings.video.emulated_headset_view_resolution.Scale", json!(p.scale)),
        ("session_settings.video.bitrate.mode.variant", json!("ConstantMbps")),
        ("session_settings.video.bitrate.mode.ConstantMbps", json!(p.bitrate_mbps)),
        ("session_settings.video.preferred_fps", json!(p.fps)),
        ("session_settings.connection.stream_protocol.variant", json!(if p.tcp { "Tcp" } else { "Udp" })),
        ("session_settings.connection.stream_port", json!(p.stream_port)),
        ("session_settings.connection.client_discovery.content.auto_trust_clients", json!(p.auto_trust)),
    ];
    for (path, value) in values {
        let pair = PathValuePair { path: parse_path(path), value: value.clone() };
        if let Err(e) = alvr_server_core::set_session_values(vec![pair]) {
            warn!("could not set {path}: {e}");
        }
    }
    info!("stream prefs: {p:?}");
}

// ---------------------------------------------------------------- headsets

/// One headset ALVR knows about, as the launcher lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Headset {
    /// ALVR's key for the headset.
    pub hostname: String,
    /// Every ALVR entry merged into this one (the same device found by discovery and added
    /// by IP shows up twice in ALVR's list).
    pub keys: Vec<String>,
    /// What the headset calls itself ("Quest 2", "Pico 4"...), once it has connected.
    pub name: String,
    pub ip: Option<std::net::IpAddr>,
    pub manual: bool,
    pub trusted: bool,
    pub streaming: bool,
}

pub fn headsets() -> Vec<Headset> {
    use alvr_common::ConnectionState as S;
    let entries = alvr_server_core::client_list().into_iter().map(|(hostname, c)| Headset {
        name: if c.display_name == "Unknown" { String::new() } else { c.display_name.clone() },
        ip: c.current_ip.or_else(|| c.manual_ips.iter().next().copied()),
        manual: !c.manual_ips.is_empty(),
        trusted: c.trusted,
        streaming: matches!(c.connection_state, S::Streaming),
        keys: vec![hostname.clone()],
        hostname,
    });
    // One row per address; the row shows the entry that is streaming, else a named one.
    let rank = |h: &Headset| (h.streaming, !h.name.is_empty(), h.trusted);
    let mut out: Vec<Headset> = Vec::new();
    for h in entries {
        match out.iter_mut().find(|o| o.ip.is_some() && o.ip == h.ip) {
            Some(o) => {
                let mut keys = std::mem::take(&mut o.keys);
                keys.extend(h.keys.iter().cloned());
                let manual = o.manual || h.manual;
                if rank(&h) > rank(o) {
                    *o = h;
                }
                o.keys = keys;
                o.manual = manual;
            }
            None => out.push(h),
        }
    }
    out
}

pub enum HeadsetAction {
    Allow(Vec<String>),
    Forget(Vec<String>),
    Add(std::net::IpAddr),
}

pub fn headset_action(a: HeadsetAction) {
    use alvr_packets::ClientListAction as A;
    match a {
        HeadsetAction::Allow(keys) => {
            for h in keys {
                info!("allowing headset {h}");
                alvr_server_core::update_client(h, A::Trust);
            }
        }
        HeadsetAction::Forget(keys) => {
            for h in keys {
                info!("forgetting headset {h}");
                alvr_server_core::update_client(h, A::RemoveEntry);
            }
        }
        HeadsetAction::Add(ip) => {
            let name = format!("headset-{ip}");
            alvr_server_core::add_manual_client(name.clone(), vec![ip]);
            info!("manual headset {name}");
        }
    }
}

/// What the connected headset offers, from its handshake.
pub fn connected_headset() -> Option<alvr_server_core::HeadsetInfo> {
    alvr_server_core::connected_headset()
}

/// The constant bitrate chosen in the settings, in bits per second.
pub fn bitrate_bps() -> u32 {
    match alvr_server_core::settings().video.bitrate.mode {
        alvr_session::BitrateMode::ConstantMbps(m) => (m as u32).saturating_mul(1_000_000),
        _ => 30_000_000,
    }
}

/// How the headset is reached: the ALVR control socket (port 9943) goes to 127.0.0.1 when
/// it runs through the PC's adb relay over USB, to the headset's own address over Wi-Fi.
pub fn link_kind() -> &'static str {
    for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let Ok(t) = std::fs::read_to_string(table) else { continue };
        for line in t.lines().skip(1) {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() > 3 && f[2].ends_with(":26D7") && f[3] == "01" {
                let ip = f[2].split(':').next().unwrap_or("");
                return if ip.ends_with("0100007F") { "USB" } else { "Wi-Fi" };
            }
        }
    }
    "Wi-Fi"
}
