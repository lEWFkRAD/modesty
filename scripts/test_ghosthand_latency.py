#!/usr/bin/env python3
"""Tests for Ghosthand's exactly-once delivery, multi-step goals, and streamed speech."""
from __future__ import annotations

import base64
import io
import json
import os
import sys
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import numpy as np
from PIL import Image

SCRIPTS_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPTS_DIR not in sys.path:
    sys.path.insert(0, SCRIPTS_DIR)

import ghosthand_common as common
import ghosthand_decider as decider
import ghosthand_stream as stream
import ghosthand_voice as voice


class _Server:
    """Small HTTP server; `reply(path, body)` returns (status, headers, chunks)."""

    def __init__(self, reply) -> None:
        self.hits: list[tuple[str, bytes]] = []
        outer = self

        class H(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *a) -> None:
                return

            def _go(self) -> None:
                body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
                outer.hits.append((self.path, body))
                status, headers, chunks = reply(self.path, body)
                try:
                    self.send_response(status)
                    for k, v in headers.items():
                        self.send_header(k, v)
                    self.send_header("Transfer-Encoding", "chunked")
                    self.end_headers()
                    for c in chunks:
                        self.wfile.write(b"%x\r\n%s\r\n" % (len(c), c))
                        self.wfile.flush()
                    self.wfile.write(b"0\r\n\r\n")
                except OSError:
                    self.close_connection = True

            do_GET = do_POST = _go

        self.srv = ThreadingHTTPServer(("127.0.0.1", 0), H)
        self.srv.daemon_threads = True
        self.url = f"http://127.0.0.1:{self.srv.server_port}"
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()

    def close(self) -> None:
        self.srv.shutdown()
        self.srv.server_close()


class TestExactlyOnce(unittest.TestCase):
    def tearDown(self) -> None:
        common.HTTP_POOL.close_all()

    def test_timed_out_post_is_not_resent(self) -> None:
        def slow(path, body):
            time.sleep(0.4)
            return 200, {}, [b"{}"]

        s = _Server(slow)
        self.addCleanup(s.close)
        self.assertIsNone(common.http_post_json(f"{s.url}/act_intent", {"goal": "click Buy"}, timeout=0.1))
        time.sleep(0.7)
        self.assertEqual(len(s.hits), 1)

    def test_error_reply_is_not_resent(self) -> None:
        s = _Server(lambda p, b: (500, {}, [b"{}"]))
        self.addCleanup(s.close)
        self.assertIsNone(common.http_post_json(f"{s.url}/do", {}))
        self.assertEqual(len(s.hits), 1)

    def test_stop_does_not_wait_for_a_running_action(self) -> None:
        def reply(path, body):
            if path == "/act_intent":
                time.sleep(0.8)
            return 200, {}, [b'{"ok": true}']

        s = _Server(reply)
        self.addCleanup(s.close)
        t = threading.Thread(target=common.http_post_json, args=(f"{s.url}/act_intent", {}))
        t.start()
        time.sleep(0.1)
        t0 = time.perf_counter()
        self.assertEqual(common.http_post_json(f"{s.url}/cancel", {}), {"ok": True})
        self.assertLess(time.perf_counter() - t0, 0.3)
        t.join()


