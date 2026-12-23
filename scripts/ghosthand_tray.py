#!/usr/bin/env python3
"""GNOME Top-Bar System Tray Toggle for Ghosthand (AyatanaAppIndicator3 + GTK3)."""
from __future__ import annotations

import os
import signal
import subprocess
import threading
from pathlib import Path

import gi

gi.require_version("Gtk", "3.0")
gi.require_version("AyatanaAppIndicator3", "0.1")
from gi.repository import AyatanaAppIndicator3 as AppIndicator  # noqa: E402
from gi.repository import GLib, Gtk  # noqa: E402

ICON_DIR = Path.home() / ".local/share/icons/hicolor/scalable/apps"
ICON_ON = str(ICON_DIR / "ghosthand-on.svg")
ICON_OFF = str(ICON_DIR / "ghosthand-off.svg")

SERVICES = [
    ("engine", "ghosthand.service", "Ghosthand Engine (Screen & Control)"),
    ("reflex", "ghosthand-reflex.service", "Reflex Agent (Desktop Automation)"),
    ("sight", "ghosthand-sight.service", "Sight (Webcam & Gaze)"),
    ("voice", "ghosthand-voice.service", "Voice (Mic & Wake-Word)"),
    ("mouse", "modesty-hologram.service", "3D Obsidian Mouse"),
]
CORE_UNITS = [u for k, u, _ in SERVICES if k != "mouse"]
ALL_UNITS = [u for _, u, _ in SERVICES]


def _systemctl(*args: str) -> int:
    return subprocess.run(
        ["systemctl", "--user", *args],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        check=False,
    ).returncode


def _is_active(unit: str) -> bool:
    return _systemctl("is-active", "--quiet", unit) == 0


def _is_enabled(unit: str) -> bool:
    return _systemctl("is-enabled", "--quiet", unit) == 0


def _notify(title: str, body: str, active: bool) -> None:
    try:
        subprocess.Popen(
            [
                "notify-send",
                "-a",
                "Ghosthand",
                "-i",
                ICON_ON if active else ICON_OFF,
                "-t",
                "2200",
                title,
                body,
            ],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
    except Exception:
        pass


class GhosthandTray:
    def __init__(self) -> None:
        self._syncing = False
        self._busy = False
        icon = ICON_ON if os.path.exists(ICON_ON) else "input-gaming"
        self.indicator = AppIndicator.Indicator.new(
            "ghosthand-control-tray",
            icon,
            AppIndicator.IndicatorCategory.APPLICATION_STATUS,
        )
        self.indicator.set_status(AppIndicator.IndicatorStatus.ACTIVE)
        self.indicator.set_title("Ghosthand Control")

        self.menu = Gtk.Menu()

        self.header_item = Gtk.MenuItem(label="Ghosthand: checking...")
        self.header_item.set_sensitive(False)
        self.menu.append(self.header_item)
        self.menu.append(Gtk.SeparatorMenuItem())

        self.btn_all_on = Gtk.MenuItem(label="Turn Ghosthand ON (All)")
        self.btn_all_on.connect("activate", self._on_all_on)
        self.menu.append(self.btn_all_on)

        self.btn_all_off = Gtk.MenuItem(label="Turn Ghosthand OFF (All)")
        self.btn_all_off.connect("activate", self._on_all_off)
        self.menu.append(self.btn_all_off)

        self.menu.append(Gtk.SeparatorMenuItem())

        self.checks: dict[str, Gtk.CheckMenuItem] = {}
        for key, unit, label in SERVICES:
            item = Gtk.CheckMenuItem(label=label)
            item.connect("toggled", self._on_unit_toggled, unit, label)
            self.menu.append(item)
            self.checks[unit] = item

        self.menu.append(Gtk.SeparatorMenuItem())

        self.chk_autostart = Gtk.CheckMenuItem(label="Auto-start Ghosthand on Login")
        self.chk_autostart.connect("toggled", self._on_autostart_toggled)
        self.menu.append(self.chk_autostart)

        self.menu.show_all()
        self.indicator.set_menu(self.menu)

        self._refresh_async()
        GLib.timeout_add_seconds(3, self._periodic_refresh)

    def _run_bg(self, fn) -> None:
        def _worker() -> None:
            self._busy = True
            try:
                fn()
            finally:
                self._busy = False
                self._refresh_async()

        threading.Thread(target=_worker, daemon=True).start()

    def _periodic_refresh(self) -> bool:
        if not self._busy:
            self._refresh_async()
        return True

    def _refresh_async(self) -> None:
        def _probe() -> None:
            states = {unit: _is_active(unit) for _, unit, _ in SERVICES}
            autostart = any(_is_enabled(u) for u in CORE_UNITS)
            GLib.idle_add(self._apply_state, states, autostart)

        threading.Thread(target=_probe, daemon=True).start()

    def _apply_state(self, states: dict[str, bool], autostart: bool) -> bool:
        self._syncing = True
        try:
            for unit, item in self.checks.items():
                item.set_active(bool(states.get(unit, False)))
            self.chk_autostart.set_active(bool(autostart))

            core_on = sum(1 for u in CORE_UNITS if states.get(u, False))
            mouse_on = bool(states.get("modesty-hologram.service", False))
            if core_on == len(CORE_UNITS):
                lbl = "GH ON"
                hdr = "Ghosthand: ALL ON" + (" + Mouse" if mouse_on else "")
                icon = ICON_ON
            elif core_on == 0 and not mouse_on:
                lbl = "GH OFF"
                hdr = "Ghosthand: OFF"
                icon = ICON_OFF
            else:
                lbl = f"GH {core_on}/{len(CORE_UNITS)}"
                hdr = f"Ghosthand: PARTIAL ({core_on}/{len(CORE_UNITS)})" + (" + Mouse" if mouse_on else "")
                icon = ICON_ON if core_on > 0 else ICON_OFF

            self.header_item.set_label(hdr)
            self.indicator.set_label(lbl, "GH OFF")
            if os.path.exists(icon):
                self.indicator.set_icon_full(icon, hdr)
        finally:
            self._syncing = False
        return False

    def _on_all_on(self, _item) -> None:
        def _work() -> None:
            _systemctl("start", *CORE_UNITS)
            _notify("Ghosthand Enabled", "Screen, Reflex, Camera, and Voice are ON.", True)

        self._run_bg(_work)

    def _on_all_off(self, _item) -> None:
        def _work() -> None:
            _systemctl("stop", *ALL_UNITS)
            _notify("Ghosthand Disabled", "All Ghosthand services & 3D Mouse are OFF.", False)

        self._run_bg(_work)

    def _on_unit_toggled(self, item: Gtk.CheckMenuItem, unit: str, label: str) -> None:
        if self._syncing:
            return
        want = item.get_active()

        def _work() -> None:
            _systemctl("start" if want else "stop", unit)
            _notify(label, "Enabled" if want else "Disabled", want)

        self._run_bg(_work)

    def _on_autostart_toggled(self, item: Gtk.CheckMenuItem) -> None:
        if self._syncing:
            return
        want = item.get_active()

        def _work() -> None:
            _systemctl("enable" if want else "disable", *CORE_UNITS)
            _notify(
                "Ghosthand Autostart",
                "Enabled on login." if want else "Disabled on login.",
                want,
            )

        self._run_bg(_work)


def main() -> int:
    signal.signal(signal.SIGINT, signal.SIG_DFL)
    signal.signal(signal.SIGTERM, signal.SIG_DFL)
    GhosthandTray()
    Gtk.main()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
