"""Logitech BRIO 850nm Infrared (`/dev/video4`) Pupil-Center Corneal-Reflection (PCCR) tracker.

Runs passively alongside the BRIO RGB sensor (`/dev/video2`). Uses MediaPipe's eye ROIs to
locate the dark IR pupil centroid and bright corneal glint inside the co-located 340x340 IR
sensor, producing a lighting- and glare-invariant gaze delta that stabilizes RGB iris tracking.
"""
from __future__ import annotations

import math
import threading
import time
from dataclasses import dataclass
from typing import Any

import numpy as np

try:
    import cv2  # type: ignore
except Exception:
    cv2 = None


@dataclass
class IrGazeSample:
    ts: float = 0.0
    iris_x: float = 0.5
    iris_y: float = 0.5
    pccr_dx: float = 0.0
    pccr_dy: float = 0.0
    glint_locked: bool = False
    conf: float = 0.0


def extract_pccr_from_eye_crop(gray_crop: np.ndarray) -> tuple[float, float, float, float, bool, float]:
    """Extract normalized pupil center + Pupil-Center Corneal-Reflection vector from an IR eye crop.

    Returns: (pupil_rx, pupil_ry, pccr_dx, pccr_dy, glint_locked, confidence)
    """
    if gray_crop is None or gray_crop.ndim != 2:
        return 0.5, 0.5, 0.0, 0.0, False, 0.0
    h, w = gray_crop.shape
    if h < 8 or w < 12:
        return 0.5, 0.5, 0.0, 0.0, False, 0.0

    arr = gray_crop.astype(np.float32)
    # Focus search on the inner window to avoid eyebrow/eyelash shadows at edges
    y0, y1 = max(1, int(h * 0.18)), min(h - 1, int(h * 0.85))
    x0, x1 = max(1, int(w * 0.14)), min(w - 1, int(w * 0.86))
    inner_raw = arr[y0:y1, x0:x1]
    if inner_raw.size < 16:
        return 0.5, 0.5, 0.0, 0.0, False, 0.0

    p2, p95 = float(np.percentile(inner_raw, 2)), float(np.percentile(inner_raw, 95))
    dyn = p95 - p2
    if dyn < 6.0:
        return 0.5, 0.5, 0.0, 0.0, False, 0.0

    # 1. Dark pupil centroid (pixels near the darkest pupil core, weighted by darkness)
    norm = np.clip((inner_raw - p2) / dyn, 0.0, 1.0)
    dark_thresh = min(0.28, max(0.16, float(np.percentile(norm, 12))))
    dark_mask = norm <= dark_thresh
    if int(np.count_nonzero(dark_mask)) < 4:
        return 0.5, 0.5, 0.0, 0.0, False, 0.0
    weights = np.where(dark_mask, np.maximum(0.01, 1.0 - norm), 0.0)
    wsum = float(weights.sum())
    if wsum <= 1e-6:
        return 0.5, 0.5, 0.0, 0.0, False, 0.0
    yy, xx = np.indices(inner_raw.shape, dtype=np.float32)
    px = (float((xx * weights).sum()) / wsum) + x0
    py = (float((yy * weights).sum()) / wsum) + y0
    pupil_rx = max(0.0, min(1.0, px / float(max(1, w - 1))))
    pupil_ry = max(0.0, min(1.0, py / float(max(1, h - 1))))

    # 2. Bright corneal glint (Purkinje specular reflection on raw unclipped intensities!)
    p90 = float(np.percentile(inner_raw, 90))
    peak = float(inner_raw.max())
    mean_v = float(inner_raw.mean())
    std_v = float(inner_raw.std())
    glint_thresh = max(p90 + 10.0, mean_v + 2.6 * std_v)
    bright_mask = (inner_raw >= glint_thresh) & (inner_raw >= (p90 + 0.45 * max(0.0, peak - p90)))
    glint_cnt = int(np.count_nonzero(bright_mask))
    glint_locked = (peak - p90) >= 10.0 and 1 <= glint_cnt <= max(18, int(inner_raw.size * 0.06))
    if glint_locked:
        bw = np.where(bright_mask, np.maximum(0.01, inner_raw - p90), 0.0)
        bsum = float(bw.sum())
        gx = (float((xx * bw).sum()) / bsum) + x0
        gy = (float((yy * bw).sum()) / bsum) + y0
        pccr_dx = (px - gx) / float(max(1, w))
        pccr_dy = (py - gy) / float(max(1, h))
        conf = min(0.95, 0.65 + min(0.30, (peak - p2) / 80.0))
    else:
        pccr_dx = pupil_rx - 0.5
        pccr_dy = pupil_ry - 0.5
        conf = min(0.60, 0.35 + min(0.25, dyn / 60.0))

    return pupil_rx, pupil_ry, pccr_dx, pccr_dy, glint_locked, conf


