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


if __name__ == "__main__":
    unittest.main()
