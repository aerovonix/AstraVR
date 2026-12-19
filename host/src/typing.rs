//! Help for typing on the VR keyboard: spelling suggestions from Android's spell checker
//! (dev.astravr.host.Spell) and voice typing with Android's speech recognizer, fed the
//! headset's microphone (dev.astravr.host.Voice).

use android_activity::AndroidApp;
use jni::{
    objects::{GlobalRef, JClass, JObject, JString},
    JNIEnv, JavaVM,
};
use std::{
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

/// SuggestionsInfo attributes.
pub const IN_DICTIONARY: i32 = 1;
pub const LOOKS_LIKE_TYPO: i32 = 2;
pub const HAS_RECOMMENDED: i32 = 4;

/// The spell checker's answer about one word.
#[derive(Clone, Debug, PartialEq)]
pub struct SpellAnswer {
    pub word: String,
    pub flags: i32,
    pub suggestions: Vec<String>,
}

impl SpellAnswer {
    /// The correction to make on its own, if the checker is confident the word is wrong.
    pub fn autocorrection(&self) -> Option<&str> {
        let sure = self.flags & LOOKS_LIKE_TYPO != 0 && self.flags & HAS_RECOMMENDED != 0 && self.flags & IN_DICTIONARY == 0;
        sure.then(|| self.suggestions.first().map(String::as_str)).flatten()
    }
}

pub enum VoiceEvent {
    Ready,
    Partial(String),
    Final(String),
    /// The speaker stopped: end the audio to get the final result.
    SpeechEnd,
    Error(i32),
    End,
}

/// Recognizer audio format (Voice.RATE, mono 16-bit).
const VOICE_RATE: u32 = 16000;

/// The open pipe into the recognizer, and the resampler from the headset's mic rate.
#[derive(Default)]
struct MicPipe {
    fd: Option<OwnedFd>,
    /// Box filter for whole-number rate ratios: running sum and count.
    sum: i32,
    n: u32,
    /// Linear interpolation otherwise: position of the next output sample (input samples,
    /// relative to the next chunk's first sample) and the previous chunk's last sample.
    pos: f64,
    prev: f32,
}

impl MicPipe {
    fn write(&mut self, rate: u32, samples: &[i16]) {
        let Some(fd) = &self.fd else { return };
        let mut out: Vec<i16> = Vec::with_capacity(samples.len() * VOICE_RATE as usize / rate.max(1) as usize + 2);
        if rate % VOICE_RATE == 0 {
            let k = rate / VOICE_RATE;
            for &s in samples {
                self.sum += s as i32;
                self.n += 1;
                if self.n == k {
                    out.push((self.sum / k as i32) as i16);
                    self.sum = 0;
                    self.n = 0;
                }
            }
        } else {
            let step = rate as f64 / VOICE_RATE as f64;
            let len = samples.len() as f64;
            while self.pos + 1.0 < len {
                let i = self.pos.floor();
                let t = (self.pos - i) as f32;
                let a = if i < 0.0 { self.prev } else { samples[i as usize] as f32 };
                let b = samples[(i + 1.0) as usize] as f32;
                out.push((a + (b - a) * t) as i16);
                self.pos += step;
            }
            self.pos -= len;
            if let Some(&l) = samples.last() {
                self.prev = l as f32;
            }
        }
        let bytes: Vec<u8> = out.iter().flat_map(|s| s.to_le_bytes()).collect();
        // Non-blocking: if the recognizer falls behind, audio is dropped, not the stream.
        let r = unsafe { libc::write(fd.as_raw_fd(), bytes.as_ptr() as *const libc::c_void, bytes.len()) };
        if r < 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EAGAIN) {
                // The recognizer closed its end: stop writing.
                self.fd = None;
            }
        }
    }
}

pub struct Typing {
    vm: JavaVM,
    spell: GlobalRef,
    voice: GlobalRef,
    activity: GlobalRef,
    mic: Arc<Mutex<MicPipe>>,
    /// Headset mic samples received so far (listening or not): shows whether the headset
    /// sends its mic at all.
    heard: Arc<AtomicU64>,
    voice_ok: bool,
}

impl Typing {
    pub fn new(app: &AndroidApp) -> Option<Self> {
        let r = (|| -> jni::errors::Result<Self> {
            let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) }?;
            let (spell, voice, activity) = {
                let mut env = vm.attach_current_thread_permanently()?;
                let act = unsafe { JObject::from_raw(app.activity_as_ptr() as jni::sys::jobject) };
                let load = |env: &mut JNIEnv, name: &str| -> jni::errors::Result<GlobalRef> {
                    env.with_local_frame(8, |env| {
                        let loader = env.call_method(&act, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?.l()?;
                        let n = env.new_string(name)?;
                        let cls = env.call_method(&loader, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;", &[(&n).into()])?.l()?;
                        env.new_global_ref(cls)
                    })
                };
                let spell = load(&mut env, "dev.astravr.host.Spell")?;
                let voice = load(&mut env, "dev.astravr.host.Voice")?;
                (spell, voice, env.new_global_ref(&act)?)
            };
            let mut t = Self { vm, spell, voice, activity, mic: Arc::default(), heard: Arc::default(), voice_ok: false };
            t.call(true, |env, c, act| env.call_static_method(c, "start", "(Landroid/content/Context;)V", &[act.into()]).map(|_| ()));
            t.voice_ok = t
                .call(false, |env, c, act| env.call_static_method(c, "available", "(Landroid/content/Context;)Z", &[act.into()])?.z())
                .unwrap_or(false);
            log::info!("voice typing: {}", if t.voice_ok { "speech recognition available" } else { "no speech recognizer" });
            Ok(t)
        })();
        match r {
            Ok(t) => Some(t),
            Err(e) => {
                log::warn!("typing help unavailable: {e}");
                None
            }
        }
    }

