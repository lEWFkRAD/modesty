#!/usr/bin/env bash
# Build the Modesty installers for Linux, macOS and Windows on our own machines, and optionally
# publish them as a Gitea release. This does by hand what .github/workflows/release.yml does on
# GitHub's runners, so a release does not depend on GitHub Actions.
#
# Run it on onyx-linux. Linux builds here, macOS on the Mac mini and Windows on WINHOST, both over
# ssh. Each machine gets the source as a git bundle, so neither needs a Gitea login, and each builds
# in its own folder (~/modesty-installer-build), away from any working checkout.
#
#   deploy/release/build-installers.sh --tag v1.0.0-rc3              build and check, publish nothing
#   deploy/release/build-installers.sh --tag v1.0.0-rc3 --publish    also tag the commit and publish
#
#   --ref <commit|branch>   what to build (default: main on Gitea, fetched fresh)
#   --publish               create the tag and a Gitea release, upload, then download and re-check.
#                           A tag with a suffix (v1.0.0-rc3) becomes a pre-release.
#   --skip-macos, --skip-windows, --skip-tests
#
# A release is still Jeff's call (docs/GOVERNANCE.md): without --publish nothing leaves the machines.
#
# Known limits: the MSIX is signed with a throwaway test certificate and the DMG is ad-hoc signed.
# The MSIX version is <major>.<minor>.<patch>.0 whatever the tag suffix, so one release candidate
# does not install over another; uninstall the old one first.
set -Eeuo pipefail

export PATH="$HOME/.cargo/bin:$PATH"
REMOTE="${MODESTY_RELEASE_REMOTE:-https://git.onyxisystems.com/modesty/modesty.git}"
API="${MODESTY_RELEASE_API:-https://git.onyxisystems.com/api/v1/repos/modesty/modesty}"
MAC_HOST="${MODESTY_RELEASE_MAC_HOST:-mac-mini}"
WIN_HOST="${MODESTY_RELEASE_WIN_HOST:-winhost}"
WORK="${MODESTY_RELEASE_WORK:-$HOME/modesty-installer-build}"
REMOTE_DIR="modesty-installer-build" # under the home folder on the Mac and on Windows

TAG="" REF="main" PUBLISH=0 DO_MAC=1 DO_WIN=1 DO_TESTS=1
while [[ $# -gt 0 ]]; do
  case "$1" in
    --tag) TAG="$2"; shift 2 ;;
    --ref) REF="$2"; shift 2 ;;
    --publish) PUBLISH=1; shift ;;
    --skip-macos) DO_MAC=0; shift ;;
    --skip-windows) DO_WIN=0; shift ;;
    --skip-tests) DO_TESTS=0; shift ;;
    -h|--help) sed -n '2,22p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "Unknown argument: $1" >&2; exit 2 ;;
  esac
done

die() { echo "ERROR: $*" >&2; exit 1; }
step() { echo; echo "=== $* ($(date +%H:%M:%S))"; }

[[ "$TAG" =~ ^v([0-9]+)\.([0-9]+)\.([0-9]+)(-[0-9A-Za-z.]+)?$ ]] \
  || die "--tag is required and must look like v1.2.3 or v1.2.3-rc1"
VERSION="${TAG#v}"
MSIX_VERSION="${BASH_REMATCH[1]}.${BASH_REMATCH[2]}.${BASH_REMATCH[3]}.0"
PRERELEASE=false; [[ -n "${BASH_REMATCH[4]}" ]] && PRERELEASE=true
if (( PUBLISH )) && (( ! DO_MAC || ! DO_WIN || ! DO_TESTS )); then
  die "--publish needs all three platforms and the tests; drop the --skip options"
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SRC="$WORK/src"
STAGE="$WORK/stage/$TAG"
LOGS="$WORK/logs/$TAG"
mkdir -p "$WORK" "$LOGS"

