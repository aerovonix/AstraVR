//! Hardware video encoding with MediaCodec, fed by GLES through an input surface.

use crate::gfx::{EyeTarget, Gfx, StereoFrame};
use alvr_common::anyhow::{anyhow, Context, Result};
use alvr_server_core::ServerCoreContext;
use alvr_session::CodecType;
use glow::HasContext;
use khronos_egl as egl;
use log::{info, warn};
use ndk::media::{
    media_codec::{DequeuedOutputBufferInfoResult, MediaCodec, MediaCodecDirection},
    media_format::MediaFormat,
};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

const COLOR_FORMAT_SURFACE: i32 = 0x7F00_0789;
const BUFFER_FLAG_KEY_FRAME: u32 = 1;
const BUFFER_FLAG_CODEC_CONFIG: u32 = 2;
const BITRATE_MODE_CBR: i32 = 2;

struct SharedCodec(MediaCodec);
// AMediaCodec is internally synchronized; output draining on another thread is the
// documented usage pattern.
unsafe impl Send for SharedCodec {}
unsafe impl Sync for SharedCodec {}

pub struct Stream {
    codec: Arc<SharedCodec>,
    surface: egl::Surface,
    target: EyeTarget,
    running: Arc<AtomicBool>,
    /// Set by the drain thread when the codec stops answering (its media process died).
    failed: Arc<AtomicBool>,
    drain: Option<JoinHandle<()>>,
    /// Encoder timestamps are microseconds; the client needs the exact nanosecond value back.
    pending: Arc<Mutex<VecDeque<Duration>>>,
    pub bitrate_bps: u32,
    /// Display interval of the headset (1 / refresh rate).
    pub frame_interval: Duration,
    pub encoder_name: String,
    /// Frames skipped because the encoder was backed up.
    pub skipped: u32,
    width: i32,
    height: i32,
    last_pts_us: i64,
}

impl Stream {
    pub fn start(core: &Arc<ServerCoreContext>, gfx: &mut Gfx) -> Result<Self> {
        let cfg = alvr_server_core::openvr_config();
        let eye_w = cfg.eye_resolution_width.max(64) as i32;
        let eye_h = cfg.eye_resolution_height.max(64) as i32;
        // Exact size: MediaCodec writes the crop window into the SPS when the size is not
        // macroblock-aligned, so the client sees exactly eye_w*2 x eye_h.
        let width = eye_w * 2;
        let height = eye_h;
        let fps = if cfg.refresh_rate > 0 { cfg.refresh_rate as f32 } else { 72.0 };
        let codec_type = match cfg.codec {
            1 => CodecType::Hevc,
            2 => CodecType::AV1,
            _ => CodecType::H264,
        };
        let mime = match codec_type {
            CodecType::H264 => "video/avc",
            CodecType::Hevc => "video/hevc",
            CodecType::AV1 => "video/av01",
        };
        let bitrate_bps = crate::session::bitrate_bps();

        let codec = MediaCodec::from_encoder_type(mime).ok_or_else(|| anyhow!("no {mime} encoder"))?;
        let encoder_name = format!(
            "{} · {}",
            match codec_type { CodecType::H264 => "H.264", CodecType::Hevc => "HEVC", CodecType::AV1 => "AV1" },
            codec.name().unwrap_or_default()
        );
        info!("Encoder {encoder_name} for {mime} {width}x{height} @ {fps} Hz");
        // Required keys first; the low-latency tuning keys are optional and some encoders
        // reject ones they do not know, so configure falls back to the required set.
        let make_format = |tuned: bool| {
            let mut fmt = MediaFormat::new();
            fmt.set_str("mime", mime);
            fmt.set_i32("width", width);
            fmt.set_i32("height", height);
            fmt.set_i32("color-format", COLOR_FORMAT_SURFACE);
            fmt.set_i32("bitrate", bitrate_bps as i32);
            fmt.set_f32("frame-rate", fps);
            // Long GOP; ALVR asks for an IDR whenever the client needs one.
            fmt.set_i32("i-frame-interval", 60);
            if tuned {
                fmt.set_i32("bitrate-mode", BITRATE_MODE_CBR);
                fmt.set_f32("operating-rate", fps);
                fmt.set_i32("priority", 0); // realtime
                fmt.set_i32("latency", 1); // emit each frame as soon as it is encoded
                fmt.set_i32("max-bframes", 0);
                if codec_type == CodecType::H264 {
                    fmt.set_i32("profile", 8); // AVCProfileHigh
                    fmt.set_i32("level", 0x10000); // AVCLevel52
                } else if codec_type == CodecType::Hevc {
                    fmt.set_i32("profile", 1); // HEVCProfileMain
                }
            }
            fmt
        };
        let mut codec = codec;
        if let Err(e) = codec.configure(&make_format(true), None, MediaCodecDirection::Encoder) {
            warn!("tuned encoder config rejected ({e}); retrying with required keys only");
            // A failed configure leaves the codec unusable; make a fresh one.
            codec = MediaCodec::from_encoder_type(mime).ok_or_else(|| anyhow!("no {mime} encoder"))?;
            codec
                .configure(&make_format(false), None, MediaCodecDirection::Encoder)
                .context("MediaCodec configure")?;
        }
        let window = codec.create_input_surface().context("createInputSurface")?;
        let surface = gfx.egl.create_surface(&window)?;
        codec.start().context("MediaCodec start")?;

        gfx.egl.make_current(surface)?;
        let target = EyeTarget::new(&gfx.gl, eye_w * 2, eye_h)?;

        let codec = Arc::new(SharedCodec(codec));
        let running = Arc::new(AtomicBool::new(true));
        let failed = Arc::new(AtomicBool::new(false));
        let pending = Arc::new(Mutex::new(VecDeque::new()));
        let drain = {
            let (codec, running, failed, pending, core) =
                (Arc::clone(&codec), Arc::clone(&running), Arc::clone(&failed), Arc::clone(&pending), Arc::clone(core));
            thread::Builder::new()
                .name("encoder-drain".into())
                .spawn(move || {
                    drain_loop(&codec.0, &running, &pending, &core, codec_type);
                    failed.store(running.load(Ordering::SeqCst), Ordering::SeqCst);
                })?
        };

        Ok(Self {
            codec, surface, target, running, failed, drain: Some(drain), pending, bitrate_bps,
            frame_interval: Duration::from_secs_f32(1.0 / fps),
            encoder_name,
            skipped: 0,
            width, height, last_pts_us: -1,
        })
    }

