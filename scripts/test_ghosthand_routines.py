#!/usr/bin/env python3
"""Offline tests for named voice routines. Nothing here touches the real desktop or the live files."""
from __future__ import annotations

import os
import tempfile
import time
import unittest
from pathlib import Path

import ghosthand_routines as routines
import ghosthand_voice as voice


class TestPhrases(unittest.TestCase):
    def test_save(self) -> None:
        for said, want in (
            ("remember this as morning setup.", ("morning setup", None)),
            ("Remember that as my morning setup routine", ("morning setup", None)),
            ("remember what I just did as invoices", ("invoices", None)),
            ("remember the last two as tidy up", ("tidy up", 2)),
            ("remember the last 3 commands as tidy up", ("tidy up", 3)),
            ("remember the last command as tidy up", ("tidy up", 1)),
            ("remember to call the bank", None),
            ("save this as report", None),
            ("open the settings", None),
        ):
            self.assertEqual(routines.parse_save(said), want, said)

    def test_names(self) -> None:
        self.assertIsNone(routines.name_problem("morning setup"))
        for bad in ("open settings", "stop", "ok", "a b c d e f g h", "", "scroll down"):
            self.assertIsNotNone(routines.name_problem(bad), bad)


class StoreCase(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.path = Path(tmp.name) / "routines.json"
        old = os.environ.get("GHOSTHAND_ROUTINES_FILE")
        os.environ["GHOSTHAND_ROUTINES_FILE"] = str(self.path)
        self.addCleanup(lambda: os.environ.update({"GHOSTHAND_ROUTINES_FILE": old}) if old else os.environ.pop("GHOSTHAND_ROUTINES_FILE", None))


class TestStore(StoreCase):
    def test_round_trip_and_private_file(self) -> None:
        s = routines.RoutineStore()
        self.assertFalse(s.put("Morning setup", [{"say": "open settings"}]))
        self.assertTrue(s.put("morning set up", [{"say": "hit refresh"}]))
        self.assertEqual(self.path.stat().st_mode & 0o777, 0o600)
        again = routines.RoutineStore()
        for said in ("morning setup.", "run my morning setup", "start the morning setup routine", "mourning setup"):
            found = again.find(said)
            self.assertIsNotNone(found, said)
            self.assertEqual(found["steps"][0]["say"], "hit refresh")
        for said in ("evening setup", "open the morning setup file", "setup", ""):
            self.assertIsNone(again.find(said), said)

    def test_forget_needs_the_exact_name(self) -> None:
        s = routines.RoutineStore()
        s.put("morning setup", [])
        self.assertIsNone(s.find_to_forget("forget mourning setup"))
        self.assertIsNone(s.find_to_forget("forget macros"))
        self.assertEqual(s.find_to_forget("forget my morning setup routine"), "morning setup")

    def test_unreadable_file_is_never_overwritten(self) -> None:
        self.path.write_text("{broken")
        s = routines.RoutineStore()
        with self.assertRaises(OSError):
            s.put("morning setup", [])
        self.assertEqual(self.path.read_text(), "{broken")


class TestVoiceRoutines(StoreCase):
    def _daemon(self, results: dict[str, str] | None = None):
        d = voice.AlwaysOnVoiceDaemon(sight_url="http://127.0.0.1:1", ghosthand_url="http://127.0.0.1:1")
        d.earcons_enabled = False
        done: list[str] = []
        said: list[str] = []
        d.speak_text = lambda text, voice=None: said.append(text) or {"ok": True}  # type: ignore[method-assign]

        def do(cmd: str, work_target=None) -> str:
            done.append(cmd)
            return (results or {}).get(cmd, f"uinput:{cmd}")

        d._do_command = do  # type: ignore[method-assign]
        d._routine_pause = lambda previous, step: 0.01  # type: ignore[method-assign]
        return d, done, said

    def _finish(self, d) -> None:
        end = time.monotonic() + 5
        while d._routine_stop is not None and time.monotonic() < end:
            time.sleep(0.01)
        self.assertIsNone(d._routine_stop)

    def test_save_then_replay_in_order(self) -> None:
        d, done, said = self._daemon({"click Refresh": "ghosthand:tier01[tier0_direct] ok=True"})
        for c in ("click Refresh", "scroll down", "copy that"):
            d._dispatch_command(c)
        self.assertIn("3 steps", d._dispatch_command("remember this as morning setup"))
        self.assertIn("click Refresh, then scroll down, then copy that", said[-1])
        done.clear()
        self.assertEqual(d._dispatch_command("morning setup."), "routine:started (morning setup)")
        self._finish(d)
        self.assertEqual(done, ["click Refresh", "scroll down", "copy that"])

    def test_only_new_commands_go_into_the_next_routine(self) -> None:
        d, _, _ = self._daemon()
        d._dispatch_command("scroll down")
        d._dispatch_command("remember this as first thing")
        self.assertEqual(d._dispatch_command("remember this as second thing"), "routine:nothing_to_save")
        d._dispatch_command("scroll up")
        self.assertIn("1 steps", d._dispatch_command("remember this as second thing"))

    def test_leaves_out_what_cannot_be_repeated(self) -> None:
        d, _, said = self._daemon({"send it": "ghosthand:countdown[5s] (risky goal)", "paste": "uinput:FAILED ctrl+v"})
        for c in ("scroll down", "click that", "send it", "paste"):
            d._dispatch_command(c)
        d._dispatch_command("remember this as morning setup")
        self.assertEqual([s["say"] for s in d.routines.find("morning setup")["steps"]], ["scroll down"])
        self.assertIn("I left out click that", said[-1])

    def test_stops_at_a_failed_or_risky_step(self) -> None:
        for outcome in ("uinput:FAILED x", "ghosthand:countdown[5s] (risky goal)"):
            d, done, said = self._daemon({"two": outcome})
            d.routines.put("morning setup", [{"say": "one"}, {"say": "two"}, {"say": "three"}])
            d._dispatch_command("morning setup")
            self._finish(d)
            time.sleep(0.05)
            self.assertEqual(done, ["one", "two"])
            self.assertIn("stopped at step 2", said[-1])

    def test_a_new_command_or_bare_stop_ends_it(self) -> None:
        d, done, _ = self._daemon()
        d._routine_pause = lambda previous, step: 0.5  # type: ignore[method-assign]
        d.routines.put("morning setup", [{"say": "one"}, {"say": "two"}])
        d._dispatch_command("morning setup")
        time.sleep(0.1)
        d._dispatch_command("scroll up")
        self._finish(d)
        self.assertEqual(done, ["one", "scroll up"])
        done.clear()
        orig, voice._stt_pcm = voice._stt_pcm, lambda *a, **k: ("Stop.", 1.0)
        self.addCleanup(setattr, voice, "_stt_pcm", orig)
        d._dispatch_command("morning setup")
        time.sleep(0.1)
        d._handle_utterance(b"")
        self._finish(d)
        self.assertEqual(done, ["one"])

    def test_typing_waits_for_the_window_it_goes_to(self) -> None:
        pause = voice.AlwaysOnVoiceDaemon._routine_pause
        self.assertEqual(pause("ghosthand:tier01[x] ok=True", {"say": "type hello", "gap_s": 5.5}), 4.0)
        self.assertEqual(pause("ghosthand:tier01[x] ok=True", {"say": "type hello", "gap_s": 90}), 5.0)
        self.assertEqual(pause("uinput:ctrl+c", {"say": "paste", "gap_s": 5.5}), 0.4)


if __name__ == "__main__":
    unittest.main()
