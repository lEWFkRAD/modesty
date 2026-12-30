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
#   MODESTY_REQUIRE_SHA256=1 fail closed if release does not publish a .sha256 checksum
#   MODESTY_FROM_SOURCE=1  build both binaries (CLI/TUI + desktop GUI) with cargo
#                           in one pass instead of downloading release assets.
#                           The source checkout to build is the current directory
#                           when it is a Modesty checkout, else $MODESTY_SOURCE_DIR
#                           (default: ~/modesty), cloned if missing.
#
# Flags:
#   --from-source          same as MODESTY_FROM_SOURCE=1
#   --skip-desktop         same as MODESTY_SKIP_DESKTOP=1
#   --setup                run `modesty setup` after installation
set -euo pipefail

FROM_SOURCE="${MODESTY_FROM_SOURCE:-0}"
SKIP_DESKTOP="${MODESTY_SKIP_DESKTOP:-0}"
RUN_SETUP=0
for arg in "$@"; do
  case "${arg}" in
    --from-source) FROM_SOURCE=1 ;;
    --skip-desktop) SKIP_DESKTOP=1 ;;
    --setup) RUN_SETUP=1 ;;
    *)
      echo "Error: unknown argument '${arg}'. Usage: install.sh [--from-source] [--skip-desktop] [--setup]" >&2
      exit 2
      ;;
  esac
done

REPO="${MODESTY_REPO:-lEWFkRAD/modesty}"
VERSION="${MODESTY_VERSION:-}"
INSTALL_DIR="${MODESTY_INSTALL_DIR:-${HOME}/.local/bin}"
ASSETS_DIR="${MODESTY_ASSETS_DIR:-${HOME}/.modesty/desktop}"

