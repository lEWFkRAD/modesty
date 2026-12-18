#!/usr/bin/env bash
set -euo pipefail
cp /mnt/c/Users/Administrator/ghosthand/ghosthand_daemon.py /root/ghosthand/
systemctl restart ghosthand
sleep 4
systemctl is-active ghosthand
curl -s -m 5 http://127.0.0.1:8767/ | grep -o 'UNIFIED[^<]*' | head -1 || true
curl -s -m 5 http://127.0.0.1:8767/ | grep -oE 'UNIFIED[^<]+' | head -1