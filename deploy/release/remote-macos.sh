#!/usr/bin/env bash
# The macOS half of deploy/release/build-installers.sh. That script copies this file and a git
# bundle of the source to ~/modesty-installer-build on the Mac and runs it there.
#
#   remote-macos.sh <commit> <version>
set -Eeuo pipefail
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"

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
cargo build --release -p modesty-cli -p modesty-desktop

rm -rf "$OUT"
bash deploy/macos/build-dmg.sh --version "$VERSION" --release-dir "$SRC/target/release" --out-dir "$OUT"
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
hdiutil detach "$MNT" >/dev/null
trap - EXIT
rmdir "$MNT"

shasum -a 256 "$DMG"
# The plain programs go into the release too, for the in-app updater and install.sh.
shasum -a 256 "$SRC/target/release/modesty" "$SRC/target/release/modesty-desktop"
echo "MACOS_BUILD_OK"
