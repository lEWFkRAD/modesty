#!/usr/bin/env python3
"""Unit tests for scripts/dexter_pointer_mcp.py (offline, zero OS/GPU side effects)."""
from __future__ import annotations

import asyncio
import io
import json
import sys
import threading
import unittest
from pathlib import Path
from unittest import mock

import msgpack
from PIL import Image
from websockets.asyncio.server import serve as ws_serve

SCRIPTS_DIR = Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import dexter_pointer_mcp as dpm  # noqa: E402


def _make_jpeg(w: int = 64, h: int = 48) -> bytes:
    im = Image.new("RGB", (w, h), (30, 40, 50))
    buf = io.BytesIO()
    im.save(buf, format="JPEG", quality=75)
    return buf.getvalue()


class FakeDexterServer:
    """Minimal protocol v106 Dexter server over loopback WebSocket for tests."""

    def __init__(self, rows_seq: list[tuple[list[list[float]], str]]) -> None:
        self.rows_seq = list(rows_seq)
        self.received_types: list[str] = []
        self.port: int = 0
        self._loop = asyncio.new_event_loop()
        self._stop = asyncio.Event()
        self._ready = threading.Event()
        self._thread = threading.Thread(target=self._run, daemon=True)

    def start(self) -> str:
        self._thread.start()
        assert self._ready.wait(5.0), "fake server failed to start"
        return f"ws://127.0.0.1:{self.port}/ws"

    def stop(self) -> None:
        self._loop.call_soon_threadsafe(self._stop.set)
        self._thread.join(timeout=5.0)
        if not self._loop.is_closed():
            self._loop.close()

    def _run(self) -> None:
        asyncio.set_event_loop(self._loop)
        self._loop.run_until_complete(self._serve())

    async def _serve(self) -> None:
        async with ws_serve(self._handler, "127.0.0.1", 0, compression=None) as server:
            sock = next(iter(server.sockets))
            self.port = sock.getsockname()[1]
            self._ready.set()
            await self._stop.wait()

    async def _handler(self, ws) -> None:
        idx = 0
        async for raw in ws:
            msg = msgpack.unpackb(raw, raw=False)
            mtype = msg.get("type")
            self.received_types.append(mtype)
            if mtype == "config":
                await ws.send(
                    msgpack.packb(
                        {
                            "type": "server_config",
                            "protocol_version": dpm.PROTOCOL_VERSION,
                            "control_hz": 30,
                            "image_schedule": {
                                "request_stride": 4,
                                "images_per_request": 1,
                                "image_stride": 1,
                                "image_on_every_capture": True,
                            },
                            "play": {
                                "button_threshold": 0.5,
                                "cursor_deadzone": 0.0,
                                "scroll_threshold": 0.5,
                                "scroll_gain": 1.0,
                            },
                            "combine": {"name": "play_steps", "numbers": {}},
                            "model": "dexter-1-0.8b-fake",
                            "allowed_features": [],
                        }
                    )
                )
            elif mtype == "view":
                await ws.send(msgpack.packb({"type": "view_set", "capture": msg["wanted"]}))
            elif mtype == "warmup":
                await ws.send(msgpack.packb({"type": "warmup_done"}))
            elif mtype == "session_begin":
                await ws.send(msgpack.packb({"type": "session_ready", "session_id": msg["session_id"]}))
            elif mtype == "obs":
                await ws.send(
                    msgpack.packb(
                        {"type": "obs_ack", "session_id": msg["session_id"], "frame_id": msg["frame_id"]}
                    )
                )
                if msg.get("request"):
                    rows, status = self.rows_seq[min(idx, len(self.rows_seq) - 1)]
                    idx += 1
                    await ws.send(
                        msgpack.packb(
                            {
                                "type": "actions",
                                "session_id": msg["session_id"],
                                "rows": rows,
                                "first_frame_id": msg["frame_id"] + 1,
                                "read_frame_id": msg["frame_id"],
                                "inference_ms": 12.5,
                                "step_status": status,
                            }
                        )
                    )
            elif mtype == "session_end":
                await ws.send(msgpack.packb({"type": "session_ended", "session_id": msg["session_id"]}))


