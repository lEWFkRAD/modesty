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
SIGN_KEYCHAIN=""
NOTARIZE_PROFILE=""
NOTARY_KEY="" NOTARY_KEY_ID="" NOTARY_ISSUER=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --version) VERSION="$2"; shift 2 ;;
    --arch) ARCH="$2"; shift 2 ;;
    --release-dir) RELEASE_DIR="$2"; shift 2 ;;
    --out-dir) OUT_DIR="$2"; shift 2 ;;
    --sign-identity) SIGN_IDENTITY="$2"; shift 2 ;;
    --sign-keychain) SIGN_KEYCHAIN="$2"; shift 2 ;;
    --notarize-profile) NOTARIZE_PROFILE="$2"; shift 2 ;;
    --notary-key) NOTARY_KEY="$2"; shift 2 ;;
    --notary-key-id) NOTARY_KEY_ID="$2"; shift 2 ;;
    --notary-issuer) NOTARY_ISSUER="$2"; shift 2 ;;
    -h|--help)
      echo "Usage: $0 [--version 1.0.0] [--arch arm64] [--release-dir path] [--out-dir path] [--sign-identity \"Developer ID Application: ...\"|-] [--sign-keychain path] [--notarize-profile profile | --notary-key file.p8 --notary-key-id id --notary-issuer id]"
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

NOTARY_AUTH=()
if [[ -n "$NOTARIZE_PROFILE" ]]; then
  NOTARY_AUTH=(--keychain-profile "$NOTARIZE_PROFILE")
elif [[ -n "$NOTARY_KEY$NOTARY_KEY_ID$NOTARY_ISSUER" ]]; then
  if [[ ! -f "$NOTARY_KEY" || -z "$NOTARY_KEY_ID" || -z "$NOTARY_ISSUER" ]]; then
    echo "--notary-key (an existing file), --notary-key-id and --notary-issuer belong together" >&2
    exit 2
  fi
  NOTARY_AUTH=(--key "$NOTARY_KEY" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER")
fi
if [[ ${#NOTARY_AUTH[@]} -gt 0 && "$SIGN_IDENTITY" == "-" ]]; then
  echo "Apple only notarizes apps signed with a Developer ID; pass --sign-identity too" >&2
  exit 2
fi

# Apple's check for malware. notarytool can end with success although Apple said no, so read the answer.
notarize() {
  local file="$1" answer id status
  answer="$(xcrun notarytool submit "$file" "${NOTARY_AUTH[@]}" --wait --timeout 60m --output-format json)"
  id="$(python3 -c 'import json,sys; print(json.load(sys.stdin).get("id",""))' <<<"$answer")"
  status="$(python3 -c 'import json,sys; print(json.load(sys.stdin).get("status",""))' <<<"$answer")"
  if [[ "$status" != "Accepted" ]]; then
    echo "Apple did not accept $(basename "$file"): ${status:-no answer}" >&2
    [[ -z "$id" ]] || xcrun notarytool log "$id" "${NOTARY_AUTH[@]}" >&2 || true
    exit 1
  fi
  echo "[macos] Apple accepted $(basename "$file")"
}

for req in \
  "$RELEASE_DIR/modesty" \
  "$RELEASE_DIR/modesty-desktop" \
  "$REPO_ROOT/desktop/renderer/index.html" \
  "$REPO_ROOT/desktop/icon.png" \
  "$SCRIPT_DIR/Modesty.entitlements" \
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
for df in model-recommendations.v2.json model-recommendations.schema.v2.json; do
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

# 3. Code sign: Developer ID if provided, else ad-hoc for local testing. The hardened runtime is on
# either way, so a test build has the same limits as a released one. Inner program first, then the app.
SIGN_ARGS=(--force --options runtime --sign "$SIGN_IDENTITY")
[[ "$SIGN_IDENTITY" == "-" ]] || SIGN_ARGS+=(--timestamp)
[[ -z "$SIGN_KEYCHAIN" ]] || SIGN_ARGS+=(--keychain "$SIGN_KEYCHAIN")
ENTITLEMENTS="$SCRIPT_DIR/Modesty.entitlements"
codesign "${SIGN_ARGS[@]}" --identifier com.onyxisystems.modesty.cli "$APP_DIR/Contents/MacOS/modesty"
codesign "${SIGN_ARGS[@]}" --entitlements "$ENTITLEMENTS" "$APP_DIR"
codesign --verify --deep --strict "$APP_DIR"

# The two programs on their own, for install.sh. A program copied out of the app would carry a
# signature that only fits inside it.
PLAIN_DIR="$OUT_DIR/plain"
rm -rf "$PLAIN_DIR" && mkdir -p "$PLAIN_DIR"
install -m 0755 "$RELEASE_DIR/modesty" "$RELEASE_DIR/modesty-desktop" "$PLAIN_DIR/"
codesign "${SIGN_ARGS[@]}" --identifier com.onyxisystems.modesty.cli "$PLAIN_DIR/modesty"
codesign "${SIGN_ARGS[@]}" --identifier com.onyxisystems.modesty.desktop --entitlements "$ENTITLEMENTS" "$PLAIN_DIR/modesty-desktop"
codesign --verify --strict "$PLAIN_DIR/modesty" "$PLAIN_DIR/modesty-desktop"

# The app gets its own proof from Apple, so it also opens on a Mac that is offline.
if [[ ${#NOTARY_AUTH[@]} -gt 0 ]]; then
  ditto -c -k --keepParent "$APP_DIR" "$OUT_DIR/Modesty-app.zip"
  notarize "$OUT_DIR/Modesty-app.zip"
  rm -f "$OUT_DIR/Modesty-app.zip"
  xcrun stapler staple "$APP_DIR"
fi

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
  DMG_SIGN_ARGS=(--force --timestamp --sign "$SIGN_IDENTITY")
  [[ -z "$SIGN_KEYCHAIN" ]] || DMG_SIGN_ARGS+=(--keychain "$SIGN_KEYCHAIN")
  codesign "${DMG_SIGN_ARGS[@]}" "$DMG_PATH"
fi

if [[ ${#NOTARY_AUTH[@]} -gt 0 ]]; then
  notarize "$DMG_PATH"
  xcrun stapler staple "$DMG_PATH"
fi

(cd "$OUT_DIR" && shasum -a 256 "$(basename "$DMG_PATH")" > "$(basename "$DMG_PATH").sha256")
echo "[macos] built $APP_DIR"
echo "[macos] built $DMG_PATH"
