#!/usr/bin/env python3
"""Commands without the wake word: which speech counts, and when."""
from __future__ import annotations

import os
import random
import tempfile
import time
import unittest
from pathlib import Path

import ghosthand_voice as voice

COMMANDS = (
    "Scroll down.", "Open Thunderbird.", "And then click the reply button.", "Now switch to Chrome", "Copy that.",
    "type hello there", "Go back.", "Go to the settings page", "Double click the folder", "Press enter", "Stop.",
    "Close the window", "Remember this as morning setup", "Read this", "Keep listening", "That's all, thanks.",
    "Page down", "Show me where to click save", "search for invoices", "Please hit refresh",
)
TALK = (
    "Yeah I think so.", "Open to ideas on that.", "Close enough.", "Hit me up later.", "Right, that makes sense.",
    "Remember when we went there?", "Go to bed.", "Find out what he wants.", "Run that by me again", "Double that.",
    "Forget about it.", "Can you hear me?", "Click what?", "Open", "The door is open.", "I'll type it later",
    "Show me the money", "Save it for later", "Thank you.", "",
)


class TestWhatCounts(unittest.TestCase):
    def test_commands(self) -> None:
        for said in COMMANDS:
            self.assertIsNotNone(voice.followup_command(said), said)

    def test_ordinary_talk(self) -> None:
        for said in TALK:
            self.assertIsNone(voice.followup_command(said), said)

    def test_lead_in_is_dropped(self) -> None:
        self.assertEqual(voice.followup_command("And then click the reply button"), "click the reply button")