    /// The codec has died (for example its media process crashed): stop this stream and
    /// start a new one.
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::SeqCst)
    }

    pub fn eye_target(&self) -> &EyeTarget {
        &self.target
    }

    pub fn request_idr(&self) {
        let mut p = MediaFormat::new();
        p.set_i32("request-sync", 0);
        if let Err(e) = self.codec.0.set_parameters(p) {
            warn!("IDR request failed: {e}");
        }
    }

    pub fn set_bitrate(&mut self, bps: f32) {
        let bps = bps.clamp(2_000_000.0, 150_000_000.0) as u32;
        if bps.abs_diff(self.bitrate_bps) < self.bitrate_bps / 20 {
            return;
        }
        let mut p = MediaFormat::new();
        p.set_i32("video-bitrate", bps as i32);
        if self.codec.0.set_parameters(p).is_ok() {
            self.bitrate_bps = bps;
        }
    }

    pub fn render_and_submit(
        &mut self,
        gfx: &Gfx,
        frame: &StereoFrame,
        scene_time: f32,
        target_ts: Duration,
    ) -> Result<()> {
        let pts_us = target_ts.as_micros() as i64;
        if pts_us <= self.last_pts_us {
            return Ok(()); // the encoder drops non-increasing timestamps anyway
        }
        // Back-pressure: if frames are piling up in the encoder (the network or the headset's
        // decoder is not keeping up), skip this one instead of blocking in eglSwapBuffers,
        // which can stall the whole render loop for seconds.
        if self.pending.lock().unwrap().len() >= 3 {
            self.skipped += 1;
            return Ok(());
        }
        self.last_pts_us = pts_us;

        gfx.egl.make_current(self.surface)?;
        gfx.render_stereo(&self.target, frame, scene_time);
        unsafe {
            gfx.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gfx.gl.viewport(0, 0, self.width, self.height);
        }
        gfx.blit(self.target.texture, [0.0, 0.0, 1.0, 1.0]);

        self.pending.lock().unwrap().push_back(target_ts);
        gfx.egl.set_presentation_time(self.surface, target_ts.as_nanos() as i64);
        gfx.egl.swap(self.surface)
    }

    pub fn stop(mut self, gfx: &mut Gfx) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(t) = self.drain.take() {
            t.join().ok();
        }
        gfx.egl.make_current_pbuffer();
        self.target.destroy(&gfx.gl);
        gfx.egl.destroy_surface(self.surface);
        self.codec.0.stop().ok();
        info!("Encoder stopped");
    }
}

fn drain_loop(
    codec: &MediaCodec,
    running: &AtomicBool,
    pending: &Mutex<VecDeque<Duration>>,
    core: &ServerCoreContext,
    codec_type: CodecType,
) {
    // A codec whose media process has died fails every call from then on; a lone error is
    // retried, a run of them ends the loop (and the caller rebuilds the encoder).
    let mut errors = 0;
    while running.load(Ordering::SeqCst) {
        let r = codec.dequeue_output_buffer(Duration::from_millis(10));
        if r.is_ok() {
            errors = 0;
        }
        match r {
            Ok(DequeuedOutputBufferInfoResult::Buffer(buf)) => {
                let info = *buf.info();
                let (off, size) = (info.offset() as usize, info.size() as usize);
                let data = buf.buffer().get(off..off + size).map(|s| s.to_vec());
                let flags = info.flags();
                codec.release_output_buffer(buf, false).ok();
                let Some(data) = data else { continue };

                if flags & BUFFER_FLAG_CODEC_CONFIG != 0 {
                    info!("Codec config: {} bytes", data.len());
                    core.set_video_config_nals(data, codec_type);
                    continue;
                }
                let pts_us = info.presentation_time_us();
                let ts = {
                    let mut q = pending.lock().unwrap();
                    // Drop entries for frames the encoder skipped.
                    while q.front().is_some_and(|t| (t.as_micros() as i64) < pts_us) {
                        q.pop_front();
                    }
                    match q.front() {
                        Some(t) if t.as_micros() as i64 == pts_us => q.pop_front().unwrap(),
                        _ => Duration::from_micros(pts_us as u64),
                    }
                };
                core.send_video_nal(ts, data, flags & BUFFER_FLAG_KEY_FRAME != 0);
            }
            Ok(_) => {} // try again later / format or buffers changed
            Err(e) => {
                errors += 1;
                if errors == 1 || errors == 20 {
                    warn!("dequeue_output_buffer: {e}");
                }
                if errors >= 20 {
                    warn!("the encoder stopped working; it will be restarted");
                    return;
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
    }
}