    /// Calls into Spell (`spell`) or Voice with the activity at hand.
    fn call<T>(&self, spell: bool, f: impl FnOnce(&mut JNIEnv, &JClass, &JObject) -> jni::errors::Result<T>) -> Option<T> {
        let mut env = self.vm.attach_current_thread_permanently().ok()?;
        let cls: &JClass = if spell { self.spell.as_obj().into() } else { self.voice.as_obj().into() };
        let act = self.activity.as_obj();
        match env.with_local_frame(8, |env| f(env, cls, act)) {
            Ok(v) => Some(v),
            Err(e) => {
                if env.exception_check().unwrap_or(false) {
                    env.exception_describe().ok();
                    env.exception_clear().ok();
                }
                log::warn!("typing: {e}");
                None
            }
        }
    }

    fn poll_string(&self, spell: bool) -> Option<String> {
        self.call(spell, |env, c, _| {
            let o = env.call_static_method(c, "poll", "()Ljava/lang/String;", &[])?.l()?;
            if o.is_null() {
                return Ok(None);
            }
            Ok(Some(env.get_string(&JString::from(o))?.into()))
        })
        .flatten()
    }

    /// Asks the spell checker about a word (answered through `poll_spell`).
    pub fn check(&self, word: &str) {
        self.call(true, |env, c, _| {
            let w = env.new_string(word)?;
            env.call_static_method(c, "check", "(Ljava/lang/String;)V", &[(&w).into()]).map(|_| ())
        });
    }

    pub fn poll_spell(&self) -> Option<SpellAnswer> {
        let s = self.poll_string(true)?;
        let mut parts = s.split('\t');
        let word = parts.next()?.to_string();
        let flags = parts.next()?.parse().ok()?;
        Some(SpellAnswer { word, flags, suggestions: parts.filter(|p| !p.is_empty()).map(String::from).collect() })
    }

    pub fn voice_available(&self) -> bool {
        self.voice_ok
    }

    /// Starts listening to the headset's microphone.
    pub fn voice_start(&self) -> bool {
        let fd = self
            .call(false, |env, c, act| env.call_static_method(c, "start", "(Landroid/content/Context;)I", &[act.into()])?.i())
            .unwrap_or(-1);
        if fd < 0 {
            return false;
        }
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
        let mut m = self.mic.lock().unwrap();
        *m = MicPipe { fd: Some(unsafe { OwnedFd::from_raw_fd(fd) }), ..Default::default() };
        true
    }

    /// Ends the utterance (the recognizer then gives its final result).
    pub fn voice_stop(&self) {
        self.mic.lock().unwrap().fd = None;
        self.call(false, |env, c, _| env.call_static_method(c, "stop", "()V", &[]).map(|_| ()));
    }

    pub fn voice_cancel(&self) {
        self.mic.lock().unwrap().fd = None;
        self.call(false, |env, c, _| env.call_static_method(c, "cancel", "()V", &[]).map(|_| ()));
    }

    pub fn poll_voice(&self) -> Option<VoiceEvent> {
        let s = self.poll_string(false)?;
        let (kind, rest) = s.split_once('\t').unwrap_or((s.as_str(), ""));
        Some(match kind {
            "ready" => VoiceEvent::Ready,
            "partial" => VoiceEvent::Partial(rest.to_string()),
            "final" => VoiceEvent::Final(rest.to_string()),
            "speechend" => VoiceEvent::SpeechEnd,
            "error" => VoiceEvent::Error(rest.parse().unwrap_or(-1)),
            _ => VoiceEvent::End,
        })
    }

    /// Ends the audio (the recognizer then gives its final result), leaving the session be.
    pub fn voice_end_audio(&self) {
        self.mic.lock().unwrap().fd = None;
    }

    /// Headset mic samples received so far.
    pub fn mic_heard(&self) -> u64 {
        self.heard.load(Ordering::Relaxed)
    }

    /// For alvr_server_core::set_microphone_sink: the headset's mic goes to the recognizer
    /// while voice typing listens, and nowhere otherwise.
    pub fn mic_sink(&self) -> alvr_server_core::MicrophoneSink {
        let mic = Arc::clone(&self.mic);
        let heard = Arc::clone(&self.heard);
        Box::new(move |rate, samples| {
            if heard.fetch_add(samples.len() as u64, Ordering::Relaxed) == 0 {
                log::info!("voice typing: the headset's mic is sending audio ({rate} Hz)");
            }
            if let Ok(mut m) = mic.lock() {
                m.write(rate, samples);
            }
        })
    }
}
