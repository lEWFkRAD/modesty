#!/usr/bin/env python3
"""Unit test suite for the modular Ghosthand Sight + Voice package."""
from __future__ import annotations

import importlib.util
import math
import struct
import sys
import tempfile
import time
import unittest
from pathlib import Path

import numpy as np

_SCRIPTS_DIR = Path(__file__).resolve().parent
if str(_SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIR))

import ghosthand_voice as gv  # noqa: E402
from sight import (  # noqa: E402
    GazeCalibrator,
    HandCalibrator,
    HandTrackpadController,
    HologramBoundsReader,
    ParallelHandWorker,
    RawSightObservation,
    SHM_HOLOGRAM_RECT_FMT,
    SightFusionEngine,
    extract_pccr_from_eye_crop,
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
        self.moves: list[tuple[int, int]] = []
        self.clicks: list[tuple[str, int]] = []
        self.left: list[bool] = []
        self.scrolls: list[tuple[int, int]] = []

    def move_rel(self, dx: int, dy: int) -> bool:
        self.moves.append((dx, dy))
        return True

    def set_left_button(self, down: bool) -> bool:
        self.left.append(down)
        return True

    def click(self, button: str = "left", count: int = 1) -> bool:
        self.clicks.append((button, count))
        return True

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
            # 10-degree head pitch nod WITH realistic VOR eye counter-rotation holds target steady!
            center_f = list(cal._samples[7][0])
            p0 = cal.predict(center_f)
            vor_nod = list(center_f)
            dp = 0.18
            vor_nod[3] += dp
            vor_nod[1] += 0.22 * dp
            vor_nod[5] += 0.65 * dp
            p1 = cal.predict(vor_nod)
            self.assertLess(abs(p1[0] - p0[0]), 0.10)
            self.assertLess(abs(p1[1] - p0[1]), 0.09)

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

    def test_hand_calibrator_persistence_and_scoring(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            p = Path(td) / "hand_cal.json"
            cal = HandCalibrator(path=p)
            pts = [(x, y) for x in np.linspace(0.30, 0.70, 6) for y in np.linspace(0.35, 0.70, 5)]
            res = cal.fit_from_session(
                box_pts=pts,
                open_pinch_dists=[0.58, 0.60, 0.62, 0.59, 0.61],
                open_mid_dists=[0.55, 0.57, 0.56, 0.58],
                closed_pinch_dists=[0.16, 0.18, 0.17, 0.19],
                palm_scales=[0.15, 0.16, 0.15, 0.16],
            )
            self.assertTrue(res["ok"])
            self.assertTrue(cal.calibrated)
            self.assertAlmostEqual(cal.box_w, 0.37, delta=0.05)
            # Resting open hand stays strictly 0.0; closed pinch hits 1.0
            self.assertEqual(cal.score_pinch(0.60), 0.0)
            self.assertEqual(cal.score_pinch(0.54), 0.0)
            self.assertGreaterEqual(cal.score_pinch(0.18), 0.95)
            # Reloads cleanly from disk
            cal2 = HandCalibrator(path=p)
            self.assertTrue(cal2.calibrated)
            self.assertAlmostEqual(cal2.open_pinch_dist, cal.open_pinch_dist, places=3)

    def test_hand_fine_tuner_gestures_and_bounds(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            hcal = HandCalibrator(path=Path(td) / "hand_cal.json")
            hcal.box_x0, hcal.box_x1 = 0.30, 0.70
            hcal.box_y0, hcal.box_y1 = 0.30, 0.70
            abs_p, rel_m = FakeAbsPointer(), FakeRelMouse()
            ctl = HandTrackpadController(abs_p, rel_m, calibrator=hcal, screen_w=4096, screen_h=1152, enabled=True, gaze_jump=True, engage_mode="instant")

            # Gaze zone lock on hand raise -> 1-shot EV_ABS jump after 5 deliberate frames
            for t in (1.00, 1.02, 1.04, 1.06, 1.08):
                st = ctl.update(RawSightObservation(ts=t, hand_nx=0.32, hand_ny=0.50, hand_conf=0.96), (0.08, 0.50), t)
            self.assertEqual(st, "gaze_jump")
            self.assertEqual(abs_p.moves, [(0.08, 0.50)])
            self.assertEqual(len(rel_m.moves), 0)

            # Full-screen reach: sweeping across comfort box reaches far right (> 0.80) using PURE EV_REL (zero extra abs moves!)
            t = 1.10
            for i in range(1, 20):
                t += 0.017
                ctl.update(RawSightObservation(ts=t, hand_nx=0.32 + i * 0.02, hand_ny=0.50, hand_conf=0.96), (0.08, 0.50), t)
            self.assertEqual(len(abs_p.moves), 1)
            self.assertGreater(len(rel_m.moves), 5)
            assert ctl.fine_xy is not None
            self.assertGreater(ctl.fine_xy[0], 0.80)  # Breaks past old +/-720px cage to reach full 4096px monitor!

            # 2-frame glitchy fist MUST NOT fire right-click or teleport cursor!
            for k in range(2):
                t += 0.017
                st_g = ctl.update(RawSightObservation(ts=t, hand_nx=0.70, hand_ny=0.50, hand_conf=0.96, fist_clutch=True), (0.10, 0.50), t)
                self.assertNotEqual(st_g, "right_click")
            t += 0.017
            ctl.update(RawSightObservation(ts=t, hand_nx=0.70, hand_ny=0.50, hand_conf=0.96, fist_clutch=False), (0.10, 0.50), t)
            self.assertEqual(len(abs_p.moves), 1)
            self.assertEqual(rel_m.clicks, [])

            # Deliberate Fist squeeze (>=10 consecutive frames) fires crisp Right Click!
            t += 0.60
            for k in range(10):
                t += 0.017
                st_f = ctl.update(RawSightObservation(ts=t, hand_nx=0.50, hand_ny=0.50, hand_conf=0.96, fist_clutch=True), (0.85, 0.45), t)
            self.assertEqual(st_f, "right_click")
            self.assertIn(("right", 1), rel_m.clicks)
            # Holding fist stays frozen (no duplicate right clicks!) until hand opens
            t += 0.017
            ctl.update(RawSightObservation(ts=t, hand_nx=0.50, hand_ny=0.50, hand_conf=0.96, fist_clutch=True), (0.85, 0.45), t)
            self.assertEqual(rel_m.clicks.count(("right", 1)), 1)
            t += 0.017
            ctl.update(RawSightObservation(ts=t, hand_nx=0.50, hand_ny=0.50, hand_conf=0.96, fist_clutch=False), (0.85, 0.45), t)

            # Debounced tap click (2-frame press -> release) and hold drag (>=280ms)
            t += 0.05
            ctl.update(RawSightObservation(ts=t, hand_nx=0.50, hand_ny=0.50, hand_conf=0.96, pinch_strength=0.85), None, t)
            t += 0.02
            ctl.update(RawSightObservation(ts=t, hand_nx=0.50, hand_ny=0.50, hand_conf=0.96, pinch_strength=0.85), None, t)
            t += 0.04
            self.assertEqual(
                ctl.update(RawSightObservation(ts=t, hand_nx=0.50, hand_ny=0.50, hand_conf=0.96, pinch_strength=0.10), None, t),
                "click",
            )
            self.assertIn(("left", 1), rel_m.clicks)
            self.assertEqual(abs_p.clicks, [])

            # Hold drag
            t += 0.10
            ctl.update(RawSightObservation(ts=t, hand_nx=0.50, hand_ny=0.50, hand_conf=0.96, pinch_strength=0.85), None, t)
            t += 0.02
            ctl.update(RawSightObservation(ts=t, hand_nx=0.50, hand_ny=0.50, hand_conf=0.96, pinch_strength=0.85), None, t)
            t += 0.30
            self.assertEqual(
                ctl.update(RawSightObservation(ts=t, hand_nx=0.54, hand_ny=0.52, hand_conf=0.96, pinch_strength=0.85), None, t),
                "drag",
            )
            self.assertEqual(rel_m.left, [True])
            t += 0.03
            ctl.update(RawSightObservation(ts=t, hand_nx=0.54, hand_ny=0.52, hand_conf=0.96, pinch_strength=0.10), None, t)
            self.assertEqual(rel_m.left, [True, False])

            # Debounced 2-finger scroll (>=5 frames)
            for k in range(8):
                t += 0.02
                st_s = ctl.update(
                    RawSightObservation(ts=t, hand_nx=0.54, hand_ny=0.52 + k * 0.02, hand_conf=0.96, two_finger_scroll=True),
                    None,
                    t,
                )
            self.assertEqual(st_s, "scroll")
            self.assertGreaterEqual(len(rel_m.scrolls), 1)

            # Calibrating mode pauses OS cursor moves while streaming raw metrics
            moves_before = len(rel_m.moves)
            ctl.calibrating = True
            t += 0.02
            ctl.update(RawSightObservation(ts=t, hand_nx=0.62, hand_ny=0.42, hand_conf=0.96, pinch_dist=0.55), None, t)
            self.assertEqual(len(rel_m.moves), moves_before)
            self.assertAlmostEqual(ctl.metrics()["pinch_dist"], 0.55, places=2)

    def test_magnetic_aim_assist_pull_and_pre_pinch_snap(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            hcal = HandCalibrator(path=Path(td) / "hand_cal.json")
            abs_p, rel_m = FakeAbsPointer(), FakeRelMouse()
            ctl = HandTrackpadController(abs_p, rel_m, calibrator=hcal, screen_w=4096, screen_h=1152, enabled=True, gaze_jump=True, magnetic_snap=True, engage_mode="instant")
            for t in (1.00, 1.02, 1.04, 1.06, 1.08):
                ctl.update(RawSightObservation(ts=t, hand_nx=0.50, hand_ny=0.50, hand_conf=0.96), (0.50, 0.50), t)
            # Cursor anchored at (2048, 576). Control is 24px away at (2072, 576).
            ctrl_snap = {"cx": 2072, "cy": 576, "label": "Submit", "role": "push button"}
            ctl.update(
                RawSightObservation(ts=1.12, hand_nx=0.50, hand_ny=0.50, hand_conf=0.96),
                (0.50, 0.50),
                1.12,
                snapped=ctrl_snap,
            )
            self.assertTrue(ctl.snap_locked)
            self.assertEqual(ctl.snap_label, "Submit")
            self.assertGreater(len(rel_m.moves), 0)
            self.assertGreater(rel_m.moves[-1][0], 0)

            # Pre-pinch onset snaps the remaining distance straight onto (2072, 576) before freezing!
            st_pre = ctl.update(
                RawSightObservation(ts=1.16, hand_nx=0.50, hand_ny=0.50, hand_conf=0.96, pinch_strength=0.48),
                (0.50, 0.50),
                1.16,
                snapped=ctrl_snap,
            )
            self.assertEqual(st_pre, "freeze")
            assert ctl.fine_xy is not None
            self.assertAlmostEqual(ctl.fine_xy[0] * 4096.0, 2072.0, delta=1.5)
            self.assertAlmostEqual(ctl.fine_xy[1] * 1152.0, 576.0, delta=1.5)

    def test_ir_pccr_pupil_and_glint_extraction(self) -> None:
        # Synthetic 40x60 8-bit 850nm IR eye crop: mid-gray sclera, dark pupil at (38, 22), bright glint at (34, 19)
        img = np.full((40, 60), 42, dtype=np.uint8)
        yy, xx = np.indices(img.shape)
        pupil_mask = ((xx - 38) ** 2 + (yy - 22) ** 2) <= 25
        img[pupil_mask] = 6
        img[18:20, 33:35] = 190  # bright Purkinje specular glint
        prx, pry, pdx, pdy, glint_locked, conf = extract_pccr_from_eye_crop(img)
        self.assertTrue(glint_locked)
        self.assertGreater(conf, 0.70)
        self.assertAlmostEqual(prx, 38.0 / 59.0, delta=0.06)
        self.assertAlmostEqual(pry, 22.0 / 39.0, delta=0.06)
        self.assertGreater(pdx, 0.02)  # pupil is to the right of glint
        self.assertGreater(pdy, 0.02)  # pupil is below glint

    def test_parallel_hand_worker_lifecycle(self) -> None:
        if importlib.util.find_spec("mediapipe") is None:
            self.skipTest("mediapipe not installed in active Python environment")
        worker = ParallelHandWorker()
        if not worker.model_path.is_file():
            self.skipTest("hand_landmarker.task not installed")
        try:
            self.assertTrue(worker.start())
            blank = np.zeros((288, 512, 3), dtype=np.uint8)
            now = time.monotonic()
            worker.submit(blank, now)
            time.sleep(0.05)
            obs = RawSightObservation(ts=time.monotonic())
            worker.apply_latest(obs, obs.ts)
            self.assertIsNone(obs.hand_nx)
        finally:
            worker.stop()
            self.assertFalse(worker.active)

    def test_beard_and_face_touch_guard(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            hcal = HandCalibrator(path=Path(td) / "hand_cal.json")
            abs_p, rel_m = FakeAbsPointer(), FakeRelMouse()
            ctl = HandTrackpadController(abs_p, rel_m, calibrator=hcal, screen_w=4096, screen_h=1152, enabled=True, gaze_jump=True, engage_mode="instant")
            face_box = (0.42, 0.25, 0.58, 0.52)  # face_w=0.16, chin=0.52, beard zone down to ~0.69
            # Hand stroking beard right below chin at face depth (palm_scale=0.12 <= 0.16*0.98) MUST be ignored!
            for i in range(10):
                t = 1.0 + i * 0.02
                st = ctl.update(
                    RawSightObservation(
                        ts=t,
                        face_box=face_box,
                        hand_nx=0.50,
                        hand_ny=0.58,
                        hand_conf=0.96,
                        palm_scale=0.12,
                        pinch_strength=0.90,
                        fist_clutch=True,
                    ),
                    (0.50, 0.50),
                    t,
                )
                self.assertEqual(st, "idle")
                self.assertTrue(ctl.face_guard_active)
            self.assertEqual(abs_p.moves, [])
            self.assertEqual(rel_m.moves, [])
            self.assertEqual(rel_m.clicks, [])

            # Hand moved out to the side (clear of face/beard) engages cleanly!
            for i in range(5):
                t = 1.5 + i * 0.02
                st2 = ctl.update(
                    RawSightObservation(ts=t, face_box=face_box, hand_nx=0.76, hand_ny=0.58, hand_conf=0.96, palm_scale=0.13),
                    (0.50, 0.50),
                    t,
                )
            self.assertEqual(st2, "gaze_jump")
            self.assertFalse(ctl.face_guard_active)

    def test_wake_word_only_parser(self) -> None:
        self.assertEqual(gv.strip_wake_word("Ghosthand click that"), "click that")
        self.assertEqual(gv.strip_wake_word("Hey ghost hand, scroll down"), "scroll down")
        self.assertIsNone(gv.strip_wake_word("normal desk conversation"))
        self.assertEqual(gv.strip_modesty_wake_word("Hey Modesty, what is this error?"), "what is this error?")
        self.assertEqual(gv.strip_modesty_wake_word("Modesty summarize this"), "summarize this")
        self.assertIsNone(gv.strip_modesty_wake_word("hello world"))
        self.assertEqual(gv._clean_for_tts("Look at `foo()` and **bold** ```py\nx=1\n```"), "Look at foo() and bold")
        self.assertTrue(gv.is_background_noise_transcript("Yeah."))
        self.assertTrue(gv.is_background_noise_transcript("Thank you."))
        self.assertFalse(gv.is_background_noise_transcript("Check my email."))

    def test_hologram_bounds_shm_reader(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            p = Path(td) / "holo_rect"
            now = time.monotonic()
            p.write_bytes(struct.pack(SHM_HOLOGRAM_RECT_FMT, 4, 0.80, 0.65, 0.96, 0.94, 1, now))
            rdr = HologramBoundsReader(path=str(p))
            try:
                rect = rdr.read_rect(max_age_s=2.0)
                self.assertIsNotNone(rect)
                assert rect is not None
                self.assertAlmostEqual(rect[0], 0.80, places=3)
                self.assertAlmostEqual(rect[3], 0.94, places=3)
                # Hidden flag (0) returns None cleanly
                p.write_bytes(struct.pack(SHM_HOLOGRAM_RECT_FMT, 6, 0.80, 0.65, 0.96, 0.94, 0, now))
                self.assertIsNone(rdr.read_rect(max_age_s=2.0))
            finally:
                rdr.close()


if __name__ == "__main__":
    unittest.main()
