#!/usr/bin/env bash
curl -s -m 5 -o /tmp/v.html -w 'code=%{http_code} bytes=%{size_download}\n' http://127.0.0.1:8767/
head -c 250 /tmp/v.html; echo
echo ===JOURNAL===
journalctl -u ghosthand -n 8 --no-pager | tail -8