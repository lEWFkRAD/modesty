#!/usr/bin/env bash
set -euo pipefail
cat > /etc/systemd/system/ghosthand.service <<'UNIT'
[Unit]
Description=Ghosthand unified reflex daemon (WINHOST WSL, no-model)
After=network.target

[Service]
Type=simple
WorkingDirectory=/root/ghosthand
ExecStart=/root/ghosthand/venv/bin/python /root/ghosthand/ghosthand_daemon.py --host 0.0.0.0 --port 8767 --display :99 --no-model
Restart=on-failure
RestartSec=3
Environment=PYTHONUNBUFFERED=1

[Install]
WantedBy=multi-user.target
UNIT
systemctl daemon-reload
systemctl enable --now ghosthand.service
sleep 5
systemctl is-active ghosthand.service
tail -3 /root/ghosthand/daemon.log 2>/dev/null || true
journalctl -u ghosthand -n 5 --no-pager 2>/dev/null | tail -5 || true