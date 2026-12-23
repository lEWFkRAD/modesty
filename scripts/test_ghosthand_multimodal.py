#!/usr/bin/env python3
"""Unit tests for Ghosthand multimodal voice + eye-gaze + hand-pointing fast paths."""
from __future__ import annotations

import os
import sys
import unittest
from pathlib import Path

import numpy as np

SCRIPTS_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPTS_DIR not in sys.path:
    sys.path.insert(0, SCRIPTS_DIR)

import ghosthand_decider as decider
import ghosthand_sight as sight


class TestDeciderFastPaths(unittest.TestCase):
    def setUp(self) -> None:
        self.options = [
            {"label": "A", "action": {"type": "click", "target": "OK", "cx": 960, "cy": 540}},
            {"label": "B", "action": {"type": "click", "target": "Cancel", "cx": 1060, "cy": 540}},
            {"label": "C", "action": {"type": "click", "target": "Delete Account", "cx": 1160, "cy": 540}},
            {"label": "Z", "action": {"type": "wait", "target": "re-observe"}},
        ]

    def test_tier0_direct_match_skips_llm(self) -> None:
        res = decider.score_options("click the OK button", self.options, engine_url="http://127.0.0.1:1/unreachable")
        self.assertEqual(res["chosen"], "A")
        self.assertEqual(res["source"], "tier0_direct")
        self.assertGreaterEqual(res["confidence"], 0.95)
        self.assertLess(res["decision_ms"], 10.0)

    def test_tier0_blocks_risky_target_even_on_exact_label(self) -> None:
        res = decider.direct_match_option("click Delete Account", self.options)
        self.assertIsNone(res)

    def test_kv_prefix_prompt_puts_options_before_goal(self) -> None:
        p = decider._build_prompt("click OK", self.options)
        self.assertLess(p.index("Options:"), p.index("Goal:"))

    def test_voice_intent_router_fast_paths(self) -> None:
        self.assertEqual(decider.route_voice_intent("stop")["intent"], "cancel")
        self.assertEqual(decider.route_voice_intent("click save")["intent"], "gui_action")
        self.assertEqual(decider.route_voice_intent("scroll down")["intent"], "gui_action")
        self.assertEqual(decider.route_voice_intent("what is the status?")["intent"], "qa")


class TestSightAndFusion(unittest.TestCase):
    def test_calibrator_and_fusion_modes(self) -> None:
        cal_path = Path("/tmp/test_ghosthand_multimodal_cal.json")
        cal = sight.GazeCalibrator(path=cal_path)
        cal.reset()
        samples = [
            ([0.2, 0.2, -0.2, -0.2, -0.4, -0.4], 0.04, 0.08),
            ([0.5, 0.2, 0.0, -0.2, 0.0, -0.4], 0.50, 0.08),
            ([0.8, 0.2, 0.2, -0.2, 0.4, -0.4], 0.96, 0.08),
            ([0.2, 0.5, -0.2, 0.0, -0.4, 0.0], 0.04, 0.50),
            ([0.5, 0.5, 0.0, 0.0, 0.0, 0.0], 0.50, 0.50),
            ([0.8, 0.5, 0.2, 0.0, 0.4, 0.0], 0.96, 0.50),
            ([0.2, 0.8, -0.2, 0.2, -0.4, 0.4], 0.04, 0.92),
            ([0.5, 0.8, 0.0, 0.2, 0.0, 0.4], 0.50, 0.92),
            ([0.8, 0.8, 0.2, 0.2, 0.4, 0.4], 0.96, 0.92),
        ]
        for feat, nx, ny in samples:
            cal.add_sample(feat, nx, ny)
        sol = cal.solve()
        self.assertTrue(sol["ok"])
        self.assertLess(sol["rmse_norm"], 0.02)

        # Vision-Pro eyes_pinch mode: eyes aim, pinch clicks without losing gaze aim
        eng = sight.SightFusionEngine(mode="eyes_pinch", calibrator=cal, screen_aspect=4096.0 / 1152.0)
        st = eng.update(
            sight.RawSightObservation(
                ts=1.0,
                gaze_feat=[0.8, 0.2, 0.2, -0.2, 0.4, -0.4],
                gaze_conf=0.9,
                hand_nx=0.3,
                hand_ny=0.7,
                hand_conf=0.8,
                pinch_strength=0.1,
            )
        )
        self.assertEqual(st.source, "gaze")
        self.assertGreater(st.nx, 0.85)
        st_pinch = eng.update(
            sight.RawSightObservation(
                ts=1.05,
                gaze_feat=[0.8, 0.2, 0.2, -0.2, 0.4, -0.4],
                gaze_conf=0.9,
                hand_nx=0.3,
                hand_ny=0.7,
                hand_conf=0.8,
                pinch_strength=0.85,
            )
        )
        self.assertEqual(st_pinch.gesture, "pinch_click")

        # Open palm held for 6 frames emits open_palm_stop
        st_palm = None
        for i in range(6):
            st_palm = eng.update(
                sight.RawSightObservation(ts=2.0 + i * 0.03, open_palm=True, hand_nx=0.5, hand_ny=0.5, hand_conf=0.9)
            )
        assert st_palm is not None
        self.assertEqual(st_palm.gesture, "open_palm_stop")
        cal.reset()


