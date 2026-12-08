"""Export the speech branch of Bandit v2 (multilingual DnR v3 checkpoint) to ONNX.
Only the shared encoder and the speech mask head are kept: the background is the original
audio minus the speech estimate.

usage: BANDIT_SRC=path/to/bandit-v2 python export_bandit.py checkpoint-multi.ckpt out.onnx
STFT/iSTFT stay outside: torchaudio Spectrogram(n_fft=2048, hop=512, hann, center, reflect,
normalized=True i.e. divided by sqrt(sum(window^2))), 48 kHz mono.
Input  spec:   [N, 2, 1025, T] (real, imag)
Output speech: [N, 2, 1025, T] (real, imag)"""
import sys, os, time, torch, numpy as np, yaml, warnings
warnings.filterwarnings("ignore")
sys.path.insert(0, os.environ["BANDIT_SRC"])
from src.models.bandit.bandit import Bandit

def unwrap(m):
    return getattr(m, "_orig_mod", m)

class SpeechCore(torch.nn.Module):
    def __init__(self, b, stem="speech"):
        super().__init__()
        self.b = b
        self.me = b.mask_estim[stem]
        self.specs = b.band_split.band_specs
        self.nfreq = 1025
    def forward(self, spec):
        n, _, f, t = spec.shape
        b = self.b
        # (N, T, 1, F, 2) like permute(0,3,1,2) + view_as_real
        x = spec.permute(0, 3, 2, 1).unsqueeze(2)  # N, T, 1, F, 2
        zs = []
        for i, nfm in enumerate(b.band_split.norm_fc_modules):
            fs_, fe_ = self.specs[i]
            xb = x[:, :, :, fs_:fe_, :].reshape(n, t, -1)
            zs.append(unwrap(nfm).combined(xb))
        z = torch.stack(zs, 1)  # N, nbands, T, emb
        q = unwrap(b.tf_model).seqband(z)
        parts_r, parts_i = [], []
        for i, nmlp in enumerate(self.me.norm_mlp):
            fs_, fe_ = self.specs[i]
            mb = nmlp.combined(q[:, i])  # N, T, bw*1*2
            mb = mb.reshape(n, t, fe_ - fs_, 2)
            if self.me.use_freq_weights:
                fw = self.me.get_buffer(f"freq_weights/{i}").float()[None, None, :, None]
                mb = mb * fw
            mb = mb.permute(0, 3, 2, 1)  # N, 2, bw, T
            pad = (0, 0, fs_, f - fe_)
            parts_r.append(torch.nn.functional.pad(mb[:, 0], pad))
            parts_i.append(torch.nn.functional.pad(mb[:, 1], pad))
        mr = torch.stack(parts_r, 0).sum(0); mi = torch.stack(parts_i, 0).sum(0)
        sr, si = spec[:, 0], spec[:, 1]
        return torch.stack([sr * mr - si * mi, sr * mi + si * mr], 1)

def build(ckpt=None):
    kw = yaml.safe_load(open(os.path.join(sys.path[0], "configs/models/bandit-mus64.yaml")))["kwargs"]
    m = Bandit(stems=["speech", "music", "sfx"], fs=48000, **kw)
    if ckpt:
        sd = torch.load(ckpt, map_location="cpu", weights_only=False)["state_dict"]
        sd = {k[len("model."):]: v for k, v in sd.items() if k.startswith("model.")}
        missing, unexpected = m.load_state_dict(sd, strict=False)
        print("missing", missing[:5], len(missing), "unexpected", unexpected[:5], len(unexpected))
        assert not [k for k in missing if "freq_weights" not in k], missing[:5]
    m.eval()
    for p in m.parameters(): p.requires_grad_(False)
    return m

if __name__ == "__main__":
    ckpt = sys.argv[1]
    out = sys.argv[2]
    secs = float(sys.argv[3]) if len(sys.argv) > 3 else 8.0
    m = build(ckpt); core = SpeechCore(m).eval()
    torch.manual_seed(0)
    L = int(secs * 48000)
    x = torch.randn(1, 1, L) * 0.1
    with torch.no_grad():
        ref = m.separate({"mixture": {"audio": x, "spectrogram": m.stft(x)}})["estimates"]["speech"]["audio"]
        spec = m.stft(x)[:, 0]  # N, F, T complex
        ri = torch.stack([spec.real, spec.imag], 1)
        d = core(ri)
        y = m.istft(torch.complex(d[:, 0], d[:, 1])[:, None], L)
    err = float((y - ref).abs().max())
    print(f"torch wrapper vs original: max error {err:.3e} (signal max {float(ref.abs().max()):.4f})")
    assert err < 1e-5
    os.makedirs(os.path.dirname(out) or ".", exist_ok=True)
    t0 = time.time()
    torch.onnx.export(core, (ri,), out, input_names=["spec"], output_names=["speech"],
                      opset_version=18, dynamo=True, external_data=False,
                      dynamic_shapes={"spec": {3: torch.export.Dim("t", min=16, max=4096)}})
    print("export s", round(time.time() - t0, 1), "MB", os.path.getsize(out) / 1e6)
    import onnxruntime as ort
    s = ort.InferenceSession(out, providers=["CPUExecutionProvider"])
    t0 = time.time(); o = s.run(None, {"spec": ri.numpy()})[0]; dt = time.time() - t0
    err = float(np.abs(o - d.numpy()).max())
    rel = err / float(np.abs(d.numpy()).max())
    print(f"onnx vs torch: max error {err:.3e} (relative {rel:.2e}), {dt:.1f}s for {secs}s of audio")
    assert rel < 1e-3
