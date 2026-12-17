"""Personal Hand Comfort-Box & Pinch Distance Calibrator (`~/.modesty/ghosthand_hand_cal.json`).

Measures the user's real desk ergonomics:
  1. Comfort box [x0..x1, y0..y1] in normalized camera coordinates so moving comfortably
     sweeps 100% of the full monitor (e.g. 4096x1152) with zero invisible walls.
  2. Personal resting open-hand thumb-index / thumb-middle distance vs closed pinch distance
     so pinch-clicks never misfire on relaxed hands and trigger crisply on intentional pinches.
"""
from __future__ import annotations

import json
from pathlib import Path
from typing import Any

import numpy as np

from .ipc import DEFAULT_HAND_CALIBRATION_PATH


class HandCalibrator:
    """Persisted personal hand comfort-box and pinch-threshold calibration."""

    def __init__(self, path: Path = DEFAULT_HAND_CALIBRATION_PATH) -> None:
        self.path = path
        self.calibrated: bool = False
        self.box_x0: float = 0.26
        self.box_x1: float = 0.74
        self.box_y0: float = 0.30
        self.box_y1: float = 0.78
        self.open_pinch_dist: float = 0.54
        self.closed_pinch_dist: float = 0.18
        self.open_mid_dist: float = 0.52
        self.median_palm_scale: float = 0.14
        self._load()

    @property
    def box_w(self) -> float:
        return max(0.14, float(self.box_x1 - self.box_x0))

    @property
    def box_h(self) -> float:
        return max(0.10, float(self.box_y1 - self.box_y0))

    def score_pinch(self, raw_dist: float | None, fallback: float = 0.0) -> float:
        """Map raw thumb-index distance / palm_scale to calibrated [0..1] pinch strength."""
        if raw_dist is None or raw_dist <= 0.0:
            return max(0.0, min(1.0, float(fallback)))
        span = max(0.10, self.open_pinch_dist - self.closed_pinch_dist)
        # Keep top 22% near open posture strictly at 0.0 so resting wobble never pre-freezes!
        start = self.open_pinch_dist - 0.22 * span
        end = self.closed_pinch_dist + 0.10 * span
        denom = max(0.06, start - end)
        return max(0.0, min(1.0, (start - float(raw_dist)) / denom))

    def score_mid_pinch(self, raw_dist: float | None, fallback: float = 0.0) -> float:
        """Map raw thumb-middle distance / palm_scale to calibrated [0..1] right-click pinch."""
        if raw_dist is None or raw_dist <= 0.0:
            return max(0.0, min(1.0, float(fallback)))
        span = max(0.10, self.open_mid_dist - self.closed_pinch_dist)
        start = self.open_mid_dist - 0.24 * span
        end = self.closed_pinch_dist + 0.10 * span
        denom = max(0.06, start - end)
        return max(0.0, min(1.0, (start - float(raw_dist)) / denom))

    def fit_from_session(
        self,
        *,
        box_pts: list[tuple[float, float]],
        open_pinch_dists: list[float],
        closed_pinch_dists: list[float],
        open_mid_dists: list[float] | None = None,
        palm_scales: list[float] | None = None,
    ) -> dict[str, Any]:
        """Solve personal comfort box + pinch thresholds from wizard samples and save."""
        if len(box_pts) >= 8:
            xs = np.asarray([float(p[0]) for p in box_pts], dtype=np.float64)
            ys = np.asarray([float(p[1]) for p in box_pts], dtype=np.float64)
            x0, x1 = float(np.percentile(xs, 4)), float(np.percentile(xs, 96))
            y0, y1 = float(np.percentile(ys, 4)), float(np.percentile(ys, 96))
            if (x1 - x0) < 0.14:
                mid_x = 0.5 * (x0 + x1)
                x0, x1 = max(0.05, mid_x - 0.12), min(0.95, mid_x + 0.12)
            if (y1 - y0) < 0.10:
                mid_y = 0.5 * (y0 + y1)
                y0, y1 = max(0.05, mid_y - 0.09), min(0.95, mid_y + 0.09)
            self.box_x0 = max(0.02, min(0.85, x0))
            self.box_x1 = max(self.box_x0 + 0.14, min(0.98, x1))
            self.box_y0 = max(0.02, min(0.85, y0))
            self.box_y1 = max(self.box_y0 + 0.10, min(0.98, y1))

        if len(open_pinch_dists) >= 4:
            self.open_pinch_dist = float(np.clip(np.median(open_pinch_dists), 0.28, 1.20))
        if open_mid_dists and len(open_mid_dists) >= 4:
            self.open_mid_dist = float(np.clip(np.median(open_mid_dists), 0.28, 1.25))
        else:
            self.open_mid_dist = max(0.32, self.open_pinch_dist * 0.96)
        if len(closed_pinch_dists) >= 4:
            closed_med = float(np.clip(np.median(closed_pinch_dists), 0.04, 0.55))
            if (self.open_pinch_dist - closed_med) < 0.08:
                closed_med = max(0.06, self.open_pinch_dist - 0.18)
            self.closed_pinch_dist = closed_med
        if palm_scales and len(palm_scales) >= 4:
            self.median_palm_scale = float(np.clip(np.median(palm_scales), 0.055, 0.36))

        self.calibrated = True
        self._save()
        return {"ok": True, **self.summary()}

    def summary(self) -> dict[str, Any]:
        return {
            "calibrated": self.calibrated,
            "box": [round(self.box_x0, 3), round(self.box_y0, 3), round(self.box_x1, 3), round(self.box_y1, 3)],
            "box_w": round(self.box_w, 3),
            "box_h": round(self.box_h, 3),
            "open_pinch_dist": round(self.open_pinch_dist, 3),
            "closed_pinch_dist": round(self.closed_pinch_dist, 3),
            "open_mid_dist": round(self.open_mid_dist, 3),
            "median_palm_scale": round(self.median_palm_scale, 3),
        }

    def reset(self) -> None:
        self.calibrated = False
        self.box_x0, self.box_x1 = 0.26, 0.74
        self.box_y0, self.box_y1 = 0.30, 0.78
        self.open_pinch_dist = 0.54
        self.closed_pinch_dist = 0.18
        self.open_mid_dist = 0.52
        self.median_palm_scale = 0.14
        try:
            self.path.unlink(missing_ok=True)
        except Exception:
            pass

    def _save(self) -> None:
        try:
            self.path.parent.mkdir(parents=True, exist_ok=True)
            data = {
                "version": 1,
                "calibrated": self.calibrated,
                "box_x0": self.box_x0,
                "box_x1": self.box_x1,
                "box_y0": self.box_y0,
                "box_y1": self.box_y1,
                "open_pinch_dist": self.open_pinch_dist,
                "closed_pinch_dist": self.closed_pinch_dist,
                "open_mid_dist": self.open_mid_dist,
                "median_palm_scale": self.median_palm_scale,
            }
            self.path.write_text(json.dumps(data, indent=2), encoding="utf-8")
        except Exception:
            pass

    def _load(self) -> None:
        try:
            if not self.path.is_file():
                return
            d = json.loads(self.path.read_text(encoding="utf-8"))
            if int(d.get("version") or 0) != 1:
                return
            self.calibrated = bool(d.get("calibrated", False))
            self.box_x0 = float(d.get("box_x0", self.box_x0))
            self.box_x1 = float(d.get("box_x1", self.box_x1))
            self.box_y0 = float(d.get("box_y0", self.box_y0))
            self.box_y1 = float(d.get("box_y1", self.box_y1))
            self.open_pinch_dist = float(d.get("open_pinch_dist", self.open_pinch_dist))
            self.closed_pinch_dist = float(d.get("closed_pinch_dist", self.closed_pinch_dist))
            self.open_mid_dist = float(d.get("open_mid_dist", self.open_mid_dist))
            self.median_palm_scale = float(d.get("median_palm_scale", self.median_palm_scale))
        except Exception:
            self.calibrated = False