class TestDecider(unittest.TestCase):
    OPTIONS = [
        {"label": "A", "action": {"type": "click", "target": "Preview"}},
        {"label": "B", "action": {"type": "click", "target": "Delete Account"}},
        {"label": "Z", "action": {"type": "wait", "target": "re-observe"}},
    ]

    def _score(self, letter: str, goal: str) -> dict:
        reply = {"choices": [{"message": {"content": letter}}]}
        s = _Server(lambda p, b: (200, {}, [json.dumps(reply).encode()]))
        self.addCleanup(s.close)
        return decider.score_options(goal, self.OPTIONS, engine_url=f"{s.url}/v1/chat/completions")

    def test_letter_is_used_when_engine_has_no_logprobs(self) -> None:
        res = self._score("A", "show me what it looks like")
        self.assertEqual((res["chosen"], res["source"]), ("A", "greedy_letter"))

    def test_risky_pick_still_asks(self) -> None:
        self.assertIsNone(self._score("B", "get rid of my profile")["chosen"])

    def test_letter_does_not_clear_a_stricter_gate(self) -> None:
        reply = {"choices": [{"message": {"content": "A"}}]}
        s = _Server(lambda p, b: (200, {}, [json.dumps(reply).encode()]))
        self.addCleanup(s.close)
        res = decider.score_options("show it", self.OPTIONS, engine_url=s.url, act_min_confidence=0.9)
        self.assertIsNone(res["chosen"])

    def test_compound_goals(self) -> None:
        for g in ("type hello, then click Save", "click Save and close the window", "type hello and press enter"):
            self.assertTrue(decider.is_compound_goal(g), g)
        for g in ("type salt and pepper", 'type "a then b"', "click Terms and Conditions", "scroll down"):
            self.assertFalse(decider.is_compound_goal(g), g)


def _jpeg(box: tuple[int, int, int, int] | None = None) -> str:
    a = np.full((720, 1280, 3), 40, np.uint8)
    if box:
        a[box[1]:box[3], box[0]:box[2]] = 230
    b = io.BytesIO()
    Image.fromarray(a).save(b, "JPEG", quality=72)
    return base64.b64encode(b.getvalue()).decode()


class TestScreenPrewarm(unittest.TestCase):
    def test_goal_text_comes_after_everything_reusable(self) -> None:
        snap = {"image_b64": _jpeg(), "send_w": 1280, "send_h": 720, "pointer": {"fresh": True, "x": 5, "y": 6}}
        a, b = stream._first_turn(snap, "Goal: one"), stream._first_turn(snap, "Goal: two")
        self.assertEqual(a[0], b[0])
        self.assertEqual(a[1]["content"][:2], b[1]["content"][:2])
        self.assertNotIn("gaze", a[1]["content"][0]["text"])

    def test_same_picture(self) -> None:
        self.assertTrue(stream._same_picture(_jpeg(), _jpeg((600, 300, 602, 316))))  # caret
        self.assertFalse(stream._same_picture(_jpeg(), _jpeg((600, 300, 700, 340))))  # new button

    def test_changed_screen_is_never_served_stale(self) -> None:
        loop = stream.ReflexLoop("http://127.0.0.1:1", "http://127.0.0.1:1", "m")
        old = {"image_b64": _jpeg(), "salient_controls": [{"label": "OK"}]}
        loop._prewarmed = (time.monotonic(), "ghost", old)
        fresh = {**old, "salient_controls": [{"label": "Delete"}]}
        self.assertIs(loop._reuse_prewarmed("ghost", fresh), fresh)


class TestRepeatGuard(unittest.TestCase):
    def _run(self, goal: str, replies: list[str]) -> list[str]:
        done: list[str] = []

        def daemon(path, body):
            if path.startswith("/do"):
                d = json.loads(body)
                done.append(str(d.get("target_text") or d.get("text") or d.get("key")))
                return 200, {}, [b'{"ok": true}']
            snap = {"ok": True, "changed": True, "image_b64": _jpeg(), "send_w": 1280, "send_h": 720}
            return 200, {}, [json.dumps(snap).encode()]

        def model(path, body):
            text = replies.pop(0) if replies else "done"
            return 200, {}, [b"data: " + json.dumps({"choices": [{"delta": {"content": text}}]}).encode() + b"\n\n", b"data: [DONE]\n\n"]

        d, m = _Server(daemon), _Server(model)
        self.addCleanup(d.close)
        self.addCleanup(m.close)
        loop = stream.ReflexLoop(d.url, m.url, "m", fast_bypass=False)
        loop.macros = type("M", (), {"lookup": lambda *a: None, "record": lambda *a: True})()
        self.metrics = loop.run_goal(goal)
        return done

    def test_model_that_forgets_done_does_not_send_twice(self) -> None:
        got = self._run("hit send", ["click_target Send", "click_target Send button", "click_target Send"])
        self.assertEqual(got, ["Send"])
        self.assertTrue(self.metrics["done"])

    def test_requested_repeats_still_run(self) -> None:
        got = self._run("click next until the last page", ["click_target Next", "click_target Next", "done"])
        self.assertEqual(got, ["Next", "Next"])

    def test_new_steps_after_a_repeat_still_run(self) -> None:
        got = self._run("open the menu and pick print", ["click_target Menu", "click_target Menu\nclick_target Print\ndone"])
        self.assertEqual(got, ["Menu", "Print"])


