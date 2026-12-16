#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"

for cand in \
  "$SCRIPT_DIR/../target/release/modesty-hologram" \
  "$HOME/.local/bin/modesty-hologram" \
  "$SCRIPT_DIR/../target/debug/modesty-hologram" \
  "$(command -v modesty-hologram 2>/dev/null || true)"; do
  if [[ -n "$cand" && -x "$cand" ]]; then
    exec "$cand" "$@"
  fi
done

echo "[modesty-hologram] native modesty-hologram binary not found; build it from the standalone modesty-hologram repository and install to ~/.local/bin/modesty-hologram" >&2
exit 1
