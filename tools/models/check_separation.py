"""Checks the Rust engine's output on a real film-style mixture from the TIGER repo.

The dialogue the app removes (mixture minus background) should match what the original
PyTorch TIGER-DnR finds when it is run on the same 11.9 s windows the app uses. (The ONNX
graph has a fixed window, and TIGER looks across the whole window, so a single PyTorch pass
over the whole file comes out a little different. On a 60 s film excerpt the windowed run
scored 0.3 dB below the whole-file pass against the true background, at a tenth of the time.)
Bandit v2 is a different model, so it's only reported.
"""
import subprocess, sys, warnings
import numpy as np, soundfile as sf, torch

warnings.filterwarnings("ignore")
repo, weights, mix_path, bg_tiger, bg_bandit = sys.argv[1:6]
sys.path.insert(0, repo)
from look2hear.models.tiger_dnr import TIGERDNR
from safetensors.torch import load_file

# What the app hears: ffmpeg's stereo decode of the file (a mono file comes out 3 dB down on
# each side), then the mid (L+R)/2.
sr = 44100
raw = subprocess.run(["ffmpeg", "-v", "error", "-i", mix_path, "-ac", "2", "-ar", str(sr), "-f", "f32le", "-"],
                     capture_output=True, check=True).stdout
mono = np.frombuffer(raw, np.float32).reshape(-1, 2).mean(1).copy()
m = TIGERDNR()
m.load_state_dict(load_file(weights))
m.eval()

CHUNK = 1023 * 512  # the app runs TIGER on fixed 1024-frame windows (11.9 s)
FADE = int(1.5 * sr)  # with 1.5 s Hann crossfades, as in separate.rs


def chunked(x):
    """The same chunk plan and crossfade as Separator::dialogue in the Rust engine."""
    n, hop = len(x), CHUNK - FADE
    starts = [0] if n <= CHUNK else sorted(set(list(range(0, n - CHUNK, hop)) + [n - CHUNK]))
    acc, wsum = np.zeros(n), np.zeros(n)
    for ci, s in enumerate(starts):
        seg = np.zeros(CHUNK, np.float32)
        e = min(s + CHUNK, n)
        seg[: e - s] = x[s:e]
        with torch.no_grad():
            d = m(torch.tensor(seg)[None, None])[0].numpy().reshape(-1)[: e - s]
        i = np.arange(e - s)
        w = np.ones(e - s)
        if ci > 0:
            w *= np.where(i < FADE, 0.5 - 0.5 * np.cos(np.pi * (i + 0.5) / FADE), 1)
        if ci + 1 < len(starts):
            fe = (e - s) - 1 - i
            w *= np.where(fe < FADE, 0.5 - 0.5 * np.cos(np.pi * (fe + 0.5) / FADE), 1)
        acc[s:e] += d * w
        wsum[s:e] += w
    return (acc / np.maximum(wsum, 1e-6)).astype(np.float32)


ref = chunked(mono)


def snr(ref, est):
    n = min(len(ref), len(est))
    ref, est = ref[:n], est[:n]
    return 10 * np.log10(np.sum(ref ** 2) / max(np.sum((ref - est) ** 2), 1e-12))


bg, sr_bg = sf.read(bg_tiger, dtype="float32", always_2d=True)
assert sr_bg == sr, (sr_bg, sr)
est = mono[: len(bg)] - bg[:, :].mean(1)
s = snr(ref, est)
print(f"TIGER: Rust dialogue vs PyTorch on the same windows: {s:.1f} dB SNR")
print(f"  mixture RMS {np.sqrt(np.mean(mono ** 2)):.4f}, dialogue RMS {np.sqrt(np.mean(est ** 2)):.4f}, background RMS {np.sqrt(np.mean(bg ** 2)):.4f}")
assert s > 25, "the Rust pipeline doesn't match the original model"

bb, sr_b = sf.read(bg_bandit, dtype="float32", always_2d=True)
print(f"Bandit v2: background RMS {np.sqrt(np.mean(bb ** 2)):.4f} at {sr_b} Hz ({len(bb) / sr_b:.1f}s)")
assert np.isfinite(bb).all() and np.sqrt(np.mean(bb ** 2)) > 1e-4
