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
            self.assertEqual(d._dispatch_command("turn off hand tracking"), "sight:hand_control=off")
            self.assertEqual(calls[-1], ("http://127.0.0.1:8769/mode", {"hand_control": False}))

            self.assertEqual(d._dispatch_command("stop"), "ghosthand:cancel")
            urls = [u for u, _ in calls[-2:]]
            self.assertIn("http://127.0.0.1:8771/cancel", urls)
            self.assertIn("http://127.0.0.1:8767/cancel", urls)
        finally:
            gvoice._http_post_json = orig_post  # type: ignore[assignment]


if __name__ == "__main__":
    unittest.main()