class _FakeStream:
    def __init__(self, sink: list, **kw) -> None:
        self.sink = sink

    def start(self) -> None: ...
    def stop(self) -> None: ...
    def abort(self) -> None: ...
    def close(self) -> None: ...

    def write(self, data) -> None:
        self.sink.append(np.asarray(data).size)


class TestVoice(unittest.TestCase):
    def _daemon(self, **kw) -> voice.AlwaysOnVoiceDaemon:
        d = voice.AlwaysOnVoiceDaemon(sight_url="http://127.0.0.1:1", **kw)
        d.earcons_enabled = False
        return d

    def test_input_that_did_not_happen_is_reported(self) -> None:
        self.assertIn("FAILED", self._daemon()._dispatch_command("click"))

    def test_pause_depends_on_what_was_said(self) -> None:
        cases = {
            "Ghosthand.": voice.PAUSE_WAKE_MS,
            "Modesty,": voice.PAUSE_WAKE_MS,
            "Ghosthand, scroll down.": voice.PAUSE_INSTANT_MS,
            "Ghosthand, open the.": voice.PAUSE_UNFINISHED_MS,
            "Ghosthand, click.": voice.PAUSE_UNFINISHED_MS,
            "Ghosthand, click refresh.": voice.PAUSE_COMPLETE_MS,
            "Modesty, why is the": voice.PAUSE_UNFINISHED_MS,
        }
        for text, want in cases.items():
            self.assertEqual(voice.pause_needed_ms(text), want, text)

    def test_command_after_a_bare_wake_word(self) -> None:
        d, heard, texts = self._daemon(), [], ["Ghosthand.", "click refresh", "click archive"]
        orig, voice._stt_pcm = voice._stt_pcm, lambda *a, **k: (texts.pop(0), 1.0)
        self.addCleanup(setattr, voice, "_stt_pcm", orig)
        d._dispatch_command = lambda cmd, work_target=None: heard.append(cmd) or "ok"  # type: ignore[method-assign]
        for _ in range(3):
            d._handle_utterance(b"")
        self.assertEqual(heard, ["click refresh"])  # armed for one command, not for the room
        self.assertEqual(d.last_action, "ignored:no_wake_word")

    def test_recited_stt_hint_is_not_a_command(self) -> None:
        self.assertEqual(voice.drop_stt_hint_echo("Ghosthand, Modesty, Barbatos,"), "Ghosthand,")
        self.assertEqual(voice.drop_stt_hint_echo("Ghosthand, Modesty,"), "Ghosthand,")
        self.assertEqual(voice.drop_stt_hint_echo("Ghosthand, Modesty, Barbatos, Alacritty, click that,"), "Ghosthand,")
        for text in ("Ghosthand, open Firefox.", "Modesty, is Barbatos up?", "Ghosthand."):
            self.assertEqual(voice.drop_stt_hint_echo(text), text)

    def test_continued_command(self) -> None:
        for first, whole, want in (
            ("open settings.", "Ghosthand, open settings, and then hit refresh.", "hit refresh."),
            ("open the setting.", "Ghosthand, open the settings and then hit refresh.", "hit refresh."),
            ("open settings.", "Open settings and hit refresh.", "hit refresh."),
            ("open settings.", "Ghosthand, open settings. Hit refresh.", None),
            ("open settings.", "Ghosthand, open settings and", None),
            ("copy that.", "Ghosthand, open settings and hit refresh.", None),
        ):
            self.assertEqual(voice.continued_command(first, whole), want, whole)

    def test_wake_word_heard_as_modest(self) -> None:
        self.assertEqual(voice.strip_modesty_wake_word("Modest."), "")
        self.assertEqual(voice.strip_modesty_wake_word("Modest, why is that?"), "why is that?")
        self.assertIsNone(voice.strip_modesty_wake_word("Modest prices this year"))
        self.assertEqual(voice.pause_needed_ms("Modest."), voice.PAUSE_WAKE_MS)

    def test_second_half_of_a_command_after_a_pause(self) -> None:
        d, heard = self._daemon(), []
        texts = ["Ghosthand, open the settings.", "Don't hit refresh.", "Ghosthand, open the settings, and then hit refresh.",
                 "Ghosthand, copy that.", "I told them so", "Ghosthand, copy that. I told them so"]
        orig, voice._stt_pcm = voice._stt_pcm, lambda *a, **k: (texts.pop(0), 1.0)
        self.addCleanup(setattr, voice, "_stt_pcm", orig)
        d._dispatch_command = lambda cmd, work_target=None: heard.append(cmd) or "ok"  # type: ignore[method-assign]
        for joined in (None, b"both", None, b"both"):
            d._handle_utterance(b"", joined=joined)
        self.assertEqual(heard, ["open the settings.", "hit refresh.", "copy that."])
        self.assertEqual(texts, [])

    def test_unstarted_daemon_cannot_reach_real_input(self) -> None:
        d = self._daemon()
        d.desktop_input._local = lambda: self.fail("opened a real input device")  # type: ignore[method-assign]
        self.assertFalse(d.desktop_input.send("key", {"key": "c", "ctrl": True}))

    def test_speech_streams_and_survives_split_samples(self) -> None:
        pcm = np.arange(3000, dtype="<i2").tobytes()
        s = _Server(lambda p, b: (200, {"X-Sample-Rate": "24000"}, [pcm[:1001], pcm[1001:]]))
        self.addCleanup(s.close)
        d = self._daemon(tts_url=f"{s.url}/tts")
        got = list(d._synth_stream("hello"))
        self.assertEqual(s.hits[0][0], "/tts/stream")
        self.assertEqual(b"".join(x for _, x in got), pcm)

    def test_old_speech_server_still_works(self) -> None:
        import wave

        b = io.BytesIO()
        with wave.open(b, "wb") as w:
            w.setparams((1, 2, 24000, 0, "NONE", ""))
            w.writeframes(b"\1\0" * 500)
        s = _Server(lambda p, _: (404, {}, [b"x"]) if p.endswith("/stream") else (200, {}, [b.getvalue()]))
        self.addCleanup(s.close)
        d = self._daemon(tts_url=f"{s.url}/tts")
        for _ in range(2):
            self.assertEqual(list(d._synth_stream("hi")), [(24000, b"\1\0" * 500)])
        self.assertEqual([p for p, _ in s.hits], ["/tts/stream", "/tts", "/tts"])

    def test_stop_cuts_playback(self) -> None:
        d, sink = self._daemon(), []
        orig, voice.sd = voice.sd, type("SD", (), {"OutputStream": staticmethod(lambda **k: _FakeStream(sink, **k))})
        self.addCleanup(setattr, voice, "sd", orig)

        def pieces():
            yield 24000, b"\0\0" * 960
            d._tts_abort.set()
            yield 24000, b"\0\0" * 96000

        d._play_pcm(pieces())
        self.assertEqual(sum(sink), 960)


if __name__ == "__main__":
    unittest.main()
