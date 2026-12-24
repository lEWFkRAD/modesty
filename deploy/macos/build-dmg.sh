#!/usr/bin/env bash
# Build macOS Modesty.app bundle and Modesty-<version>-macos-<arch>.dmg installer.
# Run on macOS (Apple Silicon arm64 or x86_64) after:
#   cargo build --release -p modesty-cli -p modesty-desktop
# Zero .basalt model weights are ever bundled in the installer.
set -euo pipefail

VERSION="1.0.0"
ARCH="$(uname -m)"
RELEASE_DIR=""
OUT_DIR=""
SIGN_IDENTITY="-"
NOTARIZE_PROFILE=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --version) VERSION="$2"; shift 2 ;;
    --arch) ARCH="$2"; shift 2 ;;
    --release-dir) RELEASE_DIR="$2"; shift 2 ;;
    --out-dir) OUT_DIR="$2"; shift 2 ;;
    --sign-identity) SIGN_IDENTITY="$2"; shift 2 ;;
    --notarize-profile) NOTARIZE_PROFILE="$2"; shift 2 ;;
    -h|--help)
      echo "Usage: $0 [--version 1.0.0] [--arch arm64] [--release-dir path] [--out-dir path] [--sign-identity \"Developer ID Application: ...\"|-] [--notarize-profile profile]"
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

for req in \
  "$RELEASE_DIR/modesty" \
  "$RELEASE_DIR/modesty-desktop" \
  "$REPO_ROOT/desktop/renderer/index.html" \
  "$REPO_ROOT/desktop/icon.png" \
  "$SCRIPT_DIR/Info.plist"; do
  if [[ ! -f "$req" ]]; then
    echo "Missing required input: $req (run: cargo build --release -p modesty-cli -p modesty-desktop)" >&2
    exit 1
  fi
done

DMG_STAGE="$OUT_DIR/dmg-stage"
APP_DIR="$DMG_STAGE/Modesty.app"
rm -rf "$DMG_STAGE" "$OUT_DIR/Modesty.iconset"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources/data"

# 1. Manifest + binaries + runtime renderer resources (skip dev tests/scripts)
sed "s|__VERSION__|${VERSION}|g" "$SCRIPT_DIR/Info.plist" > "$APP_DIR/Contents/Info.plist"
install -m 0755 "$RELEASE_DIR/modesty-desktop" "$APP_DIR/Contents/MacOS/modesty-desktop"
install -m 0755 "$RELEASE_DIR/modesty" "$APP_DIR/Contents/MacOS/modesty"
mkdir -p "$APP_DIR/Contents/Resources/desktop"
cp -R "$REPO_ROOT/desktop/renderer" "$APP_DIR/Contents/Resources/desktop/renderer"
if [[ -d "$REPO_ROOT/desktop/widget" ]]; then
  cp -R "$REPO_ROOT/desktop/widget" "$APP_DIR/Contents/Resources/desktop/widget"
fi
for icon in icon.png icon-light.png; do
  if [[ -f "$REPO_ROOT/desktop/$icon" ]]; then
    install -m 0644 "$REPO_ROOT/desktop/$icon" "$APP_DIR/Contents/Resources/desktop/$icon"
  fi
done
for df in model-recommendations.v1.json model-recommendations.schema.v1.json; do
  if [[ -f "$REPO_ROOT/data/$df" ]]; then
    cp "$REPO_ROOT/data/$df" "$APP_DIR/Contents/Resources/data/$df"
  fi
done

# 2. Generate Modesty.icns from desktop/icon.png via macOS sips + iconutil
ICONSET="$OUT_DIR/Modesty.iconset"
mkdir -p "$ICONSET"
SRC_PNG="$REPO_ROOT/desktop/icon.png"
for sz in 16 32 128 256 512; do
  sips -z "$sz" "$sz" "$SRC_PNG" --out "$ICONSET/icon_${sz}x${sz}.png" >/dev/null
  sz2=$((sz * 2))
  sips -z "$sz2" "$sz2" "$SRC_PNG" --out "$ICONSET/icon_${sz}x${sz}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP_DIR/Contents/Resources/Modesty.icns"
rm -rf "$ICONSET"

# Fail-closed guard: never bundle model weights inside the app bundle.
if find "$APP_DIR" \( -type d -iname 'models' -o -type f \( -iname '*.basalt' -o -iname '*.gguf' -o -iname '*.onnx' \) \) | grep -q .; then
  echo "Refusing to package Modesty.app containing model weights!" >&2
  exit 1
fi

# 3. Code sign (Developer ID with hardened runtime if provided, else ad-hoc for local testing)
if [[ "$SIGN_IDENTITY" == "-" ]]; then
  codesign --force --deep --sign - "$APP_DIR"
else
  codesign --force --deep --timestamp --options runtime --sign "$SIGN_IDENTITY" "$APP_DIR"
fi
codesign --verify --deep --strict "$APP_DIR"

# 4. Create drag-to-Applications DMG
ln -s /Applications "$DMG_STAGE/Applications"
DMG_PATH="$OUT_DIR/Modesty-${VERSION}-macos-${ARCH}.dmg"
rm -f "$DMG_PATH"
hdiutil create \
  -volname "Modesty ${VERSION}" \
  -srcfolder "$DMG_STAGE" \
  -ov \
  -format UDZO \
  "$DMG_PATH" >/dev/null

if [[ "$SIGN_IDENTITY" != "-" ]]; then
  codesign --force --timestamp --sign "$SIGN_IDENTITY" "$DMG_PATH"
fi

if [[ -n "$NOTARIZE_PROFILE" ]]; then
  xcrun notarytool submit "$DMG_PATH" --keychain-profile "$NOTARIZE_PROFILE" --wait
  xcrun stapler staple "$DMG_PATH"
fi

(cd "$OUT_DIR" && shasum -a 256 "$(basename "$DMG_PATH")" > "$(basename "$DMG_PATH").sha256")
echo "[macos] built $APP_DIR"
echo "[macos] built $DMG_PATH"
