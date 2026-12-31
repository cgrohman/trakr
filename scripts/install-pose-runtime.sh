#!/usr/bin/env sh
# Installs everything live pose estimation needs into ~/.local/share/trakr:
#
#   models/   RTMPose-m (Halpe26) and YOLOX-tiny, Apache-2.0
#   runtime/  ONNX Runtime 1.22, plus CUDA 12 / cuDNN 9.8 on NVIDIA machines
#
# The versions are pinned on purpose: newer cuDNN (9.29) fails on a GTX 1070.
# Files are real copies checked against known SHA-256 sums, so clearing a pip or
# uv cache cannot break them. Safe to run again: what is already there is kept.
#
#   --cpu   skip the NVIDIA libraries (1.6 of the 1.9 GB download)
set -eu

DATA_DIR="${TRAKR_DATA_DIR:-$HOME/.local/share/trakr}"
MODELS="$DATA_DIR/models"
RUNTIME="$DATA_DIR/runtime"

GPU=1
case "${1:-}" in
  "") command -v nvidia-smi >/dev/null 2>&1 || GPU=0 ;;
  --cpu) GPU=0 ;;
  *) echo "usage: $0 [--cpu]" >&2; exit 2 ;;
esac

command -v curl >/dev/null 2>&1 || { echo "error: curl is required" >&2; exit 1; }
command -v python3 >/dev/null 2>&1 || { echo "error: python3 is required to unpack downloads" >&2; exit 1; }

mkdir -p "$MODELS" "$RUNTIME"
# Beside the destination, so finished files can be moved into place in one step.
WORK="$(mktemp -d "$DATA_DIR/.install.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
trap 'exit 1' HUP INT TERM

matches() { # FILE SHA256
  python3 - "$1" "$2" <<'EOF_SHA'
import hashlib, sys
digest = hashlib.sha256()
with open(sys.argv[1], "rb") as f:
    for chunk in iter(lambda: f.read(1 << 20), b""):
        digest.update(chunk)
sys.exit(digest.hexdigest() != sys.argv[2])
EOF_SHA
}

# download_model NAME SHA256 URL: the sum is of the unpacked .onnx file.
download_model() {
  NAME="$1"
  SHA="$2"
  URL="$3"
  DEST="$MODELS/$NAME"
  if [ -f "$DEST" ] && matches "$DEST" "$SHA"; then
    echo "Already present: $DEST"
    return
  fi
  echo "Downloading $NAME..."
  curl -fsSL "$URL" -o "$WORK/model.zip"
  python3 - "$WORK/model.zip" "$WORK/$NAME" <<'EOF_UNZIP'
import sys, zipfile, shutil
src, dst = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(src) as z:
    onnx = [m for m in z.namelist() if m.endswith(".onnx")][0]
    with z.open(onnx) as fin, open(dst, "wb") as fout:
        shutil.copyfileobj(fin, fout)
EOF_UNZIP
  matches "$WORK/$NAME" "$SHA" || { echo "error: checksum mismatch, refusing to install $NAME" >&2; exit 1; }
  mv "$WORK/$NAME" "$DEST"
  rm -f "$WORK/model.zip"
  echo "Installed $DEST"
}

# download_libs SHA256 URL: put a Python wheel's shared libraries in runtime/.
download_libs() {
  SHA="$1"
  URL="$2"
  WHEEL="${URL##*/}"
  # Written last, and lists what was installed, so a missing file, a broken link
  # or an interrupted run is repaired by running this again.
  DONE="$RUNTIME/.$SHA"
  if [ -f "$DONE" ]; then
    INTACT=1
    while read -r LIB; do
      { [ -f "$RUNTIME/$LIB" ] && [ ! -L "$RUNTIME/$LIB" ]; } || INTACT=0
    done <"$DONE"
    if [ "$INTACT" = 1 ]; then
      echo "Already present: $WHEEL"
      return
    fi
  fi
  echo "Downloading $WHEEL..."
  if [ -t 2 ]; then
    curl -fL --progress-bar "$URL" -o "$WORK/wheel"
  else
    curl -fsSL "$URL" -o "$WORK/wheel"
  fi
  matches "$WORK/wheel" "$SHA" || { echo "error: checksum mismatch, refusing to install $WHEEL" >&2; exit 1; }
  python3 - "$WORK/wheel" "$RUNTIME" "$WORK" "$DONE" <<'EOF_LIBS'
import os, re, shutil, sys, zipfile
wheel, runtime, work, done = sys.argv[1:]
names = []
with zipfile.ZipFile(wheel) as z:
    for member in z.namelist():
        name = os.path.basename(member)
        # TensorRT needs libraries trakr does not install.
        if not re.fullmatch(r"lib.+\.so(\.\d+)*", name) or "tensorrt" in name:
            continue
        staged = os.path.join(work, name)
        with z.open(member) as src, open(staged, "wb") as dst:
            shutil.copyfileobj(src, dst)
        os.chmod(staged, 0o755)
        os.replace(staged, os.path.join(runtime, name))
        names.append(name)
if not names:
    sys.exit("error: no libraries found in the download")
with open(done, "w") as f:
    f.write("".join(n + "\n" for n in names))
EOF_LIBS
  rm -f "$WORK/wheel"
}