class TestWindow(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        os.environ["GHOSTHAND_ROUTINES_FILE"] = str(Path(tmp.name) / "r.json")
        self.addCleanup(os.environ.pop, "GHOSTHAND_ROUTINES_FILE", None)
        d = self.d = voice.AlwaysOnVoiceDaemon(sight_url="http://127.0.0.1:1", ghosthand_url="http://127.0.0.1:1")
        d.earcons_enabled = False
        self.done: list[str] = []
        self.asked: list[str] = []
        d._dispatch_action = lambda cmd, work_target=None: self.done.append(cmd) or "ok"  # type: ignore[method-assign]
        d._talk_to_modesty = lambda p, *a, **k: self.asked.append(p) or "ok"  # type: ignore[method-assign]
        d.speak_text = lambda t, voice=None: {}  # type: ignore[method-assign]
        self._stt, self._feed = voice._stt_pcm, voice._write_hologram_voice_feed
        voice._write_hologram_voice_feed = lambda *a, **k: None  # type: ignore[assignment]
        self.addCleanup(setattr, voice, "_stt_pcm", self._stt)
        self.addCleanup(setattr, voice, "_write_hologram_voice_feed", self._feed)

    def say(self, text: str, latch: dict | None = None) -> None:
        voice._stt_pcm = lambda *a, **k: (text, 1.0)  # type: ignore[assignment]
        self.d._handle_utterance(b"\0\0" * 1600, latch)

    def test_wake_word_is_needed_first(self) -> None:
        self.say("scroll down")
        self.assertEqual(self.done, [])

    def test_followups_need_no_wake_word_and_keep_it_open(self) -> None:
        self.say("Ghosthand, open Thunderbird")
        first = self.d._followup_until
        time.sleep(0.01)
        self.say("Scroll down.")
        self.say("Yeah, I think so.")
        self.say("And then click reply")
        self.assertEqual(self.done, ["open Thunderbird", "Scroll down.", "click reply"])
        self.assertGreater(self.d._followup_until, first)

    def test_it_closes_again(self) -> None:
        self.say("Ghosthand, open Thunderbird")
        self.d._followup_until = time.monotonic() - 1
        self.d._followup_tick()
        self.say("scroll down")
        self.assertEqual(len(self.done), 1)

    def test_talk_does_not_extend_it(self) -> None:
        self.say("Ghosthand, scroll down")
        until = self.d._followup_until
        self.say("Well that was a long meeting.")
        self.assertEqual(self.d._followup_until, until)

    def test_keep_listening_until_thats_all(self) -> None:
        self.say("Ghosthand, keep listening")
        self.assertGreater(self.d._followup_until - time.monotonic(), voice.FOLLOWUP_S + 60)
        self.say("scroll down")
        self.assertGreater(self.d._followup_until - time.monotonic(), voice.FOLLOWUP_S + 60)
        self.say("That's all.")
        self.say("scroll up")
        self.assertEqual(self.done, ["scroll down"])

    def test_dismiss_is_still_a_normal_command(self) -> None:
        self.say("Ghosthand, dismiss the notification")
        self.assertEqual(self.done, ["dismiss the notification"])

    def test_only_an_exact_routine_name_runs_without_the_wake_word(self) -> None:
        self.d.routines.put("morning setup", [{"cmd": "open mail"}])
        self.say("Ghosthand, scroll down")
        self.say("mourning setup")
        self.say("Morning setup.")
        self.assertEqual(self.done, ["scroll down", "Morning setup."])

    def test_looking_at_the_mouse(self) -> None:
        look = {"addressed_modesty": True}
        self.say("scroll down", look)
        self.say("what should I work on today", look)
        self.assertEqual((self.done, self.asked), (["scroll down"], ["what should I work on today"]))

    def quiet(self) -> None:
        self.d._convo_until = min(self.d._convo_until, time.monotonic() - 1)
        self.d._convo_tick()

    LOOK = {"addressed_modesty": True}

    def test_a_look_covers_one_sentence(self) -> None:
        self.say("what should I work on today", self.LOOK)
        for said in ("hand me the salt please", "yes I saw that game", "what is going on"):
            self.say(said)
        self.assertEqual(self.asked, ["what should I work on today"])

    def test_a_word_or_two_while_glancing_is_not_for_modesty(self) -> None:
        for said in ("Great.", "All right.", "Okay then."):
            self.say(said, self.LOOK)
        self.assertEqual((self.done, self.asked), ([], []))

    def test_the_name_gives_time_to_go_on_then_closes(self) -> None:
        self.say("Modesty, what should I work on today")
        self.say("and after that")
        self.quiet()
        self.say("hand me the salt please")
        self.assertEqual(self.asked, ["what should I work on today", "and after that"])

    def test_it_closes_while_modesty_is_still_working(self) -> None:
        def work(prompt: str, *a, **k) -> str:
            self.asked.append(prompt)
            self.quiet()
            self.assertFalse(self.d._convo_active)
            return "ok"

        self.d._talk_to_modesty = work  # type: ignore[method-assign]
        self.say("Modesty, what is our customer number")
        self.assertEqual(len(self.asked), 1)
        self.assertTrue(self.d._convo_active)  # open again, so the reply can be answered
        self.quiet()
        self.assertFalse(self.d._convo_active)

    def test_hanging_up_stays_hung_up(self) -> None:
        self.d._talk_to_modesty = lambda p, *a, **k: self.asked.append(p) or self.d.hangup() or "ok"  # type: ignore[method-assign]
        self.say("Modesty, what is our customer number")
        self.assertEqual(len(self.asked), 1)
        self.assertFalse(self.d._convo_active)

    def test_looking_makes_a_command_work_in_a_conversation(self) -> None:
        self.say("Modesty, what should I work on today")
        self.say("scroll down", self.LOOK)
        self.assertEqual((self.done, self.asked), (["scroll down"], ["what should I work on today"]))

    def test_talk_in_a_conversation_goes_to_modesty(self) -> None:
        self.say("Ghosthand, scroll down")
        self.say("Modesty, how are you")
        self.say("open the door to new ideas")
        self.assertEqual(self.done, ["scroll down"])
        self.assertEqual(self.asked, ["how are you", "open the door to new ideas"])


class TestWebsites(unittest.TestCase):
    def test_known_names_and_spoken_addresses(self) -> None:
        for said, url in {
            "Open up Google.": "https://www.google.com",
            "open the IRS website": "https://www.irs.gov",
            "Go to irs dot gov": "https://irs.gov",
            "Open YouTube in a new tab": "https://www.youtube.com",
            "pull up Google Maps": "https://www.google.com/maps",
            "open example.com": "https://example.com",
        }.items():
            self.assertEqual(voice.website_url(said), url, said)

    def test_everything_else_keeps_its_old_path(self) -> None:
        for said in (
            "Open Thunderbird", "Open Google Chrome", "open Google and search for invoices", "go to the settings page",
            "open the file report dot pdf", "open file:///etc/passwd", "open example.com/login", "click Google", "Google",
        ):
            self.assertIsNone(voice.website_url(said), said)

    def test_it_opens_the_browser_and_not_the_goal_loop(self) -> None:
        daemon = voice.AlwaysOnVoiceDaemon.__new__(voice.AlwaysOnVoiceDaemon)
        opened: list[str] = []
        daemon._open_website = lambda url: opened.append(url) or "website"  # type: ignore[method-assign]
        self.assertEqual(daemon._do_command("Open up Google."), "website")
        self.assertEqual(opened, ["https://www.google.com"])


class TestEyeContact(unittest.TestCase):
    LEFT, MIDDLE = (0.02, 0.35, 0.10, 0.64), (0.44, 0.35, 0.52, 0.64)

    def test_rough_or_unknown_tracking_never_counts(self) -> None:
        from sight.filters import eye_contact_zone

        for ex, ey in ((None, None), (0.0, 0.1), (0.061, 0.1), (0.03, None)):
            self.assertIsNone(eye_contact_zone(self.LEFT, ex, ey), (ex, ey))

    def test_mouse_in_the_middle_never_counts(self) -> None:
        from sight.filters import eye_contact_zone

        self.assertIsNone(eye_contact_zone(self.MIDDLE, 0.02, 0.02))

    def test_reading_the_middle_is_outside_the_zone(self) -> None:
        from sight.filters import eye_contact_zone

        for ey in (0.02, 0.2, 0.9):
            zone = eye_contact_zone(self.LEFT, 0.06, ey)
            assert zone
            self.assertLess(zone[2], 0.25)


class TestCalibration(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.path = Path(tmp.name) / "cal.json"

    def calibrated(self, y_noise: float = 0.0):
        from sight.filters import GazeCalibrator

        cal, rng = GazeCalibrator(path=self.path), random.Random(4)
        for y in (0.08, 0.5, 0.92):
            for x in (0.03, 0.26, 0.5, 0.74, 0.97):
                iy = 0.4 + 0.1 * y + rng.gauss(0, y_noise)
                cal.add_sample([0.7 - 0.4 * x, iy, 0.0, 0.0, 1.6 * (x - 0.5), 0.4 * (y - 0.5), 0.5, 0.5, 0.14], x, y)
        return cal, cal.solve()

    def test_error_is_measured_on_unseen_dots(self) -> None:
        cal, res = self.calibrated(y_noise=0.08)
        self.assertLess(res["err_x"], 0.06)
        self.assertGreater(res["err_y"], res["err_x"])
        self.assertGreater((res["err_x"] ** 2 + res["err_y"] ** 2) ** 0.5, res["rmse_norm"])

    def test_errors_and_dots_survive_a_restart(self) -> None:
        from sight.filters import GazeCalibrator

        cal, res = self.calibrated()
        again = GazeCalibrator(path=self.path)
        again.save()
        again = GazeCalibrator(path=self.path)
        self.assertEqual((again.err_x, again.err_y), (res["err_x"], res["err_y"]))
        self.assertEqual(len(again._samples), 15)

    def test_cancelling_keeps_the_old_calibration(self) -> None:
        cal, _ = self.calibrated()
        cal.start_over()
        self.assertTrue(cal.calibrated)
        self.assertTrue(self.path.exists())
        self.assertFalse(cal.solve()["ok"])


class TestCalibrationSource(unittest.TestCase):
    def test_clicks_do_not_teach_from_a_frozen_pointer(self) -> None:
        src = (Path(__file__).parent / "ghosthand_sight.py").read_text(encoding="utf-8")
        self.assertIn("click_xy is None and not self.pointer_unknown", src)


if __name__ == "__main__":
    unittest.main()