# Gitea calls. The login comes from git's credential helper and reaches curl on stdin, so it is
# never on a command line or in the output.
gitea() {
  local cred user pass
  cred="$(printf 'protocol=https\nhost=%s\n\n' "$(sed -E 's#https://([^/]+)/.*#\1#' <<<"$API")" | git credential fill 2>/dev/null)" \
    || die "no Gitea login in git's credential helper"
  user="$(sed -n 's/^username=//p' <<<"$cred")"; pass="$(sed -n 's/^password=//p' <<<"$cred")"
  printf 'user = "%s:%s"\n' "$user" "$pass" | curl -sS -m 600 -K - "$@"
}

step "Fetching $REF from Gitea"
[[ -d "$SRC/.git" ]] || git clone -q --no-checkout "$REMOTE" "$SRC"
git -C "$SRC" fetch -q --tags --force "$REMOTE" '+refs/heads/*:refs/remotes/origin/*'
COMMIT="$(git -C "$SRC" rev-parse --verify -q "origin/$REF^{commit}" || git -C "$SRC" rev-parse --verify -q "$REF^{commit}")" \
  || die "cannot find $REF on Gitea"
# -f: put back any tracked file that went missing or changed in this folder since the last build.
git -C "$SRC" checkout -q -f --detach "$COMMIT"
git -C "$SRC" clean -qfd -e target
[[ -z "$(git -C "$SRC" status --porcelain)" ]] || die "the build folder $SRC does not match $COMMIT"
echo "Building $TAG from $(git -C "$SRC" log -1 --format='%h %s')"

if (( PUBLISH )); then
  git -C "$SRC" merge-base --is-ancestor "$COMMIT" origin/main \
    || die "$COMMIT is not part of main on Gitea; releases are cut from main"
  code="$(gitea -o /dev/null -w '%{http_code}' "$API/releases/tags/$TAG")"
  [[ "$code" == 404 ]] || die "a release for $TAG already exists on Gitea (HTTP $code); pick a new tag"
  existing="$(git -C "$SRC" rev-parse -q --verify "refs/tags/$TAG^{commit}" || true)"
  [[ -z "$existing" || "$existing" == "$COMMIT" ]] || die "tag $TAG already points at another commit"
fi

BUNDLE="$WORK/source.bundle"
git -C "$SRC" branch -q -f installer-build "$COMMIT"
git -C "$SRC" bundle create -q "$BUNDLE" installer-build

# The other two machines build while Linux builds here.
mac_pid="" win_pid=""
if (( DO_MAC )); then
  step "Starting the macOS build on $MAC_HOST (log: $LOGS/macos.log)"
  (
    ssh -o BatchMode=yes "$MAC_HOST" "mkdir -p ~/$REMOTE_DIR"
    scp -q -o BatchMode=yes "$BUNDLE" "$SCRIPT_DIR/remote-macos.sh" "$MAC_HOST:$REMOTE_DIR/"
    ssh -o BatchMode=yes "$MAC_HOST" "bash ~/$REMOTE_DIR/remote-macos.sh $COMMIT $VERSION"
  ) >"$LOGS/macos.log" 2>&1 &
  mac_pid=$!
fi
if (( DO_WIN )); then
  step "Starting the Windows build on $WIN_HOST (log: $LOGS/windows.log)"
  (
    ssh -o BatchMode=yes "$WIN_HOST" "powershell -NoProfile -Command \"New-Item -ItemType Directory -Force \$HOME\\$REMOTE_DIR | Out-Null\""
    scp -q -o BatchMode=yes "$BUNDLE" "$SCRIPT_DIR/remote-windows.ps1" "$WIN_HOST:$REMOTE_DIR/"
    ssh -o BatchMode=yes "$WIN_HOST" "powershell -NoProfile -ExecutionPolicy Bypass -File $REMOTE_DIR\\remote-windows.ps1 -Commit $COMMIT -Version $VERSION -MsixVersion $MSIX_VERSION"
  ) >"$LOGS/windows.log" 2>&1 &
  win_pid=$!
fi