class TestDaemonDeicticAndDownscale(unittest.TestCase):
    def test_downscale_caps_long_edge(self) -> None:
        import ghosthand_daemon as daemon

        img = np.zeros((1080, 1920, 3), dtype=np.uint8)
        scaled = daemon._downscale_bgr_for_model(img, max_side=1280)
        self.assertEqual(scaled.shape[1], 1280)
        self.assertEqual(scaled.shape[0], 720)

    def test_direct_voice_step_parser(self) -> None:
        import ghosthand_daemon as daemon

        self.assertEqual(daemon.UnifiedGhosthand._parse_direct_voice_step("scroll down"), {"action": "scroll", "ticks": -5})
        self.assertEqual(daemon.UnifiedGhosthand._parse_direct_voice_step("type hello world"), {"action": "type", "text": "hello world"})
        self.assertEqual(daemon.UnifiedGhosthand._parse_direct_voice_step("press enter"), {"action": "key", "key": "enter"})
        self.assertEqual(daemon.UnifiedGhosthand._parse_direct_voice_step("hotkey ctrl plus c"), {"action": "hotkey", "keys": ["ctrl", "c"]})

    def test_magnetic_snap_and_deictic_resolution(self) -> None:
        import ghosthand_daemon as daemon

        # Construct lightweight stub without starting Xvfb/GPU
        rt = object.__new__(daemon.UnifiedGhosthand)
        rt.width = 1920
        rt.height = 1080
        rt._prewarm_lock = daemon.threading.Lock()
        rt._pointer_lock = daemon.threading.Lock()
        rt._cancel_requested = daemon.threading.Event()
        rt._drag_anchor = None
        rt._recent_context = []
        rt._prewarm_cache = {
            "ghost": {
                "ts": daemon.time.monotonic(),
                "workspace": "ghost",
                "windows": [],
                "target_win": {"pid": 1234, "title": "Dialog"},
                "digest": {
                    "salient_controls": [
                        {"label": "Save", "role": "push button", "cx": 400, "cy": 300, "frame": {"x": 360, "y": 280, "w": 80, "h": 40}},
                        {"label": "Delete", "role": "push button", "cx": 900, "cy": 300, "frame": {"x": 860, "y": 280, "w": 80, "h": 40}},
                    ]
                },
            }
        }
        rt._pointer_state = {"nx": 0.5, "ny": 0.5, "x": 960, "y": 540, "confidence": 0.0, "source": "none", "ts": 0.0}

        # Point slightly off-center from Save (400, 300) -> should magnetically snap to Save!
        upd = rt.update_pointer({"nx": 430 / 1920.0, "ny": 325 / 1080.0, "source": "gaze", "confidence": 0.9})
        self.assertTrue(upd["ok"])
        self.assertEqual(upd["pointer"]["snapped"]["label"], "Save")

        # Voice says "click that" -> resolves straight to Save!
        resolved = rt._resolve_deictic_step("click that", "ghost")
        self.assertIsNotNone(resolved)
        step, meta = resolved  # type: ignore[misc]
        self.assertEqual(step["action"], "click")
        self.assertEqual(step["target_text"], "Save")

        # Voice says "type hello world here" -> deictic_type at snapped Save coords!
        resolved_type = rt._resolve_deictic_step("type hello world here", "ghost")
        self.assertIsNotNone(resolved_type)
        tstep, _ = resolved_type  # type: ignore[misc]
        self.assertEqual(tstep["action"], "deictic_type")
        self.assertEqual(tstep["text"], "hello world")
        self.assertEqual((tstep["x"], tstep["y"]), (400, 300))


class _DummyPtr:
    def __init__(self) -> None:
        self.moves: list[tuple[float, float]] = []
        self.clicks: list[tuple[str, int]] = []

    def move(self, nx: float, ny: float, deadzone: float = 0.0) -> bool:
        self.moves.append((nx, ny))
        return True

    def move_rel(self, dx: int, dy: int) -> bool:
        self.moves.append((float(dx), float(dy)))
        return True

    def set_left_button(self, down: bool) -> bool:
        return True

    def click(self, button: str = "left", count: int = 1) -> bool:
        self.clicks.append((button, count))
        return True

    def scroll_hires(self, v_120: int, h_120: int = 0) -> bool:
        return True