# A new install of the desktop app starts with the Sage look. The app can not tell by
# itself when setup or the terminal app has run first, so note it here. A data folder
# that is already there means Modesty was in use: it keeps its look and is left alone.
note_new_install() {
  local data_dir="${MODESTY_DATA_DIR:-${HOME}/.modesty}"
  if [[ -e "${data_dir}" ]]; then
    return 0
  fi
  mkdir -p "${data_dir}"
  printf '%s\n' '{ "startTheme": "sage" }' > "${data_dir}/desktop-prefs.json"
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

build_from_source() {
  local src_dir="${MODESTY_SOURCE_DIR:-${HOME}/modesty}"
  if [[ -f "Cargo.toml" && -d "crates/modesty-desktop" ]]; then
    src_dir="$(pwd)"
  fi
  if [[ ! -f "${src_dir}/Cargo.toml" ]]; then
    echo "Cloning Modesty source -> ${src_dir}..."
    mkdir -p "$(dirname "${src_dir}")"
    git clone --depth 1 "https://github.com/${REPO}.git" "${src_dir}"
  fi
  if [[ -n "${VERSION}" ]]; then
    (cd "${src_dir}" && git fetch --depth 1 origin "refs/tags/${VERSION}:refs/tags/${VERSION}" 2>/dev/null || true)
    (cd "${src_dir}" && git checkout -q "${VERSION}" 2>/dev/null || echo "Warning: could not check out ${VERSION} in ${src_dir}; building working tree." >&2)
  fi
  if ! command -v cargo >/dev/null 2>&1; then
    echo "Error: cargo not found on PATH. Install Rust first (https://rustup.rs)." >&2
    exit 1
  fi
  local target
  mkdir -p "${INSTALL_DIR}"
  if [[ "${SKIP_DESKTOP}" != "1" ]]; then
    echo "Building modesty + modesty-desktop (cargo build --release) in ${src_dir}..."
    (cd "${src_dir}" && cargo build --release -p modesty-cli -p modesty-desktop)
    install_binary "${src_dir}/target/release/modesty" "${INSTALL_DIR}/modesty"
    install_binary "${src_dir}/target/release/modesty-desktop" "${INSTALL_DIR}/modesty-desktop"
    echo "  CLI/TUI  -> ${INSTALL_DIR}/modesty"
    echo "  GUI      -> ${INSTALL_DIR}/modesty-desktop"
    # Stage the GUI assets exactly like the release tarball does
    # (desktop/renderer, desktop/widget, icons), so modesty-desktop finds them.
    echo "  UI assets -> ${ASSETS_DIR}"
    rm -rf "${ASSETS_DIR}"
    note_new_install
    mkdir -p "${ASSETS_DIR}"
    cp -a "${src_dir}/desktop/renderer" "${src_dir}/desktop/widget" "${ASSETS_DIR}/"
    for icon in icon.png icon-light.png; do
      [[ -f "${src_dir}/desktop/${icon}" ]] && cp -a "${src_dir}/desktop/${icon}" "${ASSETS_DIR}/"
    done
    if [[ ! -f "${ASSETS_DIR}/renderer/index.html" ]]; then
      echo "Error: staged GUI assets are missing renderer/index.html." >&2
      exit 1
    fi
  else
    echo "Building modesty (cargo build --release) in ${src_dir}..."
    (cd "${src_dir}" && cargo build --release -p modesty-cli)
    install_binary "${src_dir}/target/release/modesty" "${INSTALL_DIR}/modesty"
    echo "  CLI/TUI  -> ${INSTALL_DIR}/modesty (desktop skipped)"
  fi
}

if [[ "${FROM_SOURCE}" == "1" ]]; then
  build_from_source
  if [[ -x "${INSTALL_DIR}/modesty" ]]; then
    "${INSTALL_DIR}/modesty" --version || true
    if [[ "${RUN_SETUP}" == "1" ]]; then
      "${INSTALL_DIR}/modesty" setup
    else
      echo "Run 'modesty setup' or launch Modesty Desktop to select and download your local model."
    fi
  fi
  exit 0
fi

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

sha256_of_file() {
  local file="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "${file}" | awk '{print tolower($1)}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "${file}" | awk '{print tolower($1)}'
  else
    return 1
  fi
}

lookup_asset_url() {
  local exact_name="$1"
  printf '%s' "${RELEASE_JSON}" \
    | grep -o '"browser_download_url": *"[^"]*"' \
    | sed 's/.*"browser_download_url": *"\([^"]*\)".*/\1/' \
    | awk -v target="/${exact_name}" 'substr($0, length($0) - length(target) + 1) == target { print; exit }'
}

verify_asset_checksum() {
  local name="$1"
  local file="$2"
  local expected=""
  local sha_url
  sha_url="$(lookup_asset_url "${name}.sha256" || true)"
  if [[ -n "${sha_url}" ]]; then
    expected="$(curl -fsSL "${sha_url}" | awk '{print tolower($1)}' | head -1)"
  elif [[ -n "${SHA256SUMS_CONTENT:-}" ]]; then
    expected="$(printf '%s\n' "${SHA256SUMS_CONTENT}" | awk -v f="${name}" '$2 == f || $2 == ("*" f) { print tolower($1); exit }')"
  fi

  if [[ -z "${expected}" ]]; then
    if [[ "${MODESTY_REQUIRE_SHA256:-0}" == "1" ]]; then
      echo "Error: MODESTY_REQUIRE_SHA256=1 and no SHA-256 checksum published for ${name}." >&2
      return 1
    fi
    return 0
  fi

  local actual
  actual="$(sha256_of_file "${file}")" || {
    echo "Error: cannot verify SHA-256 for ${name} (neither sha256sum nor shasum installed)." >&2
    return 1
  }
  if [[ "${actual}" != "${expected}" ]]; then
    echo "Error: SHA-256 mismatch for ${name}: expected ${expected}, got ${actual}." >&2
    return 1
  fi
  echo "  verified sha256(${name}) = ${actual:0:16}..." >&2
}

SHA256SUMS_CONTENT=""
if sums_url="$(lookup_asset_url "SHA256SUMS.txt" || true)" && [[ -n "${sums_url}" ]]; then
  SHA256SUMS_CONTENT="$(curl -fsSL "${sums_url}" 2>/dev/null || true)"
fi

fetch_asset() {
  local name="$1"
  local url
  url="$(lookup_asset_url "${name}" || true)"
  if [[ -z "${url}" ]]; then
    url="$(printf '%s' "${RELEASE_JSON}" | grep -o "\"browser_download_url\": *\"[^\"]*${name}[^\"]*\"" | head -1 | sed 's/.*"browser_download_url": *"\([^"]*\)".*/\1/')"
  fi
  if [[ -z "${url}" ]]; then
    return 1
  fi
  local tmp
  tmp="$(mktemp "${TMPDIR:-/tmp}/modesty-asset.XXXXXX")"
  curl -fsSL "${url}" -o "${tmp}"
  if ! verify_asset_checksum "${name}" "${tmp}"; then
    rm -f "${tmp}"
    return 1
  fi
  printf '%s' "${tmp}"
}

echo "Installing Modesty ${tag}..."

TMP_BIN="$(fetch_asset "${BINARY}")" || { echo "Error: no ${BINARY} asset in release ${tag}." >&2; exit 1; }
install_binary "${TMP_BIN}" "${INSTALL_DIR}/modesty"
echo "  CLI/TUI  -> ${INSTALL_DIR}/modesty"

if [[ "${SKIP_DESKTOP}" != "1" ]]; then
  if TMP_DESKTOP="$(fetch_asset "${DESKTOP_BINARY}")"; then
    note_new_install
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
if [[ "${RUN_SETUP}" == "1" && -x "${INSTALL_DIR}/modesty" ]]; then
  "${INSTALL_DIR}/modesty" setup
else
  echo "Run 'modesty setup' or launch Modesty Desktop to select and download your local model."
fi