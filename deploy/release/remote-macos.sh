#!/usr/bin/env bash
# The macOS half of deploy/release/build-installers.sh. That script copies this file and a git
# bundle of the source to ~/modesty-installer-build on the Mac and runs it there.
#
#   remote-macos.sh <commit> <version>
#
# It signs with Onyx's Developer ID and has Apple check the result when this file exists on the Mac:
#   ~/.config/modesty-release/signing.env
#     MODESTY_SIGN_IDENTITY="Developer ID Application: ..."
#     MODESTY_SIGN_KEYCHAIN=...      where the certificate is; without it, the login keychain
#     MODESTY_NOTARY_KEY=...         App Store Connect key file (.p8)
#     MODESTY_NOTARY_KEY_ID=... MODESTY_NOTARY_ISSUER=...
# Without it the app gets a test signature, which other Macs refuse to open.
set -Eeuo pipefail
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"

# Programs otherwise carry the full path of every source file, and with it the account name of
# whoever built them. release_build puts "/build" there instead; no_home_path makes sure of it.
release_build() {
  RUSTFLAGS="--remap-path-prefix=$HOME=/build" \
    CFLAGS="-ffile-prefix-map=$HOME=/build" CXXFLAGS="-ffile-prefix-map=$HOME=/build" \
    "$@" build --release -p modesty-cli -p modesty-desktop
}
no_home_path() {
  local f
  for f in "$@"; do
    if grep -qaF "$HOME" "$f"; then echo "$f still names the folder $HOME"; return 1; fi
  done
}

COMMIT="$1" VERSION="$2"
WORK="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SRC="$WORK/src" OUT="$WORK/out"

[[ -d "$SRC/.git" ]] || git init -q "$SRC"
git -C "$SRC" fetch -q --force "$WORK/source.bundle" installer-build:refs/heads/installer-build
# -f: put back any tracked file that went missing or changed in this folder since the last build.
git -C "$SRC" checkout -q -f --detach "$COMMIT"
git -C "$SRC" clean -qfd -e target
[[ -z "$(git -C "$SRC" status --porcelain)" ]] || { git -C "$SRC" status --short | head; echo "the build folder does not match $COMMIT"; exit 1; }
echo "HEAD $(git -C "$SRC" log -1 --format='%h %s')"

cd "$SRC"
cargo test -p modesty-desktop
release_build cargo
no_home_path target/release/modesty target/release/modesty-desktop

rm -rf "$OUT"
SIGNING_ENV="$HOME/.config/modesty-release/signing.env"
SIGN_OPTS=() SIGNED=0
if [[ -f "$SIGNING_ENV" ]]; then
  # shellcheck disable=SC1090
  source "$SIGNING_ENV"
  : "${MODESTY_SIGN_IDENTITY:?missing in signing.env}" "${MODESTY_NOTARY_KEY:?missing in signing.env}"
  : "${MODESTY_NOTARY_KEY_ID:?missing in signing.env}" "${MODESTY_NOTARY_ISSUER:?missing in signing.env}"
  SIGN_OPTS=(--sign-identity "$MODESTY_SIGN_IDENTITY" --notary-key "$MODESTY_NOTARY_KEY"
    --notary-key-id "$MODESTY_NOTARY_KEY_ID" --notary-issuer "$MODESTY_NOTARY_ISSUER")
  # Always named: over ssh macOS does not look into the login keychain by itself.
  SIGN_OPTS+=(--sign-keychain "${MODESTY_SIGN_KEYCHAIN:-$HOME/Library/Keychains/login.keychain-db}")
  SIGNED=1
fi
bash deploy/macos/build-dmg.sh --version "$VERSION" --release-dir "$SRC/target/release" --out-dir "$OUT" \
  ${SIGN_OPTS[@]+"${SIGN_OPTS[@]}"}
python3 deploy/macos/validate_macos_bundle.py --out-dir "$OUT"

# Open the image and run the app from it.
DMG="$(ls "$OUT"/Modesty-"$VERSION"-macos-*.dmg)"
MNT="$OUT/verify-mount"
mkdir -p "$MNT"
hdiutil attach "$DMG" -nobrowse -readonly -mountpoint "$MNT" >/dev/null
trap 'hdiutil detach "$MNT" >/dev/null 2>&1 || true' EXIT
test -d "$MNT/Modesty.app"
test -L "$MNT/Applications"
"$MNT/Modesty.app/Contents/MacOS/modesty" --version
if (( SIGNED )); then
  # Ask Gatekeeper what it would say on somebody else's Mac.
  xcrun stapler validate "$DMG"
  xcrun stapler validate "$MNT/Modesty.app"
  spctl --assess --type open --context context:primary-signature --verbose=2 "$DMG"
  spctl --assess --type execute --verbose=2 "$MNT/Modesty.app"
  echo "MACOS_SIGNING real"
else
  echo "MACOS_SIGNING test"
fi
hdiutil detach "$MNT" >/dev/null
trap - EXIT
rmdir "$MNT"

shasum -a 256 "$DMG"
# The plain programs go into the release too, for the in-app updater and install.sh.
shasum -a 256 "$OUT/plain/modesty" "$OUT/plain/modesty-desktop"
echo "MACOS_BUILD_OK"
