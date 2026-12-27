#!/usr/bin/env bash
# Build Linux release installers for Modesty Desktop:
#   1) Debian/Ubuntu .deb package (when dpkg-deb is available)
#   2) Portable distro-agnostic .tar.gz bundle with install.sh / uninstall.sh
# Plus SHA-256 checksums for every artifact. Zero model weights (.basalt) bundled.
set -euo pipefail
umask 022

VERSION="1.0.0"
ARCH="$(uname -m)"
RELEASE_DIR=""
OUT_DIR=""
SKIP_DEB=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --version) VERSION="$2"; shift 2 ;;
    --arch) ARCH="$2"; shift 2 ;;
    --release-dir) RELEASE_DIR="$2"; shift 2 ;;
    --out-dir) OUT_DIR="$2"; shift 2 ;;
    --skip-deb) SKIP_DEB=1; shift ;;
    -h|--help)
      echo "Usage: $0 [--version 1.0.0] [--arch x86_64] [--release-dir path] [--out-dir path] [--skip-deb]"
      exit 0
      ;;
    *) echo "Unknown arg: $1" >&2; exit 2 ;;
  esac
done

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
RELEASE_DIR="${RELEASE_DIR:-$REPO_ROOT/target/release}"
OUT_DIR="${OUT_DIR:-$SCRIPT_DIR/build}"

if [[ ! "$VERSION" =~ ^[0-9][0-9A-Za-z.+-]*$ ]]; then
  echo "Invalid --version: '$VERSION' (expected semver-like string)" >&2
  exit 2
fi
if [[ -z "$OUT_DIR" || "$OUT_DIR" == "/" ]]; then
  echo "Refusing unsafe --out-dir: '$OUT_DIR'" >&2
  exit 2
fi

DEB_ARCH="amd64"
case "$ARCH" in
  x86_64|amd64) ARCH="x86_64"; DEB_ARCH="amd64" ;;
  aarch64|arm64) ARCH="arm64"; DEB_ARCH="arm64" ;;
  *) echo "Unsupported Linux arch: $ARCH" >&2; exit 2 ;;
esac

stage_desktop_assets() {
  local dest="$1"
  mkdir -p "$dest"
  cp -a "$REPO_ROOT/desktop/renderer" "$dest/renderer"
  if [[ -d "$REPO_ROOT/desktop/widget" ]]; then
    cp -a "$REPO_ROOT/desktop/widget" "$dest/widget"
  fi
  for icon in icon.png icon-light.png; do
    if [[ -f "$REPO_ROOT/desktop/$icon" ]]; then
      install -m 0644 "$REPO_ROOT/desktop/$icon" "$dest/$icon"
    fi
  done
}

assert_no_model_weights() {
  local stage_dir="$1"
  local label="$2"
  if find "$stage_dir" \( -type d -iname 'models' -o -type f \( -iname '*.basalt' -o -iname '*.gguf' -o -iname '*.onnx' \) \) | grep -q .; then
    echo "Refusing to package ${label} containing model weights!" >&2
    exit 1
  fi
}

for req in \
  "$RELEASE_DIR/modesty" \
  "$RELEASE_DIR/modesty-desktop" \
  "$REPO_ROOT/desktop/renderer/index.html" \
  "$REPO_ROOT/desktop/icon.png" \
  "$SCRIPT_DIR/modesty.desktop"; do
  if [[ ! -f "$req" ]]; then
    echo "Missing required input: $req (run: cargo build --release -p modesty-cli -p modesty-desktop)" >&2
    exit 1
  fi
done

rm -rf "$OUT_DIR/stage-tar" "$OUT_DIR/stage-deb"
mkdir -p "$OUT_DIR"

