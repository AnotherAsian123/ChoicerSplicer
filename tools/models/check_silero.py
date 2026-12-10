"""Checks the Rust Silero front end (`splicer-cli vad --probs`) against Silero's own streaming
ONNX model, frame by frame, and that speech and a plain tone are told apart.

usage: check_silero.py STREAMING_ONNX AUDIO_16K_MONO.wav RUST_PROBS.txt SPEECH_SPANS
SPEECH_SPANS is "a-b,c-d" in seconds: where the test audio has speech.
"""
import subprocess, sys
import numpy as np
import onnxruntime as ort

model, wav, rust_txt, spans = sys.argv[1:5]
raw = subprocess.run(["ffmpeg", "-v", "error", "-i", wav, "-f", "f32le", "-ac", "1", "-ar", "16000", "-"],
                     capture_output=True, check=True).stdout
audio = np.frombuffer(raw, dtype=np.float32)
sess = ort.InferenceSession(model)
state = np.zeros((2, 1, 128), np.float32)
ctx = np.zeros((1, 64), np.float32)
n = (len(audio) + 511) // 512
buf = np.zeros(n * 512, np.float32)
buf[: len(audio)] = audio
ref = []
for i in range(n):
    x = np.concatenate([ctx, buf[i * 512:(i + 1) * 512][None]], 1)
    out, state = sess.run(None, {"input": x, "state": state, "sr": np.array(16000, np.int64)})
    ref.append(out[0, 0])
    ctx = x[:, -64:]
ref = np.array(ref)
rust = np.loadtxt(rust_txt)
assert len(rust) == len(ref), (len(rust), len(ref))
diff = np.abs(rust - ref).max()
print(f"{n} frames, max difference from the streaming model: {diff:.2e}")
assert diff < 1e-4, "Rust probabilities differ from Silero's streaming model"

t = (np.arange(n) + 0.5) * 512 / 16000
inside = np.zeros(n, bool)
for s in spans.split(","):
    a, b = map(float, s.split("-"))
    inside |= (t >= a + 0.2) & (t <= b - 0.2)
outside = np.ones(n, bool)
for s in spans.split(","):
    a, b = map(float, s.split("-"))
    outside &= (t < a - 0.3) | (t > b + 0.5)
print(f"mean probability: speech {rust[inside].mean():.2f}, elsewhere {rust[outside].mean():.2f}")
assert rust[inside].mean() > 0.5 and rust[outside].mean() < 0.3
print("Silero check passed")
