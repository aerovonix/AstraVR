//! Game audio for the headset: the Harbor's music and ambience, interface sounds, and app
//! audio that the window helper captures, mixed and sent to ALVR as 48 kHz stereo in 10 ms
//! chunks.

use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Read},
    net::TcpListener,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const RATE: usize = 48000;
const CHUNK: usize = RATE / 100; // frames per 10 ms
/// App audio buffered beyond this is dropped to keep latency down.
const MAX_APP_LAG: usize = RATE * 12 / 100;

/// Interface sounds, in `assets/audio/ui`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sfx {
    Hover,
    Press,
    Release,
    Back,
    Grab,
    Drop,
    Open,
    Close,
    Success,
    Error,
    Key,
    KeyAlt,
    KeyDelete,
    KeyEnter,
    Scroll,
}

impl Sfx {
    pub const ALL: [Sfx; 15] = [
        Sfx::Hover, Sfx::Press, Sfx::Release, Sfx::Back, Sfx::Grab, Sfx::Drop, Sfx::Open, Sfx::Close,
        Sfx::Success, Sfx::Error, Sfx::Key, Sfx::KeyAlt, Sfx::KeyDelete, Sfx::KeyEnter, Sfx::Scroll,
    ];

    pub fn asset(self) -> &'static std::ffi::CStr {
        match self {
            Sfx::Hover => c"audio/ui/hover.ogg",
            Sfx::Press => c"audio/ui/press.ogg",
            Sfx::Release => c"audio/ui/release.ogg",
            Sfx::Back => c"audio/ui/back.ogg",
            Sfx::Grab => c"audio/ui/grab.ogg",
            Sfx::Drop => c"audio/ui/drop.ogg",
            Sfx::Open => c"audio/ui/open.ogg",
            Sfx::Close => c"audio/ui/close.ogg",
            Sfx::Success => c"audio/ui/success.ogg",
            Sfx::Error => c"audio/ui/error.ogg",
            Sfx::Key => c"audio/ui/key.ogg",
            Sfx::KeyAlt => c"audio/ui/key_alt.ogg",
            Sfx::KeyDelete => c"audio/ui/key_delete.ogg",
            Sfx::KeyEnter => c"audio/ui/key_enter.ogg",
            Sfx::Scroll => c"audio/ui/scroll.ogg",
        }
    }

    /// Hover and key sounds come in quick runs; keep them under the clicks.
    fn gain(self) -> f32 {
        match self {
            Sfx::Hover | Sfx::Scroll => 0.45,
            Sfx::Key | Sfx::KeyAlt | Sfx::KeyDelete => 0.6,
            _ => 0.8,
        }
    }
}

/// Sounds playing at once; the oldest is cut when a new one would exceed this.
const MAX_VOICES: usize = 10;

struct Voice {
    clip: usize,
    pos: usize,
    l: f32,
    r: f32,
}

pub struct Audio {
    /// Interface sounds are on.
    pub sfx_on: AtomicBool,
    sfx: Mutex<Vec<(Sfx, f32)>>,
    pub env_on: AtomicBool,
    env_volume: AtomicU32,
    /// The Harbor scene is showing (its sound only plays there).
    pub harbor: AtomicBool,
    /// Where the head faces, in radians (positive turning right), for placing the blips.
    head_yaw: AtomicU32,
    app: Mutex<VecDeque<i16>>,
    pub port: u16,
    pub token: String,
}

impl Audio {
    pub fn set_env_volume(&self, v: f32) {
        self.env_volume.store(v.to_bits(), Ordering::Relaxed);
    }
    fn env_volume(&self) -> f32 {
        f32::from_bits(self.env_volume.load(Ordering::Relaxed))
    }
    pub fn set_head_yaw(&self, yaw: f32) {
        self.head_yaw.store(yaw.to_bits(), Ordering::Relaxed);
    }

    /// Plays an interface sound; `pan` runs from -1 (left) to 1 (right).
    pub fn play(&self, s: Sfx, pan: f32) {
        if self.sfx_on.load(Ordering::Relaxed) {
            self.sfx.lock().unwrap().push((s, pan.clamp(-1.0, 1.0)));
        }
    }
}

