#!/usr/bin/env python3
"""Offline tests: a stop ends typing at once, and keys only go to the window they are meant for.

The keyboard, mouse and window list are fakes: nothing here moves the real mouse or types on the desktop.
"""
from __future__ import annotations

import http.client
import json
import socket
import threading
import time
import unittest

import ghosthand_daemon as daemon
import ghosthand_desktop as desktop

MAIL, CHAT = 1, 2
TEXT = "Hi there,\nThanks for the note. " + "word " * 200 + "\nThanks,\n"


class FakeWindows:
    """The shell's window list: a mail window and Modesty's own chat window."""

    def __init__(self) -> None:
        self.front = MAIL
        self.activated: list[int] = []

    def __call__(self, method: str, *args: str) -> str:
        if method == "Activate":
            self.front = int(args[0])
            self.activated.append(self.front)
            return "(true,)"
        base = {"visible": True, "minimized": False, "y": 0, "w": 500, "h": 500}
        rows = [
            {**base, "id": MAIL, "pid": 11, "x": 0, "title": "Write: Hello - Thunderbird"},
            {**base, "id": CHAT, "pid": 12, "x": 500, "title": "Modesty"},
        ]
        return repr((json.dumps([{**r, "stacking": i, "focused": r["id"] == self.front} for i, r in enumerate(rows)]),))


class FakeKeyboard(desktop.UinputKeyboard):
    """Types into a list, with the window that was in front at that moment."""

    def __init__(self, windows: FakeWindows) -> None:
        super().__init__()
        self.windows = windows
        self.typed: list[tuple[int, int]] = []
        self.on_key = lambda n: None

    def _ensure_open(self) -> int:
        return 1

    def _emit(self, fd: int, ev_type: int, code: int, value: int) -> None:  # type: ignore[override]
        if ev_type == self._EV_KEY and value == 1:
            self.typed.append((self.windows.front, code))
            self.on_key(len(self.typed))


class FakePointer:
    error = None

    def __init__(self) -> None:
        self.clicks = 0
        self.held = False

    def _ensure_open(self) -> int:
        return 1

    def move(self, nx: float, ny: float, deadzone: float = 0.0) -> bool:
        return True

    def click(self, button: str = "left", count: int = 1) -> bool:
        self.clicks += 1
        return True

    def set_left_button(self, down: bool) -> bool:
        self.held = down
        return True

    def scroll_hires(self, v: int, h: int = 0) -> bool:
        return True


def make_daemon() -> daemon.UnifiedGhosthand:
    rt = object.__new__(daemon.UnifiedGhosthand)
    rt.width, rt.height = 1000, 500
    rt.shell = FakeWindows()
    rt.gnome_windows = desktop.GnomeWindows({}, call=rt.shell)
    inp = desktop.UinputDesktopInput(lambda: (1000, 500), rt.gnome_windows)
    inp.pointer = inp.wheel = FakePointer()  # type: ignore[assignment]
    inp.keyboard = FakeKeyboard(rt.shell)
    inp._ready = True
    rt.desktop_input = inp
    rt.keys = inp.keyboard
    rt.desktop_win_index = type("X", (), {"list_windows": lambda self: []})()
    rt.atspi = type("A", (), {"available": False, "window_active": lambda self, pid: True})()
    rt.state_store = type("S", (), {"mint": lambda self, **k: "ghs_test"})()
    rt.idempotency = daemon.BoundedIdempotencyStore()
    return rt


def agent_do(rt: daemon.UnifiedGhosthand, **args: object) -> dict:
    with rt.action_scope(must_name_window=True):
        res = rt.mcp_call_tool("cua_do", {"workspace": "desktop", "verify": False, **args})
    return json.loads(res["content"][0]["text"])


