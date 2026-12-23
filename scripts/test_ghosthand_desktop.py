#!/usr/bin/env python3
"""Offline tests for the Wayland desktop driver. Devices are fakes: nothing here moves the real mouse."""
from __future__ import annotations

import json
import unittest

import ghosthand_desktop as desktop
import ghosthand_stream as stream


class FakePointer:
    error = None

    def __init__(self) -> None:
        self.log: list = []

    def _ensure_open(self) -> int:
        return 1

    def move(self, nx: float, ny: float, deadzone: float = 0.008) -> bool:
        self.log.append(("move", round(nx * 1000), round(ny * 500)))
        return True

    def click(self, button: str = "left", count: int = 1) -> bool:
        self.log.append(("click", button, count))
        return True


def _rects(*rows: dict) -> str:
    base = {"visible": True, "minimized": False, "focused": False, "w": 400, "h": 300, "x": 0, "y": 0, "title": ""}
    return repr((json.dumps([{**base, "stacking": i, **r} for i, r in enumerate(rows)]),))


class TestWindows(unittest.TestCase):
    def test_focused_window_is_on_top_and_hidden_ones_are_left_out(self) -> None:
        calls: list[str] = []

        def call(method: str, *args: str) -> str:
            calls.append(method)
            return _rects({"id": 1, "pid": 11, "focused": True}, {"id": 2, "pid": 12}, {"id": 3, "pid": 13, "visible": False})

        g = desktop.GnomeWindows({}, call=call)
        rows = g.list_windows({11: "Editor"})
        self.assertEqual([r["window_id"] for r in rows], [1, 2])
        self.assertEqual(max(rows, key=lambda r: r["z_index"])["app_name"], "Editor")
        g.list_windows()
        self.assertEqual(calls, ["GetRects"])

    def test_one_malformed_window_does_not_hide_the_rest(self) -> None:
        good = _rects({"id": 1, "pid": 11, "focused": True})
        import ast
        import json

        rows = json.loads(ast.literal_eval(good)[0])
        both = repr((json.dumps([{"id": 2, "visible": True}, *rows]),))
        got = desktop.GnomeWindows({}, call=lambda *a: both).list_windows()
        self.assertEqual([w["window_id"] for w in got or []], [1])

    def test_missing_extension_falls_back(self) -> None:
        def call(method: str, *args: str) -> str:
            raise OSError("no gdbus")

        self.assertIsNone(desktop.GnomeWindows({}, call=call).list_windows())


class TestInput(unittest.TestCase):
    def _input(self) -> desktop.UinputDesktopInput:
        d = desktop.UinputDesktopInput(lambda: (1000, 500), desktop.GnomeWindows({}, call=lambda *a: "(false,)"))
        d._ready = True
        d.pointer = FakePointer()
        return d

    def test_click_always_arrives_from_the_next_pixel(self) -> None:
        d = self._input()
        d.click(300, 200)
        self.assertEqual([e[0] for e in d.pointer.log], ["move", "move", "click"])
        self.assertNotEqual(d.pointer.log[0], d.pointer.log[1])

    def test_unsupported_text_types_nothing(self) -> None:
        d = self._input()
        d.keyboard.type_text = lambda text: self.fail("typed")  # type: ignore[method-assign]
        with self.assertRaises(RuntimeError):
            d.type_text("naïve")

    def test_key_names(self) -> None:
        d = self._input()
        self.assertEqual(d._code("Return"), (28, False))
        self.assertEqual(d._code("Super"), (125, False))
        self.assertEqual(d._code("S"), (31, True))
        with self.assertRaises(RuntimeError):
            d._code("nonsense")

    def test_window_that_does_not_come_forward_is_an_error(self) -> None:
        with self.assertRaises(RuntimeError):
            self._input().focus_window(5)


class TestSystemPromptGuard(unittest.TestCase):
    def _daemon(self, active: list):
        import ghosthand_daemon as daemon

        d = object.__new__(daemon.UnifiedGhosthand)
        d.gnome_windows = desktop.GnomeWindows({}, call=lambda *a: _rects({"id": 1, "pid": 11, "focused": True}))
        d.atspi = type("A", (), {"window_active": lambda self, pid: active.pop(0) if len(active) > 1 else active[0]})()
        return daemon, d

    def test_blocked_only_when_the_focused_window_says_it_is_not_active(self) -> None:
        for answers, want in (([False], True), ([True], False), ([None], False), ([False, False, True], False)):
            _, d = self._daemon(list(answers))
            self.assertEqual(d.desktop_input_blocked(), want, answers)

    def test_nothing_is_sent_into_a_prompt(self) -> None:
        daemon, _ = self._daemon([False])
        sent: list = []
        inner = type("I", (), {n: (lambda self, *a, _n=n, **k: sent.append(_n)) for n in (
            "click", "drag", "hold", "scroll", "type_text", "press_key", "hotkey", "move", "focus_window")})()
        guarded = daemon._GuardedInput(inner, lambda: True)
        for name in sorted(daemon._GuardedInput._GUARDED):
            with self.assertRaises(RuntimeError):
                getattr(guarded, name)("x")
        self.assertEqual(sent, [])
        daemon._GuardedInput(inner, lambda: False).type_text("x")
        self.assertEqual(sent, ["type_text"])

    def test_voice_does_not_dictate_into_a_prompt(self) -> None:
        import ghosthand_voice as voice

        d = voice.AlwaysOnVoiceDaemon(sight_url="http://127.0.0.1:1", ghosthand_url="http://127.0.0.1:1")
        d.earcons_enabled = False
        sent, said = [], []
        d.desktop_input.send = lambda *a, **k: sent.append(a) or True  # type: ignore[method-assign]
        d.speak_text = lambda t, voice=None: said.append(t) or {}  # type: ignore[method-assign]
        orig, voice._http_get_json = voice._http_get_json, lambda *a, **k: {"blocked": True}
        self.addCleanup(setattr, voice, "_http_get_json", orig)
        self.assertIn("FAILED", d._do_command("type my secret"))
        self.assertEqual(sent, [])
        self.assertIn("system prompt", said[0])


