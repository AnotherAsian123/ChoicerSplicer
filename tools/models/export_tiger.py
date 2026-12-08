"""Export the dialogue branch of TIGER-DnR to ONNX, with the STFT/iSTFT moved out to Rust.

TIGER-DnR is three separate networks (dialogue, effects, music). Choicer Splicer only needs the
dialogue one: the background is the original audio minus the dialogue estimate.

Input  spec:   [1, 2, 1025, 1024] real/imag of torch.stft(n_fft=2048, hop=512, hann, center,
               reflect) of mono 44.1 kHz audio (1023 * 512 samples, about 11.9 s)
Output dialog: [1, 2, 1025, 1024] the dialogue spectrogram

1024 frames (a multiple of 16) keeps the model's adaptive pooling exact in ONNX; the graph is
static because ONNX can't express that pooling for a dynamic length.

usage: python export_tiger.py TIGER_REPO model.safetensors out.onnx
"""
import os, sys, time, warnings
import numpy as np, torch

warnings.filterwarnings("ignore")
FRAMES = 1024


class DialogCore(torch.nn.Module):
    def __init__(self, t, src_index=2):
        super().__init__()
        self.t = t
        self.k = src_index  # TIGERDNR.forward takes source 2 of the dialogue network

    def forward(self, spec_ri):
        t = self.t
        n = spec_ri.shape[0]
        sub_ri, sub_re, sub_im = [], [], []
        idx = 0
        for bw in t.band_width:
            bw = int(bw)
            sub_ri.append(spec_ri[:, :, idx:idx + bw])
            sub_re.append(spec_ri[:, 0, idx:idx + bw])
            sub_im.append(spec_ri[:, 1, idx:idx + bw])
            idx += bw
        feats = [t.BN[i](sub_ri[i].reshape(n, int(bw) * 2, -1)) for i, bw in enumerate(t.band_width)]
        feats = torch.stack(feats, 1)
        sep = t.separator(feats.view(n, t.nband, t.feature_dim, -1)).view(n, t.nband, t.feature_dim, -1)
        outs_re, outs_im = [], []
        for i, bw in enumerate(t.band_width):
            o = t.mask[i](sep[:, i]).view(n, 2, 2, t.num_output, int(bw), -1)
            m = o[:, 0] * torch.sigmoid(o[:, 1])
            mr, mi = m[:, 0], m[:, 1]
            # the original forces the masks of all outputs to sum to 1
            mr = mr - (mr.sum(1, keepdim=True) - 1) / t.num_output
            mi = mi - mi.sum(1, keepdim=True) / t.num_output
            mr, mi = mr[:, self.k], mi[:, self.k]
            outs_re.append(sub_re[i] * mr - sub_im[i] * mi)
            outs_im.append(sub_re[i] * mi + sub_im[i] * mr)
        return torch.stack([torch.cat(outs_re, 1), torch.cat(outs_im, 1)], 1)


def main():
    repo, weights, out = sys.argv[1:4]
    sys.path.insert(0, repo)
    from look2hear.models.tiger_dnr import TIGERDNR
    from safetensors.torch import load_file

    m = TIGERDNR()
    missing, unexpected = m.load_state_dict(load_file(weights), strict=False)
    assert not missing and not unexpected, (missing[:5], unexpected[:5])
    m.eval()
    for p in m.parameters():
        p.requires_grad_(False)
    core = DialogCore(m.dialog).eval()

    torch.manual_seed(0)
    length = (FRAMES - 1) * 512
    x = torch.randn(1, length) * 0.1
    win = torch.hann_window(2048)
    with torch.no_grad():
        ref = m.dialog(x[:, None, :])[:, 2]
        spec = torch.stft(x, 2048, 512, window=win, return_complex=True)
        ri = torch.stack([spec.real, spec.imag], 1)
        assert ri.shape[-1] == FRAMES, ri.shape
        d = core(ri)
        y = torch.istft(torch.complex(d[:, 0], d[:, 1]), 2048, 512, window=win, length=length)
    err = float((y - ref).abs().max())
    print(f"torch wrapper vs original: max error {err:.3e} (signal max {float(ref.abs().max()):.3f})")
    assert err < 1e-4

    t0 = time.time()
    torch.onnx.export(core, (ri,), out, input_names=["spec"], output_names=["dialog"],
                      opset_version=18, dynamo=True, external_data=False)
    print(f"exported in {time.time() - t0:.0f}s, {os.path.getsize(out) / 1e6:.1f} MB")

    import onnxruntime as ort
    s = ort.InferenceSession(out, providers=["CPUExecutionProvider"])
    t0 = time.time()
    o = s.run(None, {s.get_inputs()[0].name: ri.numpy()})[0]
    err = float(np.abs(o - d.numpy()).max())
    rel = err / float(np.abs(d.numpy()).max())
    print(f"onnx vs torch: max error {err:.3e} (relative {rel:.2e}), {time.time() - t0:.1f}s per chunk")
    assert rel < 1e-3


if __name__ == "__main__":
    main()
