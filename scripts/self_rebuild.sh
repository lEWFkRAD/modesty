#!/usr/bin/env bash
set -euo pipefail

REPO_DIR="${MODESTY_REPO_DIR:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
BIN_PATH="$REPO_DIR/target/release/modesty"
INSTALL_BIN="${MODESTY_INSTALL_BIN:-$HOME/.local/bin/modesty}"
BACKUP_BIN="${INSTALL_BIN}.last-good"
MODESTY_BIND="${MODESTY_BIND:-127.0.0.1:8790}"
RELOAD_LOG="${MODESTY_RELOAD_LOG:-$HOME/.modesty/self-reload.log}"
LOCK_FILE="${MODESTY_REBUILD_LOCK:-$HOME/.modesty/self-rebuild.lock}"
COMMIT_MSG="${1:-self-evolve: verified harness update}"
DO_RESTART="${2:-false}"
UI_ONLY="${3:-false}"

mkdir -p "$(dirname "$LOCK_FILE")"
exec 9>"$LOCK_FILE"
if ! flock -n 9; then
  echo "[self_rebuild] ERROR: another self_rebuild is already running ($LOCK_FILE)." >&2
  exit 1
fi

cd "$REPO_DIR"

echo "[self_rebuild] 1/4 Checking Native Rust Desktop, Renderer, and Browser Driver syntax..."
node "$REPO_DIR/desktop/check.mjs"
shopt -s nullglob
desktop_tests=("$REPO_DIR"/desktop/tests/*.test.mjs)
shopt -u nullglob
if (( ${#desktop_tests[@]} > 0 )); then
  node --test "${desktop_tests[@]}"
fi
if [[ -f "$REPO_DIR/scripts/browser_driver.js" ]]; then
  node --check "$REPO_DIR/scripts/browser_driver.js"
fi
echo "[self_rebuild] Desktop UI syntax OK."

if [[ "$UI_ONLY" != "true" ]]; then
  echo "[self_rebuild] 2/4 Backing up last-known-good binary & running Rust tests..."
  mkdir -p "$(dirname "$INSTALL_BIN")"
  if [[ -f "$INSTALL_BIN" ]]; then
    cp -f "$INSTALL_BIN" "$BACKUP_BIN"
  elif [[ -f "$BIN_PATH" ]]; then
    cp -f "$BIN_PATH" "$BACKUP_BIN"
  fi
  cargo test --workspace --offline --manifest-path "$REPO_DIR/Cargo.toml" -q
  echo "[self_rebuild] All Rust tests passed."

  echo "[self_rebuild] 3/4 Building & atomically installing release binary (--offline)..."
  cargo build --release --offline --manifest-path "$REPO_DIR/Cargo.toml" -q
  TMP_INSTALL="${INSTALL_BIN}.new.$$"
  install -m 0755 "$BIN_PATH" "$TMP_INSTALL"
  mv -f "$TMP_INSTALL" "$INSTALL_BIN"
  echo "[self_rebuild] Release binary installed atomically: $INSTALL_BIN"
else
  echo "[self_rebuild] 2-3/4 UI-only mode: skipped Rust rebuild."
fi

# Optional headless desktop verification gate. Set MODESTY_VERIFY_DESKTOP=0 to
# skip on headless CI boxes without Chrome, or =1 to force it. When the
# variable is unset, verification runs automatically if desktop/ has uncommitted
# tracked edits, google-chrome is installed, and a built modesty binary exists.
VERIFY_DESKTOP="${MODESTY_VERIFY_DESKTOP:-}"
VERIFY_BIN="$BIN_PATH"
if [[ ! -x "$VERIFY_BIN" && -x "$INSTALL_BIN" ]]; then
  VERIFY_BIN="$INSTALL_BIN"
fi
desktop_dirty="$(git -C "$REPO_DIR" status --porcelain -- desktop/ 2>/dev/null | grep -v '^??' || true)"
run_verify=false
if [[ "$VERIFY_DESKTOP" == "0" ]]; then
  run_verify=false
elif [[ "$VERIFY_DESKTOP" == "1" ]]; then
  run_verify=true
elif [[ -n "$desktop_dirty" ]] && command -v google-chrome >/dev/null 2>&1 && [[ -x "$VERIFY_BIN" ]]; then
  run_verify=true
fi
if [[ "$run_verify" == "true" ]]; then
  VERIFY_OUT="${MODESTY_VERIFY_OUT:-$HOME/.modesty/scratch/self-rebuild-verify}"
  echo "[self_rebuild] Verifying desktop headless (boot,themes,m01-decks)..."
  if ! python3 "$REPO_DIR/scripts/verify_desktop.py" \
    --mode headless \
    --scenarios boot,themes,m01-decks \
    --out-dir "$VERIFY_OUT" \
    --modesty-bin "$VERIFY_BIN"; then
    echo "[self_rebuild] ERROR: desktop headless verification failed; rebuild aborted." >&2
    exit 1
  fi
  echo "[self_rebuild] Desktop headless verification passed (report: $VERIFY_OUT/report.json)."
fi

echo "[self_rebuild] 4/4 Recording git checkpoint..."
if [[ -e "$REPO_DIR/.git" ]]; then
  if [[ "$UI_ONLY" == "true" ]]; then
    # Only stage desktop UI files in UI-only mode so untested Rust edits are never swept in.
    git add -u -- desktop/
  else
    git add -u
  fi
  if ! git diff --cached --quiet; then
    git commit -m "$COMMIT_MSG" >/dev/null
    REV="$(git rev-parse --short HEAD)"
    echo "[self_rebuild] Committed verified changes at $REV ($COMMIT_MSG)."
  else
    echo "[self_rebuild] No tracked file changes to commit."
  fi
fi

if [[ "$DO_RESTART" == "true" ]]; then
  echo "[self_rebuild] Scheduling health-checked restart of modesty.service (in 1.5s)..."
  mkdir -p "$(dirname "$RELOAD_LOG")"
  export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
  export DBUS_SESSION_BUS_ADDRESS="${DBUS_SESSION_BUS_ADDRESS:-unix:path=$XDG_RUNTIME_DIR/bus}"

  WATCHDOG_SCRIPT='
    set -u
    rm -f "$0"
    exec >>"$RELOAD_LOG" 2>&1
    echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] self-reload watchdog started (bind=$MODESTY_BIND ui_only=$UI_ONLY)"
    sleep 1.5
    pre_pid="$(systemctl --user show -p MainPID --value modesty.service 2>/dev/null || echo 0)"
    restart_ok=1
    if ! systemctl --user restart modesty.service; then
      echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] ERROR: systemctl --user restart modesty.service failed"
      restart_ok=0
    fi
    probe_addr="${MODESTY_BIND#http://}"
    probe_addr="${probe_addr#https://}"
    probe_addr="${probe_addr/#0.0.0.0:/127.0.0.1:}"
    health_url="http://${probe_addr}/api/health"

    probe_health() {
      local attempt
      for attempt in $(seq 1 15); do
        if curl -sf --connect-timeout 2 --max-time 4 "$health_url" >/dev/null 2>&1; then
          return 0
        fi
        sleep 0.5
      done
      return 1
    }

    post_pid="$(systemctl --user show -p MainPID --value modesty.service 2>/dev/null || echo 0)"
    pid_changed=1
    if [[ "$pre_pid" != "0" && "$post_pid" == "$pre_pid" ]]; then
      echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] WARNING: MainPID unchanged after restart ($post_pid)"
      pid_changed=0
    fi

    if [[ "$restart_ok" -eq 1 && "$pid_changed" -eq 1 ]] && probe_health; then
      echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] health probe OK ($health_url, pid $pre_pid -> $post_pid)"
    else
      echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] health probe FAILED ($health_url)"
      if [[ "$UI_ONLY" == "true" ]]; then
        echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] UI-only mode: skipping binary rollback."
      elif [[ -f "$BACKUP_BIN" ]]; then
        echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] rolling back binary to $BACKUP_BIN"
        tmp_rb="${INSTALL_BIN}.rollback.$$"
        install -m 0755 "$BACKUP_BIN" "$tmp_rb"
        mv -f "$tmp_rb" "$INSTALL_BIN"
        if systemctl --user restart modesty.service && probe_health; then
          echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] rollback complete and healthy"
        else
          echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] CRITICAL: rollback restart did not pass health probe"
        fi
      else
        echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] rollback skipped: $BACKUP_BIN not found"
      fi
    fi
  '

  # The watchdog runs from a file. systemd-run replaces every ${name} in its arguments with
  # the caller's environment, so as `bash -c "$WATCHDOG_SCRIPT"` the script lost ${probe_addr},
  # probed http:///api/health, and rolled a healthy build back.
  WATCHDOG_FILE="$(mktemp "${TMPDIR:-/tmp}/modesty-reload-watchdog.XXXXXX")"
  printf '%s\n' "$WATCHDOG_SCRIPT" >"$WATCHDOG_FILE"

  if command -v systemd-run >/dev/null 2>&1 && systemd-run --user --scope --quiet true 2>/dev/null; then
    BACKUP_BIN="$BACKUP_BIN" INSTALL_BIN="$INSTALL_BIN" MODESTY_BIND="$MODESTY_BIND" RELOAD_LOG="$RELOAD_LOG" UI_ONLY="$UI_ONLY" \
      systemd-run --user --scope --quiet bash "$WATCHDOG_FILE" >/dev/null 2>&1 </dev/null 9>&- &
  else
    BACKUP_BIN="$BACKUP_BIN" INSTALL_BIN="$INSTALL_BIN" MODESTY_BIND="$MODESTY_BIND" RELOAD_LOG="$RELOAD_LOG" UI_ONLY="$UI_ONLY" \
      setsid bash "$WATCHDOG_FILE" >/dev/null 2>&1 </dev/null 9>&- &
  fi
  echo "[self_rebuild] Safe reload scheduled (auto-rollback armed; log: $RELOAD_LOG)."
fi

echo "[self_rebuild] SUCCESS."