class BrioIrGazeTracker:
    """Background reader for Logitech BRIO's 850nm IR sensor (`/dev/video4`)."""

    def __init__(self, device_index: int = 4) -> None:
        self.device_index = int(device_index)
        self.active = False
        self.error: str | None = None
        self.frames = 0
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self._lock = threading.Lock()
        self._eye_boxes: list[tuple[float, float, float, float]] | None = None
        self._last_sample = IrGazeSample()

    def update_eye_boxes(self, boxes: list[tuple[float, float, float, float]] | None) -> None:
        """Supply normalized [(x0, y0, x1, y1), ...] eye bounding boxes from RGB FaceLandmarker."""
        with self._lock:
            self._eye_boxes = list(boxes) if boxes else None

    def get_sample(self, max_age_s: float = 0.25) -> IrGazeSample | None:
        with self._lock:
            s = self._last_sample
        if s.conf <= 0.1 or (time.monotonic() - s.ts) > max_age_s:
            return None
        return s

    def start(self) -> None:
        if cv2 is None:
            self.error = "cv2 unavailable"
            return
        self._thread = threading.Thread(target=self._run, daemon=True)
        self._thread.start()

    def stop(self) -> None:
        self._stop.set()
        if self._thread is not None:
            self._thread.join(timeout=1.5)

    def _run(self) -> None:
        cap = cv2.VideoCapture(self.device_index, cv2.CAP_V4L2) if hasattr(cv2, "CAP_V4L2") else cv2.VideoCapture(self.device_index)
        if not cap.isOpened():
            self.error = f"IR camera /dev/video{self.device_index} not openable"
            return
        cap.set(cv2.CAP_PROP_CONVERT_RGB, 0)
        cap.set(cv2.CAP_PROP_BUFFERSIZE, 1)
        self.active = True
        self.error = None
        try:
            while not self._stop.is_set():
                ok, frame = cap.read()
                if not ok or frame is None:
                    time.sleep(0.03)
                    continue
                if frame.ndim == 3:
                    gray = frame[:, :, 0]
                else:
                    gray = frame
                self.frames += 1
                with self._lock:
                    boxes = self._eye_boxes
                if not boxes:
                    time.sleep(0.015)
                    continue
                ih, iw = gray.shape[:2]
                # BRIO IR sensor is square (340x340, narrower horizontal FOV ~0.72 of 16:9 RGB center crop)
                rxs, rys, dxs, dys, confs = [], [], [], [], []
                any_glint = False
                for (bx0, by0, bx1, by1) in boxes[:2]:
                    # Map 16:9 RGB normalized X into centered square IR FOV
                    ix0 = max(0, min(iw - 2, int(((bx0 - 0.5) * 1.38 + 0.5) * iw)))
                    ix1 = max(ix0 + 1, min(iw, int(((bx1 - 0.5) * 1.38 + 0.5) * iw)))
                    iy0 = max(0, min(ih - 2, int(by0 * ih)))
                    iy1 = max(iy0 + 1, min(ih, int(by1 * ih)))
                    crop = gray[iy0:iy1, ix0:ix1]
                    prx, pry, pdx, pdy, gl, cf = extract_pccr_from_eye_crop(crop)
                    if cf > 0.25:
                        rxs.append(prx)
                        rys.append(pry)
                        dxs.append(pdx)
                        dys.append(pdy)
                        confs.append(cf)
                        any_glint = any_glint or gl
                if confs:
                    sample = IrGazeSample(
                        ts=time.monotonic(),
                        iris_x=float(np.mean(rxs)),
                        iris_y=float(np.mean(rys)),
                        pccr_dx=float(np.mean(dxs)),
                        pccr_dy=float(np.mean(dys)),
                        glint_locked=any_glint,
                        conf=float(np.mean(confs)),
                    )
                    with self._lock:
                        self._last_sample = sample
        except Exception as err:
            self.error = str(err)
        finally:
            self.active = False
            cap.release()