class TestStop(unittest.TestCase):
    def test_stop_ends_typing_at_the_next_character(self) -> None:
        rt = make_daemon()
        rt.keys.on_key = lambda n: rt.request_stop() if n == 20 else None
        out = agent_do(rt, action="type", text=TEXT, window_title="Thunderbird")
        self.assertFalse(out["ok"])
        self.assertTrue(out["stopped"])
        self.assertIn("user stopped", out["results"][0]["error"])
        self.assertLessEqual(len(rt.keys.typed), 21)

    def test_stop_skips_the_steps_that_are_left(self) -> None:
        rt = make_daemon()
        rt.keys.on_key = lambda n: rt.request_stop()
        out = agent_do(rt, window_title="Thunderbird", steps=[
            {"action": "type", "text": "abc"}, {"action": "hotkey", "keys": ["ctrl", "Return"]}])
        self.assertEqual(out["steps_executed"], 1)

    def test_an_earlier_stop_does_not_end_a_new_action(self) -> None:
        rt = make_daemon()
        rt.request_stop()
        self.assertTrue(agent_do(rt, action="type", text="hello", window_title="Thunderbird")["ok"])
        self.assertEqual(len(rt.keys.typed), 5)

    def test_every_stop_path_counts(self) -> None:
        rt = make_daemon()
        rt.coach_highlight = lambda **k: {}
        rt._pointer_lock = threading.Lock()
        rt.snap_pointer_to_control = lambda *a, **k: None
        for stop in (rt.request_stop, rt.trigger_takeover, lambda: rt.update_pointer({"gesture": "open_palm_stop"})):
            with rt.action_scope() as scope:
                scope.check()
                stop()
                self.assertRaises(daemon.InputStopped, scope.check)

    def test_a_stopped_drag_or_hold_lets_go_of_the_button(self) -> None:
        for step in ({"action": "drag", "x1": 0, "y1": 0, "x2": 400, "y2": 400},
                     {"action": "hold", "x": 10, "y": 10, "ms": 5000}):
            rt = make_daemon()
            threading.Timer(0.08, rt.request_stop).start()
            t0 = time.monotonic()
            self.assertTrue(agent_do(rt, **step)["stopped"], step)
            self.assertLess(time.monotonic() - t0, 1.0)
            self.assertFalse(rt.desktop_input.pointer.held, step)

    def test_a_pause_between_steps_can_be_stopped(self) -> None:
        rt = make_daemon()
        threading.Timer(0.05, rt.request_stop).start()
        t0 = time.monotonic()
        self.assertTrue(agent_do(rt, action="sleep", ms=5000)["stopped"])
        self.assertLess(time.monotonic() - t0, 1.0)


class TestRightWindow(unittest.TestCase):
    def test_an_agent_must_say_which_window(self) -> None:
        for step in ({"action": "type", "text": "Hi"}, {"action": "key", "key": "Return"},
                     {"action": "hotkey", "keys": ["ctrl", "Return"]}):
            rt = make_daemon()
            rt.shell.front = CHAT
            out = agent_do(rt, **step)
            self.assertFalse(out["ok"], step)
            self.assertIn("window_title", out["results"][0]["error"])
            self.assertEqual(rt.keys.typed, [])

    def test_the_named_window_is_brought_back_after_an_approval(self) -> None:
        rt = make_daemon()
        rt.shell.front = CHAT  # clicking Approve left the chat in front
        self.assertTrue(agent_do(rt, action="type", text=TEXT, window_title="Thunderbird")["ok"])
        self.assertEqual({w for w, _ in rt.keys.typed}, {MAIL})

    def test_typing_ends_when_another_window_comes_forward(self) -> None:
        rt = make_daemon()

        def switch(n: int) -> None:
            if n == 40:
                rt.shell.front = CHAT

        rt.keys.on_key = switch
        out = agent_do(rt, action="type", text=TEXT, window_title="Thunderbird")
        self.assertTrue(out["stopped"])
        stray = [code for win, code in rt.keys.typed if win == CHAT]
        self.assertLess(len(stray), 40)
        self.assertNotIn(28, stray)  # never Enter: that is what sent the text as chat messages

    def test_enter_is_never_sent_to_the_wrong_window(self) -> None:
        rt = make_daemon()

        def switch(n: int) -> None:
            if n == 3:
                rt.shell.front = CHAT

        rt.keys.on_key = switch
        agent_do(rt, action="type", text="abc\n", window_title="Thunderbird")
        self.assertEqual(len(rt.keys.typed), 3)

    def test_a_window_that_will_not_come_forward_gets_nothing(self) -> None:
        rt = make_daemon()
        rt.shell.front = CHAT
        rt.desktop_input.focus_window = lambda wid: 0.0
        self.assertFalse(agent_do(rt, action="type", text="Hi", window_title="Thunderbird")["ok"])
        self.assertEqual(rt.keys.typed, [])

    def test_a_focus_step_names_the_window_for_the_steps_after_it(self) -> None:
        rt = make_daemon()
        rt.shell.front = CHAT
        out = agent_do(rt, steps=[{"action": "focus", "window_title": "Thunderbird"}, {"action": "type", "text": "Hi"}])
        self.assertTrue(out["ok"], out)
        self.assertEqual({w for w, _ in rt.keys.typed}, {MAIL})

    def test_voice_still_types_into_the_window_in_front(self) -> None:
        rt = make_daemon()
        rt.shell.front = CHAT
        with rt.action_scope():
            rt._exec_single_step({"action": "type", "text": "hello"}, workspace="desktop", default_title=None, default_pid=None)
        self.assertEqual({w for w, _ in rt.keys.typed}, {CHAT})


