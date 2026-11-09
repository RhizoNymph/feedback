# Sets up the local segmentation pipeline (ADR-71): a Python environment with PyTorch (CUDA),
# Ultralytics and MediaPipe in %LOCALAPPDATA%\feedback\segment\venv, where the app looks for it.
# Needs Python 3.10+ (python.org) and an NVIDIA GPU for useful speed; about 3 GB of downloads.
# Models (YOLOE-26, ~30 MB, plus its text encoder; MediaPipe's face and hand landmarkers,
# 12 MB) download the first time a node segments.
$ErrorActionPreference = "Stop"
$base = Join-Path $env:LOCALAPPDATA "feedback\segment"
$venv = Join-Path $base "venv"
New-Item -ItemType Directory -Force $base | Out-Null
if (-not (Test-Path (Join-Path $venv "Scripts\python.exe"))) {
    Write-Host "Making $venv"
    python -m venv $venv
}
$py = Join-Path $venv "Scripts\python.exe"
& $py -m pip install --upgrade pip
& $py -m pip install torch torchvision --index-url https://download.pytorch.org/whl/cu130
& $py -m pip install -r (Join-Path $PSScriptRoot "requirements.txt")
& $py -c "import torch; print('PyTorch', torch.__version__, '- CUDA GPU:', torch.cuda.get_device_name(0) if torch.cuda.is_available() else 'none (will run on the CPU, slowly)')"
Write-Host "Done. Restart feedback if a segment node said it wasn't set up."
