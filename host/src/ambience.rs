//! The Harbor's ambience: small glass and soft blips that appear at random spots around the
//! listener, stay put in the room as the head turns, and ring out in a large reverb.
//!
//! ALVR carries stereo only, so placement happens here: each blip is panned from its
//! direction relative to where the head faces, and muffled a little when it is behind.
//! No Android dependencies, so `tools/ambience_preview.rs` can render this exact code.

use std::f32::consts::{FRAC_PI_2, PI, SQRT_2};

const RATE: f32 = 48000.0;
/// The notes of each kind, in file order: D major pentatonic, D5 to A6.
pub const NOTES: [u8; 9] = [74, 76, 78, 81, 83, 86, 88, 90, 93];
/// Kinds, in file order: `audio/blips/<kind>_<note>.ogg`.
pub const KINDS: [&str; 2] = ["glass", "bliss"];
const MAX_BLIPS: usize = 12;
/// Levels: the blips sit about 6 dB under the bed, their reverb twice as loud as the blips.
const DRY: f32 = 0.16;
const SEND: f32 = 1.0;
const WET: f32 = 0.41;

struct Voice {
    clip: usize,
    pos: usize,
    az: f32,
    el: f32,
    gain: f32,
    /// One-pole lowpass state and coefficient (darker behind the head).
    lp: f32,
    alpha: f32,
    l: f32,
    r: f32,
}

struct Pending {
    delay: i64,
    clip: usize,
    az: f32,
    el: f32,
    gain: f32,
}

pub struct Ambience {
    clips: Vec<Vec<f32>>,
    voices: Vec<Voice>,
    pending: Vec<Pending>,
    /// Frames until the next blip (or run of blips) is scheduled.
    next: i64,
    rng: u64,
    send: Vec<f32>,
    reverb: Reverb,
}

impl Ambience {
    /// `clips`: mono 48 kHz, kind-major, one per `NOTES` entry; empty ones are skipped.
    pub fn new(clips: Vec<Vec<f32>>, seed: u64) -> Self {
        Self {
            clips,
            voices: Vec::new(),
            pending: Vec::new(),
            next: (RATE * 2.5) as i64,
            rng: seed | 1,
            send: Vec::new(),
            reverb: Reverb::new(),
        }
    }

