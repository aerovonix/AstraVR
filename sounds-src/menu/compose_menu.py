"""
compose_menu.py [OUTDIR]

AstraVR's menu theme ("Harbor Lights"): four Vital patches played from the score below,
rendered headlessly through the Vital VST3 (pedalboard), mixed into a seamless loop.

Needs: Vital (VST3, free from vital.audio), and `pip install pedalboard mido numpy soundfile`.
Writes the loop as assets/audio/menu_loop.ogg, plus stems and the four .vital presets in
OUTDIR (default: this folder's `out/`), so the parts can be opened and changed in Vital.

The loop is seamless: the score is rendered three times in a row and the middle pass kept,
so reverb and delay tails at its start come from its own end. Free-running LFOs are set to
whole cycles per loop.
"""
import copy, json, os, sys
import numpy as np
import soundfile as sf

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
from vitalstate import json_to_state, state_to_json  # noqa: E402
from mido import Message  # noqa: E402
from pedalboard import load_plugin  # noqa: E402

OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(HERE, "out")
ASSET = os.path.join(HERE, "..", "..", "assets", "audio", "menu_loop.ogg")
VST = os.environ.get("VITAL_VST3", r"C:\Program Files\Common Files\VST3\Vital.vst3")
SR = 48000

BPM = 76.0
BEAT = 60.0 / BPM
BARS = 16
LOOP = BARS * 4 * BEAT  # seconds


def t4(sec):  # Vital envelope times are stored as seconds ** 0.25
    return float(sec) ** 0.25


def hz_per_loop(cycles):  # free LFO rate (log2 Hz) giving whole cycles per loop
    return float(np.log2(cycles / LOOP))


# ------------------------------------------------------------------ wavetables

def harmonic_frame(amps):
    n = np.arange(2048) / 2048
    y = sum(a * np.sin(2 * np.pi * (k + 1) * n) for k, a in enumerate(amps))
    return y / np.max(np.abs(y))


def table(name, frames):
    import base64
    b64 = lambda s: base64.b64encode(np.asarray(s, dtype="<f4").tobytes()).decode()
    return {"author": "AstraVR", "full_normalize": True, "remove_all_dc": True, "version": "1.0.0", "name": name,
            "groups": [{"components": [{"type": "Wave Source", "interpolation": 1, "interpolation_style": 1,
                                        "keyframes": [{"position": p, "wave_data": b64(s)} for p, s in frames]}]}]}


SINE = harmonic_frame([1.0])
SOFT = harmonic_frame([1.0, 0.35, 0.12, 0.05])
AIRY = harmonic_frame([(1.0 / k) * np.exp(-k / 10) for k in range(1, 40)])
GLASS = harmonic_frame([1.0, 0.1, 0.06, 0.02])  # mostly sine: a soft glass, not a bell
FLUTE = harmonic_frame([1.0, 0.18, 0.22, 0.04, 0.06])


def set_mods(st, routes):
    """routes: (source, destination, amount, bipolar)."""
    for k in range(len(st["modulations"])):
        st["modulations"][k] = {"source": "", "destination": ""}
    for n, (src, dst, amt, bip) in enumerate(routes, 1):
        st["modulations"][n - 1] = {"source": src, "destination": dst}
        st[f"modulation_{n}_amount"] = float(amt)
        st[f"modulation_{n}_bipolar"] = float(bip)
        st[f"modulation_{n}_power"] = 0.0
        st[f"modulation_{n}_stereo"] = 0.0
        st[f"modulation_{n}_bypass"] = 0.0


DOTTED_EIGHTH = 0.75 * BEAT


