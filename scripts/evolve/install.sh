#!/usr/bin/env bash
# Install modesty-evolve for this account: the program, the skill that explains it to Modesty, and
# the unit that finishes a switch that a reboot has cut. It is a copy on purpose: the way back must
# not be part of what is being changed. Run it again after a merged change to this folder.
#
#   scripts/evolve/install.sh             install or update
#   scripts/evolve/install.sh --remove    take it away again (records in ~/.local/state stay)
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
lib="$HOME/.local/libexec/modesty-evolve"
bin="$HOME/.local/bin/modesty-evolve"
skill="${MODESTY_DATA_DIR:-$HOME/.modesty}/skills/self-evolve"
unit="$HOME/.config/systemd/user/modesty-evolve-recover.service"

if systemctl --user list-units --no-legend --plain 'modesty-evolve-switch-*' 'modesty-evolve-rollback-*' | grep -q .; then
  echo "a switch is running; try again when it is done" >&2
  exit 1
fi
if [[ "${1:-}" == "--remove" ]]; then
  systemctl --user disable modesty-evolve-recover.service 2>/dev/null || true
  rm -f "$unit" "$bin" "$skill/SKILL.md" "$lib/modesty_evolve.py" "$lib/modesty_evolve.py.before"
  rmdir "$skill" "$lib" 2>/dev/null || true
  systemctl --user daemon-reload
  echo "removed"
  exit 0
fi
command -v bwrap >/dev/null || { echo "bwrap is missing: a trial has to run apart from the real data" >&2; exit 1; }
python3 -c 'import sys; sys.exit(sys.version_info < (3, 11))' || { echo "Python 3.11 or newer is needed" >&2; exit 1; }

mkdir -p "$lib" "$skill" "$(dirname "$bin")" "$(dirname "$unit")"
[[ ! -f "$lib/modesty_evolve.py" ]] || cp -p "$lib/modesty_evolve.py" "$lib/modesty_evolve.py.before"
install -m 0755 "$here/modesty_evolve.py" "$lib/.new" && mv -f "$lib/.new" "$lib/modesty_evolve.py" "$lib/modesty_evolve.py.before"
ln -sfn "$lib/modesty_evolve.py" "$bin"
install -m 0644 "$here/SKILL.md" "$skill/SKILL.md"
cat >"$unit" <<UNIT
[Unit]
Description=Finish a Modesty self-change that a reboot has cut
After=modesty.service glimmer-chat.service

[Service]
Type=oneshot
ExecStart=%h/.local/bin/modesty-evolve recover

[Install]
WantedBy=default.target
UNIT
systemctl --user daemon-reload
systemctl --user enable --quiet modesty-evolve-recover.service
"$bin" status
