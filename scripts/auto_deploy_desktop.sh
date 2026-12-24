#!/usr/bin/env bash
# Keep the Modesty desktop app on this machine up to date with Gitea main.
#
# Jeff approved this on 2026-12-24 for onyx-linux, for the desktop app only. It never installs or
# restarts the gateway, relay, demo or any model engine; deploy_onyx.sh does that, by hand.
#
# A systemd user timer runs it every 5 minutes. When main has a new commit that touches the desktop
# app, it builds in its own clone, runs the desktop tests, opens the app on a hidden display, backs up
# the installed copy, and only then replaces it. Open windows are left alone; reopen them to update.
# If the installed commit is not part of main, it holds instead of replacing newer work with older.
#
#   modesty-desktop-autodeploy             one check (what the timer runs)
#   modesty-desktop-autodeploy --status    what is installed, held or failed
#   modesty-desktop-autodeploy --force     build and install main now, even if held or already current
#   scripts/auto_deploy_desktop.sh --install <installed-commit>    copy to ~/.local/bin, start the timer
set -Eeuo pipefail

export PATH="$HOME/.local/bin:$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin"
REMOTE="${MODESTY_AUTODEPLOY_REMOTE:-https://git.onyxisystems.com/modesty/modesty.git}"
REF="${MODESTY_AUTODEPLOY_REF:-main}"
STATE="$HOME/.modesty/autodeploy"
SRC="$HOME/.local/share/modesty-autodeploy/src"
DEST="$HOME/.modesty/desktop"
BIN="$HOME/.local/bin/modesty-desktop"
BACKUPS="$HOME/.modesty/backups/desktop-auto"
SELF="$HOME/.local/bin/modesty-desktop-autodeploy"
UNITS="$HOME/.config/systemd/user"
DESKTOP_PATHS=(desktop crates/modesty-desktop Cargo.toml Cargo.lock)
mkdir -p "$STATE"

log() { echo "$*"; echo "$(date '+%F %T')  $*" >>"$STATE/deploy.log"; }
state() { cat "$STATE/$1" 2>/dev/null || true; }
notify() { command -v notify-send >/dev/null && timeout 5 notify-send -a Modesty "$1" "$2" 2>/dev/null || true; }

install_timer() {
  local commit="${1:-}"
  [[ "$commit" =~ ^[0-9a-f]{40}$ ]] || { echo "--install needs the full commit id that is installed now" >&2; exit 2; }
  mkdir -p "$UNITS" "$HOME/.local/bin"
  install -m 0755 "$0" "$SELF"
  echo "$commit" >"$STATE/installed-commit"
  cat >"$UNITS/modesty-desktop-autodeploy.service" <<UNIT
[Unit]
Description=Update the Modesty desktop app from Gitea main (desktop app only)
After=network-online.target

[Service]
Type=oneshot
ExecStart=$SELF
Nice=15
CPUWeight=20
IOSchedulingClass=idle
MemoryMax=6G
TimeoutStartSec=20min
UNIT
  cat >"$UNITS/modesty-desktop-autodeploy.timer" <<UNIT
[Unit]
Description=Check Gitea main for a new Modesty desktop app every 5 minutes

[Timer]
OnBootSec=3min
OnUnitInactiveSec=5min

[Install]
WantedBy=timers.target
UNIT
  systemctl --user daemon-reload
  systemctl --user enable --now modesty-desktop-autodeploy.timer
  systemctl --user start --no-block modesty-desktop-autodeploy.service
}

show_status() {
  echo "installed : $(state installed-commit)"
  echo "last check: $(state last-check)"
  [[ -f "$STATE/held" ]] && echo "HELD      : $(state held)"
  [[ -f "$STATE/failed-commit" ]] && echo "FAILED    : $(state failed-commit)"
  tail -n 8 "$STATE/deploy.log" 2>/dev/null || true
}

# Open the freshly built app on a hidden display with a throwaway data folder, and check that it
# stays up and draws a page. The real app data and the graphics cards are not used.
smoke_test() {
  local dir xvfb app display colours=0 ok=1
  dir="$(mktemp -d)"
  Xvfb -displayfd 3 -screen 0 1280x860x24 -nolisten tcp 3>"$dir/display" >/dev/null 2>&1 &
  xvfb=$!
  for _ in $(seq 1 50); do [[ -s "$dir/display" ]] && break; sleep 0.1; done
  display=":$(tr -d '[:space:]' <"$dir/display")"
  env -u WAYLAND_DISPLAY DISPLAY="$display" GDK_BACKEND=x11 DBUS_SESSION_BUS_ADDRESS=disabled: \
    LIBGL_ALWAYS_SOFTWARE=1 MESA_LOADER_DRIVER_OVERRIDE=swrast WEBKIT_DISABLE_DMABUF_RENDERER=1 \
    MODESTY_DATA_DIR="$dir/data" XDG_DATA_HOME="$dir/share" XDG_CACHE_HOME="$dir/cache" \
    MODESTY_URL=http://127.0.0.1:9 MODESTY_TOKEN=smoke-test \
    "$SRC/desktop/launch.sh" >"$dir/app.log" 2>&1 &
  app=$!
  for _ in $(seq 1 20); do
    sleep 1
    kill -0 "$app" 2>/dev/null || break
    colours="$(import -display "$display" -window root png:- 2>/dev/null | identify -format '%k' - 2>/dev/null || echo 0)"
    [[ "$colours" -gt 200 ]] && { sleep 2; kill -0 "$app" 2>/dev/null && ok=0; break; }
  done
  [[ "$ok" -eq 0 ]] || { log "smoke test: app did not draw a page (colours=$colours)"; tail -n 5 "$dir/app.log" >>"$STATE/deploy.log"; }
  kill "$app" 2>/dev/null || true
  kill "$xvfb" 2>/dev/null || true
  wait "$app" "$xvfb" 2>/dev/null || true
  rm -rf "$dir"
  return "$ok"
}

