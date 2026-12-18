#!/usr/bin/env bash
echo "=== GUI apps present ==="
for b in xterm xclock xeyes gnome-calculator firefox google-chrome chromium-browser nautilus gedit pluma zenity; do
  command -v "$b" >/dev/null 2>&1 && echo "HAVE $b" || echo "miss $b"
done
echo "=== Xvfb/openbox ==="
command -v Xvfb openbox xsetroot 2>/dev/null