step "Building Linux here (log: $LOGS/linux.log)"
(
  cd "$SRC"
  nice -n 10 cargo build --release -p modesty-cli -p modesty-desktop
  ./target/release/modesty --version
  ./target/release/modesty-desktop --version
  rm -rf "$WORK/out-linux"
  bash deploy/linux/build-linux.sh --version "$VERSION" --out-dir "$WORK/out-linux"
  python3 deploy/linux/validate_linux_bundle.py --out-dir "$WORK/out-linux"
  # The bundled interface must be the one in this commit.
  rm -rf "$WORK/smoke" && mkdir -p "$WORK/smoke"
  tar -xzf "$WORK/out-linux/Modesty-$VERSION-linux-x86_64.tar.gz" -C "$WORK/smoke"
  diff -rq "$(find "$WORK/smoke" -type d -name renderer | head -1)" desktop/renderer
  "$(find "$WORK/smoke" -type f -name modesty -path '*/bin/*' | head -1)" --version
  sha256sum target/release/modesty target/release/modesty-desktop
) >"$LOGS/linux.log" 2>&1 || { tail -20 "$LOGS/linux.log"; die "Linux build failed"; }
echo "Linux installers built."

if (( DO_TESTS )); then
  step "Running the release gate tests (log: $LOGS/tests.log)"
  (
    cd "$SRC"
    nice -n 10 cargo test --workspace
    python3 deploy/macos/validate_macos_bundle.py
    python3 deploy/windows/store/validate_store.py
    python3 deploy/windows/store/validate-msix.py
    python3 deploy/windows/store/validate_msix_manifest.py
    python3 -m unittest deploy/test_build_release_manifest.py
  ) >"$LOGS/tests.log" 2>&1 || { grep -E "FAILED|panicked|^error|Error" "$LOGS/tests.log" | tail -20; die "tests failed"; }
  echo "Tests passed."
fi

failed=0
if [[ -n "$mac_pid" ]]; then
  step "Waiting for macOS"
  if wait "$mac_pid" && grep -q MACOS_BUILD_OK "$LOGS/macos.log"; then echo "macOS installer built."
  else tail -20 "$LOGS/macos.log"; echo "macOS build failed" >&2; failed=1; fi
fi
if [[ -n "$win_pid" ]]; then
  step "Waiting for Windows"
  if wait "$win_pid" && grep -q WINDOWS_BUILD_OK "$LOGS/windows.log"; then echo "Windows installers built."
  else tail -20 "$LOGS/windows.log"; echo "Windows build failed" >&2; failed=1; fi
fi
(( failed == 0 )) || die "a platform build failed; nothing was published"

step "Collecting installers in $STAGE"
rm -rf "$STAGE" && mkdir -p "$STAGE"
cp "$WORK/out-linux/Modesty-$VERSION-linux-x86_64.deb" "$WORK/out-linux/Modesty-$VERSION-linux-x86_64.tar.gz" "$STAGE/"
if (( DO_MAC )); then
  scp -q -o BatchMode=yes "$MAC_HOST:$REMOTE_DIR/out/Modesty-$VERSION-macos-arm64.dmg" "$STAGE/"
fi
if (( DO_WIN )); then
  scp -q -o BatchMode=yes "$WIN_HOST:$REMOTE_DIR/out/Modesty-$MSIX_VERSION.msix" \
    "$WIN_HOST:$REMOTE_DIR/out/Modesty-$VERSION-windows-x64.zip" "$STAGE/"
fi
# The plain programs, under the names the in-app updater (crates/modesty-core/src/github_update.rs)
# and install.sh look for. Without them a release has installers but nothing an installed copy can
# update itself from.
cp "$SRC/target/release/modesty" "$STAGE/modesty-Linux-X64"
cp "$SRC/target/release/modesty-desktop" "$STAGE/modesty-desktop-Linux-X64"
if (( DO_MAC )); then
  scp -q -o BatchMode=yes "$MAC_HOST:$REMOTE_DIR/src/target/release/modesty" "$STAGE/modesty-macOS-ARM64"
  scp -q -o BatchMode=yes "$MAC_HOST:$REMOTE_DIR/src/target/release/modesty-desktop" "$STAGE/modesty-desktop-macOS-ARM64"