def patch_pad(js):
    st = js["settings"]
    js.update(preset_name="Harbor Lights Pad", author="AstraVR", comments="wide night pad")
    st["wavetables"][0] = table("Pad soft-airy", [(0, SOFT), (256, AIRY)])
    st["wavetables"][1] = table("Sine", [(0, SINE)])
    st.update({
        "osc_1_on": 1, "osc_1_level": 0.6, "osc_1_unison_voices": 7, "osc_1_unison_detune": 7 ** 0.5,
        "osc_1_unison_blend": 0.8, "osc_1_stereo_spread": 1, "osc_1_random_phase": 1, "osc_1_destination": 0,
        "osc_2_on": 1, "osc_2_level": 0.3, "osc_2_transpose": -12, "osc_2_destination": 0, "osc_2_unison_voices": 1,
        "filter_1_on": 1, "filter_1_model": 0, "filter_1_style": 0, "filter_1_cutoff": 58, "filter_1_resonance": 0.18,
        "filter_1_keytrack": 0,
        "env_1_attack": t4(1.4), "env_1_attack_power": 1.5, "env_1_decay": t4(3.0), "env_1_sustain": 0.75,
        "env_1_release": t4(2.6), "env_1_release_power": -3,
        "chorus_on": 1, "chorus_dry_wet": 0.4, "chorus_feedback": 0.15, "chorus_mod_depth": 0.45,
        "reverb_on": 1, "reverb_dry_wet": 0.45, "reverb_decay_time": float(np.log2(6.0)), "reverb_size": 0.9,
        "reverb_high_shelf_gain": -5, "reverb_pre_low_cutoff": 30,
        "delay_on": 0, "polyphony": 12, "velocity_track": 0.25,
        "lfo_1_sync": 0, "lfo_1_frequency": hz_per_loop(4),
        "lfo_2_sync": 0, "lfo_2_frequency": hz_per_loop(3),
    })
    set_mods(st, [("lfo_1", "filter_1_cutoff", 0.06, 1),       # slow breath in the brightness
                  ("lfo_2", "osc_1_wave_frame", 0.35, 0)])
    return js


def patch_sub(js):
    st = js["settings"]
    js.update(preset_name="Harbor Lights Sub", author="AstraVR", comments="round sine bass")
    st["wavetables"][0] = table("Sine", [(0, SINE)])
    st.update({
        "osc_1_on": 1, "osc_1_level": 0.7, "osc_1_unison_voices": 1, "osc_1_destination": 0,
        "osc_2_on": 0, "osc_3_on": 0,
        "filter_1_on": 1, "filter_1_model": 0, "filter_1_style": 0, "filter_1_cutoff": 50, "filter_1_resonance": 0.0,
        "env_1_attack": t4(0.12), "env_1_decay": t4(2.0), "env_1_sustain": 0.8, "env_1_release": t4(1.0),
        "chorus_on": 0, "reverb_on": 0, "delay_on": 0, "polyphony": 2, "velocity_track": 0.2,
    })
    set_mods(st, [])
    return js


def patch_glass(js):
    st = js["settings"]
    js.update(preset_name="Harbor Lights Glass", author="AstraVR", comments="soft starlight plucks")
    for k in range(3):
        st["wavetables"][k] = table("Sine", [(0, SINE)])
    st["wavetables"][0] = table("Glass", [(0, GLASS)])
    st.update({
        "osc_1_on": 1, "osc_1_level": 0.6, "osc_1_unison_voices": 2, "osc_1_unison_detune": 3 ** 0.5,
        "osc_1_stereo_spread": 1,
        "osc_2_on": 1, "osc_2_level": 0.0, "osc_2_transpose": 12, "osc_2_tune": 0.0,       # octave shimmer
        "osc_3_on": 0, "osc_3_level": 0.0,
        "osc_1_destination": 0, "osc_2_destination": 0,                                     # through the lowpass
        "filter_1_on": 1, "filter_1_model": 0, "filter_1_style": 0, "filter_1_cutoff": 86, "filter_1_resonance": 0.0,
        "filter_1_keytrack": 0.3, "filter_2_on": 0,
        "env_1_attack": t4(0.008), "env_1_decay": t4(1.6), "env_1_sustain": 0.0, "env_1_release": t4(1.6),
        "env_1_decay_power": -4, "env_1_release_power": -4,
        "env_2_attack": t4(0.001), "env_2_decay": t4(0.35), "env_2_sustain": 0.0, "env_2_release": t4(0.3),
        "env_2_decay_power": -3,
        "env_3_attack": t4(0.001), "env_3_decay": t4(0.14), "env_3_sustain": 0.0, "env_3_release": t4(0.12),
        "env_3_decay_power": -3,
        "delay_on": 1, "delay_style": 1, "delay_sync": 0, "delay_frequency": float(np.log2(1 / DOTTED_EIGHTH)),
        "delay_feedback": 0.4, "delay_dry_wet": 0.28, "delay_filter_cutoff": 68, "delay_filter_spread": 0.5,
        "reverb_on": 1, "reverb_dry_wet": 0.42, "reverb_decay_time": float(np.log2(5.0)), "reverb_size": 0.9,
        "reverb_high_shelf_gain": -7, "chorus_on": 0, "polyphony": 12, "velocity_track": 0.45,
    })
    set_mods(st, [("env_2", "osc_2_level", 0.1, 0)])
    return js


