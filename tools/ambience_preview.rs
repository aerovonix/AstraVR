//! Renders the Harbor ambience offline with the host's own blip engine, for listening on a
//! computer. `sounds-src/menu/preview_ambience.py` prepares the inputs and runs this.
//!
//! ambience_preview <dir> <seconds> <out.wav>
//!   <dir>/bed.f32           interleaved stereo f32, 48 kHz (the menu bed)
//!   <dir>/<kind>_<note>.f32 mono f32 blips, as in assets/audio/blips
//! The listener turns slowly (one full turn a minute) to show the blips staying in place.

#[path = "../host/src/ambience.rs"]
mod ambience;

use std::{fs, io::Write};

fn read_f32(path: &std::path::Path) -> Vec<f32> {
    fs::read(path)
        .map(|b| b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
        .unwrap_or_default()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dir = std::path::Path::new(&args[1]);
    let seconds: f32 = args[2].parse().unwrap();
    let bed = read_f32(&dir.join("bed.f32"));
    let mut clips = Vec::new();
    for kind in ambience::KINDS {
        for n in ambience::NOTES {
            clips.push(read_f32(&dir.join(format!("{kind}_{n}.f32"))));
        }
    }
    // As the host mixes them: the music loop at 0.55, both scaled by the environment volume.
    let env = 0.6f32;
    let mut amb = ambience::Ambience::new(clips, 0x5eed);
    let frames = (seconds * 48000.0) as usize;
    let mut out = Vec::with_capacity(frames * 2);
    let mut chunk = [0f32; 960];
    for c in 0..frames / 480 {
        chunk.fill(0.0);
        let yaw = (c as f32 * 0.01 / 60.0) * std::f32::consts::TAU;
        amb.mix(&mut chunk, env, yaw);
        for f in 0..480 {
            let i = (c * 480 + f) % (bed.len() / 2);
            for s in 0..2 {
                out.push(bed[2 * i + s] * 0.55 * env + chunk[2 * f + s]);
            }
        }
    }
    let peak = out.iter().fold(0f32, |m, x| m.max(x.abs()));
    let mut w = fs::File::create(&args[3]).unwrap();
    let data = out.len() as u32 * 2;
    w.write_all(b"RIFF").unwrap();
    w.write_all(&(36 + data).to_le_bytes()).unwrap();
    w.write_all(b"WAVEfmt ").unwrap();
    for v in [16u32.to_le_bytes(), [1, 0, 2, 0], 48000u32.to_le_bytes(), (48000u32 * 4).to_le_bytes()] {
        w.write_all(&v).unwrap();
    }
    w.write_all(&[4, 0, 16, 0]).unwrap();
    w.write_all(b"data").unwrap();
    w.write_all(&data.to_le_bytes()).unwrap();
    let pcm: Vec<u8> = out.iter().flat_map(|x| ((x.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()).collect();
    w.write_all(&pcm).unwrap();
    println!("{seconds} s, peak {peak:.3}");
}
