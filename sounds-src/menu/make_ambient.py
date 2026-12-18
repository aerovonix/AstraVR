"""
make_ambient.py

Turns the composed theme into the Harbor's ambient bed, and renders the glass blips that the
host scatters around the listener.

1. Mixes the pad, drone and lead stems from compose_menu.py (run that first).
2. Paulstretches the mix 3x: long windows with randomised phases smear the melody into
   slowly shifting chords. Input and output are both treated as circular, so the stretched
   loop is still seamless.
3. Adds a long, dark reverb by circular convolution (the tail wraps onto the start).
4. Writes assets/audio/menu_loop.ogg.
5. Renders the blips through Vital into assets/audio/blips/*.ogg (mono: the host places
   each one in the room and runs them through its own reverb).

Needs what compose_menu.py needs.
"""
import copy, os, sys
import numpy as np
import soundfile as sf

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.dirname(HERE))
import compose_menu as cm  # noqa: E402

SR = cm.SR
OUT = os.path.join(HERE, "out")
ASSETS = os.path.join(HERE, "..", "..", "assets", "audio")
STRETCH = 3
WINDOW = 1 << 16  # ~1.4 s: long windows, smooth result


def write_ogg(path, a):
    """a: (channels, samples). Blocks, because libsndfile's Vorbis encoder overflows the
    stack on large writes on Windows."""
    a = np.atleast_2d(a)
    with sf.SoundFile(path, "w", SR, a.shape[0], format="OGG", subtype="VORBIS", compression_level=0.35) as f:
        for k in range(0, a.shape[1], 4096):
            f.write(a[:, k:k + 4096].T)


def paulstretch(x, stretch, w, rng):
    """Circular Paulstretch of one channel."""
    n = len(x)
    out_n = n * stretch
    hop = w // 2
    frames = out_n // hop
    t = np.linspace(-1, 1, w)
    win = (1 - t * t) ** 1.25
    out = np.zeros(out_n)
    idx = np.arange(w)
    for f in range(frames):
        start_in = int(f * hop / stretch)
        seg = x[(start_in + idx) % n] * win
        mag = np.abs(np.fft.rfft(seg))
        ph = rng.uniform(0, 2 * np.pi, len(mag))
        y = np.fft.irfft(mag * np.exp(1j * ph), w) * win
        o = (f * hop + idx) % out_n
        np.add.at(out, o, y)
    return out


def room_ir(seconds, t60, rng):
    """Stereo noise reverb that darkens as it decays."""
    n = int(seconds * SR)
    t = np.arange(n) / SR
    ir = np.zeros((2, n))
    pre = int(0.035 * SR)
    for c in range(2):
        noise = rng.standard_normal(n)
        # Darken over time: blend a running lowpass in as the tail goes on.
        lp = np.zeros(n)
        acc = 0.0
        for i in range(0, n, 256):  # cheap time-varying one-pole, block-wise
            a = 0.25 + 0.7 * min(1.0, t[i] / (seconds * 0.6))
            blk = noise[i:i + 256]
            y = np.empty_like(blk)
            for k, v in enumerate(blk):
                acc = a * acc + (1 - a) * v
                y[k] = acc
            lp[i:i + 256] = y
        env = 10 ** (-3 * t / t60)
        ir[c, pre:] = (lp * env)[: n - pre]
    return ir / np.sqrt((ir ** 2).sum(axis=1, keepdims=True))


def circular_convolve(x, ir):
    n = x.shape[1]
    out = np.empty_like(x)
    for c in range(2):
        h = np.zeros(n)
        m = min(n, ir.shape[1])
        h[:m] = ir[c, :m]
        out[c] = np.fft.irfft(np.fft.rfft(x[c]) * np.fft.rfft(h), n)
    return out


def base():
    level = {"pad": 0.55, "drone": 0.6, "lead": 0.5}
    mix = None
    for k, g in level.items():
        a, _ = sf.read(os.path.join(OUT, f"stem_{k}.wav"))
        a = a.T / (np.max(np.abs(a)) + 1e-9) * g
        mix = a if mix is None else mix + a
    rng = np.random.default_rng(5)
    # Independent phases per channel make the stretch wide.
    stretched = np.stack([paulstretch(mix[c], STRETCH, WINDOW, rng) for c in range(2)])
    stretched /= np.max(np.abs(stretched))
    wet = circular_convolve(stretched, room_ir(10.0, 8.0, rng))
    wet /= np.max(np.abs(wet))
    bed = 0.45 * stretched + 0.75 * wet  # mostly reverb
    bed = np.tanh(bed * 1.2) / 1.2
    bed *= 0.075 / np.sqrt(np.mean(bed ** 2))
    bed = np.clip(bed, -0.97, 0.97)
    print(f"bed: {bed.shape[1] / SR:.1f} s, peak {np.max(np.abs(bed)):.3f}, wrap step {np.max(np.abs(bed[:, 0] - bed[:, -1])):.4f}")
    sf.write(os.path.join(OUT, "menu_bed.wav"), bed.T, SR, subtype="PCM_16")
    write_ogg(os.path.join(ASSETS, "menu_loop.ogg"), bed)


