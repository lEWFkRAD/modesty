#!/usr/bin/env python3
"""Unit test suite for the modular Ghosthand Sight + Voice package."""
from __future__ import annotations

import math
import sys
import tempfile
import unittest
from pathlib import Path

_SCRIPTS_DIR = Path(__file__).resolve().parent
if str(_SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIR))

import ghosthand_voice as gv  # noqa: E402
from sight import (  # noqa: E402
    GazeCalibrator,
    HandTrackpadController,
    RawSightObservation,
    SightFusionEngine,
)


class FakeAbsPointer:
    def __init__(self) -> None:
        self.moves: list[tuple[float, float]] = []
        self.clicks: list[tuple[str, int]] = []
        self.left: list[bool] = []

    def move(self, nx: float, ny: float, deadzone: float = 0.0) -> bool:
        self.moves.append((round(nx, 4), round(ny, 4)))
        return True

    def set_left_button(self, down: bool) -> bool:
        self.left.append(down)
        return True

    def click(self, button: str = "left", count: int = 1) -> bool:
        self.clicks.append((button, count))
        return True


class FakeRelMouse:
    def __init__(self) -> None:
        self.scrolls: list[tuple[int, int]] = []

    def scroll_hires(self, v_120: int, h_120: int = 0) -> bool:
        self.scrolls.append((v_120, h_120))
        return True


