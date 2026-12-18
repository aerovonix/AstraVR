"""
preview_ambience.py

Renders out/ambience_preview.wav: the menu bed plus the blips as the headset plays them,
using the host's own blip engine (host/src/ambience.rs, compiled with rustc for this
computer). Run make_ambient.py first.

    python preview_ambience.py [seconds]
"""
import os, subprocess, sys, tempfile
import numpy as np
import soundfile as sf

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.normpath(os.path.join(HERE, "..", ".."))
BLIPS = os.path.join(ROOT, "assets", "audio", "blips")
seconds = sys.argv[1] if len(sys.argv) > 1 else "90"

with tempfile.TemporaryDirectory() as tmp:
    bed, sr = sf.read(os.path.join(HERE, "out", "menu_bed.wav"), dtype="float32")
    assert sr == 48000
    bed.astype("<f4").tofile(os.path.join(tmp, "bed.f32"))
    for f in os.listdir(BLIPS):
        a, sr = sf.read(os.path.join(BLIPS, f), dtype="float32")
        assert sr == 48000 and a.ndim == 1
        a.astype("<f4").tofile(os.path.join(tmp, f.replace(".ogg", ".f32")))
    exe = os.path.join(tmp, "ambience_preview.exe")
    subprocess.run(["rustc", "--edition", "2021", "-O", "-o", exe,
                    os.path.join(ROOT, "tools", "ambience_preview.rs")], check=True)
    out = os.path.join(HERE, "out", "ambience_preview.wav")
    subprocess.run([exe, tmp, seconds, out], check=True)
    print("wrote", out)
