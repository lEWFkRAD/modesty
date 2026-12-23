"""Open an installed program by its spoken name, or bring it forward if it is already open.

Only programs from the applications menu, matched by their full name: nothing here runs a command that was spoken.
"""
from __future__ import annotations

import configparser
import os
import re
import subprocess
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable

START_S = 10.0  # a cold start from a snap can take several seconds

_OPEN_RE = re.compile(
    r"^(?:please )?(?:open(?: up)?|launch|start(?: up)?|pull up|bring up|switch to|go to)(?: the| my)? (.+?)(?: app| application| program)?$"
)
# A misheard word must never start one of these.
_NEVER_RE = re.compile(r"\b(?:uninstall|remove|repair|reset|restart|clear|update|updater|updates|firmware|drivers?|toggle|remote assist)\b", re.I)
# Also ordinary words for something on the screen, which is tried first.
COMMON_WORDS = frozenset(
    "settings files help logs fonts drawing characters screenshot clocks disks mines code terminal calculator".split()
)
_ALIASES = {
    "chrome": "google chrome", "edge": "microsoft edge", "vs code": "visual studio code", "vscode": "visual studio code",
    "file manager": "files",
}
_NOT_A_NAME = frozenset(
    "env wine wine64 bash sh zsh python python3 perl java node electron flatpak snap gio xdg-open xterm sudo pkexec "
    "browser-gate qemu-system-x86_64 gapplication code start run launch open main app".split()
)
_TERMINALS = frozenset(("gnome-terminal", "alacritty", "xterm"))
_RUNS_AS = {"google-chrome": {"chrome"}, "code_code": {"code"}}  # programs whose menu entry names something else


def _squash(text: str) -> str:
    return re.sub(r"[^a-z0-9]+", "", text.lower())


@dataclass
class App:
    id: str  # desktop file name without ".desktop"
    name: str
    keys: set[str] = field(default_factory=set)  # squashed short names
    process: set[str] = field(default_factory=set)  # squashed process names


def _dirs() -> list[Path]:
    data = os.environ.get("XDG_DATA_DIRS") or "/usr/local/share:/usr/share"
    home = os.environ.get("XDG_DATA_HOME") or str(Path.home() / ".local/share")
    return [Path(d) / "applications" for d in [home, *data.split(":"), "/var/lib/snapd/desktop"] if d]


def installed(dirs: list[Path] | None = None) -> list[App]:
    apps: dict[str, App | None] = {}
    for root in dirs if dirs is not None else _dirs():
        for path in sorted(root.rglob("*.desktop")) if root.is_dir() else []:
            app_id = str(path.relative_to(root)).replace("/", "-")[: -len(".desktop")]
            if app_id in apps:
                continue  # the first folder wins, as in the menu
            cfg = configparser.RawConfigParser(strict=False, interpolation=None)
            try:
                cfg.read(path, encoding="utf-8")
                entry = cfg["Desktop Entry"]
            except (OSError, KeyError, configparser.Error, UnicodeDecodeError):
                continue
            name = entry.get("Name", "").strip()
            hidden = any(entry.get(k, "false").strip().lower() == "true" for k in ("NoDisplay", "Hidden", "Terminal"))
            if not name or hidden or entry.get("Type", "Application") != "Application" or _NEVER_RE.search(name):
                apps[app_id] = None
                continue
            words = [os.path.basename(w.strip("\"'")).lower() for w in entry.get("Exec", "").split()[:6] if not w.startswith(("%", "-"))]
            programs = {w for w in words if w and "=" not in w and w not in _NOT_A_NAME and not w.endswith((".sh", ".py"))}
            if len(entry.get("Exec", "").split()) > 1 and programs & _TERMINALS:
                programs = set()  # something that runs in a terminal: its window is the terminal's
            wm_class = entry.get("StartupWMClass", "").lower()
            app = App(app_id, name)
            app.keys = {_squash(re.sub(r"\s*\(.*?\)|\s+\d{4}$", "", name)), _squash(app_id.rsplit(".", 1)[-1])}
            app.keys |= {_squash(p) for p in list(programs)[:1]}
            app.process = {_squash(p) for p in _RUNS_AS.get(app_id, set()) | programs | ({wm_class} if wm_class not in _NOT_A_NAME else set())} - {""}
            apps[app_id] = app
    return [a for a in apps.values() if a is not None]