put_files() { # from-desktop-dir from-binary
  mkdir -p "$DEST"
  rsync -rc --delete "$1/renderer" "$1/widget" "$DEST/"
  rsync -c "$1"/icon*.png "$1/launch.sh" "$DEST/"
  install -m 0755 "$2" "$BIN.new.$$"
  mv -f "$BIN.new.$$" "$BIN"
}

deploy() {
  local target="$1" installed="$2" short="${1:0:9}" backup
  cd "$SRC"
  git checkout -q --force --detach "$target"
  git clean -qfd -- desktop crates
  log "building $short: $(git log -1 --format=%s)"
  node desktop/check.mjs >/dev/null
  node --test desktop/tests/*.test.mjs >"$STATE/last-tests.log" 2>&1
  cargo build --release --locked -j 8 -p modesty-desktop >"$STATE/last-build.log" 2>&1
  smoke_test

  backup="$BACKUPS/$(date +%Y%m%d-%H%M%S)-${installed:0:9}"
  mkdir -p "$backup"
  cp -a "$DEST" "$backup/desktop"
  cp -a "$BIN" "$backup/modesty-desktop"
  diff -r "$DEST" "$backup/desktop" >/dev/null
  cmp -s "$BIN" "$backup/modesty-desktop"

  if ! { put_files "$SRC/desktop" "$SRC/target/release/modesty-desktop" &&
    diff -r "$SRC/desktop/renderer" "$DEST/renderer" >/dev/null &&
    cmp -s "$SRC/target/release/modesty-desktop" "$BIN"; }; then
    log "install failed, putting back $backup"
    put_files "$backup/desktop" "$backup/modesty-desktop"
    return 1
  fi
  # Keep the five newest automatic backups. Backups made by hand live elsewhere and are not touched.
  find "$BACKUPS" -mindepth 1 -maxdepth 1 -type d | sort | head -n -5 | xargs -r rm -rf --
}

main() {
  local force="$1" target installed held
  exec 9>"$STATE/lock"
  flock -n 9 || { echo "another check is running"; exit 0; }
  if [[ ! -d "$SRC/.git" ]]; then
    git clone -q --no-checkout --reference-if-able "$HOME/modesty" --dissociate "$REMOTE" "$SRC"
    git -C "$SRC" config core.hooksPath /dev/null
  fi
  git -C "$SRC" fetch -q "$REMOTE" "$REF" || { log "could not reach Gitea, will try again"; exit 0; }
  target="$(git -C "$SRC" rev-parse FETCH_HEAD)"
  installed="$(state installed-commit)"
  date '+%F %T' >"$STATE/last-check"

  if [[ "$force" != yes ]]; then
    [[ "$target" == "$installed" || "$target" == "$(state failed-commit)" ]] && exit 0
    if ! git -C "$SRC" merge-base --is-ancestor "$installed" "$target" 2>/dev/null; then
      held="$REF is at ${target:0:9}, which does not include the installed ${installed:0:9}. Merge it, or run --force to replace it."
      if [[ "$(state held)" != "$held" ]]; then
        echo "$held" >"$STATE/held"
        log "HELD: $held"
        notify "Modesty desktop update held" "$held"
      fi
      exit 0
    fi
    if git -C "$SRC" diff --quiet "$installed" "$target" -- "${DESKTOP_PATHS[@]}"; then
      echo "$target" >"$STATE/installed-commit"
      rm -f "$STATE/held"
      log "${target:0:9} has no desktop changes, nothing to install"
      exit 0
    fi
  fi

  trap 'echo "$target" >"$STATE/failed-commit"; log "FAILED at line $LINENO for ${target:0:9}; the installed app was not changed"; notify "Modesty desktop update failed" "${target:0:9}: see ~/.modesty/autodeploy/deploy.log"' ERR
  deploy "$target" "$installed"
  trap - ERR
  echo "$target" >"$STATE/installed-commit"
  rm -f "$STATE/held" "$STATE/failed-commit"
  log "INSTALLED ${target:0:9}"
  notify "Modesty desktop updated" "Now on ${target:0:9}. Close and reopen Modesty to see it."
}

case "${1:-}" in
  "") main no ;;
  --force) main yes ;;
  --status) show_status ;;
  --install) install_timer "${2:-}" ;;
  *) sed -n '2,17p' "$0"; exit 2 ;;
esac