class TestClicks(unittest.TestCase):
    def test_an_unnamed_click_never_lands_in_modesty(self) -> None:
        rt = make_daemon()
        rt.shell.front = CHAT
        for step in ({"action": "click", "x": 700, "y": 100}, {"action": "click", "target_text": "Send"}):
            out = agent_do(rt, **step)
            self.assertFalse(out["ok"], step)
            self.assertIn("Modesty's own window", out["results"][0]["error"])
        self.assertTrue(agent_do(rt, action="click", x=100, y=100)["ok"])
        self.assertEqual(rt.desktop_input.pointer.clicks, 1)

    def test_every_modesty_window_is_known(self) -> None:
        for title in ("Modesty", "Modesty Requests", "Modesty M-01 Widget", "Modesty - Google Chrome"):
            self.assertTrue(daemon._is_modesty_window({"title": title, "app_name": ""}), title)
        self.assertFalse(daemon._is_modesty_window({"title": "Re: Modesty - Thunderbird", "app_name": "thunderbird"}))

    def test_a_named_window_comes_forward_before_the_click(self) -> None:
        rt = make_daemon()
        rt.shell.front = CHAT
        self.assertTrue(agent_do(rt, action="click", x=100, y=100, window_title="Thunderbird")["ok"])
        self.assertEqual(rt.shell.activated, [MAIL])

    def test_modesty_can_be_named_on_purpose(self) -> None:
        rt = make_daemon()
        self.assertTrue(agent_do(rt, action="click", x=700, y=100, window_title="Modesty")["ok"])


class TestOverHttp(unittest.TestCase):
    def setUp(self) -> None:
        self.rt = make_daemon()
        handler = daemon.make_handler(self.rt, require_auth=False)
        self.server = daemon._ThreadingHTTPServer(("127.0.0.1", 0), handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        self.port = self.server.server_address[1]

    def _start_typing(self) -> socket.socket:
        body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "cua_do", "arguments": {
            "workspace": "desktop", "action": "type", "text": TEXT * 5, "window_title": "Thunderbird", "verify": False}}})
        sock = socket.create_connection(("127.0.0.1", self.port))
        self.addCleanup(sock.close)
        head = f"POST /mcp HTTP/1.1\r\nHost: x\r\nContent-Length: {len(body)}\r\n\r\n"
        sock.sendall((head + body).encode())
        deadline = time.monotonic() + 5
        while len(self.rt.keys.typed) < 10 and time.monotonic() < deadline:
            time.sleep(0.005)
        self.assertGreaterEqual(len(self.rt.keys.typed), 10)
        return sock

    def _assert_typing_ends(self) -> None:
        time.sleep(0.1)
        seen = len(self.rt.keys.typed)
        time.sleep(0.2)
        self.assertEqual(len(self.rt.keys.typed), seen)
        self.assertLess(seen, len(TEXT))

    def test_typing_ends_when_the_caller_hangs_up(self) -> None:
        self._start_typing().close()
        self._assert_typing_ends()

    def test_cancel_reaches_typing_under_way(self) -> None:
        sock = self._start_typing()
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=2)
        self.addCleanup(conn.close)
        conn.request("POST", "/cancel", "{}")
        self.assertTrue(json.loads(conn.getresponse().read())["cancelled"])
        self._assert_typing_ends()
        self.assertIn(b"user stopped", sock.recv(65536))

    def test_a_caller_that_waits_gets_all_of_it_typed(self) -> None:
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=20)
        self.addCleanup(conn.close)
        conn.request("POST", "/mcp", json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
            "name": "cua_do", "arguments": {"workspace": "desktop", "action": "type", "text": "hello you", "pid": 11,
                                             "verify": False}}}))
        self.assertIn('\\"ok\\": true', conn.getresponse().read().decode())
        self.assertEqual(len(self.rt.keys.typed), 9)


if __name__ == "__main__":
    unittest.main()