def spoken_name(cmd: str) -> str | None:
    """"Thunderbird" from "Open up Thunderbird."; None if `cmd` is not a request to open something."""
    m = _OPEN_RE.match(re.sub(r"\s+", " ", cmd.lower()).strip(" .!?,"))
    return m.group(1).strip() if m else None


def find(name: str, apps: list[App], *, full_name_only: bool = False) -> App | None:
    """The one program called `name`. None if there is none, or if it could be several."""
    wanted = _squash(_ALIASES.get(name, name))
    if not wanted:
        return None
    exact = [a for a in apps if _squash(a.name) == wanted]
    found = exact or ([] if full_name_only else [a for a in apps if wanted in a.keys])
    return found[0] if len(found) == 1 else None


def _process_names(pid: int) -> tuple[set[str], str]:
    names: set[str] = set()
    cgroup = ""
    try:
        names.add(_squash(Path(f"/proc/{pid}/comm").read_text(encoding="utf-8")))
        cgroup = Path(f"/proc/{pid}/cgroup").read_text(encoding="utf-8").strip().rsplit("/", 1)[-1].replace("\\x2d", "-")
        names.add(_squash(os.path.basename(os.readlink(f"/proc/{pid}/exe"))))
    except OSError:
        pass
    return names - {""}, cgroup


def is_window_of(app: App, pid: int, names: Callable[[int], tuple[set[str], str]] = _process_names) -> bool:
    running, cgroup = names(pid)
    if f"-{app.id}-" in cgroup or cgroup == f"{app.id}.service":
        return True
    if "_" in app.id and cgroup.startswith(f"snap.{app.id.split('_')[0]}."):
        return True
    # The kernel cuts process names at 15 characters.
    return any(r == p or (len(r) >= 12 and p.startswith(r)) for r in running for p in app.process)


def open_app(app: App, windows: Any, *, start_s: float = START_S) -> str:
    """`windows` is a ghosthand_desktop.GnomeWindows. Returns "focused", "started", or "failed: ..."."""
    def mine() -> dict[str, Any] | None:
        windows.invalidate()
        rows = [w for w in windows.list_windows() or [] if is_window_of(app, int(w["pid"]))]
        return max(rows, key=lambda w: w["z_index"]) if rows else None

    win = mine()
    if win is not None:
        return "focused" if windows.activate(win["window_id"]) else "failed: could not bring it forward"
    before = {w["window_id"] for w in windows.list_windows() or []}
    try:
        # Its own scope: the program must outlive the service that starts it, and its memory limit.
        proc = subprocess.Popen(
            ["systemd-run", "--user", "--scope", "--collect", "--quiet", "--slice=app.slice", "gtk-launch", app.id],
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True,
        )
    except OSError as err:
        return f"failed: {err}"
    began = time.monotonic()
    while time.monotonic() - began < start_s:
        if proc.poll():
            return f"failed: exit {proc.returncode}"
        time.sleep(0.25)
        win = mine()
        if win is None and time.monotonic() - began > 2.0:
            # A program can run under another name than its menu entry. Take a window that only just appeared.
            new = [w for w in windows.list_windows() or [] if w["window_id"] not in before and _age_s(int(w["pid"])) < start_s + 2]
            win = new[0] if len(new) == 1 else None
        if win is not None:
            windows.activate(win["window_id"])
            return "started"
    return "started, no window yet"


def _age_s(pid: int) -> float:
    try:
        start = int(Path(f"/proc/{pid}/stat").read_text(encoding="utf-8").rsplit(")", 1)[1].split()[19])
        uptime = float(Path("/proc/uptime").read_text(encoding="utf-8").split()[0])
    except (OSError, ValueError, IndexError):
        return float("inf")
    return uptime - start / os.sysconf("SC_CLK_TCK")
