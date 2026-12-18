"""
compose_menu.py [OUTDIR]

AstraVR's menu theme ("Harbor Lights"): four Vital patches played from the score below,
rendered headlessly through the Vital VST3 (pedalboard), mixed into a seamless loop.

Needs: Vital (VST3, free from vital.audio), and `pip install pedalboard mido numpy soundfile`.
Writes the loop (theme.ogg, menu_loop.wav), its stems and the .vital presets to OUTDIR
(default: this folder's `out/`), so the parts can be opened and changed in Vital.
make_ambient.py then turns the stems into the game's menu bed and blips.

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
ASSET = os.path.join(OUT, "theme.ogg")
VST = os.environ.get("VITAL_VST3", r"C:\Program Files\Common Files\VST3\Vital.vst3")
SR = 48000

BPM = 56.0
BEAT = 60.0 / BPM
BARS = 16
LOOP = BARS * 4 * BEAT  # seconds
LOOP_BEATS = BARS * 4

# Free tempo: no steady pulse. Time stretches and squeezes along the loop (sums of whole
# cycles per loop, so it lands back on the start), and every note sits a little off the
# grid. With these amplitudes the tempo drifts by up to about +-40% but never stalls.
WARP = [(1, 1.6), (2, 0.8), (3, 0.4)]  # (cycles per loop, amplitude in beats)


def when(beat):
    """Seconds from the top of the loop for a (possibly fractional) beat."""
    w = sum(a * np.sin(2 * np.pi * k * beat / LOOP_BEATS) for k, a in WARP)
    return (beat + w) * BEAT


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


# Echo times that match no beat, so the echoes don't tick out a tempo either.
ECHO_SHIMMER = 0.83
ECHO_LEAD = 0.97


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
        "env_1_attack": t4(2.6), "env_1_attack_power": 1.5, "env_1_decay": t4(4.0), "env_1_sustain": 0.8,
        "env_1_release": t4(4.5), "env_1_release_power": -3,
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


def patch_drone(js):
    st = js["settings"]
    js.update(preset_name="Harbor Lights Drone", author="AstraVR", comments="held pedal that slowly breathes")
    st["wavetables"][0] = table("Drone soft-airy", [(0, SINE), (128, SOFT), (256, AIRY)])
    st["wavetables"][1] = table("Sine", [(0, SINE)])
    st.update({
        "osc_1_on": 1, "osc_1_level": 0.55, "osc_1_unison_voices": 5, "osc_1_unison_detune": 4 ** 0.5,
        "osc_1_unison_blend": 0.7, "osc_1_stereo_spread": 1, "osc_1_random_phase": 1, "osc_1_wave_frame": 40,
        "osc_1_destination": 0,
        "osc_2_on": 1, "osc_2_level": 0.45, "osc_2_transpose": -12, "osc_2_unison_voices": 1, "osc_2_destination": 0,
        "osc_3_on": 0,
        "filter_1_on": 1, "filter_1_model": 0, "filter_1_style": 0, "filter_1_cutoff": 54, "filter_1_resonance": 0.22,
        "filter_1_keytrack": 0,
        "env_1_attack": t4(4.0), "env_1_attack_power": 1, "env_1_decay": t4(1.0), "env_1_sustain": 1.0,
        "env_1_release": t4(6.0),
        "chorus_on": 1, "chorus_dry_wet": 0.35, "chorus_feedback": 0.25, "chorus_mod_depth": 0.5,
        "reverb_on": 1, "reverb_dry_wet": 0.5, "reverb_decay_time": float(np.log2(8.0)), "reverb_size": 1.0,
        "reverb_high_shelf_gain": -6, "reverb_pre_low_cutoff": 20,
        "delay_on": 0, "polyphony": 6, "velocity_track": 0.0,
        # Slow movement, whole cycles per loop so the seam lines up.
        "lfo_1_sync": 0, "lfo_1_frequency": hz_per_loop(2),
        "lfo_2_sync": 0, "lfo_2_frequency": hz_per_loop(3),
        "lfo_3_sync": 0, "lfo_3_frequency": hz_per_loop(5),
    })
    set_mods(st, [("lfo_1", "filter_1_cutoff", 0.08, 1),
                  ("lfo_2", "osc_1_wave_frame", 0.3, 1),
                  ("lfo_3", "osc_2_level", 0.15, 1)])
    return js


# The drone holds D and A under every chord, through the whole render.
DRONE = [(38, 0.0, 0.0, 90), (45, 0.0, 0.0, 84), (50, 0.0, 0.0, 70)]


def patch_shimmer(js):
    st = js["settings"]
    js.update(preset_name="Harbor Lights Shimmer", author="AstraVR", comments="tiny sine blips in a long reverb")
    st["wavetables"][0] = table("Sine", [(0, SINE)])
    st["wavetables"][1] = table("Sine", [(0, SINE)])
    st.update({
        "osc_1_on": 1, "osc_1_level": 0.6, "osc_1_unison_voices": 1, "osc_1_destination": 0,
        "osc_2_on": 1, "osc_2_level": 0.0, "osc_2_transpose": 12, "osc_2_destination": 0,   # octave glint
        "osc_3_on": 0,
        "filter_1_on": 1, "filter_1_model": 0, "filter_1_style": 0, "filter_1_cutoff": 110, "filter_1_resonance": 0.0,
        "filter_2_on": 0,
        "env_1_attack": t4(0.004), "env_1_decay": t4(0.16), "env_1_sustain": 0.0, "env_1_release": t4(0.14),
        "env_1_decay_power": -3,
        "env_2_attack": t4(0.002), "env_2_decay": t4(0.06), "env_2_sustain": 0.0, "env_2_release": t4(0.05),
        "delay_on": 1, "delay_style": 1, "delay_sync": 0, "delay_frequency": float(np.log2(1 / ECHO_SHIMMER)),
        "delay_feedback": 0.55, "delay_dry_wet": 0.4, "delay_filter_cutoff": 88, "delay_filter_spread": 0.7,
        "reverb_on": 1, "reverb_dry_wet": 0.82, "reverb_decay_time": float(np.log2(9.0)), "reverb_size": 1.0,
        "reverb_high_shelf_gain": -2, "reverb_pre_low_cutoff": 60,
        "chorus_on": 1, "chorus_dry_wet": 0.3, "chorus_feedback": 0.2, "chorus_mod_depth": 0.6,
        "polyphony": 16, "velocity_track": 0.5,
    })
    set_mods(st, [("env_2", "osc_2_level", 0.25, 0)])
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
        "env_1_attack": t4(0.28), "env_1_attack_power": 1, "env_1_decay": t4(2.0), "env_1_sustain": 0.66,
        "env_1_release": t4(1.6), "env_1_release_power": -2,
        "chorus_on": 1, "chorus_dry_wet": 0.25, "chorus_feedback": 0.1, "chorus_mod_depth": 0.3,
        "delay_on": 1, "delay_style": 1, "delay_sync": 0, "delay_frequency": float(np.log2(1 / ECHO_LEAD)),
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
# Upper chord tones per two-bar chord (the shimmer plays them an octave up).
ARP_TONES = {0: [74, 76, 78, 81, 85], 2: [71, 73, 74, 78, 81], 4: [74, 78, 79, 81, 85], 6: [76, 78, 81, 83, 88],
             8: [71, 74, 76, 78, 83], 10: [73, 76, 78, 81, 85], 12: [74, 76, 78, 79, 83], 14: [74, 76, 81, 83, 88]}

MELODY = [  # (beat, length, note) - the lead carries the whole loop
    # Bars 1-8: a rising question over the first four chords.
    (0.0, 1.5, 76), (1.5, 0.5, 78), (2.0, 2.0, 81),
    (4.0, 3.0, 78), (7.0, 1.0, 76),
    (8.0, 1.5, 74), (9.5, 0.5, 73), (10.0, 2.0, 74),
    (12.0, 2.0, 78), (14.0, 1.0, 76), (15.0, 1.0, 73),
    (16.0, 1.5, 71), (17.5, 0.5, 73), (18.0, 2.0, 74),
    (20.0, 3.0, 78), (23.0, 1.0, 76),
    (24.0, 2.0, 76), (26.0, 1.0, 78), (27.0, 1.0, 76),
    (28.0, 3.5, 69),
    # Bars 9-16: the answer.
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
    pad, shimmer, lead = [], [], []
    loose = np.random.default_rng(23)
    for i, (bar, bass, voicing) in enumerate(CHORDS):
        end_bar = CHORDS[i + 1][0] if i + 1 < len(CHORDS) else BARS
        start, length = bar * 4.0, (end_bar - bar) * 4.0
        for k, n in enumerate(voicing):
            roll = 0.22 * k + float(loose.uniform(-0.08, 0.08))  # chords roll in, unevenly
            pad.append((n, start + roll, length - 0.1, 78 - 4 * k))
    # Shimmer: a few tiny blips per bar, an octave above the old arpeggio, placed on random
    # sixteenths (fixed seed) and left to ring in the reverb and echoes.
    rng = np.random.default_rng(11)
    for bar in range(BARS):
        chord_bar = max(b for b in ARP_TONES if b <= bar)
        tones = [t + 12 for t in ARP_TONES[chord_bar] if t + 12 <= 98]
        count = 3 if bar < 8 else 4
        for slot in sorted(rng.choice(16, size=count, replace=False)):
            n = tones[rng.integers(len(tones))]
            vel = int(rng.integers(44, 76))
            shimmer.append((n, bar * 4.0 + slot * 0.25 + float(rng.uniform(-0.1, 0.1)), 0.12, vel))
    for beat, length, n in MELODY:
        lead.append((n, beat + float(loose.uniform(-0.12, 0.12)), length * 0.96, int(loose.integers(74, 88))))
    return {"pad": pad, "drone": DRONE, "shimmer": shimmer, "lead": lead}


# ------------------------------------------------------------------ render

def render(v, base, patch_fn, notes, passes=3, held=False):
    """Plays `notes` `passes` times back to back; returns the middle pass plus what follows it.
    `held`: the notes start once and sound through every pass (a drone that never retriggers)."""
    xml, blob, i, j, js = copy.deepcopy(base)
    patch_fn(js)
    v.raw_state = json_to_state(xml, blob, i, j, js)
    pre = 6.0  # let parameter smoothing and effect buffers settle after the state load
    msgs = []
    for p in range(1 if held else passes):
        for n, beat, length, vel in notes:
            t = pre + p * LOOP + when(beat)
            msgs.append(Message("note_on", note=n, velocity=vel, time=t))
            off = pre + passes * LOOP + 1.0 if held else pre + p * LOOP + when(beat + length)
            msgs.append(Message("note_off", note=n, velocity=0, time=off))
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
    th = np.linspace(0.0, np.pi / 2, xfade)  # equal power: the drone's two sides are not identical
    out[:, :xfade] = after * np.cos(th) + out[:, :xfade] * np.sin(th)
    return out


def main():
    os.makedirs(OUT, exist_ok=True)
    v = load_plugin(VST)
    base = state_to_json(v.raw_state)
    parts = score()
    n = int(round(LOOP * SR))
    xfade = int(1.5 * SR)
    stems = {}
    for name, fn in (("pad", patch_pad), ("drone", patch_drone), ("shimmer", patch_shimmer), ("lead", patch_lead)):
        a, js = render(v, base, fn, parts[name], held=name == "drone")
        stems[name] = seamless(a, n, xfade)
        peak = np.max(np.abs(stems[name]))
        print(f"{name}: peak {peak:.3f}, rms {np.sqrt(np.mean(stems[name] ** 2)):.4f}")
        json.dump(js, open(os.path.join(OUT, f"{js['preset_name']}.vital"), "w"))
        sf.write(os.path.join(OUT, f"stem_{name}.wav"), (stems[name] / (peak + 1e-9) * 0.8).T, SR, subtype="PCM_16")

    level = {"pad": 0.5, "drone": 0.62, "shimmer": 0.5, "lead": 0.55}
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
