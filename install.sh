#!/usr/bin/env bash
# Modesty installer: one easy package for the GUI, harness, and TUI.
#
#   curl -fsSL https://raw.githubusercontent.com/lEWFkRAD/modesty/main/install.sh | bash
#
# Installs the `modesty` CLI/TUI binary, the `modesty-desktop` GUI binary,
# and the desktop UI assets from a GitHub release (lEWFkRAD/modesty).
#
# Environment overrides:
#   MODESTY_VERSION        release tag to install (default: latest)
#   MODESTY_REPO           release repo (default: lEWFkRAD/modesty)
#   MODESTY_INSTALL_DIR    binary destination (default: ~/.local/bin)
#   MODESTY_ASSETS_DIR     desktop UI assets destination (default: ~/.modesty/desktop)
#   MODESTY_SKIP_DESKTOP=1 install only the CLI/TUI binary
set -euo pipefail

REPO="${MODESTY_REPO:-lEWFkRAD/modesty}"
VERSION="${MODESTY_VERSION:-}"
INSTALL_DIR="${MODESTY_INSTALL_DIR:-${HOME}/.local/bin}"
ASSETS_DIR="${MODESTY_ASSETS_DIR:-${HOME}/.modesty/desktop}"
SKIP_DESKTOP="${MODESTY_SKIP_DESKTOP:-0}"

OS="$(uname -s | tr '[:upper:]' '[:lower:]')"
ARCH="$(uname -m)"

case "${OS}-${ARCH}" in
  linux-x86_64)
    BINARY="modesty-Linux-X64"
    DESKTOP_BINARY="modesty-desktop-Linux-X64"
    ASSETS_ARCHIVE="modesty-desktop-assets.tar.gz"
    ;;
  darwin-arm64)
    BINARY="modesty-macOS-ARM64"
    DESKTOP_BINARY="modesty-desktop-macOS-ARM64"
    ASSETS_ARCHIVE="modesty-desktop-assets.tar.gz"
    ;;
  *)
    echo "Error: unsupported platform ${OS}-${ARCH}." >&2
    echo "Windows users: run deploy\\windows\\install-staff.ps1 from the repo." >&2
    echo "Other platforms: build from source with 'cargo build --release'." >&2
    exit 1
    ;;
esac

API="https://api.github.com/repos/${REPO}/releases"
if [[ -n "${VERSION}" ]]; then
  RELEASE_JSON="${API}/tags/${VERSION}"
else
  RELEASE_JSON="${API}/latest"
fi

echo "Resolving latest Modesty release from ${REPO}..."
RELEASE_JSON="$(curl -fsSL -H 'Accept: application/vnd.github+json' "${RELEASE_JSON}")"

tag="$(printf '%s' "${RELEASE_JSON}" | grep -o '"tag_name": *"[^"]*"' | head -1 | sed 's/.*"tag_name": *"\([^"]*\)".*/\1/')"
if [[ -z "${tag}" ]]; then
  echo "Error: could not resolve a release tag from ${REPO}." >&2
  exit 1
fi

fetch_asset() {
  local name="$1"
  local url
  url="$(printf '%s' "${RELEASE_JSON}" | grep -o "\"browser_download_url\": *\"[^\"]*${name}[^\"]*\"" | head -1 | sed 's/.*"browser_download_url": *"\([^"]*\)".*/\1/')"
  if [[ -z "${url}" ]]; then
    return 1
  fi
  local tmp
  tmp="$(mktemp "${TMPDIR:-/tmp}/modesty-asset.XXXXXX")"
  curl -fsSL "${url}" -o "${tmp}"
  printf '%s' "${tmp}"
}

install_binary() {
  local tmp="$1"
  local dest="$2"
  mkdir -p "$(dirname "${dest}")"
  if [[ -f "${dest}" ]]; then
    cp "${dest}" "${dest}.bak" 2>/dev/null || true
  fi
  chmod +x "${tmp}"
  mv "${tmp}" "${dest}"
}

echo "Installing Modesty ${tag}..."

TMP_BIN="$(fetch_asset "${BINARY}")" || { echo "Error: no ${BINARY} asset in release ${tag}." >&2; exit 1; }
install_binary "${TMP_BIN}" "${INSTALL_DIR}/modesty"
echo "  CLI/TUI  -> ${INSTALL_DIR}/modesty"

if [[ "${SKIP_DESKTOP}" != "1" ]]; then
  if TMP_DESKTOP="$(fetch_asset "${DESKTOP_BINARY}")"; then
    install_binary "${TMP_DESKTOP}" "${INSTALL_DIR}/modesty-desktop"
    echo "  GUI      -> ${INSTALL_DIR}/modesty-desktop"
  else
    echo "  GUI      skipped (no ${DESKTOP_BINARY} asset in release ${tag})"
  fi

  if TMP_ASSETS="$(fetch_asset "${ASSETS_ARCHIVE}")"; then
    mkdir -p "${ASSETS_DIR}"
    tar -xzf "${TMP_ASSETS}" -C "${ASSETS_DIR}"
    rm -f "${TMP_ASSETS}"
    echo "  UI assets -> ${ASSETS_DIR}"
  else
    echo "  UI assets skipped (no ${ASSETS_ARCHIVE} in release ${tag})"
  fi
fi

if ! command -v modesty >/dev/null 2>&1; then
  echo "Installed. Add ${INSTALL_DIR} to your PATH, then run: modesty --version"
else
  "${INSTALL_DIR}/modesty" --version || true
fi