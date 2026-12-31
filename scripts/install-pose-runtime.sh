#!/usr/bin/env sh
# Downloads Apache-2.0 RTMPose-m (Halpe26) and YOLOX-tiny ONNX models into
# ~/.local/share/trakr/models/ for live pose estimation.
#
# Also expects ONNX Runtime 1.22 (`libonnxruntime.so.1.22.0`, plus CUDA 12 /
# cuDNN 9.8 libs for GTX 1070 GPU acceleration) in ~/.local/share/trakr/runtime/.
set -eu

DATA_DIR="${TRAKR_DATA_DIR:-$HOME/.local/share/trakr}"
MODELS="$DATA_DIR/models"
RUNTIME="$DATA_DIR/runtime"
mkdir -p "$MODELS" "$RUNTIME"

command -v curl >/dev/null 2>&1 || { echo "error: curl is required" >&2; exit 1; }
command -v python3 >/dev/null 2>&1 || { echo "error: python3 is required to unpack zip models" >&2; exit 1; }

download_model() {
  NAME="$1"
  URL="$2"
  DEST="$MODELS/$NAME"
  if [ -f "$DEST" ]; then
    echo "Already present: $DEST"
    return
  fi
  echo "Downloading $NAME..."
  TMP="$(mktemp)"
  curl -fsSL "$URL" -o "$TMP"
  python3 - "$TMP" "$DEST" <<'EOF_UNZIP'
import sys, zipfile, shutil
src, dst = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(src) as z:
    onnx = [m for m in z.namelist() if m.endswith(".onnx")][0]
    with z.open(onnx) as fin, open(dst, "wb") as fout:
        shutil.copyfileobj(fin, fout)
EOF_UNZIP
  rm -f "$TMP"
  echo "Installed $DEST"
}

download_model   "rtmpose-m-halpe26.onnx"   "https://download.openmmlab.com/mmpose/v1/projects/rtmposev1/onnx_sdk/rtmpose-m_simcc-body7_pt-body7-halpe26_700e-256x192-4d3e73dd_20230605.zip"

download_model   "yolox-tiny.onnx"   "https://download.openmmlab.com/mmpose/v1/projects/rtmposev1/onnx_sdk/yolox_tiny_8xb8-300e_humanart-6f3252f9.zip"

echo "Models ready in $MODELS."
if [ ! -e "$RUNTIME/libonnxruntime.so" ] && [ ! -e "$RUNTIME/libonnxruntime.so.1.22.0" ]; then
  echo "Note: place libonnxruntime.so.1.22.0 (and CUDA 12 / cuDNN 9.8 libs for GPU) in $RUNTIME"
fi