class TestPointerPosition(unittest.TestCase):
    WIN = {"bounds": {"x": 1600, "y": 200, "w": 800, "h": 600}}

    def _daemon(self, pos: tuple[int, int] | None):
        import ghosthand_daemon as daemon

        d = object.__new__(daemon.UnifiedGhosthand)
        d.desktop_input = type("I", (), {"cursor_pos": lambda self: pos})()
        return d

    def test_wayland_never_claims_to_know_the_pointer(self) -> None:
        d = desktop.UinputDesktopInput(lambda: (1000, 500), desktop.GnomeWindows({}, call=lambda *a: "(false,)"))
        self.assertIsNone(d.cursor_pos())
        self.assertEqual(self._daemon(None)._cursor_norm(d, 1000, 500), (0.5, 0.5))

    def test_known_pointer_is_still_used(self) -> None:
        d = self._daemon((250, 100))
        self.assertEqual(d._cursor_norm(d.desktop_input, 1000, 400), (0.25, 0.25))
        self.assertEqual(d._attention_point(None, self.WIN, 4096, 1152), (250, 100, True))

    def test_close_up_uses_the_window_when_the_pointer_is_unknown(self) -> None:
        d = self._daemon(None)
        self.assertEqual(d._attention_point({"fresh": False, "x": 5, "y": 5}, self.WIN, 4096, 1152), (2000, 500, False))
        self.assertEqual(d._attention_point({"fresh": True, "x": 5, "y": 6}, self.WIN, 4096, 1152), (5, 6, True))
        self.assertEqual(d._attention_point(None, None, 4096, 1152), (2048, 576, False))

    def test_background_click_does_not_move_the_pointer_to_a_guess(self) -> None:
        import numpy as np

        for pos, want in ((None, ["click"]), ((9, 8), ["click", "move"])):
            d, calls = self._daemon(pos), []
            inp = type("I", (), {
                "delivery": "uinput",
                "cursor_pos": lambda self, _p=pos: _p,
                "click": lambda self, *a, _c=calls, **k: _c.append("click") or 1.0,
                "move": lambda self, *a, _c=calls: _c.append("move") or 1.0,
            })()
            d.desktop_input = inp
            d.gnome_windows = None
            d.atspi = type("A", (), {"available": False})()
            d.resolve_window = lambda *a, **k: None  # type: ignore[method-assign]
            d._grab_bgr = lambda ws: (np.zeros((100, 200, 3), np.uint8), 0.0)  # type: ignore[method-assign]
            d.vision = type("V", (), {"ground": lambda self, *a, **k: {
                "x": 50, "y": 40, "strategy": "s", "model": "m", "model_calls": 1, "dma_ms": 0.0, "inference_ms": 0.0}})()
            res = d._exec_single_step(
                {"action": "click", "instruction": "the icon", "mode": "background"},
                workspace="desktop", default_title=None, default_pid=None,
            )
            self.assertEqual(calls, want, res)


class TestOffset(unittest.TestCase):
    WIN = {"bounds": {"x": 800, "y": 100, "w": 900, "h": 600}, "buffer_xy": (774, 77)}

    def _off(self, x: int, y: int, w: int) -> tuple[int, int] | None:
        return desktop.screen_offset({"x": x, "y": y, "w": w, "h": 600}, self.WIN)

    def test_offsets(self) -> None:
        self.assertEqual(self._off(800, 100, 900), (0, 0))  # already screen positions
        self.assertEqual(self._off(774, 77, 952), (0, 0))  # the same, with the shadow
        self.assertEqual(self._off(0, 0, 900), (800, 100))
        self.assertEqual(self._off(0, 0, 952), (774, 77))
        self.assertIsNone(self._off(0, 0, 500))  # a different window of the same app
        self.assertIsNone(desktop.screen_offset(None, self.WIN))


class TestNotFound(unittest.TestCase):
    def test_parses_and_ends_the_reply(self) -> None:
        self.assertEqual(stream.parse_commands("not_found"), [{"__not_found__": True}])
        self.assertEqual(stream.parse_commands("click_target not_found button")[0].get("action"), "click")


if __name__ == "__main__":
    unittest.main()