def patch_lead(js):
    st = js["settings"]
    js.update(preset_name="Harbor Lights Lead", author="AstraVR", comments="soft breathy lead")
    st["wavetables"][0] = table("Flute-ish", [(0, FLUTE)])
    st.update({
        "osc_1_on": 1, "osc_1_level": 0.62, "osc_1_unison_voices": 3, "osc_1_unison_detune": 2 ** 0.5,
        "osc_1_unison_blend": 0.5, "osc_1_stereo_spread": 0.5, "osc_1_destination": 0,
        "osc_2_on": 0, "osc_3_on": 0,
        "filter_1_on": 1, "filter_1_model": 0, "filter_1_style": 0, "filter_1_cutoff": 76, "filter_1_resonance": 0.1,
        "filter_1_keytrack": 0.3,
        "env_1_attack": t4(0.09), "env_1_attack_power": 1, "env_1_decay": t4(1.4), "env_1_sustain": 0.62,
        "env_1_release": t4(0.9), "env_1_release_power": -2,
        "chorus_on": 1, "chorus_dry_wet": 0.25, "chorus_feedback": 0.1, "chorus_mod_depth": 0.3,
        "delay_on": 1, "delay_style": 1, "delay_sync": 0, "delay_frequency": float(np.log2(1 / DOTTED_EIGHTH)),
        "delay_feedback": 0.3, "delay_dry_wet": 0.18, "delay_filter_cutoff": 76, "delay_filter_spread": 0.5,
        "reverb_on": 1, "reverb_dry_wet": 0.38, "reverb_decay_time": float(np.log2(4.5)), "reverb_size": 0.85,
        "reverb_high_shelf_gain": -4, "polyphony": 4, "velocity_track": 0.4,
        "portamento_time": -4.0,
    })
    set_mods(st, [])
    return js


# ------------------------------------------------------------------ the score
# Times in beats from the top of the loop; notes are MIDI numbers.

CHORDS = [  # (bar, bass, voicing)
    (0, 38, [57, 61, 64, 66]),    # Dmaj9
    (2, 35, [57, 61, 62, 66]),    # Bm9
    (4, 31, [54, 59, 61, 62]),    # Gmaj7(#11)
    (6, 33, [52, 57, 59, 64]),    # A6sus2
    (8, 40, [55, 59, 62, 66]),    # Em9
    (10, 42, [52, 57, 61, 66]),   # F#m7(add11)
    (12, 31, [54, 57, 59, 62]),   # Gmaj9
    (14, 33, [52, 57, 59, 62]),   # Asus4
    (15, 33, [52, 57, 61, 64]),   # A
]
# Upper chord tones for the glass arpeggio, per two-bar chord.
ARP_TONES = {0: [74, 76, 78, 81, 85], 2: [71, 73, 74, 78, 81], 4: [74, 78, 79, 81, 85], 6: [76, 78, 81, 83, 88],
             8: [71, 74, 76, 78, 83], 10: [73, 76, 78, 81, 85], 12: [74, 76, 78, 79, 83], 14: [74, 76, 81, 83, 88]}

MELODY = [  # (beat, length, note) - enters at bar 9
    (32.0, 1.5, 71), (33.5, 0.5, 69), (34.0, 1.0, 71), (35.0, 1.0, 74),
    (36.0, 3.0, 78), (39.0, 1.0, 76),
    (40.0, 2.0, 73), (42.0, 1.0, 69), (43.0, 1.0, 73),
    (44.0, 3.0, 76), (47.0, 1.0, 74),
    (48.0, 1.5, 74), (49.5, 0.5, 73), (50.0, 1.0, 74), (51.0, 1.0, 78),
    (52.0, 2.0, 81), (54.0, 2.0, 78),
    (56.0, 2.0, 76), (58.0, 1.0, 74), (59.0, 1.0, 71),
    (60.0, 3.5, 73),
]


def score():
    pad, sub, glass, lead = [], [], [], []
    for i, (bar, bass, voicing) in enumerate(CHORDS):
        end_bar = CHORDS[i + 1][0] if i + 1 < len(CHORDS) else BARS
        start, length = bar * 4.0, (end_bar - bar) * 4.0
        for k, n in enumerate(voicing):
            pad.append((n, start + 0.03 * k, length - 0.1, 78 - 4 * k))
        sub.append((bass + 12 if bass < 33 else bass, start, length - 0.15, 80))
    rng = np.random.default_rng(7)
    for bar in range(BARS):
        chord_bar = max(b for b in ARP_TONES if b <= bar)
        # Keep the plucks below C6: higher, they turn glassy-harsh over the pad.
        tones = [t - 12 if t > 83 else t for t in ARP_TONES[chord_bar]]
        # Sparse in the first half, fuller under the melody.
        steps = [0, 3, 6] if bar < 8 else [0, 2, 3, 5, 6, 7]
        order = [0, 2, 4, 3, 1, 4, 2, 3] if bar % 2 == 0 else [1, 3, 4, 2, 0, 3, 4, 1]
        for s in steps:
            n = tones[order[s] % len(tones)]
            vel = int(np.clip(50 + 26 * rng.random() + (10 if s == 0 else 0), 40, 92))
            glass.append((n, bar * 4.0 + s * 0.5, 0.45, vel))
    for beat, length, n in MELODY:
        lead.append((n, beat, length * 0.96, 84))
    # A two-note call in the first half, so the lead is not new when it enters.
    lead += [(76, 22.0, 1.0, 62), (78, 23.0, 2.6, 66)]
    return {"pad": pad, "sub": sub, "glass": glass, "lead": lead}


