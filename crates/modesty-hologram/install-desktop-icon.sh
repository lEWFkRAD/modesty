#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
BIN_DIR="${HOME}/.local/bin"
APP_DIR="${HOME}/.local/share/applications"
ICON_SVG_DIR="${HOME}/.local/share/icons/hicolor/scalable/apps"
ICON_PNG_DIR="${HOME}/.local/share/icons/hicolor/512x512/apps"

echo "Building release modesty-hologram..."
cargo build --release --manifest-path "${REPO_ROOT}/Cargo.toml" -p modesty-hologram

mkdir -p "${BIN_DIR}" "${APP_DIR}" "${ICON_SVG_DIR}" "${ICON_PNG_DIR}"
install -m 755 "${REPO_ROOT}/target/release/modesty-hologram" "${BIN_DIR}/modesty-hologram"
install -m 644 "${SCRIPT_DIR}/assets/modesty-hologram.svg" "${ICON_SVG_DIR}/modesty-hologram.svg"
install -m 644 "${SCRIPT_DIR}/assets/modesty-hologram.png" "${ICON_PNG_DIR}/modesty-hologram.png"

DESKTOP_FILE="${APP_DIR}/modesty-hologram.desktop"
cat > "${DESKTOP_FILE}" <<EOF
[Desktop Entry]
Version=1.0
Type=Application
Name=Modesty Obsidian Mouse
GenericName=3D Obsidian Mouse Hologram
Comment=Free-roaming transparent Rust 60fps 3D Obsidian Mouse companion with Click-to-Talk & Job Dispatch
Exec=${BIN_DIR}/modesty-hologram
Icon=${ICON_PNG_DIR}/modesty-hologram.png
Terminal=false
StartupWMClass=modesty-hologram
Categories=Utility;Development;
Keywords=modesty;mouse;hologram;ai;assistant;companion;
Actions=Talk;Stay;Hero;Cheese;

[Desktop Action Talk]
Name=Launch with Talk & Job HUD
Exec=${BIN_DIR}/modesty-hologram --talk

[Desktop Action Stay]
Name=Launch Anchored (No Roam)
Exec=${BIN_DIR}/modesty-hologram --stay

[Desktop Action Hero]
Name=Launch Hero Size
Exec=${BIN_DIR}/modesty-hologram --size hero

[Desktop Action Cheese]
Name=Launch with Holo-Cheese Toy
Exec=${BIN_DIR}/modesty-hologram --toy cheese
EOF
chmod 755 "${DESKTOP_FILE}"

if [ -d "${HOME}/Desktop" ]; then
  DESKTOP_SHORTCUT="${HOME}/Desktop/Modesty Obsidian Mouse.desktop"
  cp "${DESKTOP_FILE}" "${DESKTOP_SHORTCUT}"
  chmod 755 "${DESKTOP_SHORTCUT}"
  if command -v gio >/dev/null 2>&1; then
    gio set "${DESKTOP_SHORTCUT}" metadata::trusted true 2>/dev/null || true
  fi
fi

if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -f -t "${HOME}/.local/share/icons/hicolor" 2>/dev/null || true
fi
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "${APP_DIR}" 2>/dev/null || true
fi

echo "Installed Modesty Obsidian Mouse to ${BIN_DIR}/modesty-hologram and desktop launcher."