class TestSightPackage(unittest.TestCase):
    def test_ultrawide_calibrator_edge_reach_and_tilt_stability(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            cal = GazeCalibrator(path=Path(td) / "cal.json")
            for ny in (0.08, 0.50, 0.92):
                for nx in (0.03, 0.26, 0.50, 0.74, 0.97):
                    ang = (nx - 0.5) * 1.15
                    feat = [
                        0.5 - 0.06 * math.tanh(ang * 1.6),
                        0.5 + 0.05 * (ny - 0.5),
                        math.sin(ang) * 0.55,
                        0.01 * (ny - 0.5),  # tiny calibration pitch variance
                        math.tanh(ang * 1.8) * 0.55,
                        (ny - 0.5) * 0.5,
                    ]
                    cal.add_sample(feat, nx, ny)
            sol = cal.solve()
            self.assertTrue(sol["ok"])
            self.assertLess(sol["rmse_norm"], 0.03)
            # Far edges stay reachable
            self.assertLess(cal.predict(cal._samples[5][0])[0], 0.08)
            self.assertGreater(cal.predict(cal._samples[9][0])[0], 0.92)
            # 10-degree head pitch tilt after calibration does NOT blow up gaze
            center_f = list(cal._samples[7][0])
            p0 = cal.predict(center_f)
            tilted = list(center_f)
            tilted[3] += 0.18
            p1 = cal.predict(tilted)
            self.assertLess(abs(p1[0] - p0[0]), 0.12)
            self.assertLess(abs(p1[1] - p0[1]), 0.15)

    def test_blink_rollback_and_double_blink(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            cal = GazeCalibrator(path=Path(td) / "cal.json")
            for f, sx, sy in (
                ([0.2, 0.2, -0.2, -0.2, -0.4, -0.4], 0.1, 0.1),
                ([0.8, 0.2, 0.2, -0.2, 0.4, -0.4], 0.9, 0.1),
                ([0.5, 0.5, 0.0, 0.0, 0.0, 0.0], 0.5, 0.5),
                ([0.2, 0.8, -0.2, 0.2, -0.4, 0.4], 0.1, 0.9),
                ([0.8, 0.8, 0.2, 0.2, 0.4, 0.4], 0.9, 0.9),
            ):
                cal.add_sample(f, sx, sy)
            cal.solve()
            eng = SightFusionEngine(mode="eyes_pinch", calibrator=cal)
            center = [0.5, 0.5, 0.0, 0.0, 0.0, 0.0]
            for t in (1.00, 1.05, 1.10, 1.15):
                st = eng.update(RawSightObservation(ts=t, gaze_feat=center, gaze_conf=0.94, blink_score=0.05))
            steady = (st.nx, st.ny)
            # Blink with severe eyelid dip must stay frozen at pre-blink gaze
            dip = [0.5, 0.9, 0.0, 0.0, 0.0, 0.9]
            st_b1 = eng.update(RawSightObservation(ts=1.20, gaze_feat=dip, gaze_conf=0.94, blink_score=0.65))
            self.assertLess(abs(st_b1.ny - steady[1]), 0.02)
            eng.update(RawSightObservation(ts=1.35, gaze_feat=center, gaze_conf=0.94, blink_score=0.05))
            st_b2 = eng.update(RawSightObservation(ts=1.50, gaze_feat=dip, gaze_conf=0.94, blink_score=0.65))
            self.assertEqual(st_b2.gesture, "double_blink")

    def test_hand_fine_tuner_gestures_and_bounds(self) -> None:
        abs_p, rel_m = FakeAbsPointer(), FakeRelMouse()
        ctl = HandTrackpadController(abs_p, rel_m, screen_w=4096, screen_h=1152, enabled=True, gaze_jump=True)

        # Gaze zone lock on hand raise
        for t in (1.00, 1.03, 1.06):
            st = ctl.update(RawSightObservation(ts=t, hand_nx=0.50, hand_ny=0.50, hand_conf=0.96), (0.20, 0.50), t)
        self.assertEqual(st, "gaze_jump")
        self.assertEqual(abs_p.moves[-1], (0.20, 0.50))

        # Horizontal bound (+/-640px -> 0.20 + 640/4096 = 0.35625 max)
        ctl.update(RawSightObservation(ts=1.10, hand_nx=0.95, hand_ny=0.50, hand_conf=0.96), (0.20, 0.50), 1.10)
        self.assertLessEqual(abs_p.moves[-1][0], 0.357)
        self.assertGreater(abs_p.moves[-1][0], 0.25)

        # Fist re-aim jumps Gaze Zone to new target
        self.assertEqual(
            ctl.update(RawSightObservation(ts=1.80, hand_nx=0.50, hand_ny=0.50, hand_conf=0.96, fist_clutch=True), (0.85, 0.45), 1.80),
            "clutch",
        )
        self.assertEqual(
            ctl.update(RawSightObservation(ts=1.85, hand_nx=0.50, hand_ny=0.50, hand_conf=0.96, fist_clutch=False), (0.85, 0.45), 1.85),
            "gaze_jump",
        )
        self.assertEqual(abs_p.moves[-1], (0.85, 0.45))

        # Tap click, hold drag, middle-pinch right-click, 2-finger scroll
        ctl.update(RawSightObservation(ts=2.00, hand_nx=0.50, hand_ny=0.50, hand_conf=0.96, pinch_strength=0.82), None, 2.00)
        self.assertEqual(
            ctl.update(RawSightObservation(ts=2.10, hand_nx=0.50, hand_ny=0.50, hand_conf=0.96, pinch_strength=0.10), None, 2.10),
            "click",
        )
        self.assertEqual(abs_p.clicks, [("left", 1)])
        ctl.update(RawSightObservation(ts=2.40, hand_nx=0.50, hand_ny=0.50, hand_conf=0.96, pinch_strength=0.82), None, 2.40)
        self.assertEqual(
            ctl.update(RawSightObservation(ts=2.70, hand_nx=0.54, hand_ny=0.52, hand_conf=0.96, pinch_strength=0.82), None, 2.70),
            "drag",
        )
        self.assertEqual(abs_p.left, [True])
        ctl.update(RawSightObservation(ts=2.75, hand_nx=0.54, hand_ny=0.52, hand_conf=0.96, pinch_strength=0.10), None, 2.75)
        self.assertEqual(abs_p.left, [True, False])
        self.assertEqual(
            ctl.update(RawSightObservation(ts=3.30, hand_nx=0.54, hand_ny=0.52, hand_conf=0.96, mid_pinch_strength=0.85), None, 3.30),
            "right_click",
        )
        self.assertIn(("right", 1), abs_p.clicks)
        ctl.update(RawSightObservation(ts=3.70, hand_nx=0.54, hand_ny=0.52, hand_conf=0.96, two_finger_scroll=True), None, 3.70)
        ctl.update(RawSightObservation(ts=3.74, hand_nx=0.54, hand_ny=0.58, hand_conf=0.96, two_finger_scroll=True), None, 3.74)
        self.assertEqual(
            ctl.update(RawSightObservation(ts=3.78, hand_nx=0.54, hand_ny=0.64, hand_conf=0.96, two_finger_scroll=True), None, 3.78),
            "scroll",
        )
        self.assertGreaterEqual(len(rel_m.scrolls), 1)

    def test_wake_word_only_parser(self) -> None:
        self.assertEqual(gv.strip_wake_word("Ghosthand click that"), "click that")
        self.assertEqual(gv.strip_wake_word("Hey ghost hand, scroll down"), "scroll down")
        self.assertIsNone(gv.strip_wake_word("normal desk conversation"))


if __name__ == "__main__":
    unittest.main()
