#!/usr/bin/env python3
"""Opening programs by name: which name means which program, and what must never start."""
from __future__ import annotations

import tempfile
import unittest
from pathlib import Path
from unittest import mock

import ghosthand_apps as programs
import ghosthand_voice as voice

MENU = {
    "thunderbird_thunderbird": ("Thunderbird Mail", "/snap/bin/thunderbird %u", ""),
    "google-chrome": ("Google Chrome", "/usr/local/bin/browser-gate /usr/bin/google-chrome-stable %U", ""),
    "org.gnome.Settings": ("Settings", "gnome-control-center", ""),
    "wine-Tax 2026": ("Tax Suite 2026", 'env WINEPREFIX="/w" wine C:\\\\tax.exe', "StartupWMClass=taxsuitelauncher.exe"),
    "wine-Uninstall": ("Uninstall", "wine C:\\\\un.exe", ""),
    "kubota-reset": ("Kubota (clear history and restart)", "/opt/reset.sh", ""),
    "accounting-vm": ("Accounting VM", "/opt/vm/start.sh", ""),
    "org.gnome.Terminal": ("Terminal", "gnome-terminal", ""),
    "in-terminal": ("Console Tool", "gnome-terminal -- /opt/tool", ""),
    "steam": ("Steam", "steam", ""),
    "steam_steam": ("Steam", "/snap/bin/steam", ""),
    "hidden": ("Secret Helper", "helper", "NoDisplay=true"),
}


class FakeWindows:
    def __init__(self, rows: list[dict]) -> None:
        self.rows, self.activated = rows, []

    def invalidate(self) -> None: ...

    def list_windows(self) -> list[dict]:
        return self.rows

    def activate(self, window_id: int) -> bool:
        self.activated.append(window_id)
        return True


class Menu(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        for app_id, (name, run, extra) in MENU.items():
            (Path(tmp.name) / f"{app_id}.desktop").write_text(f"[Desktop Entry]\nType=Application\nName={name}\nExec={run}\n{extra}\n")
        self.apps = programs.installed([Path(tmp.name)])

    def opened(self, said: str) -> str | None:
        name = programs.spoken_name(said)
        app = programs.find(name, self.apps) if name else None
        return app.id if app else None


class TestNames(Menu):
    def test_how_people_say_it(self) -> None:
        for said, want in {
            "Open Thunderbird.": "thunderbird_thunderbird", "open up Thunderbird Mail": "thunderbird_thunderbird",
            "launch the Chrome app": "google-chrome", "Open Tax Suite": "wine-Tax 2026", "open taxsuite": "wine-Tax 2026",
            "open the accounting VM": "accounting-vm", "switch to Terminal": "org.gnome.Terminal",
        }.items():
            self.assertEqual(self.opened(said), want, said)

    def test_never_started_by_voice(self) -> None:
        for said in ("open uninstall", "open Kubota", "open Kubota (clear history and restart)", "open secret helper"):
            self.assertIsNone(self.opened(said), said)

    def test_anything_unclear_is_left_alone(self) -> None:
        for said in ("open Steam", "open mail", "open tax", "open the door", "open wine", "open Thunderbird and hit reply", "Thunderbird"):
            self.assertIsNone(self.opened(said), said)


class TestWindows(Menu):
    def match(self, app_id: str, names: set[str], cgroup: str) -> bool:
        app = next(a for a in self.apps if a.id == app_id)
        return programs.is_window_of(app, 1, lambda pid: (names, cgroup))

    def test_which_window_belongs_to_a_program(self) -> None:
        self.assertTrue(self.match("thunderbird_thunderbird", {"thunderbirdbin"}, "snap.thunderbird.thunderbird-1.scope"))
        self.assertTrue(self.match("google-chrome", {"chrome"}, "app-com.google.Chrome-1.scope"))
        self.assertTrue(self.match("wine-Tax 2026", {"taxsuitelaunch"}, "x.scope"))
        self.assertTrue(self.match("accounting-vm", {"qemusystemx86"}, "accounting-vm.service"))
        self.assertTrue(self.match("org.gnome.Terminal", {"gnometerminal"}, "gnome-terminal-server.service"))
        self.assertFalse(self.match("in-terminal", {"gnometerminal"}, "gnome-terminal-server.service"))
        self.assertFalse(self.match("google-chrome", {"thunderbird"}, "other.scope"))

    def test_an_open_program_comes_forward_instead_of_starting_again(self) -> None:
        app = next(a for a in self.apps if a.id == "google-chrome")
        wins = FakeWindows([{"window_id": 1, "pid": 10, "z_index": 1}, {"window_id": 2, "pid": 10, "z_index": 5}])
        with mock.patch.object(programs, "is_window_of", return_value=True), mock.patch.object(programs.subprocess, "Popen") as run:
            self.assertEqual(programs.open_app(app, wins), "focused")
        run.assert_not_called()
        self.assertEqual(wins.activated, [2])


class TestVoice(Menu):
    def do(self, said: str, *, on_screen: bool = False) -> tuple[str, list[str]]:
        d = voice.AlwaysOnVoiceDaemon(sight_url="http://127.0.0.1:1", ghosthand_url="http://127.0.0.1:1", reflex_url="")
        done: list[str] = []
        d._open_program = lambda app: done.append(app.id) or "program"  # type: ignore[method-assign]
        d._open_website = lambda url: done.append(url) or "website"  # type: ignore[method-assign]
        d.speak_text = lambda t, voice=None: {}  # type: ignore[method-assign]
        with mock.patch.object(programs, "installed", return_value=self.apps), \
                mock.patch.object(voice, "_http_post_json", return_value={"executed": on_screen, "ok": True}), \
                mock.patch.object(voice, "_http_get_json", return_value=None):
            return d._do_command(said), done

    def test_program_or_website(self) -> None:
        self.assertEqual(self.do("Open Thunderbird.")[1], ["thunderbird_thunderbird"])
        self.assertEqual(self.do("Open Google Chrome")[1], ["google-chrome"])
        self.assertEqual(self.do("Open up Google.")[1], ["https://www.google.com"])

    def test_common_words_look_on_the_screen_first(self) -> None:
        self.assertEqual(self.do("open settings", on_screen=True)[1], [])
        self.assertEqual(self.do("open settings")[1], ["org.gnome.Settings"])


if __name__ == "__main__":
    unittest.main()