class TestSightAndReflexUpgrades(unittest.TestCase):
    def test_hand_control_keyboard_and_intent_gates(self) -> None:
        abs_p, rel_p = _DummyPtr(), _DummyPtr()
        ctl = sight.HandTrackpadController(abs_p, rel_p, enabled=True, engage_mode="intent")  # type: ignore[arg-type]

        # 1) Keyboard activity suppresses engagement completely
        obs_ok = sight.RawSightObservation(hand_nx=0.5, hand_ny=0.5, hand_conf=0.95, palm_scale=0.14, palm_facing=True)
        for i in range(12):
            st = ctl.update(obs_ok, (0.5, 0.5), 1.0 + i * 0.02, keyboard_active=True)
            self.assertEqual(st, "idle")
        self.assertEqual(len(abs_p.moves), 0)

        # 2) Non-palm-facing hand (e.g. reaching over keyboard) must NOT engage in intent mode
        obs_flat = sight.RawSightObservation(hand_nx=0.5, hand_ny=0.5, hand_conf=0.95, palm_scale=0.14, palm_facing=False)
        for i in range(12):
            st = ctl.update(obs_flat, (0.5, 0.5), 2.0 + i * 0.02)
            self.assertEqual(st, "idle")
        self.assertEqual(len(abs_p.moves), 0)

        # 3) Steady upright palm-facing hand engages on frame 8
        engaged = False
        for i in range(9):
            st = ctl.update(obs_ok, (0.5, 0.5), 3.0 + i * 0.02)
            if st == "gaze_jump":
                engaged = True
                break
        self.assertTrue(engaged)

    def test_hand_control_clutch_mode(self) -> None:
        abs_p, rel_p = _DummyPtr(), _DummyPtr()
        ctl = sight.HandTrackpadController(abs_p, rel_p, enabled=True, engage_mode="clutch")  # type: ignore[arg-type]

        # Plain pointing hand must NOT engage in clutch mode
        obs_pt = sight.RawSightObservation(hand_nx=0.5, hand_ny=0.5, hand_conf=0.95, palm_scale=0.14, palm_facing=True, open_palm=False)
        for i in range(10):
            self.assertEqual(ctl.update(obs_pt, (0.5, 0.5), 1.0 + i * 0.02), "idle")

        # Open palm held 5 frames engages clutch mode
        obs_palm = sight.RawSightObservation(hand_nx=0.5, hand_ny=0.5, hand_conf=0.95, palm_scale=0.14, palm_facing=True, open_palm=True)
        engaged = any(ctl.update(obs_palm, (0.5, 0.5), 2.0 + i * 0.02) == "gaze_jump" for i in range(6))
        self.assertTrue(engaged)

    def test_9d_gaze_calibrator_v4_compat_and_online_drift(self) -> None:
        import json

        cal_path = Path("/tmp/test_ghosthand_v4_upgrade_cal.json")
        # Write a legacy v4 (6D) file and verify seamless load into 9D calibrator
        v4_payload = {
            "v": 4,
            "mean": [0.5, 0.5, 0.0, 0.0, 0.0, 0.0],
            "std": [0.1, 0.1, 0.2, 0.2, 0.2, 0.2],
            "wx": [0.5, -0.3, 0.0, 0.0, 0.0, 0.0, 0.0],
            "wy": [0.5, 0.0, 0.3, 0.0, 0.0, 0.0, 0.0],
            "bias_x": 0.0,
            "bias_y": 0.0,
            "rmse": 0.02,
        }
        cal_path.write_text(json.dumps(v4_payload), encoding="utf-8")
        cal = sight.GazeCalibrator(path=cal_path)
        self.assertTrue(cal.calibrated)
        px0, py0 = cal.predict([0.5, 0.5, 0.0, 0.0, 0.0, 0.0, 0.52, 0.48, 0.14])
        self.assertAlmostEqual(px0, 0.5, places=3)

        # Online drift adaptation nudges bias toward nearby click and rejects distant/edge clicks
        res_ok = cal.adapt_bias([0.5, 0.5, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5, 0.14], 0.58, 0.54, alpha=0.1)
        self.assertTrue(res_ok["ok"])
        self.assertGreater(cal.bias_x, 0.005)
        res_far = cal.adapt_bias([0.5, 0.5, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5, 0.14], 0.92, 0.92, alpha=0.1)
        self.assertFalse(res_far["ok"])
        res_edge = cal.adapt_bias([0.5, 0.5, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5, 0.14], 0.01, 0.5, alpha=0.1)
        self.assertFalse(res_edge["ok"])
        cal.reset()

    def test_reflex_click_id_and_idle_gate(self) -> None:
        import ghosthand_stream as gstream

        cmds = gstream.parse_commands("click_id 2")
        self.assertEqual(cmds, [{"action": "click", "control_id": 2}])
        resolved = gstream.resolve_control_payload(
            cmds[0],
            {2: {"cx": 640, "cy": 420, "label": "Submit", "role": "push button"}},
        )
        self.assertEqual(
            resolved,
            {"action": "click", "x": 640, "y": 420, "target_text": "Submit", "instruction": "click Submit"},
        )

        eyes = gstream.Eyes(daemon_url="http://127.0.0.1:8767", fps=10.0, idle_gate=True)
        self.assertFalse(eyes.is_active)
        eyes.set_active(True, workspace="desktop")
        self.assertTrue(eyes.is_active)
        self.assertEqual(eyes.workspace, "desktop")
        eyes.set_active(False)
        self.assertFalse(eyes.is_active)

    def test_reflex_coord_scaling_and_snapshot_context(self) -> None:
        import ghosthand_stream as gstream

        # Scaled image-space click (1280x720 -> 1920x1080) maps cleanly back to display space
        scaled = gstream.resolve_control_payload(
            {"action": "click", "x": 640, "y": 360},
            {},
            scale_x=1.5,
            scale_y=1.5,
        )
        self.assertEqual(scaled, {"action": "click", "x": 960, "y": 540})

        # click_id stays at exact native AT-SPI coordinates regardless of image scale
        by_id = {1: {"cx": 400, "cy": 300, "label": "OK", "role": "push button"}}
        exact = gstream.resolve_control_payload({"action": "click", "control_id": 1}, by_id, scale_x=2.0, scale_y=2.0)
        self.assertEqual(exact, {"action": "click", "x": 400, "y": 300, "target_text": "OK", "instruction": "click OK"})

        ctx, parsed_ids = gstream._format_snapshot_context({
            "pointer": {"fresh": True, "x": 400, "y": 300, "snapped": {"label": "OK", "role": "push button", "cx": 400, "cy": 300}},
            "salient_controls": [{"label": "OK", "role": "push button", "cx": 400, "cy": 300}],
        })
        self.assertIn('User gaze/pointer is on push button "OK"', ctx)
        self.assertIn('[1] push button "OK" (400, 300)', ctx)
        self.assertEqual(parsed_ids[1]["cx"], 400)

        sess = gstream._make_nodelay_session()
        self.assertIsInstance(sess.get_adapter("http://127.0.0.1:8767"), gstream._NoDelayHTTPAdapter)

    def test_voice_sight_toggles_and_cancel(self) -> None:
        import ghosthand_voice as gvoice

        calls: list[tuple[str, dict]] = []
        orig_post = gvoice._http_post_json
        try:
            def _fake_post(url: str, body: dict, timeout: float = 2.0):
                calls.append((url, body))
                return {"ok": True}

            gvoice._http_post_json = _fake_post  # type: ignore[assignment]
            d = gvoice.AlwaysOnVoiceDaemon(reflex_url="http://127.0.0.1:8771")
            d.desktop_input._sight_up = lambda: True  # type: ignore[method-assign]
            self.assertEqual(d._dispatch_command("turn off hand tracking"), "sight:hand_control=off")
            self.assertEqual(calls[-1], ("http://127.0.0.1:8769/mode", {"hand_control": False}))

            self.assertEqual(d._dispatch_command("stop"), "ghosthand:cancel")
            urls = [u for u, _ in calls[-3:]]
            self.assertIn("http://127.0.0.1:8771/cancel", urls)
            self.assertIn("http://127.0.0.1:8767/cancel", urls)
            self.assertIn("http://127.0.0.1:8767/coach/clear", urls)

            self.assertEqual(d._dispatch_command("copy"), "uinput:ctrl+c")
            self.assertEqual(calls[-1], ("http://127.0.0.1:8769/uinput/key", {"key": "c", "ctrl": True}))
        finally:
            gvoice._http_post_json = orig_post  # type: ignore[assignment]

    def test_spectral_vad_and_phonetic_wake_words(self) -> None:
        import ghosthand_voice as gvoice

        # Phonetic wake-word aliases & persistent convo hang-up phrases
        self.assertEqual(gvoice.strip_wake_word("Hey go stand, scroll down"), "scroll down")
        self.assertEqual(gvoice.strip_wake_word("ghost and click that"), "click that")
        self.assertEqual(gvoice.strip_modesty_wake_word("Hey modesti, summarize this"), "summarize this")
        for phrase in ("I'm done", "im done", "hang up", "end the call", "thanks, that's all", "goodbye"):
            self.assertIsNotNone(gvoice._HANGUP_RE.match(phrase), phrase)
        self.assertIsNone(gvoice._HANGUP_RE.match("open Chrome on my desktop"))

        # Spectral VAD rejects 70 Hz fan rumble and broadband white noise, detects 420 Hz speech!
        vad = gvoice.AdaptiveSpeechVad()
        t = np.arange(gvoice.BLOCK_SAMPLES, dtype=np.float32) / gvoice.SAMPLE_RATE
        rumble = (np.sin(2 * np.pi * 70.0 * t) * 9000.0).astype(np.int16)
        rng = np.random.default_rng(7)
        white = (rng.normal(0.0, 0.15, size=gvoice.BLOCK_SAMPLES).clip(-1.0, 1.0) * 32767.0).astype(np.int16)
        for _ in range(10):
            self.assertEqual(vad.push(rumble), "none")
        for _ in range(10):
            self.assertEqual(vad.push(white), "none")

        voice = ((np.sin(2 * np.pi * 420.0 * t) * 0.6 + np.sin(2 * np.pi * 840.0 * t) * 0.4) * 7000.0).astype(np.int16)
        quiet = np.zeros(gvoice.BLOCK_SAMPLES, dtype=np.int16)
        started = any(vad.push(voice) == "start" for _ in range(6))
        self.assertTrue(started)
        for _ in range(10):
            vad.push(voice)
        ended = any(vad.push(quiet) == "ready" for _ in range(20))
        self.assertTrue(ended)

    def test_gaze_saccade_snap(self) -> None:
        cal_path = Path("/tmp/test_ghosthand_saccade_cal.json")
        cal = sight.GazeCalibrator(path=cal_path)
        cal.reset()
        for feat, nx, ny in [
            ([0.2, 0.5, -0.2, 0.0, -0.4, 0.0], 0.10, 0.50),
            ([0.5, 0.5, 0.0, 0.0, 0.0, 0.0], 0.50, 0.50),
            ([0.8, 0.5, 0.2, 0.0, 0.4, 0.0], 0.90, 0.50),
            ([0.5, 0.2, 0.0, -0.2, 0.0, -0.4], 0.50, 0.15),
            ([0.5, 0.8, 0.0, 0.2, 0.0, 0.4], 0.50, 0.85),
        ]:
            cal.add_sample(feat, nx, ny)
        cal.solve()
        eng = sight.SightFusionEngine(mode="eyes_pinch", calibrator=cal, screen_aspect=4096.0 / 1152.0)
        # Fixate on left side
        for i in range(5):
            st_l = eng.update(sight.RawSightObservation(ts=1.0 + i * 0.02, gaze_feat=[0.2, 0.5, -0.2, 0.0, -0.4, 0.0], gaze_conf=0.94))
        self.assertLess(st_l.nx, 0.20)
        # Sudden saccade to far right -> must snap in ONE frame instead of lagging!
        st_r = eng.update(sight.RawSightObservation(ts=1.12, gaze_feat=[0.8, 0.5, 0.2, 0.0, 0.4, 0.0], gaze_conf=0.94))
        self.assertGreater(st_r.nx, 0.80)
        cal.reset()

    def test_delta_roi_crop_and_offset_mapping(self) -> None:
        import ghosthand_daemon as daemon
        import ghosthand_stream as gstream

        # Small localized change on a 4096x1152 monitor produces a compact padded ROI
        roi = daemon.compute_delta_roi(4096, 1152, [1200, 400, 1340, 460])
        self.assertIsNotNone(roi)
        rx0, ry0, rw, rh = roi  # type: ignore[misc]
        self.assertLessEqual(rx0, 1200)
        self.assertLessEqual(ry0, 400)
        self.assertGreaterEqual(rw, 320)
        self.assertGreaterEqual(rh, 240)
        self.assertLess(rw * rh, 4096 * 1152 * 0.25)

        # Large screen change (>28%) returns None so caller sends full frame
        self.assertIsNone(daemon.compute_delta_roi(1920, 1080, [0, 0, 1500, 800]))

        # ROI crop coordinate mapping adds (offset_x, offset_y) after scaling
        mapped = gstream.resolve_control_payload(
            {"action": "click", "x": 100, "y": 50},
            {},
            scale_x=2.0,
            scale_y=2.0,
            offset_x=1100,
            offset_y=300,
        )
        self.assertEqual(mapped, {"action": "click", "x": 1300, "y": 400})

    def test_speculative_click_target_and_tool_filter(self) -> None:
        import ghosthand_stream as gstream

        cmds = gstream.parse_commands('click_target "Send button"')
        self.assertEqual(cmds, [{"action": "click", "instruction": "click Send button", "target_text": "Send button"}])
        self.assertEqual(gstream._payload_str(cmds[0]), "click_target Send button")

        dbl = gstream.parse_commands("double_click_target Inbox folder")
        self.assertEqual(dbl, [{"action": "double_click", "instruction": "double_click Inbox folder", "target_text": "Inbox folder"}])

        emitted: list[str] = []
        flt = gstream.ToolCallFilter(emitted.append)
        flt.feed("<tool_call><function=click_target><parameter=description>Submit</parameter></function></tool_call>")
        self.assertEqual(emitted, ["click_target Submit"])

    def test_reflex_mid_flight_steer_and_flush(self) -> None:
        import ghosthand_stream as gstream

        rl = gstream.ReflexLoop("http://127.0.0.1:8767", "http://127.0.0.1:8012", "qwen4-35b-a3b")
        # Steering when idle returns False
        self.assertFalse(rl.steer("wait, click the second one"))
        # Steering while active queues text and triggers _steer_event
        rl.active_goal = "open settings"
        self.assertTrue(rl.steer("no, click Privacy instead"))
        self.assertTrue(rl._steer_event.is_set())
        drained = rl._drain_steers()
        self.assertEqual(drained, ["no, click Privacy instead"])
        self.assertFalse(rl._steer_event.is_set())

    def test_voice_coach_steering_and_risky_countdown(self) -> None:
        import ghosthand_voice as gvoice

        self.assertEqual(gvoice.strip_coach_intent("show me where the export button is"), "the export button is")
        self.assertEqual(gvoice.strip_coach_intent("point to Settings"), "Settings")
        self.assertEqual(gvoice.strip_coach_intent("highlight the search bar"), "search bar")
        self.assertIsNone(gvoice.strip_coach_intent("open Chrome"))

        posts: list[tuple[str, dict]] = []
        orig_post = gvoice._http_post_json
        orig_get = gvoice._http_get_json
        try:
            def _fake_post(url: str, body: dict, timeout: float = 2.0):
                posts.append((url, body))
                if url.endswith("/steer"):
                    return {"ok": True, "steered": True}
                return {"ok": True}

            def _fake_get(url: str, timeout: float = 1.0):
                if url.endswith("/status"):
                    return {"ok": True, "active_goal": "open settings"}
                return {"ok": True}

            gvoice._http_post_json = _fake_post  # type: ignore[assignment]
            gvoice._http_get_json = _fake_get  # type: ignore[assignment]

            d = gvoice.AlwaysOnVoiceDaemon(reflex_url="http://127.0.0.1:8771")
            # 1) Coach mode routes to /goal with mode="coach"
            res_coach = d._dispatch_command("show me where Settings is")
            self.assertTrue(res_coach.startswith("reflex:coach"))
            self.assertEqual(posts[-1][0], "http://127.0.0.1:8771/goal")
            self.assertEqual(posts[-1][1].get("mode"), "coach")

            # 2) Active reflex goal triggers mid-flight /steer instead of queuing a new goal
            res_steer = d._dispatch_command("no click the second one")
            self.assertEqual(res_steer, "reflex:steered (no click the second one)")
            self.assertEqual(posts[-1], ("http://127.0.0.1:8771/steer", {"text": "no click the second one"}))

            # 3) Background prefix sets mode="background" when idle
            gvoice._http_get_json = lambda url, timeout=1.0: {"ok": True, "active_goal": None}  # type: ignore[assignment]
            res_bg = d._dispatch_command("in the background on desktop open calculator")
            self.assertIn("desktop/background", res_bg)
            self.assertEqual(posts[-1][1].get("mode"), "background")
        finally:
            gvoice._http_post_json = orig_post  # type: ignore[assignment]
            gvoice._http_get_json = orig_get  # type: ignore[assignment]

    def test_daemon_prefetch_cache_and_takeover(self) -> None:
        import json
        import threading
        import ghosthand_daemon as daemon

        # Verify trigger_takeover increments both cancel_seq and takeover_seq and writes clear=True
        fake = object.__new__(daemon.UnifiedGhosthand)
        fake._cancel_requested = threading.Event()
        fake._cancel_seq = 0
        fake._takeover_seq = 0
        fake._coach_lock = threading.Lock()
        fake._coach_proc = None
        fake._coach_shm_path = "/tmp/test_ghosthand_coach_clear.json"
        out = fake.trigger_takeover("double_escape")
        self.assertTrue(out["takeover"])
        self.assertEqual(out["takeover_seq"], 1)
        self.assertEqual(out["cancel_seq"], 1)
        self.assertTrue(fake._cancel_requested.is_set())
        saved = json.loads(Path("/tmp/test_ghosthand_coach_clear.json").read_text(encoding="utf-8"))
        self.assertTrue(saved["clear"])
        Path("/tmp/test_ghosthand_coach_clear.json").unlink(missing_ok=True)

    def test_foveated_ultrawide_and_zoom_roi(self) -> None:
        import ghosthand_daemon as daemon
        import ghosthand_stream as gstream

        # 4096x1152 ultrawide foveates cleanly to ~2051x1152 around gaze/cursor x
        fov = daemon.compute_foveated_roi(4096, 1152, focus_x=3100)
        self.assertIsNotNone(fov)
        rx0, ry0, rw, rh = fov  # type: ignore[misc]
        self.assertEqual(ry0, 0)
        self.assertEqual(rh, 1152)
        self.assertGreaterEqual(rw, 1900)
        self.assertLessEqual(rw, 2200)
        self.assertLessEqual(rx0, 3100)
        self.assertGreaterEqual(rx0 + rw, 3100)

        # Standard 16:9 display returns None (full frame already sharp)
        self.assertIsNone(daemon.compute_foveated_roi(1920, 1080, focus_x=960))

        # Stuck-loop zoom returns 960x640 centered on target
        zm = daemon.compute_foveated_roi(4096, 1152, focus_x=1800, focus_y=600, zoom=True)
        self.assertEqual(zm, (1320, 280, 960, 640))

        # look_full command parsing + ToolCallFilter
        self.assertEqual(gstream.parse_commands("look_full"), [{"__look_full__": True}])
        out: list[str] = []
        gstream.ToolCallFilter(out.append).feed("<tool_call><function=look_full></function></tool_call>")
        self.assertEqual(out, ["look_full"])

    def test_barge_in_detector_rejects_echo_triggers_on_speech(self) -> None:
        import ghosthand_voice as gvoice

        det = gvoice.BargeInDetector(required_frames=10, warmup_frames=8)
        t = np.arange(gvoice.BLOCK_SAMPLES, dtype=np.float32) / gvoice.SAMPLE_RATE
        # Steady far-field speaker echo (~0.04 amplitude) must NOT self-interrupt TTS
        echo = ((np.sin(2 * np.pi * 450.0 * t) * 0.6 + np.sin(2 * np.pi * 900.0 * t) * 0.4) * 1400.0).astype(np.int16)
        for _ in range(30):
            self.assertFalse(det.push(echo, tts_out_rms=0.18))

        # Strong near-field human voice (~0.35 amplitude) sustained >= 200ms MUST trigger barge-in
        human = ((np.sin(2 * np.pi * 380.0 * t) * 0.6 + np.sin(2 * np.pi * 760.0 * t) * 0.4) * 12000.0).astype(np.int16)
        triggered = any(det.push(human, tts_out_rms=0.12) for _ in range(14))
        self.assertTrue(triggered)

    def test_macro_memory_record_lookup_and_self_heal(self) -> None:
        import ghosthand_macros as gm

        mpath = Path("/tmp/test_ghosthand_macros_store.json")
        mpath.unlink(missing_ok=True)
        mem = gm.MacroMemory(path=mpath)

        # Raw pixel clicks without target_text are rejected (too brittle across window moves)
        self.assertFalse(mem.record("desktop", "chrome", "click random", [{"action": "click", "x": 120, "y": 240}]))

        # Semantic steps record cleanly and match normalized goal strings
        ok = mem.record(
            "desktop",
            "chrome",
            "Search for weather!",
            [
                {"action": "click", "x": 500, "y": 100, "target_text": "Address bar"},
                {"action": "type", "text": "weather"},
                {"action": "key", "key": "Return"},
            ],
        )
        self.assertTrue(ok)
        steps = mem.lookup("desktop", "Chrome", "search for weather")
        self.assertIsNotNone(steps)
        self.assertEqual(len(steps), 3)  # type: ignore[arg-type]
        self.assertNotIn("x", steps[0])  # type: ignore[index]
        self.assertEqual(steps[0]["target_text"], "Address bar")  # type: ignore[index]

        # Self-healing invalidation evicts drifted macro
        self.assertTrue(mem.invalidate("desktop", "chrome", "search for weather"))
        self.assertIsNone(mem.lookup("desktop", "chrome", "search for weather"))
        mpath.unlink(missing_ok=True)

    def test_common_and_vision_utils_refactor(self) -> None:
        import json

        import ghosthand_common as gcommon
        import ghosthand_daemon as daemon
        import ghosthand_vision_utils as vutils

        # Token loading precedence: env > explicit file
        tpath = Path("/tmp/test_gh_common_tok")
        tpath.write_text("file-tok-123\n", encoding="utf-8")
        try:
            self.assertEqual(gcommon.load_ghosthand_token(env={}, token_path=tpath), "file-tok-123")
            self.assertEqual(
                gcommon.ghosthand_auth_headers(env={"GHOSTHAND_AUTH_TOKEN": "env-tok-999"}, token_path=tpath),
                {"Authorization": "Bearer env-tok-999"},
            )
        finally:
            tpath.unlink(missing_ok=True)

        # Hologram feed active-call guard prevents reflex from clobbering live voice call
        fpath = Path("/tmp/test_gh_common_feed.json")
        fpath.unlink(missing_ok=True)
        try:
            self.assertTrue(gcommon.write_hologram_feed("speaking", status="IN CALL · SPEAKING", energy=0.6, feed_path=str(fpath)))
            self.assertFalse(gcommon.write_hologram_feed("coding", status="GHOSTHAND ACT", respect_active_call=True, feed_path=str(fpath)))
            cur = json.loads(fpath.read_text(encoding="utf-8"))
            self.assertEqual(cur["mode"], "speaking")
            self.assertAlmostEqual(cur["energy"], 0.6, places=2)
        finally:
            fpath.unlink(missing_ok=True)

        # Re-exports from ghosthand_vision_utils stay identical on ghosthand_daemon
        self.assertIs(daemon.compute_delta_roi, vutils.compute_delta_roi)
        self.assertIs(daemon.compute_foveated_roi, vutils.compute_foveated_roi)
        self.assertIs(daemon._downscale_bgr_for_model, vutils.downscale_bgr_for_model)

    def test_wayland_desktop_capture_overlay_filter_and_sight_region_bounds(self) -> None:
        import ghosthand_daemon as daemon
        import ghosthand_vision_utils as vutils

        # Overlay window filter skips Modesty 3D mouse so real foreground app wins
        self.assertTrue(daemon._is_overlay_window({"title": "Modesty Obsidian Mouse", "app_name": "modesty-hologram"}))
        self.assertFalse(daemon._is_overlay_window({"title": "Inbox - Mozilla Thunderbird", "app_name": "thunderbird"}))

        rt = object.__new__(daemon.UnifiedGhosthand)
        rt.width = 1920
        rt.height = 1080
        rt.last_desktop_backend = "wayland_pipewire"
        rt.list_windows = lambda ws: [  # type: ignore[method-assign]
            {"title": "Modesty Obsidian Mouse", "app_name": "modesty-hologram", "pid": 999, "z_index": 99},
            {"title": "Mozilla Firefox", "app_name": "firefox", "pid": 123, "z_index": 50},
        ]
        win = rt.resolve_window("desktop")
        self.assertIsNotNone(win)
        self.assertEqual(win["pid"], 123)  # type: ignore[index]

        # sight_read_region uses full 4096x1152 desktop bounds (never inverted!) and returns sharp crop
        rt._workspace_size = lambda ws: (4096, 1152) if ws == "desktop" else (1920, 1080)  # type: ignore[method-assign]
        rt.get_pointer = lambda max_age_s=5.0: {"fresh": True, "x": 2800, "y": 600, "nx": 0.6836, "ny": 0.5208, "source": "gaze"}  # type: ignore[method-assign]
        rt.snap_pointer_to_control = lambda *a, **kw: None  # type: ignore[method-assign]
        rt.atspi = type("_A", (), {"available": False})()
        rt._grab_bgr = lambda ws: (np.full((1152, 4096, 3), 42, dtype=np.uint8), 1.2)  # type: ignore[method-assign]

        reg = rt.sight_read_region(workspace="desktop", radius=300, include_image=True)
        bbox = reg["region"]["bbox"]
        self.assertEqual(bbox, [2500, 300, 3100, 900])
        self.assertLess(bbox[0], bbox[2])
        self.assertEqual(reg["display_w"], 4096)
        self.assertEqual(reg["window"]["pid"], 123)
        self.assertIn("image_b64", reg)
        self.assertTrue(len(reg["image_b64"]) > 200)
        self.assertIn("ocr_text", reg)
        self.assertIn("controls", reg)
        self.assertTrue(vutils.WaylandShmDesktopCapture({"WAYLAND_DISPLAY": "wayland-0"}).is_wayland)
        self.assertFalse(vutils.WaylandShmDesktopCapture({"DISPLAY": ":0"}).is_wayland)


if __name__ == "__main__":
    unittest.main()
