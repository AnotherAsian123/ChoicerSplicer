#!/usr/bin/env bash
# Fetches Silero VAD's 16 kHz "sequence" ONNX export (MIT) from the silero-vad PyPI wheel,
# checks it, and copies it with its licence into DIST.
set -euo pipefail
DIST=${1:?usage: fetch_silero.sh DIST [STREAMING_COPY]}
VERSION=6.3
SHA256=b8918bcf4e9e13870dd43a6eda22ab4faaa0afcb22b9c7cd6bc85900d30cffca
work=$(mktemp -d)
pip download "silero-vad==$VERSION" --no-deps -d "$work" -q
unzip -q -o "$work"/silero_vad-*.whl -d "$work/x"
echo "$SHA256  $work/x/silero_vad/data/silero_vad_16k_sequence.onnx" | sha256sum -c
mkdir -p "$DIST"
cp "$work/x/silero_vad/data/silero_vad_16k_sequence.onnx" "$DIST/silero-vad-16k-sequence.onnx"
cp "$(find "$work/x" -name LICENSE -path '*dist-info*' | head -1)" "$DIST/SILERO-LICENSE.txt"
# The streaming model too, for checking the Rust output against it (not published).
if [ -n "${2:-}" ]; then mkdir -p "$(dirname "$2")"; cp "$work/x/silero_vad/data/silero_vad.onnx" "$2"; fi
echo "Silero VAD $VERSION ready in $DIST"
