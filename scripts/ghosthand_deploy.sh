#!/usr/bin/env bash
# Deploy the Ghosthand unified reflex daemon to a remote Linux / WSL target over SSH.
# The daemon runs CPU-only (--no-model): Xvfb + XTest + AT-SPI, no CUDA/Dexter needed.
# Usage: ./ghosthand_deploy.sh <ssh-host> [port] [display]
#   e.g.  ./ghosthand_deploy.sh omarchy 8767 :98
set -euo pipefail

HOST="${1:?usage: ghosthand_deploy.sh <ssh-host> [port] [display]}"
PORT="${2:-8767}"
DISPLAY_NUM="${3:-:98}"
SRC="$(cd "$(dirname "$0")" && pwd)"
REMOTE_DIR='$HOME/ghosthand'

echo "==> rsync daemon files to $HOST:$REMOTE_DIR"
ssh "$HOST" "mkdir -p $REMOTE_DIR"
scp -q "$SRC/ghosthand_daemon.py" "$SRC/ghosthand_math.py" \
      "$SRC/dexter_pointer_mcp.py" "$SRC/ghosthand_decider.py" \
      "$HOST:$REMOTE_DIR/"

echo "==> set up venv + deps on $HOST"
ssh "$HOST" 'bash -s' <<'REMOTE'
set -euo pipefail
cd "$HOME/ghosthand"
command -v python3 >/dev/null || { echo "python3 missing on target"; exit 1; }
[ -d venv ] || python3 -m venv venv
./venv/bin/pip install -q --upgrade pip
./venv/bin/pip install -q numpy pillow \
  || true
./venv/bin/pip install -q torch --index-url https://download.pytorch.org/whl/cpu \
  || ./venv/bin/pip install -q torch
if ! command -v Xvfb >/dev/null 2>&1; then
  sudo apt-get update -y && sudo apt-get install -y xvfb openbox x11-utils
fi
REMOTE

echo "==> install + start systemd user service on $HOST"
ssh "$HOST" "bash -s" <<REMOTE
set -euo pipefail
mkdir -p "\$HOME/.config/systemd/user"
cat > "\$HOME/.config/systemd/user/ghosthand.service" <<UNIT
[Unit]
Description=Ghosthand remote reflex daemon (no-model)
After=network.target

[Service]
Type=simple
WorkingDirectory=$HOME/ghosthand
ExecStart=$HOME/ghosthand/venv/bin/python $HOME/ghosthand/ghosthand_daemon.py --host 0.0.0.0 --port $PORT --display $DISPLAY_NUM --no-model
Restart=on-failure
RestartSec=3
Environment=PYTHONUNBUFFERED=1

[Install]
WantedBy=default.target
UNIT
systemctl --user daemon-reload
systemctl --user enable --now ghosthand.service
sleep 2
systemctl --user status ghosthand.service --no-pager | head -6
REMOTE

echo "==> done. Viewer: http://$HOST:$PORT/   MCP: http://$HOST:$PORT/mcp"