# ---------------------------------------------------------------- blips

PENTA = [74, 76, 78, 81, 83, 86, 88, 90, 93]  # D major pentatonic, D5..A6


def patch_glass_blip(js):
    st = js["settings"]
    js.update(preset_name="Harbor Blip Glass", author="AstraVR", comments="short glass blip, placed in the room by the host")
    st["wavetables"][0] = cm.table("Sine", [(0, cm.SINE)])
    st["wavetables"][1] = cm.table("Sine", [(0, cm.SINE)])
    st.update({
        "osc_1_on": 1, "osc_1_level": 0.6, "osc_1_unison_voices": 1, "osc_1_destination": 0,
        "osc_2_on": 1, "osc_2_level": 0.0, "osc_2_transpose": 24, "osc_2_destination": 0,   # two octaves: glassy
        "osc_3_on": 0,
        "filter_1_on": 1, "filter_1_model": 0, "filter_1_style": 0, "filter_1_cutoff": 112, "filter_1_resonance": 0.0,
        "env_1_attack": cm.t4(0.003), "env_1_decay": cm.t4(0.9), "env_1_sustain": 0.0, "env_1_release": cm.t4(0.9),
        "env_1_decay_power": -4,
        "env_2_attack": cm.t4(0.001), "env_2_decay": cm.t4(0.09), "env_2_sustain": 0.0, "env_2_release": cm.t4(0.08),
        "chorus_on": 0, "delay_on": 0,
        "reverb_on": 1, "reverb_dry_wet": 0.2, "reverb_decay_time": float(np.log2(1.2)), "reverb_size": 0.5,
        "reverb_high_shelf_gain": -3, "polyphony": 4, "velocity_track": 0.3,
    })
    cm.set_mods(st, [("env_2", "osc_2_level", 0.2, 0)])
    return js


def patch_bliss_blip(js):
    st = js["settings"]
    js.update(preset_name="Harbor Blip Bliss", author="AstraVR", comments="soft rounded blip with a slow bloom")
    st["wavetables"][0] = cm.table("Soft", [(0, cm.SOFT)])
    st.update({
        "osc_1_on": 1, "osc_1_level": 0.6, "osc_1_unison_voices": 3, "osc_1_unison_detune": 1.0,
        "osc_1_stereo_spread": 0.0, "osc_1_destination": 0, "osc_2_on": 0, "osc_3_on": 0,
        "filter_1_on": 1, "filter_1_model": 0, "filter_1_style": 0, "filter_1_cutoff": 96, "filter_1_resonance": 0.1,
        "env_1_attack": cm.t4(0.03), "env_1_decay": cm.t4(1.4), "env_1_sustain": 0.0, "env_1_release": cm.t4(1.2),
        "env_1_decay_power": -2,
        "chorus_on": 1, "chorus_dry_wet": 0.4, "chorus_mod_depth": 0.5, "delay_on": 0,
        "reverb_on": 1, "reverb_dry_wet": 0.2, "reverb_decay_time": float(np.log2(1.5)), "reverb_size": 0.5,
        "reverb_high_shelf_gain": -4, "polyphony": 4, "velocity_track": 0.3,
    })
    cm.set_mods(st, [])
    return js


def blips():
    from mido import Message
    from pedalboard import load_plugin
    v = load_plugin(cm.VST)
    base_state = cm.state_to_json(v.raw_state)
    d = os.path.join(ASSETS, "blips")
    os.makedirs(d, exist_ok=True)
    for f in os.listdir(d):
        os.remove(os.path.join(d, f))
    count = 0
    for kind, fn in (("glass", patch_glass_blip), ("bliss", patch_bliss_blip)):
        xml, blob, i, j, js = copy.deepcopy(base_state)
        fn(js)
        v.raw_state = cm.json_to_state(xml, blob, i, j, js)
        pre, dur = 4.0, 2.2
        for n in PENTA:
            msgs = [Message("note_on", note=n, velocity=80, time=pre), Message("note_off", note=n, velocity=0, time=pre + 0.1)]
            v.reset()
            a = v(msgs, duration=pre + dur, sample_rate=SR, num_channels=2, buffer_size=512, reset=True)
            mono = a[:, int(pre * SR):].mean(axis=0)
            fade = int(0.3 * SR)
            mono[-fade:] *= np.linspace(1, 0, fade) ** 2
            mono = mono / (np.max(np.abs(mono)) + 1e-9) * 0.8
            write_ogg(os.path.join(d, f"{kind}_{n}.ogg"), mono[None, :])
            count += 1
        import json
        json.dump(js, open(os.path.join(OUT, f"{js['preset_name']}.vital"), "w"))
    print(f"blips: {count} written to {os.path.normpath(d)}")


if __name__ == "__main__":
    base()
    blips()