download_model \
  "rtmpose-m-halpe26.onnx" \
  26f3a19e61304a600dfb82d1001d41d24343b89fc70a33ffc84657e0b0bf2ecf \
  "https://download.openmmlab.com/mmpose/v1/projects/rtmposev1/onnx_sdk/rtmpose-m_simcc-body7_pt-body7-halpe26_700e-256x192-4d3e73dd_20230605.zip"

download_model \
  "yolox-tiny.onnx" \
  ceb11c07298f95c50d7c5abeb906d03340c85f23aa79e3e66966e7fb6c307250 \
  "https://download.openmmlab.com/mmpose/v1/projects/rtmposev1/onnx_sdk/yolox_tiny_8xb8-300e_humanart-6f3252f9.zip"

if [ "$(uname -s)-$(uname -m)" != "Linux-x86_64" ]; then
  echo "Models ready in $MODELS."
  echo "Note: the runtime is only installed on 64-bit x86 Linux. Place ONNX Runtime 1.22 in $RUNTIME yourself."
  exit 0
fi

PYPI="https://files.pythonhosted.org/packages"
# The GPU build also runs on the CPU, which is what --cpu uses it for.
download_libs 86b064c8f6cbe6da03f51f46351237d985f8fd5eb907d3f9997ea91881131a13 \
  "$PYPI/b5/5c/3f9700ba277d52c121dd2cebc8a672fb60b53e888972fc6682b6692a766c/onnxruntime_gpu-1.22.0-cp312-cp312-manylinux_2_27_x86_64.manylinux_2_28_x86_64.whl"
if [ "$GPU" = 1 ]; then
  download_libs 25bba2dfb01d48a9b59ca474a1ac43c6ebf7011f1b0b8cc44f54eb6ac48a96c3 \
    "$PYPI/bc/46/a92db19b8309581092a3add7e6fceb4c301a3fd233969856a8cbf042cd3c/nvidia_cuda_runtime_cu12-12.9.79-py3-none-manylinux2014_x86_64.manylinux_2_17_x86_64.whl"
  download_libs e3f1171dbdc83c5932a45f0f4c99180a70de9bd2718c1ab77d14104f6d7147f9 \
    "$PYPI/46/0c/c75bbfb967457a0b7670b8ad267bfc4fffdf341c074e0a80db06c24ccfd4/nvidia_nvjitlink_cu12-12.9.86-py3-none-manylinux2010_x86_64.manylinux_2_12_x86_64.whl"
  download_libs 210cf05005a447e29214e9ce50851e83fc5f4358df8b453155d5e1918094dcb4 \
    "$PYPI/b8/85/e4af82cc9202023862090bfca4ea827d533329e925c758f0cde964cb54b7/nvidia_cuda_nvrtc_cu12-12.9.86-py3-none-manylinux2010_x86_64.manylinux_2_12_x86_64.whl"
  download_libs d7d51055f161b317c7105ddaae90e71eda059026074ffef93cf7cde2886bfe72 \
    "$PYPI/7b/ea/9b6c36aef90766eebb4763aded157039e797ae9789c9c216e960d1d3cd47/nvidia_cublas_cu12-12.9.3.13-py3-none-manylinux_2_27_x86_64.whl"
  download_libs c67884f2a7d276b4b80eb56a79322a95df592ae5e765cf1243693365ccab4e28 \
    "$PYPI/95/f4/61e6996dd20481ee834f57a8e9dca28b1869366a135e0d42e2aa8493bdd4/nvidia_cufft_cu12-11.4.1.4-py3-none-manylinux2014_x86_64.manylinux_2_17_x86_64.whl"
  download_libs 49b274db4780d421bd2ccd362e1415c13887c53c214f0d4b761752b8f9f6aa1e \
    "$PYPI/31/44/193a0e171750ca9f8320626e8a1f2381e4077a65e69e2fb9708bd479e34a/nvidia_curand_cu12-10.3.10.19-py3-none-manylinux_2_27_x86_64.whl"
  download_libs d6b02cd0e3e24aa31d0193a8c39fec239354360d7d81055edddb69f35d53a4c8 \
    "$PYPI/77/f0/8236c886a061d203e51247aec2b8e3a8f5350178251ab57237daf2140680/nvidia_cudnn_cu12-9.8.0.87-py3-none-manylinux_2_27_x86_64.whl"
fi

echo "Live pose is ready in $DATA_DIR."