# ---------------------------------------------------------------------------
# 1. Portable tarball bundle (installs to ~/.local or --prefix /usr/local)
# ---------------------------------------------------------------------------
BUNDLE_NAME="Modesty-${VERSION}-linux-${ARCH}"
TAR_STAGE="$OUT_DIR/stage-tar/$BUNDLE_NAME"
mkdir -p "$TAR_STAGE/bin" "$TAR_STAGE/share/modesty/data" "$TAR_STAGE/share/applications" "$TAR_STAGE/share/icons/hicolor/256x256/apps"

install -m 0755 "$RELEASE_DIR/modesty" "$TAR_STAGE/bin/modesty"
install -m 0755 "$RELEASE_DIR/modesty-desktop" "$TAR_STAGE/bin/modesty-desktop"
stage_desktop_assets "$TAR_STAGE/share/modesty/desktop"
for df in model-recommendations.v1.json model-recommendations.schema.v1.json; do
  if [[ -f "$REPO_ROOT/data/$df" ]]; then
    cp -a "$REPO_ROOT/data/$df" "$TAR_STAGE/share/modesty/data/$df"
  fi
done
install -m 0644 "$SCRIPT_DIR/modesty.desktop" "$TAR_STAGE/share/applications/modesty.desktop"
install -m 0644 "$REPO_ROOT/desktop/icon.png" "$TAR_STAGE/share/icons/hicolor/256x256/apps/modesty.png"

# Fail-closed guard: never bundle model weights in the installer.
assert_no_model_weights "$TAR_STAGE" "Linux bundle"

cat > "$TAR_STAGE/install.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
umask 022

PREFIX="${HOME}/.local"
while [[ $# -gt 0 ]]; do
  case "$1" in
    --prefix) PREFIX="${2/#\~/${HOME}}"; shift 2 ;;
    -h|--help) echo "Usage: ./install.sh [--prefix ~/.local|/usr/local]"; exit 0 ;;
    *) echo "Unknown arg: $1" >&2; exit 2 ;;
  esac
done

SRC_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
mkdir -p "$PREFIX/bin" "$PREFIX/share/modesty" "$PREFIX/share/applications" "$PREFIX/share/icons/hicolor/256x256/apps"

install -m 0755 "$SRC_DIR/bin/modesty" "$PREFIX/bin/modesty"
install -m 0755 "$SRC_DIR/bin/modesty-desktop" "$PREFIX/bin/modesty-desktop"
rm -rf "$PREFIX/share/modesty/desktop" "$PREFIX/share/modesty/data"
cp -a "$SRC_DIR/share/modesty/desktop" "$PREFIX/share/modesty/desktop"
cp -a "$SRC_DIR/share/modesty/data" "$PREFIX/share/modesty/data"
install -m 0644 "$SRC_DIR/share/icons/hicolor/256x256/apps/modesty.png" "$PREFIX/share/icons/hicolor/256x256/apps/modesty.png"
sed "s|^Exec=.*|Exec=$PREFIX/bin/modesty-desktop|" "$SRC_DIR/share/applications/modesty.desktop" > "$PREFIX/share/applications/modesty.desktop"
chmod 0644 "$PREFIX/share/applications/modesty.desktop"

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$PREFIX/share/applications" >/dev/null 2>&1 || true
fi

echo "Installed Modesty into $PREFIX"
echo "Run: $PREFIX/bin/modesty-desktop"
EOF
chmod 0755 "$TAR_STAGE/install.sh"

cat > "$TAR_STAGE/uninstall.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
umask 022

PREFIX="${HOME}/.local"
while [[ $# -gt 0 ]]; do
  case "$1" in
    --prefix) PREFIX="${2/#\~/${HOME}}"; shift 2 ;;
    -h|--help) echo "Usage: ./uninstall.sh [--prefix ~/.local|/usr/local]"; exit 0 ;;
    *) echo "Unknown arg: $1" >&2; exit 2 ;;
  esac
done

rm -f "$PREFIX/bin/modesty" \
      "$PREFIX/bin/modesty-desktop" \
      "$PREFIX/share/applications/modesty.desktop" \
      "$PREFIX/share/icons/hicolor/256x256/apps/modesty.png"