/// Starts the mixer. `loops` are Ogg Vorbis files with a gain each; `clips` holds the
/// file for each of `Sfx::ALL`, in order; `blips` the ambience's, in `ambience` file order
/// (empty: no blips).
pub fn start(loops: Vec<(Vec<u8>, f32)>, clips: Vec<Option<Vec<u8>>>, blips: Vec<Option<Vec<u8>>>) -> std::io::Result<Arc<Audio>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let mut tok = [0u8; 16];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        f.read_exact(&mut tok).ok();
    }
    let audio = Arc::new(Audio {
        sfx_on: AtomicBool::new(true),
        sfx: Mutex::new(Vec::new()),
        env_on: AtomicBool::new(true),
        env_volume: AtomicU32::new(0.6f32.to_bits()),
        harbor: AtomicBool::new(true),
        head_yaw: AtomicU32::new(0f32.to_bits()),
        app: Mutex::new(VecDeque::new()),
        port: listener.local_addr()?.port(),
        token: tok.iter().map(|b| format!("{b:02x}")).collect(),
    });

    // App audio from the window helper.
    let a = Arc::clone(&audio);
    thread::Builder::new().name("app-audio".into()).spawn(move || {
        for conn in listener.incoming() {
            let Ok(conn) = conn else { continue };
            let mut r = BufReader::new(conn);
            let mut line = String::new();
            if r.read_line(&mut line).is_err() || line.trim() != a.token {
                log::warn!("app audio: rejected a connection without the token");
                continue;
            }
            log::info!("app audio connected");
            let mut buf = [0u8; 3840];
            let (mut bytes, mut peak, mut since) = (0usize, 0i16, Instant::now());
            loop {
                match r.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        bytes += n;
                        for b in buf[..n & !1].chunks_exact(2) {
                            peak = peak.max(i16::from_le_bytes([b[0], b[1]]).saturating_abs());
                        }
                        if since.elapsed() > Duration::from_secs(5) {
                            log::info!("app audio: {:.0} kB/s, peak {:.0}%", bytes as f32 / 1024.0 / since.elapsed().as_secs_f32(), peak as f32 / 327.67);
                            (bytes, peak, since) = (0, 0, Instant::now());
                        }
                        let mut q = a.app.lock().unwrap();
                        q.extend(buf[..n & !1].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
                        let excess = q.len().saturating_sub(MAX_APP_LAG * 2);
                        q.drain(..excess & !1);
                    }
                }
            }
            a.app.lock().unwrap().clear();
            log::info!("app audio disconnected");
        }
    })?;

    // Mixer.
    let a = Arc::clone(&audio);
    thread::Builder::new().name("audio-mix".into()).spawn(move || {
        let t0 = Instant::now();
        let mut tracks: Vec<LoopTrack> = loops
            .into_iter()
            .filter_map(|(bytes, gain)| match LoopTrack::new(bytes, gain) {
                Ok(t) => Some(t),
                Err(e) => {
                    log::warn!("audio loop: {e}");
                    None
                }
            })
            .collect();
        let clips: Vec<Vec<f32>> = clips
            .into_iter()
            .zip(Sfx::ALL)
            .map(|(bytes, s)| match bytes.as_deref().map(decode) {
                Some(Ok(v)) => v,
                Some(Err(e)) => {
                    log::warn!("sound {s:?}: {e}");
                    Vec::new()
                }
                None => {
                    log::warn!("sound {s:?}: missing");
                    Vec::new()
                }
            })
            .collect();
        // Blips are mono: keep the left channel of what `decode` gives.
        let blips: Vec<Vec<f32>> = blips
            .into_iter()
            .map(|b| b.as_deref().and_then(|b| decode(b).ok()).map_or(Vec::new(), |v| v.iter().step_by(2).copied().collect()))
            .collect();
        let blip_count = blips.iter().filter(|c| !c.is_empty()).count();
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
        let mut ambience = crate::ambience::Ambience::new(if blip_count > 0 { blips } else { Vec::new() }, seed);
        let mut amb = vec![0f32; CHUNK * 2];
        log::info!(
            "audio: {} loops, {} interface sounds, {} blips ready in {:.1} s",
            tracks.len(),
            clips.iter().filter(|c| !c.is_empty()).count(),
            blip_count,
            t0.elapsed().as_secs_f32()
        );
        let mut voices: Vec<Voice> = Vec::new();
        let mut last_start = [None::<Instant>; Sfx::ALL.len()];
        let mut out = vec![0i16; CHUNK * 2];
        // Environment fade: linear in time, shaped with smoothstep so it eases in and out.
        // Out over 1.5 s (an app window opened), in over 2 s.
        let mut env_fade = 0.0f32; // 0..1 progress towards fully audible
        let mut env_level = 0.0f32; // volume target the fade runs towards
        let mut app_primed = false;
        let mut next = Instant::now();
        loop {
            next += Duration::from_millis(10);
            let now = Instant::now();
            if next > now {
                thread::sleep(next - now);
            } else if now - next > Duration::from_millis(100) {
                next = now; // fell far behind (e.g. suspended): don't burst
            }
            for (s, pan) in a.sfx.lock().unwrap().drain(..) {
                let i = Sfx::ALL.iter().position(|x| *x == s).unwrap_or(0);
                // The same sound twice within 40 ms is one event seen twice (hover flicker).
                if clips[i].is_empty() || last_start[i].is_some_and(|t| now.duration_since(t) < Duration::from_millis(40)) {
                    continue;
                }
                last_start[i] = Some(now);
                if voices.len() >= MAX_VOICES {
                    voices.remove(0);
                }
                // Constant-power pan, unity in the middle.
                let th = (pan * 0.5 + 0.5) * std::f32::consts::FRAC_PI_2;
                let g = s.gain() * std::f32::consts::SQRT_2;
                voices.push(Voice { clip: i, pos: 0, l: th.cos() * g, r: th.sin() * g });
            }
            let audible = a.env_on.load(Ordering::Relaxed) && a.harbor.load(Ordering::Relaxed);
            env_level = a.env_volume();
            // The fade moves less than 1% per chunk, so the blips take its value at the start.
            {
                let f = env_fade;
                amb.fill(0.0);
                ambience.mix(&mut amb, env_level * f * f * (3.0 - 2.0 * f), f32::from_bits(a.head_yaw.load(Ordering::Relaxed)));
            }
            let mut app = a.app.lock().unwrap();
            // Wait for 30 ms of app audio after an underrun before playing it again.
            if app.len() >= CHUNK * 2 * 3 {
                app_primed = true;
            } else if app.len() < CHUNK * 2 {
                app_primed = false;
            }
            for i in 0..CHUNK {
                env_fade = if audible {
                    (env_fade + 1.0 / (RATE as f32 * 2.0)).min(1.0)
                } else {
                    (env_fade - 1.0 / (RATE as f32 * 1.5)).max(0.0)
                };
                let env_gain = env_level * env_fade * env_fade * (3.0 - 2.0 * env_fade);
                let mut l = 0.0f32;
                let mut r = 0.0f32;
                // Loops keep moving while silent, so they come back where they would be.
                for t in &mut tracks {
                    let [tl, tr] = t.frame();
                    l += tl * t.gain;
                    r += tr * t.gain;
                }
                l = l * env_gain + amb[2 * i];
                r = r * env_gain + amb[2 * i + 1];
                for v in &mut voices {
                    let c = &clips[v.clip];
                    if v.pos + 1 < c.len() {
                        l += c[v.pos] * v.l;
                        r += c[v.pos + 1] * v.r;
                        v.pos += 2;
                    }
                }
                if app_primed {
                    l += app.pop_front().unwrap_or(0) as f32 / 32768.0;
                    r += app.pop_front().unwrap_or(0) as f32 / 32768.0;
                }
                out[2 * i] = (l.clamp(-1.0, 1.0) * 32767.0) as i16;
                out[2 * i + 1] = (r.clamp(-1.0, 1.0) * 32767.0) as i16;
            }
            drop(app);
            voices.retain(|v| v.pos + 1 < clips[v.clip].len());
            if !alvr_server_core::push_game_audio(&out) {
                a.app.lock().unwrap().clear();
            }
        }
    })?;
    Ok(audio)
}