    fn rand(&mut self) -> f32 {
        // xorshift64*
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        (self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32 / (1u64 << 24) as f32
    }

    fn range(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.rand()
    }

    /// Queues one blip, or now and then a short rising run of two or three, somewhere around
    /// the listener, and picks when the next one comes.
    fn schedule(&mut self) {
        let kinds = self.clips.len() / NOTES.len();
        if kinds == 0 {
            return;
        }
        let kind = if kinds > 1 && self.rand() > 0.6 { 1 } else { 0 };
        // Two dice: the middle of the range more often than its ends.
        let note = (((self.rand() + self.rand()) * 0.5 * NOTES.len() as f32) as usize).min(NOTES.len() - 1);
        let az = self.range(-PI, PI);
        let el = self.range(-0.1, 0.8);
        let gain = self.range(0.35, 0.8);
        let run = if self.rand() < 0.22 { 2 + (self.rand() * 2.0) as usize } else { 1 };
        let drift = self.range(0.15, 0.4) * if self.rand() < 0.5 { -1.0 } else { 1.0 };
        let mut delay = 0i64;
        for k in 0..run {
            let n = (note + k).min(NOTES.len() - 1);
            self.pending.push(Pending {
                delay,
                clip: kind * NOTES.len() + n,
                az: az + drift * k as f32,
                el,
                gain: gain * (1.0 - 0.15 * k as f32),
            });
            delay += (self.range(0.16, 0.34) * RATE) as i64;
        }
        self.next = (self.range(0.9, 3.4) * RATE) as i64;
    }

    /// Where a blip sits relative to the head: stereo gains and the lowpass coefficient.
    fn place(az: f32, el: f32, yaw: f32, gain: f32) -> (f32, f32, f32) {
        let (s, c) = (az - yaw).sin_cos();
        let ce = el.cos();
        let (x, z) = (s * ce, c * ce); // right, front
        let th = (x * 0.5 + 0.5) * FRAC_PI_2;
        let front = z * 0.5 + 0.5; // 1 ahead, 0 behind
        let g = gain * (0.75 + 0.25 * front) * SQRT_2 * DRY;
        (th.cos() * g, th.sin() * g, 0.3 + 0.7 * front.powf(0.7))
    }

    /// Adds one chunk of ambience to `out` (interleaved stereo). `level` is the environment's
    /// volume and fade (0 stops new blips; the tails still ring out). `yaw` is the head's
    /// heading in radians, positive turning right.
    pub fn mix(&mut self, out: &mut [f32], level: f32, yaw: f32) {
        let frames = out.len() / 2;
        if self.clips.is_empty() || frames == 0 {
            return;
        }
        if level > 0.02 {
            self.next -= frames as i64;
            if self.next <= 0 {
                self.schedule();
            }
        }
        let mut i = 0;
        while i < self.pending.len() {
            self.pending[i].delay -= frames as i64;
            if self.pending[i].delay > 0 {
                i += 1;
                continue;
            }
            let p = self.pending.swap_remove(i);
            if self.clips.get(p.clip).is_none_or(|c| c.is_empty()) || level <= 0.02 {
                continue;
            }
            if self.voices.len() >= MAX_BLIPS {
                self.voices.remove(0);
            }
            let (l, r, alpha) = Self::place(p.az, p.el, yaw, p.gain * level);
            self.voices.push(Voice { clip: p.clip, pos: 0, az: p.az, el: p.el, gain: p.gain, lp: 0.0, alpha, l, r });
        }

        self.send.clear();
        self.send.resize(frames, 0.0);
        for v in &mut self.voices {
            let clip = &self.clips[v.clip];
            let (tl, tr, ta) = Self::place(v.az, v.el, yaw, v.gain * level);
            let send = v.gain * level * SEND;
            let n = frames.min(clip.len() - v.pos);
            // Gains glide across the chunk so a fast head turn doesn't step.
            let inv = 1.0 / frames as f32;
            for f in 0..n {
                let t = f as f32 * inv;
                let x = clip[v.pos + f];
                v.lp += (v.alpha + (ta - v.alpha) * t) * (x - v.lp);
                out[2 * f] += v.lp * (v.l + (tl - v.l) * t);
                out[2 * f + 1] += v.lp * (v.r + (tr - v.r) * t);
                self.send[f] += x * send;
            }
            v.pos += n;
            (v.l, v.r, v.alpha) = (tl, tr, ta);
        }
        self.voices.retain(|v| v.pos < self.clips[v.clip].len());

        for f in 0..frames {
            let (l, r) = self.reverb.tick(self.send[f]);
            out[2 * f] += l * WET;
            out[2 * f + 1] += r * WET;
        }
    }
}

// ------------------------------------------------------------------- reverb
// Freeverb (Jezar's public-domain design): eight damped combs into four allpasses per side,
// the right side's delays a little longer for width. Delays are stretched past the
// original's for a bigger room, with a short predelay before the first reflections.

const COMBS: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const ALLPASSES: [usize; 4] = [556, 441, 341, 225];
const SPREAD: usize = 23;
const SIZE: f32 = 1.35;
const FEEDBACK: f32 = 0.93;
const DAMP: f32 = 0.32;
const PREDELAY: f32 = 0.045;

struct Comb {
    buf: Vec<f32>,
    i: usize,
    store: f32,
}

impl Comb {
    fn tick(&mut self, x: f32) -> f32 {
        let y = self.buf[self.i];
        self.store = y * (1.0 - DAMP) + self.store * DAMP;
        self.buf[self.i] = x + self.store * FEEDBACK;
        self.i = (self.i + 1) % self.buf.len();
        y
    }
}

struct Allpass {
    buf: Vec<f32>,
    i: usize,
}

impl Allpass {
    fn tick(&mut self, x: f32) -> f32 {
        let b = self.buf[self.i];
        self.buf[self.i] = x + b * 0.5;
        self.i = (self.i + 1) % self.buf.len();
        b - x
    }
}

struct Reverb {
    combs: [Vec<Comb>; 2],
    allpasses: [Vec<Allpass>; 2],
    pre: Vec<f32>,
    pi: usize,
}

impl Reverb {
    fn new() -> Self {
        let len = |n: usize| ((n as f32 * RATE / 44100.0 * SIZE) as usize).max(1);
        let side = |extra: usize| {
            (
                COMBS.iter().map(|&n| Comb { buf: vec![0.0; len(n + extra)], i: 0, store: 0.0 }).collect(),
                ALLPASSES.iter().map(|&n| Allpass { buf: vec![0.0; len(n + extra)], i: 0 }).collect(),
            )
        };
        let (cl, al) = side(0);
        let (cr, ar) = side(SPREAD);
        Self { combs: [cl, cr], allpasses: [al, ar], pre: vec![0.0; (PREDELAY * RATE) as usize], pi: 0 }
    }

    fn tick(&mut self, x: f32) -> (f32, f32) {
        let d = std::mem::replace(&mut self.pre[self.pi], x) * 0.015;
        self.pi = (self.pi + 1) % self.pre.len();
        let mut out = [0.0f32; 2];
        for s in 0..2 {
            let mut y = 0.0;
            for c in &mut self.combs[s] {
                y += c.tick(d);
            }
            for a in &mut self.allpasses[s] {
                y = a.tick(y);
            }
            out[s] = y;
        }
        (out[0], out[1])
    }
}
