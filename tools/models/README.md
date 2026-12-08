# AI voice-removal models

Choicer Splicer can take the original dialogue out of a scene with one of two open
dialogue/music/effects separation models. Nothing here ships with the app: the
[Models workflow](../../.github/workflows/models.yml) downloads the original weights, converts
them to ONNX, checks them, and publishes them as the `models-v1` release, which the app
downloads from on request.

| Model | Original | What's kept | Input |
|---|---|---|---|
| TIGER-DnR | [JusperLee/TIGER-DnR](https://huggingface.co/JusperLee/TIGER-DnR) (Apache-2.0) | the dialogue network | 44.1 kHz, 1024 STFT frames (11.9 s) per call |
| Bandit v2 | [Zenodo 12701995](https://zenodo.org/records/12701995) `checkpoint-multi.ckpt` (CC BY-SA 4.0) | encoder + speech mask head | 48 kHz, any number of frames (8 s used) |

Both graphs take one mono spectrogram `[1, 2, 1025, frames]` (real, imaginary;
`n_fft=2048`, `hop=512`, periodic Hann, centred with reflect padding; Bandit's is divided by
`sqrt(sum(window²))`) and return the dialogue spectrogram in the same shape. The STFT, inverse
STFT, chunking and crossfades are done in Rust (`crates/splicer-core/src/separate.rs`), and the
background is the original audio minus the dialogue.

The export scripts check the ONNX output against the original PyTorch model, and the workflow
runs both models through the Rust engine on a film-style test mixture from the TIGER repository.

Run locally:

```sh
pip install --index-url https://download.pytorch.org/whl/cpu torch torchaudio
pip install -r tools/models/requirements.txt
python tools/models/export_tiger.py path/to/TIGER model.safetensors tiger-dnr-dialog.onnx
BANDIT_SRC=path/to/bandit-v2 python tools/models/export_bandit.py checkpoint-multi.ckpt bandit-v2-speech.onnx 8
```