type OggReader = lewton::inside_ogg::OggStreamReader<std::io::Cursor<Arc<[u8]>>>;

/// A looping Ogg Vorbis track, decoded as it plays (a long bed fully decoded would take
/// tens of megabytes), and resampled to 48 kHz by linear interpolation if it isn't.
struct LoopTrack {
    data: Arc<[u8]>,
    reader: OggReader,
    gain: f32,
    /// Source frames per output frame.
    step: f64,
    frac: f64,
    prev: [f32; 2],
    next: [f32; 2],
    decoded: VecDeque<[f32; 2]>,
}

impl LoopTrack {
    fn new(bytes: Vec<u8>, gain: f32) -> Result<Self, String> {
        let data: Arc<[u8]> = bytes.into();
        let reader = Self::open(&data)?;
        let step = reader.ident_hdr.audio_sample_rate as f64 / RATE as f64;
        let mut t = Self { data, reader, gain, step, frac: 0.0, prev: [0.0; 2], next: [0.0; 2], decoded: VecDeque::new() };
        // Check that it decodes to something before trusting it in the loop.
        t.fill()?;
        t.prev = t.source();
        t.next = t.source();
        Ok(t)
    }

    fn open(data: &Arc<[u8]>) -> Result<OggReader, String> {
        lewton::inside_ogg::OggStreamReader::new(std::io::Cursor::new(Arc::clone(data))).map_err(|e| e.to_string())
    }