def _fake_cua(tool: str, _args: dict | None = None, timeout: float = 8.0) -> dict:
    """Stands in for cua-driver, so no test reads or clicks a real desktop."""
    return {
        "get_screen_size": {"width": 1000, "height": 800},
        "list_windows": {"windows": []},
        "get_cursor_position": {"x": 10, "y": 10},
    }.get(tool, {})


class DexterPointerMcpTests(unittest.TestCase):
    def setUp(self) -> None:
        patcher = mock.patch.object(dpm.CuaScreenCapture, "_call_cua", mock.Mock(side_effect=_fake_cua))
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_rect_clamp_and_coord_roundtrip(self) -> None:
        display = dpm.Rect(0, 0, 4096, 1152)
        clamped = dpm.Rect(-50, 100, 5000, 2000).clamp_inside(display)
        self.assertEqual(clamped, dpm.Rect(0, 100, 4096, 1052))

        rect = dpm.Rect(100, 50, 1000, 500)
        pt = dpm.norm_to_screen(0.5, 0.5, rect)
        self.assertEqual(pt, dpm.ScreenPoint(600, 300))
        xn, yn = dpm.screen_to_norm(pt, rect)
        self.assertAlmostEqual(xn, 0.5, places=3)
        self.assertAlmostEqual(yn, 0.5, places=3)

    def test_mouse_policy_click_release_and_scroll(self) -> None:
        policy = dpm.MousePolicy(
            {"button_threshold": 0.5, "cursor_deadzone": 0.0, "scroll_threshold": 0.5, "scroll_gain": 1.0}
        )
        rect = dpm.Rect(0, 0, 1000, 1000)

        pos, l1, r1, s1, rel1 = policy.decide([0.25, 0.75, 0.9, 0.0, 0.0], rect)
        self.assertEqual(pos, dpm.ScreenPoint(250, 750))
        self.assertTrue(l1)
        self.assertFalse(r1)
        self.assertEqual(s1, 0)
        self.assertFalse(rel1)

        _, l2, _, _, rel2 = policy.decide([0.25, 0.75, 0.1, 0.0, -1.2], rect)
        self.assertFalse(l2)
        self.assertTrue(rel2)

    def test_episode_ground_dry_run_against_fake_server(self) -> None:
        rows_seq = [
            (
                [
                    [0.2, 0.3, 0.0, 0.0, 0.0],
                    [0.2, 0.3, 0.9, 0.0, 0.0],
                    [0.2, 0.3, 0.1, 0.0, 0.0],
                ],
                "complete",
            )
        ]
        server = FakeDexterServer(rows_seq)
        url = server.start()
        try:
            client = dpm.DexterClient(url)
            rect = dpm.Rect(100, 200, 1000, 500)
            vmouse = dpm.VirtualMouse(dpm.ScreenPoint(600, 450))
            jpeg = _make_jpeg()
            res = client.run_episode(
                instruction="Click Save",
                display=dpm.Rect(0, 0, 1920, 1080),
                wanted=rect,
                mouse=vmouse,
                jpeg_provider=lambda _r: (jpeg, 5.0),
                end_rule="release",
                timeout_s=5.0,
                max_steps=4,
                static_jpeg=jpeg,
            )
            self.assertEqual(res["outcome"], "released")
            self.assertTrue(res["click_performed"])
            self.assertEqual(res["click_button"], "left")
            self.assertEqual(res["click_x"], 300)
            self.assertEqual(res["click_y"], 350)
            self.assertEqual(res["model_calls"], 1)
            self.assertAlmostEqual(res["timings"]["inference_ms"], 12.5, places=2)
            self.assertIn("warmup", server.received_types)
            self.assertIn("session_end", server.received_types)
            client.close()
        finally:
            server.stop()

    def test_runtime_handle_ground_emits_cua_timings(self) -> None:
        rows_seq = [
            (
                [
                    [0.5, 0.5, 0.9, 0.0, 0.0],
                    [0.5, 0.5, 0.0, 0.0, 0.0],
                ],
                "complete",
            )
        ]
        server = FakeDexterServer(rows_seq)
        url = server.start()
        try:
            with mock.patch.dict("os.environ", {"DEXTER_SERVER_URL": url}):
                rt = dpm.DexterMcpRuntime()
                self.addCleanup(rt.close)
                jpeg = _make_jpeg()
                rt.capture.display_rect = mock.Mock(return_value=dpm.Rect(0, 0, 1000, 800))  # type: ignore[method-assign]
                rt.capture.capture_rect_jpeg = mock.Mock(return_value=(jpeg, 11.2))  # type: ignore[method-assign]
                out = rt.call_tool("cua_pointer_ground", {"instruction": "Click center"})
                payload = json.loads(out["content"][0]["text"])
                self.assertEqual(payload["x"], 500)
                self.assertEqual(payload["y"], 400)
                self.assertEqual(payload["predicted_action"], "left_click")
                timings = out["_meta"]["cua_timings"]
                self.assertAlmostEqual(timings["observation_ms"], 11.2, places=2)
                self.assertAlmostEqual(timings["inference_ms"], 12.5, places=2)
                self.assertEqual(timings["dispatch_ms"], 0.0)
                rt.close()
        finally:
            server.stop()

    def test_parse_instruction_intent(self) -> None:
        self.assertEqual(
            dpm.parse_instruction_intent("Double-click the archive folder"),
            ("double_click", ["archive folder", "archive"]),
        )
        self.assertEqual(
            dpm.parse_instruction_intent("Right-click the tray icon"),
            ("right_click", ["tray icon", "tray"]),
        )
        self.assertEqual(
            dpm.parse_instruction_intent("Drag the slider to 50%")[0], "drag"
        )
        self.assertEqual(
            dpm.parse_instruction_intent("Scroll down the page")[0], "scroll"
        )
        self.assertEqual(
            dpm.parse_instruction_intent("Click the Apply Filter button", "Apply Filter"),
            ("click", ["Apply Filter"]),
        )

    def test_find_best_accessibility_element(self) -> None:
        elements = [
            {"role": "push button", "label": "Apply Filter", "element_token": "s1:0", "enabled": True, "frame": {"x": 100, "y": 200, "w": 200, "h": 48}},
            {"role": "push button", "label": "Reset Values", "element_token": "s1:1", "enabled": True, "frame": {"x": 100, "y": 260, "w": 200, "h": 44}},
            {"role": "label", "label": "Apply Filter", "element_token": "s1:2", "enabled": True},
        ]
        best = dpm.find_best_accessibility_element(elements, ["Apply Filter", "Apply"])
        self.assertIsNotNone(best)
        assert best is not None
        self.assertEqual(best["element_token"], "s1:0")
        self.assertIsNone(dpm.find_best_accessibility_element(elements, ["Canvas Launch"]))

    def test_safety_monitor_pointer_move_and_escape_kill(self) -> None:
        positions = [(100, 100), (140, 100)]
        it = iter([dpm.ScreenPoint(*p) for p in positions])

        def real_pos() -> dpm.ScreenPoint:
            return next(it)

        monitor = dpm.SafetyMonitor(
            real_position_fn=real_pos,
            cursor_control=False,
            baseline=dpm.ScreenPoint(100, 100),
            enabled=True,
        )
        self.assertIsNone(monitor.poll())
        self.assertEqual(monitor.poll(), "user_pointer_moved")

        esc_monitor = dpm.SafetyMonitor(
            real_position_fn=lambda: dpm.ScreenPoint(5, 5),
            cursor_control=False,
            baseline=dpm.ScreenPoint(5, 5),
            enabled=True,
            esc_double_window_s=5.0,
        )
        states = iter([True, False, True])
        esc_monitor._esc_down = lambda: next(states)  # type: ignore[method-assign]
        self.assertIsNone(esc_monitor.poll())
        self.assertIsNone(esc_monitor.poll())
        self.assertEqual(esc_monitor.poll(), "escape_kill_switch")

    def test_handle_act_accessibility_first_background(self) -> None:
        rt = dpm.DexterMcpRuntime()
        self.addCleanup(rt.close)
        win = dpm.WindowInfo(pid=42, window_id=7, title="Test", app_name="test", bounds=dpm.Rect(0, 0, 800, 600))
        state = {
            "elements": [
                {
                    "role": "push button",
                    "label": "Apply Filter",
                    "element_token": "s00000001:0",
                    "enabled": True,
                    "frame": {"x": 100, "y": 200, "w": 200, "h": 50},
                }
            ],
            "truncated": False,
        }
        rt.capture.resolve_window = mock.Mock(return_value=win)  # type: ignore[method-assign]
        rt.capture.get_window_state = mock.Mock(return_value=(state, 15.0))  # type: ignore[method-assign]
        rt.capture.click = mock.Mock(return_value=({"summary": "clicked"}, 5.0))  # type: ignore[method-assign]
        out = rt.call_tool(
            "cua_pointer_act",
            {"instruction": "Click the Apply Filter button", "return_image": False, "verify": False},
        )
        payload = json.loads(out["content"][0]["text"])
        self.assertEqual(payload["strategy"], "accessibility")
        self.assertEqual(payload["delivery"], "background")
        self.assertEqual(payload["outcome"], "completed")
        self.assertEqual(payload["click_x"], 200)
        self.assertEqual(payload["click_y"], 225)
        self.assertEqual(payload["element"]["label"], "Apply Filter")
        self.assertEqual(out["_meta"]["cua_timings"]["inference_ms"], 0.0)
        self.assertEqual(out["_meta"]["cua_timings"]["dispatch_ms"], 5.0)
        rt.capture.click.assert_called_once()

    def test_handle_act_dexter_fallback_background_click(self) -> None:
        rows_seq = [
            (
                [
                    [0.5, 0.5, 0.9, 0.0, 0.0],
                    [0.5, 0.5, 0.0, 0.0, 0.0],
                ],
                "complete",
            )
        ]
        server = FakeDexterServer(rows_seq)
        url = server.start()

        class FakeMouse(dpm.MouseBackend):
            name = "fake"

            def position(self) -> dpm.ScreenPoint:
                return dpm.ScreenPoint(10, 10)

            def apply(self, *_args, **_kwargs) -> None:
                pass

            def release_all(self) -> None:
                pass

        try:
            with mock.patch.dict("os.environ", {"DEXTER_SERVER_URL": url}):
                rt = dpm.DexterMcpRuntime()
                self.addCleanup(rt.close)
                rt._mouse = FakeMouse()
                jpeg = _make_jpeg()
                win = dpm.WindowInfo(pid=42, window_id=7, title="Canvas App", app_name="canvas", bounds=dpm.Rect(0, 0, 1000, 800))
                rt.capture.display_rect = mock.Mock(return_value=dpm.Rect(0, 0, 1000, 800))  # type: ignore[method-assign]
                rt.capture.find_window_rect = mock.Mock(return_value=None)  # type: ignore[method-assign]
                rt.capture.resolve_window = mock.Mock(return_value=None)  # type: ignore[method-assign]
                rt.capture.cursor_position = mock.Mock(return_value=dpm.ScreenPoint(10, 10))  # type: ignore[method-assign]
                rt.capture.capture_rect_jpeg = mock.Mock(return_value=(jpeg, 8.0))  # type: ignore[method-assign]
                rt.capture.window_for_point = mock.Mock(return_value=win)  # type: ignore[method-assign]
                rt.capture.prime_window_context = mock.Mock(return_value=None)  # type: ignore[method-assign]
                rt.capture.click = mock.Mock(return_value=({"summary": "background clicked"}, 6.0))  # type: ignore[method-assign]
                out = rt.call_tool(
                    "cua_pointer_act",
                    {"instruction": "Click the Canvas Launch button", "return_image": False, "verify": False},
                )
                payload = json.loads(out["content"][0]["text"])
                self.assertEqual(payload["strategy"], "dexter_background")
                self.assertEqual(payload["delivery"], "background")
                self.assertEqual(payload["click_x"], 500)
                self.assertEqual(payload["click_y"], 400)
                self.assertFalse(payload["ax_attempt"]["found"])
                self.assertEqual(out["_meta"]["cua_timings"]["inference_ms"], 12.5)
                rt.close()
        finally:
            server.stop()

    def test_episode_aborts_on_user_pointer_move(self) -> None:
        rows_seq = [
            (
                [
                    [0.5, 0.5, 0.9, 0.0, 0.0],
                    [0.5, 0.5, 0.9, 0.0, 0.0],
                    [0.5, 0.5, 0.0, 0.0, 0.0],
                ],
                "complete",
            )
        ]
        server = FakeDexterServer(rows_seq)
        url = server.start()
        try:
            client = dpm.DexterClient(url)
            jpeg = _make_jpeg()
            vmouse = dpm.VirtualMouse(dpm.ScreenPoint(10, 10))
            positions = iter([
                dpm.ScreenPoint(10, 10),
                dpm.ScreenPoint(10, 10),
                dpm.ScreenPoint(60, 10),
                dpm.ScreenPoint(60, 10),
            ])
            monitor = dpm.SafetyMonitor(
                real_position_fn=lambda: next(positions),
                cursor_control=False,
                baseline=dpm.ScreenPoint(10, 10),
                enabled=True,
            )
            res = client.run_episode(
                instruction="Click Save",
                display=dpm.Rect(0, 0, 1000, 800),
                wanted=dpm.Rect(0, 0, 1000, 800),
                mouse=vmouse,
                jpeg_provider=lambda _r: (jpeg, 5.0),
                end_rule="release",
                timeout_s=5.0,
                static_jpeg=jpeg,
                safety_monitor=monitor,
            )
            self.assertEqual(res["outcome"], "aborted_user_input")
            self.assertEqual(res["abort_reason"], "user_pointer_moved")
            client.close()
        finally:
            server.stop()

    def test_visual_diff_images_detects_change(self) -> None:
        a = Image.new("RGB", (320, 180), (20, 30, 40))
        b = Image.new("RGB", (320, 180), (20, 30, 40))
        same = dpm.visual_diff_images(a, b)
        self.assertFalse(same["changed"])
        self.assertEqual(same["changed_pct"], 0.0)

        c = Image.new("RGB", (320, 180), (20, 30, 40))
        for x in range(100, 160):
            for y in range(60, 120):
                c.putpixel((x, y), (240, 240, 240))
        changed = dpm.visual_diff_images(a, c)
        self.assertTrue(changed["changed"])
        self.assertGreater(changed["changed_pct"], 1.0)

    def test_resolve_window_prefers_topmost_modal_dialog(self) -> None:
        cap = dpm.CuaScreenCapture()
        cap._list_windows_raw = mock.Mock(  # type: ignore[method-assign]
            return_value=[
                {
                    "pid": 999,
                    "window_id": 1001,
                    "title": "invoice-1042.pdf",
                    "app_name": "Evince",
                    "bounds": {"x": 0, "y": 0, "width": 4096, "height": 1152},
                    "is_on_screen": True,
                    "z_index": 0,
                },
                {
                    "pid": 999,
                    "window_id": 1002,
                    "title": "Properties",
                    "app_name": "Evince",
                    "bounds": {"x": 1700, "y": 330, "width": 685, "height": 490},
                    "is_on_screen": True,
                    "z_index": 2,
                },
            ]
        )
        win = cap.resolve_window(pid=999)
        self.assertIsNotNone(win)
        assert win is not None
        self.assertEqual(win.window_id, 1002)
        self.assertEqual(win.title, "Properties")

    def test_infer_window_from_instruction_and_unicode_times_label(self) -> None:
        cap = dpm.CuaScreenCapture()
        cap._list_windows_raw = mock.Mock(  # type: ignore[method-assign]
            return_value=[
                {
                    "pid": 100,
                    "window_id": 1,
                    "title": "Hermes",
                    "app_name": "com.nousresearch.hermes",
                    "bounds": {"x": 2201, "y": 37, "width": 955, "height": 1131},
                    "is_on_screen": True,
                    "z_index": 1,
                },
                {
                    "pid": 200,
                    "window_id": 2,
                    "title": "Mines",
                    "app_name": "Gnome-mines",
                    "bounds": {"x": 3087, "y": -14, "width": 1061, "height": 1227},
                    "is_on_screen": True,
                    "z_index": 0,
                },
            ]
        )
        win = cap.infer_window_from_instruction(
            "Click an unrevealed cell in the Minesweeper grid",
            display=dpm.Rect(0, 0, 4096, 1152),
        )
        self.assertIsNotNone(win)
        assert win is not None
        self.assertEqual(win.pid, 200)
        self.assertEqual(win.title, "Mines")

        # Unicode × in "8 × 8\n10 mines" must match ASCII "8 x 8"
        el = {"role": "push button", "label": "8 \u00d7 8\n10 mines", "element_token": "s1:0", "enabled": True}
        self.assertIsNotNone(dpm.find_best_accessibility_element([el], ["8 x 8"]))

    def test_single_char_calculator_and_clause_stripping(self) -> None:
        kind, cands = dpm.parse_instruction_intent("Click the digit 2 button on the calculator")
        self.assertEqual(kind, "click")
        self.assertIn("2", cands)

        calc_els = [
            {"role": "push button", "label": "2", "element_token": "s2:0", "enabled": True},
            {"role": "push button", "label": "+", "element_token": "s2:1", "enabled": True},
            {"role": "push button", "label": "\u2212", "element_token": "s2:2", "enabled": True},
            {"role": "push button", "label": "=", "element_token": "s2:3", "enabled": True},
            {"role": "push button", "label": "2045", "element_token": "s2:4", "enabled": True},
        ]
        m2 = dpm.find_best_accessibility_element(calc_els, cands)
        self.assertIsNotNone(m2)
        assert m2 is not None
        self.assertEqual(m2["element_token"], "s2:0")

        _, plus_cands = dpm.parse_instruction_intent("Click the + button on the calculator")
        mp = dpm.find_best_accessibility_element(calc_els, plus_cands)
        self.assertIsNotNone(mp)
        assert mp is not None
        self.assertEqual(mp["element_token"], "s2:1")

        _, minus_cands = dpm.parse_instruction_intent("Click the - button")
        mm = dpm.find_best_accessibility_element(calc_els, minus_cands)
        self.assertIsNotNone(mm)
        assert mm is not None
        self.assertEqual(mm["element_token"], "s2:2")

    def test_handle_run_steps_batches_actions_and_verifies_visual_diff(self) -> None:
        rt = dpm.DexterMcpRuntime()
        self.addCleanup(rt.close)
        win = dpm.WindowInfo(pid=77, window_id=9, title="Evince", app_name="Evince", bounds=dpm.Rect(0, 0, 1000, 800))
        state = {
            "elements": [
                {
                    "role": "push button",
                    "label": "100%",
                    "element_token": "s00000001:0",
                    "enabled": True,
                    "frame": {"x": 50, "y": 10, "w": 60, "h": 30},
                },
                {
                    "role": "check box",
                    "label": "Night Mode",
                    "element_token": "s00000001:1",
                    "enabled": True,
                    "frame": {"x": 120, "y": 10, "w": 80, "h": 30},
                },
            ],
            "truncated": False,
        }
        before_im = Image.new("RGB", (320, 180), (240, 240, 240))
        after_im = Image.new("RGB", (320, 180), (20, 20, 25))
        rt.capture.display_rect = mock.Mock(return_value=dpm.Rect(0, 0, 1000, 800))  # type: ignore[method-assign]
        rt.capture.resolve_window = mock.Mock(return_value=win)  # type: ignore[method-assign]
        rt.capture.get_window_state = mock.Mock(return_value=(state, 10.0))  # type: ignore[method-assign]
        rt.capture.click = mock.Mock(return_value=({"summary": "clicked"}, 8.0))  # type: ignore[method-assign]
        rt.capture.hotkey = mock.Mock(return_value=({"summary": "hotkey"}, 5.0))  # type: ignore[method-assign]
        rt.capture.capture_rect_image = mock.Mock(side_effect=[(before_im, 15.0), (after_im, 16.0)])  # type: ignore[method-assign]

        out = rt.call_tool(
            "cua_pointer_run_steps",
            {
                "pid": 77,
                "delay_ms": 0,
                "return_image": False,
                "verify_final": True,
                "steps": [
                    {"action": "click", "instruction": "Click the 100% button"},
                    {"action": "click", "instruction": "Click the Night Mode checkbox"},
                    {"action": "hotkey", "keys": ["ctrl", "f"]},
                ],
            },
        )
        payload = json.loads(out["content"][0]["text"])
        self.assertEqual(payload["mode"], "run_steps")
        self.assertEqual(payload["steps_succeeded"], 3)
        self.assertEqual(payload["steps_failed"], 0)
        self.assertTrue(payload["visual_diff"]["changed"])
        self.assertEqual(rt.capture.click.call_count, 2)
        rt.capture.hotkey.assert_called_once()

    def test_ax_state_diff_detects_value_change_and_modal(self) -> None:
        before = dpm.snapshot_ax_state(
            [
                {"role": "text", "label": "display", "value": "2045", "enabled": True},
                {"role": "push button", "label": "Save", "enabled": True},
            ],
            window_title="Calculator",
            same_pid_titles=["Calculator"],
        )
        after = dpm.snapshot_ax_state(
            [
                {"role": "text", "label": "display", "value": "3565", "enabled": True},
                {"role": "push button", "label": "Save", "enabled": True},
                {"role": "push button", "label": "Close", "enabled": True},
            ],
            window_title="Calculator",
            same_pid_titles=["Calculator", "Properties"],
        )
        diff = dpm.diff_ax_state(before, after)
        self.assertTrue(diff["changed"])
        self.assertEqual(diff["modal_opened"], "Properties")
        self.assertIn("push button:Close", diff["added_elements"])
        self.assertEqual(diff["value_changes"][0]["before"], "2045")
        self.assertEqual(diff["value_changes"][0]["after"], "3565")

    def test_handle_act_auto_heals_noop_background_click(self) -> None:
        rt = dpm.DexterMcpRuntime()
        self.addCleanup(rt.close)
        win = dpm.WindowInfo(pid=88, window_id=12, title="App", app_name="app", bounds=dpm.Rect(0, 0, 800, 600))
        state = {
            "elements": [
                {
                    "role": "push button",
                    "label": "Apply",
                    "element_token": "s1:0",
                    "enabled": True,
                    "frame": {"x": 100, "y": 100, "w": 80, "h": 40},
                }
            ],
            "truncated": False,
        }
        same_im = Image.new("RGB", (160, 90), (20, 20, 20))
        changed_im = Image.new("RGB", (160, 90), (220, 220, 220))
        rt.capture.display_rect = mock.Mock(return_value=dpm.Rect(0, 0, 800, 600))  # type: ignore[method-assign]
        rt.capture.resolve_window = mock.Mock(return_value=win)  # type: ignore[method-assign]
        rt.capture.same_pid_window_titles = mock.Mock(return_value=["App"])  # type: ignore[method-assign]
        rt.capture.get_window_state = mock.Mock(return_value=(state, 5.0))  # type: ignore[method-assign]
        rt.capture.bring_to_front = mock.Mock(return_value=({}, 4.0))  # type: ignore[method-assign]
        rt.capture.click = mock.Mock(return_value=({"summary": "ok"}, 6.0))  # type: ignore[method-assign]
        rt.capture.capture_rect_image = mock.Mock(side_effect=[(same_im, 3.0), (same_im, 3.0), (changed_im, 3.0)])  # type: ignore[method-assign]

        out = rt.call_tool(
            "cua_pointer_act",
            {"instruction": "Click Apply", "pid": 88, "return_image": False, "verify": True, "auto_heal": True},
        )
        payload = json.loads(out["content"][0]["text"])
        self.assertTrue(payload.get("healed"))
        self.assertEqual(payload.get("delivery"), "foreground_healed")
        self.assertTrue(payload["visual_diff"]["changed"])
        rt.capture.bring_to_front.assert_called_once()

    def test_math_ncc_cache_kalman_and_optimal_stopping(self) -> None:
        import ghosthand_math as gm
        import numpy as np

        # 1. KalmanPointer2D reduces high-frequency jitter while tracking smooth motion
        kf = gm.KalmanPointer2D(dt=1.0 / 30.0)
        xs = [100 + i * 5 + ((-4) if i % 2 else 4) for i in range(12)]
        ys = [200 + ((-3) if i % 2 else 3) for i in range(12)]
        filtered = [kf.update(x, y) for x, y in zip(xs, ys)]
        self.assertAlmostEqual(filtered[-1][1], 200.0, delta=3.5)
        self.assertGreater(filtered[-1][0], 145.0)

        # 2. NccVisualCache rejects flat background and locates textured button sub-ms
        flat = np.full((300, 300, 3), 40, dtype=np.uint8)
        cache = gm.NccVisualCache(rho_threshold=0.90)
        self.assertFalse(cache.store("flat_btn", flat, 150, 150))

        frame = np.full((300, 300, 3), 24, dtype=np.uint8)
        # Draw textured button around (120, 140)
        for dy in range(-18, 18):
            for dx in range(-18, 18):
                frame[140 + dy, 120 + dx] = ((dx * 7 + dy * 11) % 200 + 30, 140, 210)
        self.assertTrue(cache.store("calc:7", frame, 120, 140))

        # Shift button by (+20, -15) pixels -> NCC must still find exact new center!
        shifted = np.full((300, 300, 3), 24, dtype=np.uint8)
        shifted[140 - 15 - 18 : 140 - 15 + 18, 120 + 20 - 18 : 120 + 20 + 18] = frame[140 - 18 : 140 + 18, 120 - 18 : 120 + 18]
        hit = cache.locate("calc:7", shifted)
        self.assertIsNotNone(hit)
        assert hit is not None
        self.assertAlmostEqual(hit[0], 140, delta=2)
        self.assertAlmostEqual(hit[1], 125, delta=2)
        self.assertGreaterEqual(hit[2], 0.95)

        # 3. fast_visual_diff returns exact spatial change_bbox
        diff = gm.fast_visual_diff(frame, shifted)
        self.assertTrue(diff["changed"])
        self.assertIsNotNone(diff["change_bbox"])

        # 4. Optimal stopping wait_until_settled stops early once UI stabilizes
        frames = [frame, shifted, shifted, shifted, shifted]
        idx = {"i": 0}
        def grab():
            i = min(idx["i"], len(frames) - 1)
            idx["i"] += 1
            return frames[i]
        _, vdiff, settle_ms = gm.wait_until_settled(grab, frame, max_wait_ms=200.0, poll_ms=2.0, quiet_frames_needed=2)
        self.assertTrue(vdiff["changed"])
        self.assertLess(settle_ms, 80.0)

        # 5. Information-theoretic salience digest prioritizes value changes and change_bbox proximity
        digest = gm.build_ui_salience_digest(
            [
                {"role": "push button", "label": "Far", "frame": {"x": 900, "y": 900, "w": 40, "h": 40}},
                {"role": "text", "label": "Result", "value": "42", "frame": {"x": 120, "y": 110, "w": 80, "h": 30}},
                {"role": "push button", "label": "Near", "frame": {"x": 130, "y": 130, "w": 40, "h": 40}},
            ],
            change_bbox={"x": 110, "y": 100, "w": 80, "h": 60},
            state_diff={"value_changes": [{"label": "Result", "before": "0", "after": "42"}], "added_elements": []},
            max_items=3,
        )
        self.assertEqual(digest["salient_controls"][0]["label"], "Result")
        self.assertEqual(digest["salient_controls"][1]["label"], "Near")

    def test_turbojpeg_simd_encoder_roundtrip(self) -> None:
        import ghosthand_math as gm
        import numpy as np

        enc = gm.TurboJpegEncoder()
        if not enc.available:
            self.skipTest("libturbojpeg not installed")
        bgrx = np.full((120, 160, 4), 40, dtype=np.uint8)
        bgrx[20:100, 30:130, :3] = (200, 120, 40)
        jpg = enc.encode_bgr_array(bgrx, quality=80)
        self.assertTrue(jpg.startswith(b"\xff\xd8"))
        self.assertTrue(jpg.endswith(b"\xff\xd9"))
        with Image.open(io.BytesIO(jpg)) as im:
            self.assertEqual(im.size, (160, 120))


if __name__ == "__main__":
    unittest.main()
