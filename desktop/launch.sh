#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
export MODESTY_DESKTOP_DIR="$SCRIPT_DIR"
export GTK_IM_MODULE="${GTK_IM_MODULE:-gtk-im-context-simple}"
# WebKitGTK renders on GPU by default; the DMABUF renderer is opt-out only.
# WEBKIT_DISABLE_DMABUF_RENDERER=1 restores the old software-rendering path
# (escape hatch for historical NVIDIA repaint/input stalls on some Linux setups).
export WEBKIT_DISABLE_DMABUF_RENDERER="${WEBKIT_DISABLE_DMABUF_RENDERER:-0}"

for cand in \
  "$SCRIPT_DIR/../target/release/modesty-desktop" \
  "$HOME/.local/bin/modesty-desktop" \
  "$SCRIPT_DIR/../target/debug/modesty-desktop" \
  "$(command -v modesty-desktop 2>/dev/null || true)"; do
  if [[ -n "$cand" && -x "$cand" ]]; then
    exec "$cand" "$@"
  fi
done

echo "[modesty-desktop] native modesty-desktop binary not found; build with: cargo build --release -p modesty-desktop" >&2
exit 1