    /// Decodes until there is audio, going back to the start at the end of the file.
    fn fill(&mut self) -> Result<(), String> {
        let mut restarts = 0;
        while self.decoded.is_empty() {
            match self.reader.read_dec_packet_itl() {
                Ok(Some(pkt)) => {
                    let ch = (self.reader.ident_hdr.audio_channels as usize).max(1);
                    self.decoded.extend(pkt.chunks_exact(ch).map(|f| {
                        let l = f[0] as f32 / 32768.0;
                        [l, if ch > 1 { f[1] as f32 / 32768.0 } else { l }]
                    }));
                }
                Ok(None) | Err(_) => {
                    restarts += 1;
                    if restarts > 2 {
                        return Err("no audio in the file".into());
                    }
                    self.reader = Self::open(&self.data)?;
                }
            }
        }
        Ok(())
    }

    fn source(&mut self) -> [f32; 2] {
        if self.fill().is_err() {
            return [0.0; 2];
        }
        self.decoded.pop_front().unwrap_or([0.0; 2])
    }

    fn frame(&mut self) -> [f32; 2] {
        let f = self.frac as f32;
        let out = [self.prev[0] + (self.next[0] - self.prev[0]) * f, self.prev[1] + (self.next[1] - self.prev[1]) * f];
        self.frac += self.step;
        while self.frac >= 1.0 {
            self.frac -= 1.0;
            self.prev = self.next;
            self.next = self.source();
        }
        out
    }
}

/// Decodes an Ogg Vorbis file to interleaved stereo f32 at 48 kHz.
fn decode(bytes: &[u8]) -> Result<Vec<f32>, String> {
    let mut r = lewton::inside_ogg::OggStreamReader::new(std::io::Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let rate = r.ident_hdr.audio_sample_rate as usize;
    let ch = r.ident_hdr.audio_channels as usize;
    let mut st: Vec<f32> = Vec::new();
    while let Some(pkt) = r.read_dec_packet_itl().map_err(|e| e.to_string())? {
        for f in pkt.chunks_exact(ch) {
            let l = f[0] as f32 / 32768.0;
            let rr = if ch > 1 { f[1] as f32 / 32768.0 } else { l };
            st.push(l);
            st.push(rr);
        }
    }
    if st.len() < 4 {
        return Err("empty".into());
    }
    if rate == RATE {
        return Ok(st);
    }
    // Linear resample to 48 kHz.
    let frames = st.len() / 2;
    let out_frames = frames * RATE / rate;
    let mut out = Vec::with_capacity(out_frames * 2);
    for i in 0..out_frames {
        let x = i as f64 * rate as f64 / RATE as f64;
        let i0 = x as usize % frames;
        let i1 = (i0 + 1) % frames;
        let f = (x - x.floor()) as f32;
        for c in 0..2 {
            out.push(st[2 * i0 + c] * (1.0 - f) + st[2 * i1 + c] * f);
        }
    }
    Ok(out)
}