# ------------------------------------------------------------------ render

def render(v, base, patch_fn, notes, passes=3):
    """Plays `notes` `passes` times back to back; returns the middle pass plus what follows it."""
    xml, blob, i, j, js = copy.deepcopy(base)
    patch_fn(js)
    v.raw_state = json_to_state(xml, blob, i, j, js)
    pre = 6.0  # let parameter smoothing and effect buffers settle after the state load
    msgs = []
    for p in range(passes):
        for n, beat, length, vel in notes:
            t = pre + p * LOOP + beat * BEAT
            msgs.append(Message("note_on", note=n, velocity=vel, time=t))
            msgs.append(Message("note_off", note=n, velocity=0, time=t + length * BEAT))
    msgs.sort(key=lambda m: (m.time, m.type == "note_on"))
    v.reset()
    dur = pre + passes * LOOP
    a = v(msgs, duration=dur, sample_rate=SR, num_channels=2, buffer_size=512, reset=True)
    s0 = int((pre + LOOP) * SR)
    return a[:, s0:], js


def seamless(a, n, xfade):
    """a: the middle pass and what follows. Crossfades the start with what follows the end,
    so the loop wraps without a step."""
    out = a[:, :n].copy()
    after = a[:, n:n + xfade]
    r = np.linspace(0.0, 1.0, xfade) ** 0.5
    out[:, :xfade] = after * (1 - r) + out[:, :xfade] * r
    return out


def main():
    os.makedirs(OUT, exist_ok=True)
    v = load_plugin(VST)
    base = state_to_json(v.raw_state)
    parts = score()
    n = int(round(LOOP * SR))
    xfade = int(0.25 * SR)
    stems = {}
    for name, fn in (("pad", patch_pad), ("sub", patch_sub), ("glass", patch_glass), ("lead", patch_lead)):
        a, js = render(v, base, fn, parts[name])
        stems[name] = seamless(a, n, xfade)
        peak = np.max(np.abs(stems[name]))
        print(f"{name}: peak {peak:.3f}, rms {np.sqrt(np.mean(stems[name] ** 2)):.4f}")
        json.dump(js, open(os.path.join(OUT, f"{js['preset_name']}.vital"), "w"))
        sf.write(os.path.join(OUT, f"stem_{name}.wav"), (stems[name] / (peak + 1e-9) * 0.8).T, SR, subtype="PCM_16")

    level = {"pad": 0.62, "sub": 0.42, "glass": 0.3, "lead": 0.5}
    mix = sum(level[k] * stems[k] / (np.max(np.abs(stems[k])) + 1e-9) for k in stems)
    # Gentle saturation keeps chord peaks from spiking; then set the level the host expects
    # (it plays this at 0.55 with the wind under it).
    mix = np.tanh(mix * 1.1) / 1.1
    target_rms = 0.075
    mix *= target_rms / np.sqrt(np.mean(mix ** 2))
    mix = np.clip(mix, -0.97, 0.97)
    jump = np.max(np.abs(mix[:, 0] - mix[:, -1]))
    print(f"mix: {n / SR:.2f} s, peak {np.max(np.abs(mix)):.3f}, rms {np.sqrt(np.mean(mix ** 2)):.4f}, "
          f"wrap step {jump:.4f}")
    sf.write(os.path.join(OUT, "menu_loop.wav"), mix.T, SR, subtype="PCM_16")
    # libsndfile's Vorbis encoder overflows the stack on large writes (Windows): feed blocks.
    with sf.SoundFile(ASSET, "w", SR, 2, format="OGG", subtype="VORBIS", compression_level=0.3) as f:
        for k in range(0, mix.shape[1], 4096):
            f.write(mix[:, k:k + 4096].T)
    print("wrote", os.path.normpath(ASSET))


if __name__ == "__main__":
    main()