fi
if (( DO_WIN )); then
  scp -q -o BatchMode=yes "$WIN_HOST:$REMOTE_DIR/target/release/modesty.exe" "$STAGE/modesty-Windows-X64.exe"
  scp -q -o BatchMode=yes "$WIN_HOST:$REMOTE_DIR/target/release/modesty-desktop.exe" "$STAGE/modesty-desktop-Windows-X64.exe"
fi
chmod 644 "$STAGE"/*
# Each file must be the one its build machine reported.
for f in "$STAGE"/Modesty-* "$STAGE"/modesty-*; do
  sum="$(sha256sum "$f" | cut -d' ' -f1)"
  grep -qi "$sum" "$LOGS"/*.log "$WORK/out-linux/$(basename "$f").sha256" 2>/dev/null \
    || die "$(basename "$f") does not match the checksum from its build"
done
# The interface files for a copy that updates itself; made here from the commit being built.
tar -czf "$STAGE/modesty-desktop-assets.tar.gz" --owner=0 --group=0 --numeric-owner \
  -C "$SRC/desktop" renderer widget icon.png icon-light.png
(cd "$STAGE" && sha256sum Modesty-* modesty-* > SHA256SUMS.txt && cat SHA256SUMS.txt)
# install.sh reads a <name>.sha256 file beside each plain program.
(cd "$STAGE" && for f in modesty-*; do sha256sum "$f" > "$f.sha256"; done)

if (( ! PUBLISH )); then
  echo
  echo "Built and checked, not published. Installers: $STAGE"
  echo "To publish, run again with --publish."
  exit 0
fi

step "Publishing $TAG on Gitea"
short="$(git -C "$SRC" rev-parse --short "$COMMIT")"
body_file="$(mktemp)"; trap 'rm -f "$body_file"' EXIT
TAG="$TAG" COMMIT="$COMMIT" SHORT="$short" PRERELEASE="$PRERELEASE" STAGE="$STAGE" python3 - >"$body_file" <<'PY'
import json, os
e = os.environ
sums = open(os.path.join(e["STAGE"], "SHA256SUMS.txt")).read().strip()
names = [line.split()[-1] for line in sums.splitlines()]
body = (
    f"## Modesty Desktop {e['TAG']}\n\n"
    f"Built from `main` at `{e['SHORT']}` on our own machines (deploy/release/build-installers.sh).\n\n"
    "### Files\n"
    + "".join(f"- `{n}`\n" for n in names)
    + "\nThe Windows MSIX is test-signed with a placeholder certificate, and its package version does "
    "not change between release candidates, so uninstall an older one first. The macOS DMG is ad-hoc "
    "signed and not notarized.\n\n"
    f"### SHA-256\n```text\n{sums}\n```\n"
)
print(json.dumps({
    "tag_name": e["TAG"], "target_commitish": e["COMMIT"],
    "name": f"Modesty Desktop {e['TAG']} (Windows, macOS, Linux)",
    "body": body, "draft": False, "prerelease": e["PRERELEASE"] == "true",
}))
PY
release="$(gitea -X POST -H 'Content-Type: application/json' --data @"$body_file" "$API/releases")"
id="$(python3 -c 'import sys,json; print(json.load(sys.stdin).get("id",""))' <<<"$release" 2>/dev/null || true)"
[[ -n "$id" ]] || die "Gitea did not create the release: ${release:0:300}"
for f in "$STAGE"/*; do
  name="$(basename "$f")"
  gitea -o /dev/null -f -X POST -F "attachment=@$f" "$API/releases/$id/assets?name=$name" \
    || die "upload of $name failed; the release exists but is incomplete"
  echo "uploaded $name"
done

step "Downloading the published files to check them"
check="$(mktemp -d)"; trap 'rm -rf "$check" "$body_file"' EXIT
web="${API/\/api\/v1\/repos/}"
while read -r _ name; do
  gitea -f -L -o "$check/$name" "$web/releases/download/$TAG/$name"
done <"$STAGE/SHA256SUMS.txt"
(cd "$check" && sha256sum -c "$STAGE/SHA256SUMS.txt")
echo
echo "Published: $web/releases/tag/$TAG"
