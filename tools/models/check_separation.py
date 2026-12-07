"""Checks the Rust engine's output on a real film-style mixture from the TIGER repo.

The dialogue the app removes (mixture minus background) should match what the original
PyTorch TIGER-DnR finds. Bandit v2 is a different model, so it's only reported.
"""
import sys, warnings
import numpy as np, soundfile as sf, torch

warnings.filterwarnings("ignore")
repo, weights, mix_path, bg_tiger, bg_bandit = sys.argv[1:6]
sys.path.insert(0, repo)
from look2hear.models.tiger_dnr import TIGERDNR
from safetensors.torch import load_file

mix, sr = sf.read(mix_path, dtype="float32", always_2d=True)
mono = mix.mean(1)
m = TIGERDNR()
m.load_state_dict(load_file(weights))
m.eval()
with torch.no_grad():
    ref = m(torch.tensor(mono)[None, None])[0].numpy().reshape(-1)[: len(mono)]


def snr(ref, est):
    n = min(len(ref), len(est))
    ref, est = ref[:n], est[:n]
    return 10 * np.log10(np.sum(ref ** 2) / max(np.sum((ref - est) ** 2), 1e-12))


bg, sr_bg = sf.read(bg_tiger, dtype="float32", always_2d=True)
assert sr_bg == sr == 44100, (sr_bg, sr)
est = mono[: len(bg)] - bg[:, :].mean(1)
s = snr(ref, est)
print(f"TIGER: Rust dialogue vs original PyTorch dialogue: {s:.1f} dB SNR")
print(f"  mixture RMS {np.sqrt(np.mean(mono ** 2)):.4f}, dialogue RMS {np.sqrt(np.mean(est ** 2)):.4f}, background RMS {np.sqrt(np.mean(bg ** 2)):.4f}")
assert s > 15, "the Rust pipeline doesn't match the original model"

bb, sr_b = sf.read(bg_bandit, dtype="float32", always_2d=True)
print(f"Bandit v2: background RMS {np.sqrt(np.mean(bb ** 2)):.4f} at {sr_b} Hz ({len(bb) / sr_b:.1f}s)")
assert np.isfinite(bb).all() and np.sqrt(np.mean(bb ** 2)) > 1e-4
