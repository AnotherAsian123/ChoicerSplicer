"""Writes models.json: size and SHA-256 of every file the app may download."""
import hashlib, json, os, sys

d = sys.argv[1]
MODELS = ["tiger-dnr-dialog.onnx", "bandit-v2-speech.onnx", "silero-vad-16k-sequence.onnx"]


def entry(name):
    p = os.path.join(d, name)
    h = hashlib.sha256()
    with open(p, "rb") as f:
        for b in iter(lambda: f.read(1 << 20), b""):
            h.update(b)
    return {"file": name, "sha256": h.hexdigest(), "size": os.path.getsize(p)}


print(json.dumps({
    "version": 1,
    "models": [entry(m) for m in MODELS if os.path.exists(os.path.join(d, m))],
    # The library the app loads comes first.
    "runtime": {"windows-x86_64": [entry("onnxruntime.dll"), entry("onnxruntime_providers_shared.dll"), entry("DirectML.dll")]},
}, indent=2))