rm -rf "$PREFIX/share/modesty"

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$PREFIX/share/applications" >/dev/null 2>&1 || true
fi

echo "Uninstalled Modesty from $PREFIX (user data in ~/.modesty preserved)"
EOF
chmod 0755 "$TAR_STAGE/uninstall.sh"

TAR_PATH="$OUT_DIR/${BUNDLE_NAME}.tar.gz"
tar -C "$OUT_DIR/stage-tar" -czf "$TAR_PATH" "$BUNDLE_NAME"
(cd "$OUT_DIR" && sha256sum "$(basename "$TAR_PATH")" > "$(basename "$TAR_PATH").sha256")
echo "[linux] built $TAR_PATH"

# ---------------------------------------------------------------------------
# 2. Debian/Ubuntu .deb package
# ---------------------------------------------------------------------------
if [[ "$SKIP_DEB" -eq 0 ]] && command -v dpkg-deb >/dev/null 2>&1; then
  DEB_STAGE="$OUT_DIR/stage-deb"
  mkdir -p "$DEB_STAGE/DEBIAN" \
           "$DEB_STAGE/usr/bin" \
           "$DEB_STAGE/usr/share/modesty/data" \
           "$DEB_STAGE/usr/share/applications" \
           "$DEB_STAGE/usr/share/icons/hicolor/256x256/apps"

  install -m 0755 "$RELEASE_DIR/modesty" "$DEB_STAGE/usr/bin/modesty"
  install -m 0755 "$RELEASE_DIR/modesty-desktop" "$DEB_STAGE/usr/bin/modesty-desktop"
  stage_desktop_assets "$DEB_STAGE/usr/share/modesty/desktop"
  for df in model-recommendations.v1.json model-recommendations.schema.v1.json; do
    if [[ -f "$REPO_ROOT/data/$df" ]]; then
      cp -a "$REPO_ROOT/data/$df" "$DEB_STAGE/usr/share/modesty/data/$df"
    fi
  done
  install -m 0644 "$SCRIPT_DIR/modesty.desktop" "$DEB_STAGE/usr/share/applications/modesty.desktop"
  install -m 0644 "$REPO_ROOT/desktop/icon.png" "$DEB_STAGE/usr/share/icons/hicolor/256x256/apps/modesty.png"

  assert_no_model_weights "$DEB_STAGE" ".deb"

  INSTALLED_KB="$(du -sk "$DEB_STAGE/usr" | awk '{print $1}')"
  # dpkg sorts 1.0.0-rc1 after 1.0.0; with a tilde (1.0.0~rc1) the final release is the newer one.
  DEB_VERSION="${VERSION/-/\~}"
  cat > "$DEB_STAGE/DEBIAN/control" <<EOF
Package: modesty-desktop
Version: ${DEB_VERSION}
Section: devel
Priority: optional
Architecture: ${DEB_ARCH}
Installed-Size: ${INSTALLED_KB}
Maintainer: Onyx Intelligence Systems LLC <hello@onyxisystems.com>
Homepage: https://onyxisystems.com/modesty/
Depends: libwebkit2gtk-4.1-0 | libwebkit2gtk-4.0-37, libgtk-3-0
Description: Modesty Desktop local-first AI workspace
 Local-first AI desktop workspace and CLI paired with Barbatos on hardware
 you own. Model weights are fetched and SHA-256 verified on first run.
EOF

  chmod 0755 "$DEB_STAGE" "$DEB_STAGE/DEBIAN"
  chmod 0644 "$DEB_STAGE/DEBIAN/control"
  DEB_PATH="$OUT_DIR/${BUNDLE_NAME}.deb"
  dpkg-deb --build --root-owner-group "$DEB_STAGE" "$DEB_PATH" >/dev/null
  (cd "$OUT_DIR" && sha256sum "$(basename "$DEB_PATH")" > "$(basename "$DEB_PATH").sha256")
  echo "[linux] built $DEB_PATH"
fi
