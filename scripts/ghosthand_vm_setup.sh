#!/usr/bin/env bash
set -euo pipefail
cd ~/ghosthand
python3 -m venv venv
./venv/bin/pip install -q numpy pillow
./venv/bin/pip install -q torch --index-url https://download.pytorch.org/whl/cpu
./venv/bin/python -c "import numpy, torch; print('DEPS-OK', torch.__version__)"