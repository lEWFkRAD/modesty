#!/usr/bin/env python3
"""ghosthand-ctl — One-command controller for all Ghosthand & Modesty companion services."""
from __future__ import annotations

import shutil
import subprocess
import sys

SERVICES: dict[str, tuple[str, str]] = {
    "engine": ("ghosthand.service", "Ghosthand Engine (Screen & Control)"),
    "reflex": ("ghosthand-reflex.service", "Ghosthand Reflex (Desktop Automation)"),
    "sight": ("ghosthand-sight.service", "Ghosthand Sight (Webcam & Gaze)"),
    "voice": ("ghosthand-voice.service", "Ghosthand Voice (Mic & Wake-Word)"),
    "mouse": ("modesty-hologram.service", "3D Obsidian Mouse Companion"),
}

GHOSTHAND_CORE = ("engine", "reflex", "sight", "voice")
ALL_KEYS = ("engine", "reflex", "sight", "voice", "mouse")


def _run_systemctl(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["systemctl", "--user", *args],
        text=True,
        capture_output=True,
        check=False,
    )


def is_active(unit: str) -> bool:
    return _run_systemctl("is-active", "--quiet", unit).returncode == 0


def is_enabled(unit: str) -> bool:
    return _run_systemctl("is-enabled", "--quiet", unit).returncode == 0


def notify(title: str, body: str, icon: str = "ghosthand-on") -> None:
    if shutil.which("notify-send"):
        subprocess.Popen(
            ["notify-send", "-a", "Ghosthand", "-i", icon, "-t", "2400", title, body],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )


def set_units(keys: tuple[str, ...], turn_on: bool, *, persist: bool = False) -> None:
    units = [SERVICES[k][0] for k in keys]
    if turn_on:
        if persist:
            _run_systemctl("enable", *units)
        _run_systemctl("start", *units)
    else:
        _run_systemctl("stop", *units)
        if persist:
            _run_systemctl("disable", *units)


def set_autostart(keys: tuple[str, ...], enable: bool) -> None:
    units = [SERVICES[k][0] for k in keys]
    _run_systemctl("enable" if enable else "disable", *units)


def print_status() -> int:
    print("Ghosthand Status:")
    any_on = False
    for key in ALL_KEYS:
        unit, label = SERVICES[key]
        active = is_active(unit)
        enabled = is_enabled(unit)
        if active:
            any_on = True
        state_s = "\033[32mON \033[0m" if active else "\033[90mOFF\033[0m"
        boot_s = "autostart" if enabled else "manual"
        print(f"  {key:<7} [{state_s}] ({boot_s:<9})  {label}")
    return 0 if any_on else 1


def usage() -> None:
    print(
        "Usage: ghosthand-ctl <command> [args]\n"
        "\n"
        "Commands:\n"
        "  status                       Show live status of all Ghosthand components\n"
        "  on [--with-mouse]            Turn Ghosthand ON (engine, reflex, sight, voice)\n"
        "  off                          Turn ALL Ghosthand services + 3D mouse OFF\n"
        "  toggle                       Toggle Ghosthand ON/OFF\n"
        "  <part> <on|off|toggle>       Control one part: engine | reflex | sight | voice | mouse\n"
        "  autostart <on|off>           Enable or disable Ghosthand auto-start on login\n"
    )


def main(argv: list[str]) -> int:
    if not argv or argv[0] in ("-h", "--help", "help"):
        usage()
        return 0

    cmd = argv[0].lower()
    args = [a.lower() for a in argv[1:]]

    if cmd == "status":
        return print_status()

    if cmd == "on":
        keys = ALL_KEYS if "--with-mouse" in args else GHOSTHAND_CORE
        set_units(keys, True)
        notify("Ghosthand Enabled", "Screen, Reflex, Camera, and Voice are ON.", "ghosthand-on")
        print_status()
        return 0

    if cmd == "off":
        set_units(ALL_KEYS, False)
        notify("Ghosthand Disabled", "All Ghosthand services & 3D Mouse are OFF.", "ghosthand-off")
        print_status()
        return 0

    if cmd == "toggle":
        any_core_on = any(is_active(SERVICES[k][0]) for k in GHOSTHAND_CORE)
        if any_core_on:
            set_units(ALL_KEYS, False)
            notify("Ghosthand Disabled", "All Ghosthand services & 3D Mouse are OFF.", "ghosthand-off")
        else:
            set_units(GHOSTHAND_CORE, True)
            notify("Ghosthand Enabled", "Screen, Reflex, Camera, and Voice are ON.", "ghosthand-on")
        print_status()
        return 0

    if cmd == "autostart" and args and args[0] in ("on", "off"):
        en = args[0] == "on"
        set_autostart(GHOSTHAND_CORE, en)
        notify("Ghosthand Autostart", f"Login auto-start {'ENABLED' if en else 'DISABLED'}.", "ghosthand-on" if en else "ghosthand-off")
        print_status()
        return 0

    if cmd in SERVICES:
        action = args[0] if args else "toggle"
        unit, label = SERVICES[cmd]
        if action == "on":
            turn_on = True
        elif action == "off":
            turn_on = False
        elif action == "toggle":
            turn_on = not is_active(unit)
        else:
            usage()
            return 2
        set_units((cmd,), turn_on)
        notify(label, "Enabled" if turn_on else "Disabled", "ghosthand-on" if turn_on else "ghosthand-off")
        print_status()
        return 0

    usage()
    return 2


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
