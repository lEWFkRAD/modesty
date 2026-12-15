#!/usr/bin/env bash
# Fast zero-overhead wrapper for cua-driver MCP on Linux (GNOME Wayland + XWayland).
# Resolves the live XAUTHORITY cookie from systemd user env before exec'ing cua-driver.
set -euo pipefail

if [ -z "${DISPLAY:-}" ]; then
  sys_disp="$(systemctl --user show-environment 2>/dev/null | sed -n 's/^DISPLAY=//p' | head -n1 || true)"
  export DISPLAY="${sys_disp:-:0}"
fi

sys_xauth="$(systemctl --user show-environment 2>/dev/null | sed -n 's/^XAUTHORITY=//p' | head -n1 || true)"
if [ -n "$sys_xauth" ] && [ -r "$sys_xauth" ]; then
  export XAUTHORITY="$sys_xauth"
elif [ -z "${XAUTHORITY:-}" ] || [ ! -r "${XAUTHORITY:-}" ]; then
  latest_xauth="$(ls -t "/run/user/$(id -u)"/.mutter-Xwaylandauth.* 2>/dev/null | head -n1 || true)"
  if [ -n "$latest_xauth" ] && [ -r "$latest_xauth" ]; then
    export XAUTHORITY="$latest_xauth"
  fi
fi

CUA_BIN="${MODESTY_CUA_DRIVER_BIN:-$HOME/.local/bin/cua-driver}"
exec "$CUA_BIN" mcp "$@"
