"""Builds a 16 kHz test clip for the speech detector: quiet room noise, a spoken sentence
(espeak-ng), a loud steady tone (not speech), then a second sentence. Prints the speech spans
as "a-b,c-d" for check_silero.py.

usage: make_vad_test.py OUT.wav
"""
import subprocess, sys, tempfile, os, wave
import numpy as np

RATE = 16000
out = sys.argv[1]
rng = np.random.default_rng(7)


def say(text):
    with tempfile.TemporaryDirectory() as d:
        p = os.path.join(d, "s.wav")
        subprocess.run(["espeak-ng", "-s", "150", "-w", p, text], check=True)
        raw = subprocess.run(["ffmpeg", "-v", "error", "-i", p, "-f", "f32le", "-ac", "1", "-ar", str(RATE), "-"],
                             capture_output=True, check=True).stdout
    x = np.frombuffer(raw, dtype=np.float32)
    nz = np.nonzero(np.abs(x) > 0.01)[0]
    return x[nz[0]:nz[-1] + 1] * 0.5


def gap(secs):
    return np.zeros(int(secs * RATE), np.float32)


tone = 0.3 * np.sin(2 * np.pi * 440 * np.arange(int(1.5 * RATE)) / RATE).astype(np.float32)
parts = [gap(1.5), say("You shall not pass, said the old wizard on the bridge."), gap(1.0), tone, gap(1.0),
         say("Fly, you fools. Run while you still can."), gap(1.5)]
spans, t = [], 0.0
for i, p in enumerate(parts):
    if i in (1, 5):
        spans.append(f"{t:.2f}-{t + len(p) / RATE:.2f}")
    t += len(p) / RATE
audio = np.concatenate(parts)
audio = audio + rng.normal(0, 0.002, len(audio)).astype(np.float32)
with wave.open(out, "wb") as w:
    w.setnchannels(1)
    w.setsampwidth(2)
    w.setframerate(RATE)
    w.writeframes((np.clip(audio, -1, 1) * 32767).astype(np.int16).tobytes())
print(",".join(spans))
