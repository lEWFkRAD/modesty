#!/usr/bin/env python3
"""Ghosthand Sight (`ghosthand_sight.py`) — real-time webcam Eye-Gaze & Hand-Pointing tracker.

Powered by Google MediaPipe Tasks (`FaceLandmarker` 478 3D landmarks + Iris 468/473 +
3D Head Pose Matrix + Eye Blendshapes + `HandLandmarker` 21 3D joints) with automatic
fallback to OpenCV if MediaPipe models are absent.

Features:
  - 6D Gaze Vector: [iris_x, iris_y, head_yaw, head_pitch, blend_lr, blend_ud]
    mapped to screen [0, 1]^2 via 5/9-point polynomial ridge regression with
    multi-frame averaging on each calibration point (blink-proof!).
  - 21-Joint Hand Tracking: zero false skin triggers, index-finger pointing ray,
    palm-normalized thumb-index pinch click/hold, and 5-finger open-palm stop.
  - One-Euro adaptive filter: ultra-smooth at fixation, zero lag during saccades.
  - Pushes 30-60 Hz fused pointer state to Ghosthand (`POST :8767/pointer/update`)
    and serves `/health`, `/pointer`, `/preview.jpg`, `/mode`, `/calibrate/*` on `:8769`.
"""
from __future__ import annotations

import argparse
import collections
import fcntl
import glob
import http.client
import http.server
import json
import math
import mmap
import os
import re
import select
import signal
import socketserver
import struct
import subprocess
import threading
import time
import urllib.parse
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

import numpy as np

try:
    import cv2  # type: ignore
except Exception:
    cv2 = None

DEFAULT_CAMERA = 0
DEFAULT_GHOSTHAND_URL = "http://127.0.0.1:8767"
DEFAULT_PORT = 8769
DEFAULT_CALIBRATION_PATH = Path.home() / ".modesty" / "ghosthand_gaze_cal.json"
DEFAULT_AUX_CALIBRATION_PATH = Path.home() / ".modesty" / "ghosthand_gaze_cal_aux.json"
DEFAULT_MODEL_DIR = Path.home() / ".modesty" / "models" / "sight"
OVERLAY_SCRIPT = Path(__file__).resolve().parent / "ghosthand_overlay.py"
SHM_POINTER_PATH = "/dev/shm/ghosthand_sight_ptr"
# Lock-free 40-byte seqlock struct: seq(I), nx(f), ny(f), conf(f), pinch(f), src(B), gest(B), flags(H), ts(d), voice_ts(d)
SHM_POINTER_FMT = "<IffffBBHdd"
SHM_POINTER_SIZE = struct.calcsize(SHM_POINTER_FMT)


def detect_screen_geometry() -> tuple[int, int]:
    """Auto-detect physical monitor width x height (e.g. 4096x1152 on 49" 32:9)."""
    try:
        env_w = int(os.environ.get("SIGHT_SCREEN_W") or 0)
        env_h = int(os.environ.get("SIGHT_SCREEN_H") or 0)
        if env_w > 0 and env_h > 0:
            return env_w, env_h
    except ValueError:
        pass
    try:
        env = os.environ.copy()
        env.setdefault("DISPLAY", ":0")
        out = subprocess.check_output(["xrandr", "--listmonitors"], env=env, text=True, timeout=2.0)
        m = re.search(r"(\d+)/\d+x(\d+)/\d+", out)
        if m:
            return int(m.group(1)), int(m.group(2))
    except Exception:
        pass
    return 1920, 1080


def resolve_graphical_env() -> dict[str, str]:
    """Resolve user's active Wayland/X11 session env so overlay launches on the real monitor."""
    env = os.environ.copy()
    try:
        out = subprocess.check_output(["systemctl", "--user", "show-environment"], text=True, timeout=2.0)
        for line in out.splitlines():
            if "=" in line:
                k, v = line.split("=", 1)
                if k in ("DISPLAY", "WAYLAND_DISPLAY", "XAUTHORITY", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS") and v.strip():
                    env[k] = v.strip()
    except Exception:
        pass
    env.setdefault("DISPLAY", ":0")
    return env


# ---------------------------------------------------------------------------
# 1. One-Euro Adaptive Low-Pass Filter (CHI 2012)
# ---------------------------------------------------------------------------

class OneEuroFilter1D:
    def __init__(self, min_cutoff: float = 1.2, beta: float = 0.05, d_cutoff: float = 1.0) -> None:
        self.min_cutoff = float(min_cutoff)
        self.beta = float(beta)
        self.d_cutoff = float(d_cutoff)
        self._x_prev: float | None = None
        self._dx_prev: float = 0.0
        self._t_prev: float | None = None

    @staticmethod
    def _alpha(cutoff: float, dt: float) -> float:
        tau = 1.0 / (2.0 * math.pi * max(cutoff, 1e-4))
        return 1.0 / (1.0 + tau / max(dt, 1e-4))

    def reset(self) -> None:
        self._x_prev = None
        self._dx_prev = 0.0
        self._t_prev = None

    def filter(self, x: float, t: float | None = None) -> float:
        now = time.monotonic() if t is None else float(t)
        if self._x_prev is None or self._t_prev is None:
            self._x_prev = float(x)
            self._dx_prev = 0.0
            self._t_prev = now
            return float(x)
        dt = max(1e-4, now - self._t_prev)
        dx = (float(x) - self._x_prev) / dt
        a_d = self._alpha(self.d_cutoff, dt)
        dx_hat = a_d * dx + (1.0 - a_d) * self._dx_prev
        cutoff = self.min_cutoff + self.beta * abs(dx_hat)
        a = self._alpha(cutoff, dt)
        x_hat = a * float(x) + (1.0 - a) * self._x_prev
        self._x_prev = x_hat
        self._dx_prev = dx_hat
        self._t_prev = now
        return x_hat


class OneEuroFilter2D:
    def __init__(self, min_cutoff: float = 1.2, beta: float = 0.05, d_cutoff: float = 1.0) -> None:
        self.fx = OneEuroFilter1D(min_cutoff=min_cutoff, beta=beta, d_cutoff=d_cutoff)
        self.fy = OneEuroFilter1D(min_cutoff=min_cutoff, beta=beta, d_cutoff=d_cutoff)

    def reset(self) -> None:
        self.fx.reset()
        self.fy.reset()

    def filter(self, x: float, y: float, t: float | None = None) -> tuple[float, float]:
        now = time.monotonic() if t is None else float(t)
        return self.fx.filter(x, now), self.fy.filter(y, now)


# ---------------------------------------------------------------------------
# 2. Ridge-Regression Screen Calibrator (6D gaze+head+blendshape -> [0, 1]^2)
# ---------------------------------------------------------------------------

class GazeCalibrator:
    """Drift-resistant ultrawide standardized Ridge + smooth Gaussian RBF calibrator.

    Uses ONLY translation-invariant 6D gaze+orientation features:
      [iris_x, iris_y, yaw, pitch, blend_lr, blend_ud]
    Intentionally excludes raw 2D head/nose pixel position so slouching, leaning,
    shifting in your chair, or looking away and turning back NEVER breaks calibration!
    Standardizing features BEFORE ridge eliminates center shrinkage (outer 30% reach),
    and a gentle Gaussian RBF residual layer (when >= 9 points) conforms smoothly to
    curved 49" 32:9 monitors. Supports instant 1-click recenter bias `(bias_x, bias_y)`.
    """

    FEAT_DIM = 6
    PHI_DIM = 7
    # Physical minimum std floors [iris_x, iris_y, yaw, pitch, blr, bud]:
    # Prevents low-variance calibration axes (especially head pitch!) from exploding
    # when you tilt or nod your head differently after calibration.
    MIN_STD = np.array([0.06, 0.04, 0.12, 0.12, 0.20, 0.12], dtype=np.float64)
    # Exclude pitch (idx 3) from RBF distance so tilting/nodding never kills the RBF warp
    RBF_MASK = np.array([1.0, 1.0, 1.0, 0.0, 1.0, 1.0], dtype=np.float64)

    def __init__(self, path: Path = DEFAULT_CALIBRATION_PATH, ridge_lambda: float = 8e-2) -> None:
        self.path = path
        self.ridge_lambda = float(ridge_lambda)
        self._samples: list[tuple[list[float], tuple[float, float]]] = []
        self._mean: np.ndarray | None = None
        self._std: np.ndarray | None = None
        self._wx: np.ndarray | None = None
        self._wy: np.ndarray | None = None
        self._rbf_z: np.ndarray | None = None
        self._rbf_wx: np.ndarray | None = None
        self._rbf_wy: np.ndarray | None = None
        self._rbf_sigma: float = 1.5
        self.bias_x: float = 0.0
        self.bias_y: float = 0.0
        self.rmse: float | None = None
        self.load()

    @classmethod
    def _pad_feat(cls, feat: list[float]) -> list[float]:
        out = [float(v) for v in feat[: cls.FEAT_DIM]]
        defaults = [0.5, 0.5, 0.0, 0.0, 0.0, 0.0]
        while len(out) < cls.FEAT_DIM:
            out.append(defaults[len(out)])
        return out

    def add_sample(self, feat: list[float], screen_nx: float, screen_ny: float) -> int:
        self._samples.append((self._pad_feat(feat), (float(screen_nx), float(screen_ny))))
        return len(self._samples)

    def reset(self) -> None:
        self._samples.clear()
        self._mean = None
        self._std = None
        self._wx = None
        self._wy = None
        self._rbf_z = None
        self._rbf_wx = None
        self._rbf_wy = None
        self.bias_x = 0.0
        self.bias_y = 0.0
        self.rmse = None
        try:
            if self.path.exists():
                self.path.unlink()
        except OSError:
            pass

    def recenter(self, feat: list[float], target_nx: float = 0.5, target_ny: float = 0.5) -> dict[str, Any]:
        """Instant 1-point zero-drift bias adjustment without redoing full calibration."""
        if not self.calibrated:
            return {"ok": False, "error": "not calibrated yet"}
        old_bx, old_by = self.bias_x, self.bias_y
        self.bias_x, self.bias_y = 0.0, 0.0
        px, py = self.predict(feat)
        self.bias_x = max(-0.25, min(0.25, float(target_nx) - px))
        self.bias_y = max(-0.25, min(0.25, float(target_ny) - py))
        if abs(self.bias_x - old_bx) > 1e-4 or abs(self.bias_y - old_by) > 1e-4:
            self.save()
        return {"ok": True, "bias_x": round(self.bias_x, 4), "bias_y": round(self.bias_y, 4)}

    def solve(self) -> dict[str, Any]:
        if len(self._samples) < 4:
            return {"ok": False, "error": f"need at least 4 calibration points (have {len(self._samples)})"}
        F = np.asarray([f for f, _ in self._samples], dtype=np.float64)
        yx = np.array([pt[0] for _, pt in self._samples], dtype=np.float64)
        yy = np.array([pt[1] for _, pt in self._samples], dtype=np.float64)

        mean = F.mean(axis=0)
        std_raw = F.std(axis=0)
        std = np.where(std_raw > 1e-4, np.maximum(std_raw, self.MIN_STD), 1.0)
        Z = (F - mean) / std
        Z[:, std_raw <= 1e-4] = 0.0

        X = np.hstack([np.ones((len(self._samples), 1), dtype=np.float64), Z])
        # Stronger regularization on head-tilt axes that barely varied during calibration
        reg_diag = np.full(X.shape[1], self.ridge_lambda, dtype=np.float64)
        reg_diag[0] = 0.0
        for i in range(self.FEAT_DIM):
            if std_raw[i] < self.MIN_STD[i]:
                reg_diag[i + 1] = self.ridge_lambda * 4.0
        A = X.T @ X + np.diag(reg_diag)
        wx = np.linalg.solve(A, X.T @ yx)
        wy = np.linalg.solve(A, X.T @ yy)

        pred_x = X @ wx
        pred_y = X @ wy

        # Smooth Gaussian RBF residual layer (pitch-invariant via RBF_MASK!)
        rbf_z = None
        rbf_wx = None
        rbf_wy = None
        rbf_sigma = 1.5
        if len(self._samples) >= 9:
            Zm = Z * self.RBF_MASK
            diff = Zm[:, None, :] - Zm[None, :, :]
            d2 = np.sum(diff * diff, axis=2)
            pos_d = np.sqrt(d2[d2 > 1e-8])
            rbf_sigma = float(max(1.2, float(np.median(pos_d)) * 0.95)) if pos_d.size else 1.5
            K = np.exp(-0.5 * d2 / (rbf_sigma ** 2))
            K_reg = K + np.eye(len(self._samples), dtype=np.float64) * 0.45
            rx = yx - pred_x
            ry = yy - pred_y
            rbf_wx = np.linalg.solve(K_reg, rx)
            rbf_wy = np.linalg.solve(K_reg, ry)
            rbf_z = Zm
            pred_x = pred_x + K @ rbf_wx
            pred_y = pred_y + K @ rbf_wy

        self._mean = mean
        self._std = np.where(std_raw > 1e-4, np.maximum(std_raw, self.MIN_STD), 1e9)
        self._wx = wx
        self._wy = wy
        self._rbf_z = rbf_z
        self._rbf_wx = rbf_wx
        self._rbf_wy = rbf_wy
        self._rbf_sigma = rbf_sigma
        self.bias_x = 0.0
        self.bias_y = 0.0

        err = np.sqrt((pred_x - yx) ** 2 + (pred_y - yy) ** 2)
        self.rmse = float(np.sqrt(np.mean(err ** 2)))
        self.save()
        return {"ok": True, "samples": len(self._samples), "rmse_norm": round(self.rmse, 4)}

    def predict_raw(self, feat: list[float]) -> tuple[float, float]:
        """Return UNCLAMPED (nx, ny) so off-screen/keyboard glances (ny > 1.12) can be rejected."""
        if self._wx is not None and self._wy is not None and self._mean is not None and self._std is not None:
            f = np.asarray(self._pad_feat(feat), dtype=np.float64)
            z = np.clip((f - self._mean) / self._std, -2.8, 2.8)
            nx = float(self._wx[0] + np.dot(z, self._wx[1:]))
            ny = float(self._wy[0] + np.dot(z, self._wy[1:]))
            if self._rbf_z is not None and self._rbf_wx is not None and self._rbf_wy is not None:
                zm = z * self.RBF_MASK
                d2 = np.sum((self._rbf_z - zm) ** 2, axis=1)
                k = np.exp(-0.5 * d2 / (self._rbf_sigma ** 2))
                nx += float(np.dot(k, self._rbf_wx))
                ny += float(np.dot(k, self._rbf_wy))
            nx += self.bias_x
            ny += self.bias_y
            return nx, ny
        ix, iy, yaw, pitch, blr, bud = self._pad_feat(feat)
        nx = 0.5 + (0.5 - ix) * 1.9 + blr * 0.45 - yaw * 0.85
        ny = 0.5 + (iy - 0.5) * 2.1 + bud * 0.45 - pitch * 0.85
        return nx, ny

    def predict(self, feat: list[float]) -> tuple[float, float]:
        nx, ny = self.predict_raw(feat)
        return max(0.0, min(1.0, nx)), max(0.0, min(1.0, ny))

    @property
    def calibrated(self) -> bool:
        return self._wx is not None and self._wy is not None and self._mean is not None

    def save(self) -> None:
        if self._wx is None or self._wy is None or self._mean is None or self._std is None:
            return
        try:
            self.path.parent.mkdir(parents=True, exist_ok=True)
            payload: dict[str, Any] = {
                "v": 3,
                "mean": self._mean.tolist(),
                "std": self._std.tolist(),
                "wx": self._wx.tolist(),
                "wy": self._wy.tolist(),
                "bias_x": self.bias_x,
                "bias_y": self.bias_y,
                "rmse": self.rmse,
                "samples": len(self._samples),
            }
            if self._rbf_z is not None and self._rbf_wx is not None and self._rbf_wy is not None:
                payload["rbf_z"] = self._rbf_z.tolist()
                payload["rbf_wx"] = self._rbf_wx.tolist()
                payload["rbf_wy"] = self._rbf_wy.tolist()
                payload["rbf_sigma"] = self._rbf_sigma
            self.path.write_text(json.dumps(payload, indent=2), encoding="utf-8")
        except OSError:
            pass

    def load(self) -> None:
        try:
            if not self.path.exists():
                return
            data = json.loads(self.path.read_text(encoding="utf-8"))
            if data.get("v") != 3:
                return
            mean = np.array(data["mean"], dtype=np.float64)
            std = np.array(data["std"], dtype=np.float64)
            wx = np.array(data["wx"], dtype=np.float64)
            wy = np.array(data["wy"], dtype=np.float64)
            if mean.shape == (self.FEAT_DIM,) and std.shape == (self.FEAT_DIM,) and wx.shape == (self.PHI_DIM,) and wy.shape == (self.PHI_DIM,):
                self._mean = mean
                self._std = np.maximum(std, self.MIN_STD)
                self._wx = wx
                self._wy = wy
                self.bias_x = float(data.get("bias_x") or 0.0)
                self.bias_y = float(data.get("bias_y") or 0.0)
                self.rmse = float(data.get("rmse") or 0.0)
                if "rbf_z" in data and "rbf_wx" in data and "rbf_wy" in data:
                    self._rbf_z = np.array(data["rbf_z"], dtype=np.float64) * self.RBF_MASK
                    self._rbf_wx = np.array(data["rbf_wx"], dtype=np.float64)
                    self._rbf_wy = np.array(data["rbf_wy"], dtype=np.float64)
                    self._rbf_sigma = float(data.get("rbf_sigma") or 1.5)
        except Exception:
            pass


# ---------------------------------------------------------------------------
# 3. Vision Detectors: MediaPipe Tasks (Primary) + OpenCV Fallback
# ---------------------------------------------------------------------------

@dataclass
class RawSightObservation:
    ts: float = 0.0
    gaze_feat: list[float] | None = None  # [iris_x, iris_y, yaw, pitch, blend_lr, blend_ud]
    gaze_conf: float = 0.0
    blink_score: float = 0.0
    hand_nx: float | None = None
    hand_ny: float | None = None
    hand_conf: float = 0.0
    pinch_strength: float = 0.0
    open_palm: bool = False
    pointing: bool = False
    backend: str = "mediapipe-tasks"
    debug_pts: dict[str, Any] = field(default_factory=dict, repr=False)


class MediaPipeTasksSightDetector:
    """High-FPS Google MediaPipe Tasks detector with dynamic full-res Face ROI cropping
    (4x faster with identical 1080p iris resolution) + adaptive-rate downscaled Hand tracking."""

    def __init__(self, model_dir: Path = DEFAULT_MODEL_DIR, *, run_hands: bool = True) -> None:
        self.available = False
        self.run_hands = bool(run_hands)
        self._face_lm: Any = None
        self._hand_lm: Any = None
        self._mp: Any = None
        self._ts_ms = 0
        self._face_roi: tuple[int, int, int, int] | None = None
        self._hand_frame_idx = 0
        self._last_hand_seen_ts = 0.0
        self._last_hand_obs: tuple[float | None, float | None, float, float, bool, bool, Any] | None = None
        self.error: str | None = None
        face_model = model_dir / "face_landmarker.task"
        hand_model = model_dir / "hand_landmarker.task"
        if not face_model.is_file() or (self.run_hands and not hand_model.is_file()):
            self.error = f"missing .task models in {model_dir}"
            return
        try:
            import mediapipe as mp  # type: ignore
            from mediapipe.tasks import python as mp_python  # type: ignore
            from mediapipe.tasks.python import vision  # type: ignore

            self._mp = mp
            self._face_lm = vision.FaceLandmarker.create_from_options(
                vision.FaceLandmarkerOptions(
                    base_options=mp_python.BaseOptions(model_asset_path=str(face_model)),
                    running_mode=vision.RunningMode.VIDEO,
                    num_faces=1,
                    min_face_detection_confidence=0.4,
                    min_face_presence_confidence=0.4,
                    min_tracking_confidence=0.4,
                    output_face_blendshapes=True,
                    output_facial_transformation_matrixes=True,
                )
            )
            if self.run_hands:
                self._hand_lm = vision.HandLandmarker.create_from_options(
                    vision.HandLandmarkerOptions(
                        base_options=mp_python.BaseOptions(model_asset_path=str(hand_model)),
                        running_mode=vision.RunningMode.VIDEO,
                        num_hands=1,
                        min_hand_detection_confidence=0.45,
                        min_hand_presence_confidence=0.45,
                        min_tracking_confidence=0.45,
                    )
                )
            self.available = True
        except Exception as err:
            self.error = str(err)
            self.available = False

    def process(self, bgr: np.ndarray, *, force_hands: bool = False) -> RawSightObservation:
        obs = RawSightObservation(ts=time.monotonic(), backend="mediapipe-tasks")
        if not self.available or cv2 is None or bgr is None or bgr.size == 0:
            return obs

        fh, fw = bgr.shape[:2]
        self._ts_ms = max(self._ts_ms + 1, int(obs.ts * 1000))

        # --- 1) Stationary Fixed-Frame FaceLandmarker (keeps RunningMode.VIDEO tracker & focal length 100% stable!) ---
        face_rgb = cv2.cvtColor(bgr, cv2.COLOR_BGR2RGB)
        cw, ch = fw, fh
        face_mp_img = self._mp.Image(image_format=self._mp.ImageFormat.SRGB, data=face_rgb)
        fres = self._face_lm.detect_for_video(face_mp_img, self._ts_ms)
        if fres.face_landmarks:
            lm = fres.face_landmarks[0]
            if len(lm) >= 478:
                def eye_ratio_local(inner: int, outer: int, top: int, bot: int, iris: int) -> tuple[float, float]:
                    ex = lm[outer].x - lm[inner].x
                    ey = lm[outer].y - lm[inner].y
                    elen2 = max(1e-8, ex * ex + ey * ey)
                    rx = ((lm[iris].x - lm[inner].x) * ex + (lm[iris].y - lm[inner].y) * ey) / elen2
                    vx = lm[bot].x - lm[top].x
                    vy = lm[bot].y - lm[top].y
                    vlen2 = max(1e-8, vx * vx + vy * vy)
                    ry = ((lm[iris].x - lm[top].x) * vx + (lm[iris].y - lm[top].y) * vy) / vlen2
                    return max(-0.2, min(1.2, rx)), max(-0.2, min(1.2, ry))

                lx, ly = eye_ratio_local(33, 133, 159, 145, 468)
                rx, ry = eye_ratio_local(362, 263, 386, 374, 473)
                iris_x = (lx + rx) * 0.5
                iris_y = (ly + ry) * 0.5

                yaw, pitch = 0.0, 0.0
                if fres.facial_transformation_matrixes:
                    mat = np.asarray(fres.facial_transformation_matrixes[0], dtype=np.float64)
                    if mat.shape == (4, 4):
                        yaw = float(math.atan2(mat[0, 2], max(1e-5, abs(float(mat[2, 2])))))
                        pitch = float(math.asin(max(-1.0, min(1.0, float(mat[1, 2])))))

                blr, bud, blink_score = 0.0, 0.0, 0.0
                if fres.face_blendshapes:
                    bs = {c.category_name: float(c.score) for c in fres.face_blendshapes[0]}
                    look_right = 0.5 * (bs.get("eyeLookOutRight", 0.0) + bs.get("eyeLookInLeft", 0.0))
                    look_left = 0.5 * (bs.get("eyeLookOutLeft", 0.0) + bs.get("eyeLookInRight", 0.0))
                    look_down = 0.5 * (bs.get("eyeLookDownLeft", 0.0) + bs.get("eyeLookDownRight", 0.0))
                    look_up = 0.5 * (bs.get("eyeLookUpLeft", 0.0) + bs.get("eyeLookUpRight", 0.0))
                    blr = look_right - look_left
                    bud = look_down - look_up
                    blink_score = max(bs.get("eyeBlinkLeft", 0.0), bs.get("eyeBlinkRight", 0.0))

                # Head-roll derotation: tilting head sideways (ear-to-shoulder) keeps gaze X/Y aligned with monitor!
                roll = math.atan2(
                    (lm[263].y - lm[33].y) * float(ch),
                    max(1e-5, (lm[263].x - lm[33].x) * float(cw)),
                )
                if abs(roll) > 0.03 and abs(roll) < 0.85:
                    cr_r, sr_r = math.cos(-roll), math.sin(-roll)
                    dix, diy = iris_x - 0.5, iris_y - 0.5
                    iris_x = 0.5 + (dix * cr_r - diy * sr_r)
                    iris_y = 0.5 + (dix * sr_r + diy * cr_r)
                    n_blr = blr * cr_r - bud * sr_r
                    n_bud = blr * sr_r + bud * cr_r
                    blr, bud = n_blr, n_bud

                obs.gaze_feat = [iris_x, iris_y, yaw, pitch, blr, bud]
                obs.gaze_conf = 0.94
                obs.blink_score = blink_score
                obs.debug_pts["irises"] = [(lm[468].x, lm[468].y), (lm[473].x, lm[473].y)]

        # --- 2) Adaptive-Rate Downscaled Hand Tracking (16x fewer pixels + 15Hz idle -> 60Hz instant lock!) ---
        if self.run_hands and self._hand_lm is not None:
            self._hand_frame_idx += 1
            hand_active = force_hands or ((obs.ts - self._last_hand_seen_ts) <= 1.2)
            run_now = hand_active or (self._hand_frame_idx % 4 == 0)
            if run_now:
                hw = 480
                hh = max(180, int(round(fh * (hw / float(max(1, fw))))))
                small_h = cv2.resize(bgr, (hw, hh), interpolation=cv2.INTER_LINEAR)
                hand_rgb = cv2.cvtColor(small_h, cv2.COLOR_BGR2RGB)
                hand_mp_img = self._mp.Image(image_format=self._mp.ImageFormat.SRGB, data=hand_rgb)
                hres = self._hand_lm.detect_for_video(hand_mp_img, self._ts_ms)
                if hres.hand_landmarks:
                    self._last_hand_seen_ts = obs.ts
                    hlm = hres.hand_landmarks[0]
                    wrist = hlm[0]
                    thumb_tip = hlm[4]
                    idx_mcp, idx_pip, idx_tip = hlm[5], hlm[6], hlm[8]
                    mid_mcp, mid_pip, mid_tip = hlm[9], hlm[10], hlm[12]
                    ring_pip, ring_tip = hlm[14], hlm[16]
                    pinky_pip, pinky_tip = hlm[18], hlm[20]

                    palm_scale = max(1e-4, math.hypot(idx_mcp.x - wrist.x, idx_mcp.y - wrist.y))
                    pinch_dist = math.hypot(thumb_tip.x - idx_tip.x, thumb_tip.y - idx_tip.y) / palm_scale
                    obs.pinch_strength = max(0.0, min(1.0, (0.44 - pinch_dist) / 0.24))

                    ext_index = idx_tip.y < idx_pip.y
                    ext_mid = mid_tip.y < mid_pip.y
                    ext_ring = ring_tip.y < ring_pip.y
                    ext_pinky = pinky_tip.y < pinky_pip.y
                    obs.open_palm = ext_index and ext_mid and ext_ring and ext_pinky and obs.pinch_strength < 0.22
                    obs.pointing = (not obs.open_palm)

                    anchor_x = 1.0 - (idx_mcp.x * 0.65 + mid_mcp.x * 0.35)
                    anchor_y = idx_mcp.y * 0.65 + mid_mcp.y * 0.35
                    obs.hand_nx = max(0.0, min(1.0, anchor_x))
                    obs.hand_ny = max(0.0, min(1.0, anchor_y))
                    obs.hand_conf = 0.96
                    obs.debug_pts["hand"] = [(p.x, p.y) for p in hlm]
                    self._last_hand_obs = (
                        obs.hand_nx, obs.hand_ny, obs.hand_conf, obs.pinch_strength,
                        obs.open_palm, obs.pointing, obs.debug_pts["hand"],
                    )
                else:
                    self._last_hand_obs = None
            elif self._last_hand_obs is not None and (obs.ts - self._last_hand_seen_ts) <= 0.2:
                obs.hand_nx, obs.hand_ny, obs.hand_conf, obs.pinch_strength, obs.open_palm, obs.pointing, hpts = self._last_hand_obs
                obs.debug_pts["hand"] = hpts

        return obs


class OpenCvSightDetector:
    """Fallback detector if MediaPipe Tasks is not installed."""

    def __init__(self) -> None:
        self.available = cv2 is not None
        self._face_cascade = None
        if cv2 is not None:
            haar_root = getattr(cv2, "data", None)
            base = getattr(haar_root, "haarcascades", "") if haar_root else ""
            face_xml = os.path.join(base, "haarcascade_frontalface_default.xml")
            if os.path.isfile(face_xml):
                self._face_cascade = cv2.CascadeClassifier(face_xml)

    def process(self, bgr: np.ndarray) -> RawSightObservation:
        obs = RawSightObservation(ts=time.monotonic(), backend="opencv-fallback")
        if cv2 is None or bgr is None or bgr.size == 0 or self._face_cascade is None:
            return obs
        h, w = bgr.shape[:2]
        gray = cv2.cvtColor(bgr, cv2.COLOR_BGR2GRAY)
        faces = self._face_cascade.detectMultiScale(gray, scaleFactor=1.15, minNeighbors=3, minSize=(60, 60))
        if len(faces) > 0:
            fx, fy, fw, fh = max(faces, key=lambda r: int(r[2]) * int(r[3]))
            hx = (fx + fw * 0.5) / float(max(1, w))
            hy = (fy + fh * 0.5) / float(max(1, h))
            obs.gaze_feat = [hx, hy, 0.5 - hx, 0.5 - hy, 0.0, 0.0]
            obs.gaze_conf = 0.45
        return obs


# ---------------------------------------------------------------------------
# 4. Multimodal Fusion State Machine + Multi-Frame Calibration Buffer
# ---------------------------------------------------------------------------

@dataclass
class SightState:
    nx: float = 0.5
    ny: float = 0.5
    confidence: float = 0.0
    source: str = "none"
    gaze_nx: float | None = None
    gaze_ny: float | None = None
    gaze_conf: float = 0.0
    hand_nx: float | None = None
    hand_ny: float | None = None
    hand_conf: float = 0.0
    gesture: str = "idle"
    pinch_strength: float = 0.0
    calibrated: bool = False
    mode: str = "eyes_pinch"
    backend: str = "mediapipe-tasks"
    ts: float = 0.0
    last_gaze_feat: list[float] | None = field(default=None, repr=False)

    def to_payload(self) -> dict[str, Any]:
        return {
            "nx": round(self.nx, 4),
            "ny": round(self.ny, 4),
            "confidence": round(self.confidence, 3),
            "source": self.source,
            "gaze": {"nx": round(self.gaze_nx, 4), "ny": round(self.gaze_ny, 4), "conf": round(self.gaze_conf, 3)}
            if self.gaze_nx is not None and self.gaze_ny is not None
            else None,
            "hand": {"nx": round(self.hand_nx, 4), "ny": round(self.hand_ny, 4), "conf": round(self.hand_conf, 3)}
            if self.hand_nx is not None and self.hand_ny is not None
            else None,
            "gesture": self.gesture,
            "pinch_strength": round(self.pinch_strength, 3),
            "calibrated": self.calibrated,
            "mode": self.mode,
            "backend": self.backend,
            "ts": round(self.ts, 3),
        }


class SightFusionEngine:
    """Fuses Eye Gaze + Air-Trackpad Hand Control with Pinch-Freeze stability.

    Modes:
      - `eyes_pinch`: Calibrated eye gaze aims; pinching thumb+index freezes aim & clicks.
      - `hand_ray` (Air Trackpad): Relative knuckle motion glides the cursor from any
        comfortable resting posture with smooth velocity acceleration (no gorilla arm!).
      - `fused` (Eyes + Refine): Eyes jump cursor when you look to a new region (>12% jump),
        while subtle hand movements fine-tune to the exact pixel!
    """

    def __init__(
        self,
        mode: str = "eyes_pinch",
        calibrator: GazeCalibrator | None = None,
        aux_calibrator: GazeCalibrator | None = None,
        screen_aspect: float = 16.0 / 9.0,
    ) -> None:
        self.mode = mode
        self.calibrator = calibrator or GazeCalibrator()
        self.aux_calibrator = aux_calibrator
        self.screen_aspect = max(1.0, float(screen_aspect))
        self._gaze_filter = OneEuroFilter2D(min_cutoff=0.35, beta=0.04)
        self._hand_filter = OneEuroFilter2D(min_cutoff=0.85, beta=0.07)
        self._fixation_xy: tuple[float, float] | None = None
        self._recent_gaze_feats: collections.deque[tuple[float, list[float]]] = collections.deque(maxlen=8)
        self._recent_aux_gaze_feats: collections.deque[tuple[float, list[float]]] = collections.deque(maxlen=8)
        self.face_cam0: bool = False
        self.face_cam1: bool = False
        self._last_valid_gaze_ts: float = 0.0
        self._blink_until: float = 0.0
        self._pre_blink_hist: collections.deque[tuple[float, float, float]] = collections.deque(maxlen=10)
        self._in_blink: bool = False
        self._blink_start_ts: float = 0.0
        self._last_blink_ts: float = 0.0
        self._last_blink_xy: tuple[float, float] | None = None
        self._last_double_blink_ts: float = 0.0
        self._pinching = False
        self._pinch_frozen_xy: tuple[float, float] | None = None
        self._prev_hand_raw: tuple[float, float] | None = None
        self._prev_gaze_anchor: tuple[float, float] | None = None
        self._cursor_x: float = 0.5
        self._cursor_y: float = 0.5
        self._palm_frames = 0
        self._last_click_ts = 0.0
        self._last_stop_ts = 0.0
        self.state = SightState(mode=mode, calibrated=self.calibrator.calibrated)

    def get_averaged_gaze_feat(self, max_age_s: float = 1.5) -> list[float] | None:
        now = time.monotonic()
        recent = [f for ts, f in self._recent_gaze_feats if (now - ts) <= max_age_s]
        if not recent:
            return self.state.last_gaze_feat
        # Median across recent frames rejects single-frame blinks/glitches cleanly
        arr = np.median(np.asarray(recent, dtype=np.float64), axis=0)
        return [float(v) for v in arr]

    def get_averaged_aux_gaze_feat(self, max_age_s: float = 1.5) -> list[float] | None:
        now = time.monotonic()
        recent = [f for ts, f in self._recent_aux_gaze_feats if (now - ts) <= max_age_s]
        if not recent:
            return None
        arr = np.median(np.asarray(recent, dtype=np.float64), axis=0)
        return [float(v) for v in arr]

    def update(self, obs: RawSightObservation, aux_obs: RawSightObservation | None = None) -> SightState:
        now = obs.ts or time.monotonic()
        st = SightState(
            ts=now,
            mode=self.mode,
            backend=obs.backend,
            calibrated=self.calibrator.calibrated or bool(self.aux_calibrator and self.aux_calibrator.calibrated),
            gaze_conf=obs.gaze_conf,
            hand_conf=obs.hand_conf,
            pinch_strength=obs.pinch_strength,
            last_gaze_feat=obs.gaze_feat,
        )

        # 1. Pre-Blink Rollback + Wide Blink Freeze + Intentional Double-Blink Detector!
        # Catch eyelid droop early (blink > 0.30) and roll back to the clean gaze from ~100ms BEFORE
        # the blink started so blinking NEVER moves the reticle down or sideways!
        blink_max = max(float(obs.blink_score), float(aux_obs.blink_score) if aux_obs is not None else 0.0)
        double_blink_xy: tuple[float, float] | None = None
        if blink_max > 0.30:
            if not self._in_blink:
                self._in_blink = True
                self._blink_start_ts = now
                # Roll back fixation to pre-blink stable gaze (~100ms before eyelid started closing!)
                pre_xy = self._fixation_xy
                for ts_h, hx_h, hy_h in self._pre_blink_hist:
                    if (now - ts_h) >= 0.08:
                        pre_xy = (hx_h, hy_h)
                        break
                if pre_xy is not None:
                    self._fixation_xy = pre_xy
                # Intentional double-blink check: 2 crisp blinks 0.14s..0.75s apart -> activate looked-at window!
                if (
                    self._last_blink_ts > 0.0
                    and 0.14 <= (now - self._last_blink_ts) <= 0.75
                    and (now - self._last_double_blink_ts) >= 0.95
                    and self._last_blink_xy is not None
                ):
                    double_blink_xy = self._last_blink_xy
                    self._last_double_blink_ts = now
                    self._last_blink_ts = 0.0
                else:
                    self._last_blink_ts = now
                    self._last_blink_xy = pre_xy
            self._blink_until = now + 0.15
        elif blink_max < 0.22:
            if self._in_blink:
                # Ignore very long eye closures (>0.55s) as double-blink triggers
                if (now - self._blink_start_ts) > 0.55:
                    self._last_blink_ts = 0.0
                self._in_blink = False
        blinking = self._in_blink or (now < self._blink_until)

        # Dual-camera calibrated gaze fusion with Look-Away + Keyboard-Glance Rejection Gate!
        gaze_preds: list[tuple[float, float, float]] = []
        self.face_cam0 = bool(obs.gaze_feat is not None and obs.gaze_conf > 0.2)
        self.face_cam1 = bool(aux_obs is not None and aux_obs.gaze_feat is not None and aux_obs.gaze_conf > 0.2)
        if self.face_cam0 and obs.gaze_feat is not None:
            yaw0 = float(obs.gaze_feat[2]) if len(obs.gaze_feat) > 2 else 0.0
            pitch0 = float(obs.gaze_feat[3]) if len(obs.gaze_feat) > 3 else 0.0
            if abs(yaw0) <= 0.92 and abs(pitch0) <= 0.72:
                if not blinking:
                    self._recent_gaze_feats.append((now, obs.gaze_feat))
                px0, py0 = self.calibrator.predict_raw(obs.gaze_feat)
                w0 = obs.gaze_conf * max(0.05, math.cos(max(-1.35, min(1.35, yaw0))) ** 4)
                if self.calibrator.calibrated:
                    w0 *= 5.0
                gaze_preds.append((px0, py0, w0))

        if self.face_cam1 and aux_obs is not None and aux_obs.gaze_feat is not None:
            yaw1 = float(aux_obs.gaze_feat[2]) if len(aux_obs.gaze_feat) > 2 else 0.0
            pitch1 = float(aux_obs.gaze_feat[3]) if len(aux_obs.gaze_feat) > 3 else 0.0
            if abs(yaw1) <= 0.92 and abs(pitch1) <= 0.72:
                if not blinking:
                    self._recent_aux_gaze_feats.append((now, aux_obs.gaze_feat))
                cal1 = self.aux_calibrator or self.calibrator
                px1, py1 = cal1.predict_raw(aux_obs.gaze_feat)
                w1 = aux_obs.gaze_conf * max(0.05, math.cos(max(-1.35, min(1.35, yaw1))) ** 4)
                if cal1.calibrated:
                    w1 *= 5.0
                gaze_preds.append((px1, py1, w1))
                st.gaze_conf = max(st.gaze_conf, aux_obs.gaze_conf)

        if gaze_preds and not blinking:
            w_tot = sum(w for _, _, w in gaze_preds)
            raw_gx = sum(x * w for x, _, w in gaze_preds) / max(1e-6, w_tot)
            raw_gy = sum(y * w for _, y, w in gaze_preds) / max(1e-6, w_tot)
            # Keyboard-glance / off-screen rejection: looking down at keyboard (raw_gy > 1.10) or
            # far off-monitor pauses gaze instead of dragging the reticle along the bottom edge!
            looking_at_keyboard = (raw_gy > 1.10) or (raw_gx < -0.18) or (raw_gx > 1.18) or (raw_gy < -0.18)
            if looking_at_keyboard:
                st.gaze_conf = 0.0
            else:
                if self._last_valid_gaze_ts > 0.0 and (now - self._last_valid_gaze_ts) > 0.35:
                    self._gaze_filter.reset()
                    self._fixation_xy = None
                self._last_valid_gaze_ts = now
                clamped_x = max(0.0, min(1.0, raw_gx))
                clamped_y = max(0.0, min(1.0, raw_gy))
                gx, gy = self._gaze_filter.filter(clamped_x, clamped_y, now)
                gx, gy = max(0.0, min(1.0, gx)), max(0.0, min(1.0, gy))
                if self._fixation_xy is None:
                    self._fixation_xy = (gx, gy)
                else:
                    dx = gx - self._fixation_xy[0]
                    dy = gy - self._fixation_xy[1]
                    dist = math.hypot(dx / 0.022, dy / 0.036)
                    if dist < 1.0:
                        alpha = 0.06
                    elif dist < 2.2:
                        alpha = 0.25
                    else:
                        alpha = 1.0
                    self._fixation_xy = (
                        self._fixation_xy[0] + dx * alpha,
                        self._fixation_xy[1] + dy * alpha,
                    )
                self._pre_blink_hist.append((now, self._fixation_xy[0], self._fixation_xy[1]))
                st.gaze_nx, st.gaze_ny = self._fixation_xy
        elif blinking and self._fixation_xy is not None:
            st.gaze_nx, st.gaze_ny = self._fixation_xy
            st.gaze_conf = max(st.gaze_conf, 0.85)
        else:
            st.gaze_conf = 0.0

        # Relative Air-Trackpad delta from stable knuckle anchor (with non-linear acceleration!)
        hand_dx, hand_dy = 0.0, 0.0
        has_hand = obs.hand_nx is not None and obs.hand_ny is not None and obs.hand_conf > 0.35
        if has_hand:
            hx, hy = self._hand_filter.filter(obs.hand_nx, obs.hand_ny, now)  # type: ignore[arg-type]
            st.hand_nx, st.hand_ny = max(0.0, min(1.0, hx)), max(0.0, min(1.0, hy))
            if self._prev_hand_raw is not None:
                rx = hx - self._prev_hand_raw[0]
                ry = hy - self._prev_hand_raw[1]
                speed = math.hypot(rx, ry)
                # Micro-deadzone kills tremor; aspect-corrected gain makes 1 inch of hand move
                # equal physical inches horizontally & vertically (even on 49" 32:9 ultrawide!)
                if speed > 0.0022:
                    gain_y = 2.0 + min(3.0, speed * 52.0)
                    aspect_scale = (16.0 / 9.0) / max(1.0, self.screen_aspect)
                    gain_x = gain_y * max(0.35, min(1.2, aspect_scale))
                    hand_dx = rx * gain_x
                    hand_dy = ry * gain_y
            self._prev_hand_raw = (hx, hy)
        else:
            self._prev_hand_raw = None

        # Gesture state machine with hysteresis + Pinch-Freeze Lock
        if obs.open_palm:
            self._palm_frames += 1
            self._pinch_frozen_xy = None
            if self._palm_frames >= 6 and (now - self._last_stop_ts) > 1.0:
                st.gesture = "open_palm_stop"
                self._last_stop_ts = now
            else:
                st.gesture = "open_palm"
        else:
            self._palm_frames = 0
            # Pre-pinch freeze (>0.48) locks aim BEFORE fingers close!
            if obs.pinch_strength >= 0.48 and self._pinch_frozen_xy is None:
                self._pinch_frozen_xy = (self._cursor_x, self._cursor_y)
            elif obs.pinch_strength < 0.35:
                self._pinch_frozen_xy = None

            if not self._pinching and obs.pinch_strength >= 0.72:
                self._pinching = True
                if (now - self._last_click_ts) > 0.35:
                    st.gesture = "pinch_click"
                    self._last_click_ts = now
                else:
                    st.gesture = "pinch_hold"
            elif self._pinching:
                if obs.pinch_strength <= 0.42:
                    self._pinching = False
                    st.gesture = "point" if obs.pointing else "idle"
                else:
                    st.gesture = "pinch_hold"
            elif obs.pointing:
                st.gesture = "point"
            else:
                st.gesture = "idle"

        # Compute fused pointer coordinates
        has_gaze = st.gaze_nx is not None and st.gaze_ny is not None
        if self._pinch_frozen_xy is not None:
            # Keep aim rock-steady during pinch!
            st.nx, st.ny = self._pinch_frozen_xy
            st.confidence = max(st.gaze_conf, st.hand_conf, 0.85)
            st.source = self.state.source if self.state.source != "none" else ("hand" if has_hand else "gaze")
        elif self.mode == "hand_ray" and has_hand:
            self._cursor_x = max(0.0, min(1.0, self._cursor_x + hand_dx))
            self._cursor_y = max(0.0, min(1.0, self._cursor_y + hand_dy))
            st.nx, st.ny, st.confidence, st.source = self._cursor_x, self._cursor_y, st.hand_conf, "hand"
        elif self.mode == "fused" and has_gaze and has_hand:
            # Eyes teleport cursor on deliberate gaze saccade (>14% screen jump); hand micro-refines!
            if self._prev_gaze_anchor is None:
                self._prev_gaze_anchor = (st.gaze_nx, st.gaze_ny)  # type: ignore[assignment]
                self._cursor_x, self._cursor_y = st.gaze_nx, st.gaze_ny  # type: ignore[assignment]
            else:
                gaze_jump = math.hypot(st.gaze_nx - self._prev_gaze_anchor[0], st.gaze_ny - self._prev_gaze_anchor[1])  # type: ignore[operator]
                if gaze_jump > 0.14:
                    self._cursor_x, self._cursor_y = st.gaze_nx, st.gaze_ny  # type: ignore[assignment]
                    self._prev_gaze_anchor = (st.gaze_nx, st.gaze_ny)  # type: ignore[assignment]
                else:
                    self._cursor_x = max(0.0, min(1.0, self._cursor_x + hand_dx))
                    self._cursor_y = max(0.0, min(1.0, self._cursor_y + hand_dy))
            st.nx, st.ny, st.confidence, st.source = self._cursor_x, self._cursor_y, max(st.hand_conf, st.gaze_conf), "fused"
        elif has_gaze:
            self._cursor_x, self._cursor_y = st.gaze_nx, st.gaze_ny  # type: ignore[assignment]
            self._prev_gaze_anchor = (st.gaze_nx, st.gaze_ny)  # type: ignore[assignment]
            st.nx, st.ny, st.confidence, st.source = self._cursor_x, self._cursor_y, st.gaze_conf, "gaze"
        elif has_hand:
            self._cursor_x = max(0.0, min(1.0, self._cursor_x + hand_dx))
            self._cursor_y = max(0.0, min(1.0, self._cursor_y + hand_dy))
            st.nx, st.ny, st.confidence, st.source = self._cursor_x, self._cursor_y, st.hand_conf, "hand"
        else:
            st.nx, st.ny, st.confidence, st.source = self._cursor_x, self._cursor_y, 0.0, "none"

        if double_blink_xy is not None:
            st.gesture = "double_blink"
            st.nx, st.ny = double_blink_xy
            st.confidence = max(st.confidence, 0.92)
            st.source = "gaze"

        self.state = st
        return st


# ---------------------------------------------------------------------------
# 5. Keep-Alive Pusher -> Ghosthand (:8767/pointer/update)
# ---------------------------------------------------------------------------

class _PointerPusher:
    def __init__(self, ghosthand_url: str) -> None:
        parsed = urllib.parse.urlsplit(ghosthand_url)
        self.host = parsed.hostname or "127.0.0.1"
        self.port = parsed.port or 8767
        self._conn: http.client.HTTPConnection | None = None
        self._lock = threading.Lock()

    def push(self, payload: dict[str, Any]) -> bool:
        body = json.dumps(payload).encode("utf-8")
        headers = {"Content-Type": "application/json", "Connection": "keep-alive"}
        with self._lock:
            for attempt in range(2):
                if self._conn is None:
                    self._conn = http.client.HTTPConnection(self.host, self.port, timeout=1.0)
                try:
                    self._conn.request("POST", "/pointer/update", body=body, headers=headers)
                    resp = self._conn.getresponse()
                    resp.read()
                    if resp.will_close:
                        self._conn.close()
                        self._conn = None
                    return resp.status < 400
                except Exception:
                    try:
                        if self._conn is not None:
                            self._conn.close()
                    except Exception:
                        pass
                    self._conn = None
                    if attempt == 0:
                        continue
        return False


# ---------------------------------------------------------------------------
# 5B. Native Linux /dev/uinput Absolute Pointer (moves real Wayland cursor!)
# ---------------------------------------------------------------------------

class UinputAbsolutePointer:
    """Zero-dependency Linux kernel /dev/uinput absolute pointer for Wayland & X11.

    Creates a virtual direct-pointing tablet/touchpad device (ABS_X/ABS_Y in
    0..65535 + BTN_LEFT) so GNOME Wayland maps (nx, ny) 1:1 to your real screen
    cursor with ~0.1 ms latency.
    """

    _UI_SET_EVBIT = 0x40045564
    _UI_SET_KEYBIT = 0x40045565
    _UI_SET_RELBIT = 0x40045566
    _UI_SET_ABSBIT = 0x40045567
    _UI_SET_PROPBIT = 0x4004556E
    _UI_DEV_CREATE = 0x5501
    _UI_DEV_DESTROY = 0x5502

    _EV_SYN = 0x00
    _EV_KEY = 0x01
    _EV_REL = 0x02
    _EV_ABS = 0x03
    _SYN_REPORT = 0x00
    _BTN_LEFT = 0x110
    _BTN_RIGHT = 0x111
    _BTN_MIDDLE = 0x112
    _REL_WHEEL = 0x08
    _ABS_X = 0x00
    _ABS_Y = 0x01
    _INPUT_PROP_DIRECT = 0x01
    _ABS_MAX = 65535

    def __init__(self) -> None:
        self._fd: int | None = None
        self._lock = threading.Lock()
        self._last_nx: float | None = None
        self._last_ny: float | None = None
        self.error: str | None = None

    def _ensure_open(self) -> int | None:
        if self._fd is not None:
            return self._fd
        try:
            fd = os.open("/dev/uinput", os.O_WRONLY | os.O_NONBLOCK)
            fcntl.ioctl(fd, self._UI_SET_EVBIT, self._EV_KEY)
            fcntl.ioctl(fd, self._UI_SET_KEYBIT, self._BTN_LEFT)
            fcntl.ioctl(fd, self._UI_SET_KEYBIT, self._BTN_RIGHT)
            fcntl.ioctl(fd, self._UI_SET_KEYBIT, self._BTN_MIDDLE)
            fcntl.ioctl(fd, self._UI_SET_EVBIT, self._EV_REL)
            fcntl.ioctl(fd, self._UI_SET_RELBIT, self._REL_WHEEL)
            fcntl.ioctl(fd, self._UI_SET_EVBIT, self._EV_ABS)
            fcntl.ioctl(fd, self._UI_SET_ABSBIT, self._ABS_X)
            fcntl.ioctl(fd, self._UI_SET_ABSBIT, self._ABS_Y)
            try:
                fcntl.ioctl(fd, self._UI_SET_PROPBIT, self._INPUT_PROP_DIRECT)
            except OSError:
                pass

            # struct uinput_user_dev: 80-byte name + input_id(4xH) + ff_effects_max(I) + 4x64 int arrays
            name = b"Ghosthand Sight Pointer".ljust(80, b"\x00")
            input_id = struct.pack("HHHHI", 0x03, 0x1234, 0x5678, 1, 0)
            absmax = [0] * 64
            absmin = [0] * 64
            absfuzz = [0] * 64
            absflat = [0] * 64
            absmax[self._ABS_X] = self._ABS_MAX
            absmax[self._ABS_Y] = self._ABS_MAX
            uidev = (
                name
                + input_id
                + struct.pack("64i", *absmax)
                + struct.pack("64i", *absmin)
                + struct.pack("64i", *absfuzz)
                + struct.pack("64i", *absflat)
            )
            os.write(fd, uidev)
            fcntl.ioctl(fd, self._UI_DEV_CREATE)
            time.sleep(0.08)
            self._fd = fd
            self.error = None
            return fd
        except Exception as err:
            self.error = str(err)
            return None

    @staticmethod
    def _emit(fd: int, ev_type: int, code: int, value: int) -> None:
        os.write(fd, struct.pack("llHHi", 0, 0, ev_type, code, int(value)))

    def move(self, nx: float, ny: float, deadzone: float = 0.008) -> bool:
        nx = max(0.0, min(1.0, float(nx)))
        ny = max(0.0, min(1.0, float(ny)))
        with self._lock:
            if self._last_nx is not None and self._last_ny is not None:
                if math.hypot(nx - self._last_nx, ny - self._last_ny) < deadzone:
                    return True
            fd = self._ensure_open()
            if fd is None:
                return False
            ax = int(round(nx * self._ABS_MAX))
            ay = int(round(ny * self._ABS_MAX))
            try:
                self._emit(fd, self._EV_ABS, self._ABS_X, ax)
                self._emit(fd, self._EV_ABS, self._ABS_Y, ay)
                self._emit(fd, self._EV_SYN, self._SYN_REPORT, 0)
                self._last_nx, self._last_ny = nx, ny
                return True
            except OSError as err:
                self.error = str(err)
                return False

    def click(self, button: str = "left", count: int = 1) -> bool:
        btn = self._BTN_RIGHT if button == "right" else (self._BTN_MIDDLE if button == "middle" else self._BTN_LEFT)
        with self._lock:
            fd = self._ensure_open()
            if fd is None:
                return False
            try:
                for i in range(max(1, min(int(count), 3))):
                    self._emit(fd, self._EV_KEY, btn, 1)
                    self._emit(fd, self._EV_SYN, self._SYN_REPORT, 0)
                    time.sleep(0.015)
                    self._emit(fd, self._EV_KEY, btn, 0)
                    self._emit(fd, self._EV_SYN, self._SYN_REPORT, 0)
                    if i + 1 < count:
                        time.sleep(0.045)
                return True
            except OSError as err:
                self.error = str(err)
                return False

    def scroll(self, ticks: int) -> bool:
        with self._lock:
            fd = self._ensure_open()
            if fd is None:
                return False
            try:
                step = 1 if ticks > 0 else -1
                for _ in range(min(abs(int(ticks)), 24)):
                    self._emit(fd, self._EV_REL, self._REL_WHEEL, step)
                    self._emit(fd, self._EV_SYN, self._SYN_REPORT, 0)
                    time.sleep(0.012)
                return True
            except OSError as err:
                self.error = str(err)
                return False

    def close(self) -> None:
        with self._lock:
            if self._fd is not None:
                try:
                    fcntl.ioctl(self._fd, self._UI_DEV_DESTROY)
                except Exception:
                    pass
                try:
                    os.close(self._fd)
                except Exception:
                    pass
                self._fd = None


class UinputKeyboard:
    """Native Linux kernel /dev/uinput virtual keyboard (works on ALL Wayland & X11 terminals/apps!)."""

    _UI_SET_EVBIT = 0x40045564
    _UI_SET_KEYBIT = 0x40045565
    _UI_DEV_CREATE = 0x5501
    _UI_DEV_DESTROY = 0x5502
    _EV_SYN = 0x00
    _EV_KEY = 0x01
    _SYN_REPORT = 0x00
    _KEY_LEFTSHIFT = 42
    _KEY_LEFTCTRL = 29

    # Linux input-event-codes.h US QWERTY keycodes -> (code, needs_shift)
    _CHAR_MAP: dict[str, tuple[int, bool]] = {
        "1": (2, False), "!": (2, True), "2": (3, False), "@": (3, True),
        "3": (4, False), "#": (4, True), "4": (5, False), "$": (5, True),
        "5": (6, False), "%": (6, True), "6": (7, False), "^": (7, True),
        "7": (8, False), "&": (8, True), "8": (9, False), "*": (9, True),
        "9": (10, False), "(": (10, True), "0": (11, False), ")": (11, True),
        "-": (12, False), "_": (12, True), "=": (13, False), "+": (13, True),
        "\t": (15, False), "\n": (28, False), " ": (57, False),
        "q": (16, False), "w": (17, False), "e": (18, False), "r": (19, False),
        "t": (20, False), "y": (21, False), "u": (22, False), "i": (23, False),
        "o": (24, False), "p": (25, False), "[": (26, False), "{": (26, True),
        "]": (27, False), "}": (27, True), "a": (30, False), "s": (31, False),
        "d": (32, False), "f": (33, False), "g": (34, False), "h": (35, False),
        "j": (36, False), "k": (37, False), "l": (38, False), ";": (39, False),
        ":": (39, True), "'": (40, False), '"': (40, True), "`": (41, False),
        "~": (41, True), "\\": (43, False), "|": (43, True), "z": (44, False),
        "x": (45, False), "c": (46, False), "v": (47, False), "b": (48, False),
        "n": (49, False), "m": (50, False), ",": (51, False), "<": (51, True),
        ".": (52, False), ">": (52, True), "/": (53, False), "?": (53, True),
    }
    _NAMED_KEYS: dict[str, int] = {
        "escape": 1, "esc": 1, "backspace": 14, "tab": 15, "enter": 28, "return": 28,
        "space": 57, "up": 103, "left": 105, "right": 106, "down": 108,
        "pageup": 104, "pagedown": 109, "delete": 111, "home": 102, "end": 107,
    }

    def __init__(self) -> None:
        self._fd: int | None = None
        self._lock = threading.Lock()
        self.error: str | None = None

    def _ensure_open(self) -> int | None:
        if self._fd is not None:
            return self._fd
        try:
            fd = os.open("/dev/uinput", os.O_WRONLY | os.O_NONBLOCK)
            fcntl.ioctl(fd, self._UI_SET_EVBIT, self._EV_KEY)
            for kc in range(1, 128):
                fcntl.ioctl(fd, self._UI_SET_KEYBIT, kc)
            name = b"Ghosthand Sight Keyboard".ljust(80, b"\x00")
            input_id = struct.pack("HHHHI", 0x03, 0x1234, 0x5679, 1, 0)
            zeros = struct.pack("256i", *([0] * 256))
            os.write(fd, name + input_id + zeros)
            fcntl.ioctl(fd, self._UI_DEV_CREATE)
            time.sleep(0.08)
            self._fd = fd
            self.error = None
            return fd
        except Exception as err:
            self.error = str(err)
            return None

    @staticmethod
    def _emit(fd: int, ev_type: int, code: int, value: int) -> None:
        os.write(fd, struct.pack("llHHi", 0, 0, ev_type, code, int(value)))

    def _tap(self, fd: int, code: int, shift: bool = False, ctrl: bool = False) -> None:
        if ctrl:
            self._emit(fd, self._EV_KEY, self._KEY_LEFTCTRL, 1)
        if shift:
            self._emit(fd, self._EV_KEY, self._KEY_LEFTSHIFT, 1)
        if ctrl or shift:
            self._emit(fd, self._EV_SYN, self._SYN_REPORT, 0)
        self._emit(fd, self._EV_KEY, code, 1)
        self._emit(fd, self._EV_SYN, self._SYN_REPORT, 0)
        self._emit(fd, self._EV_KEY, code, 0)
        self._emit(fd, self._EV_SYN, self._SYN_REPORT, 0)
        if shift:
            self._emit(fd, self._EV_KEY, self._KEY_LEFTSHIFT, 0)
        if ctrl:
            self._emit(fd, self._EV_KEY, self._KEY_LEFTCTRL, 0)
        if ctrl or shift:
            self._emit(fd, self._EV_SYN, self._SYN_REPORT, 0)
        time.sleep(0.0025)

    def press_key(self, key: str, count: int = 1, ctrl: bool = False) -> bool:
        k = key.strip().lower()
        kc = self._NAMED_KEYS.get(k)
        if kc is None and len(k) == 1 and k in self._CHAR_MAP:
            kc = self._CHAR_MAP[k][0]
        if kc is None:
            return False
        with self._lock:
            fd = self._ensure_open()
            if fd is None:
                return False
            try:
                for _ in range(max(1, min(int(count), 200))):
                    self._tap(fd, kc, ctrl=ctrl)
                return True
            except OSError as err:
                self.error = str(err)
                return False

    def type_text(self, text: str) -> int:
        if not text:
            return 0
        with self._lock:
            fd = self._ensure_open()
            if fd is None:
                return 0
            typed = 0
            try:
                for ch in text:
                    if "A" <= ch <= "Z":
                        kc, _ = self._CHAR_MAP[ch.lower()]
                        self._tap(fd, kc, shift=True)
                        typed += 1
                    elif ch in self._CHAR_MAP:
                        kc, sh = self._CHAR_MAP[ch]
                        self._tap(fd, kc, shift=sh)
                        typed += 1
                return typed
            except OSError as err:
                self.error = str(err)
                return typed

    def close(self) -> None:
        with self._lock:
            if self._fd is not None:
                try:
                    fcntl.ioctl(self._fd, self._UI_DEV_DESTROY)
                except Exception:
                    pass
                try:
                    os.close(self._fd)
                except Exception:
                    pass
                self._fd = None


class ShmPointerPublisher:
    """Lock-free POSIX /dev/shm seqlock publisher (~0.005 ms) for VSync reticle overlay."""

    _SRC_IDS = {"none": 0, "gaze": 1, "hand": 2, "fused": 3}
    _GEST_IDS = {"idle": 0, "pointing": 1, "pinch_hold": 2, "pinch_click": 3, "open_palm": 4, "open_palm_stop": 5, "double_blink": 6}

    def __init__(self, path: str = SHM_POINTER_PATH) -> None:
        self.path = path
        self._fd: int | None = None
        self._mm: mmap.mmap | None = None
        self._seq = 0
        try:
            fd = os.open(path, os.O_CREAT | os.O_RDWR, 0o600)
            os.ftruncate(fd, SHM_POINTER_SIZE)
            self._fd = fd
            self._mm = mmap.mmap(fd, SHM_POINTER_SIZE)
        except OSError:
            self._fd = None
            self._mm = None

    def publish(self, st: SightState, *, voice_state: str = "idle", auto_focus: bool = False) -> None:
        if self._mm is None:
            return
        src_id = self._SRC_IDS.get(st.source, 0)
        gest_id = self._GEST_IDS.get(st.gesture, 0)
        flags = 0
        if st.confidence >= 0.25:
            flags |= 1
        if voice_state == "listening":
            flags |= 2
        elif voice_state == "wake":
            flags |= 4
        if auto_focus:
            flags |= 8
        self._seq = (self._seq + 1) & 0x7FFFFFFE  # odd -> writing
        odd = self._seq | 1
        even = (odd + 1) & 0x7FFFFFFE
        self._seq = even
        try:
            # Write odd seq, payload, then even seq (seqlock)
            self._mm[0:4] = struct.pack("<I", odd)
            self._mm[4:SHM_POINTER_SIZE] = struct.pack(
                "<ffffBBHdd",
                float(st.nx),
                float(st.ny),
                float(st.confidence),
                float(st.pinch_strength),
                src_id,
                gest_id,
                flags,
                float(st.ts),
                float(time.monotonic()),
            )
            self._mm[0:4] = struct.pack("<I", even)
        except Exception:
            pass

    def close(self) -> None:
        try:
            if self._mm is not None:
                self._mm.close()
        except Exception:
            pass
        try:
            if self._fd is not None:
                os.close(self._fd)
        except Exception:
            pass
        self._mm = None
        self._fd = None


class PhysicalMouseWatcher:
    """Passive read-only watcher on physical /dev/input/by-id/*-event-mouse devices.

    Lets Gaze-to-Focus yield cleanly for ~2s whenever you touch your real mouse!
    """

    def __init__(self) -> None:
        self.last_move_ts: float = 0.0
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None

    def start(self) -> None:
        self._thread = threading.Thread(target=self._run, daemon=True)
        self._thread.start()

    def stop(self) -> None:
        self._stop.set()

    def _run(self) -> None:
        fds: list[int] = []
        for path in sorted(glob.glob("/dev/input/by-id/*-event-mouse")):
            try:
                fds.append(os.open(path, os.O_RDONLY | os.O_NONBLOCK))
            except OSError:
                continue
        if not fds:
            return
        try:
            while not self._stop.is_set():
                r, _, _ = select.select(fds, [], [], 0.25)
                for fd in r:
                    try:
                        data = os.read(fd, 512)
                        if data:
                            self.last_move_ts = time.monotonic()
                    except OSError:
                        pass
        finally:
            for fd in fds:
                try:
                    os.close(fd)
                except OSError:
                    pass


class GnomeFocusController:
    """Manages GNOME Wayland focus-follows-mouse ('sloppy') for zero-click Gaze-to-Focus."""

    def __init__(self) -> None:
        self._orig_focus_mode: str | None = None
        self._orig_auto_raise: str | None = None
        self._enabled = False

    def _gsettings(self, *args: str) -> str | None:
        try:
            env = resolve_graphical_env()
            out = subprocess.check_output(["gsettings", *args], env=env, text=True, timeout=1.5, stderr=subprocess.DEVNULL)
            return out.strip()
        except Exception:
            return None

    def set_enabled(self, enabled: bool) -> bool:
        if enabled == self._enabled:
            return True
        if enabled:
            if self._orig_focus_mode is None:
                self._orig_focus_mode = self._gsettings("get", "org.gnome.desktop.wm.preferences", "focus-mode") or "'click'"
                self._orig_auto_raise = self._gsettings("get", "org.gnome.desktop.wm.preferences", "auto-raise") or "false"
            self._gsettings("set", "org.gnome.desktop.wm.preferences", "focus-mode", "sloppy")
            self._gsettings("set", "org.gnome.desktop.wm.preferences", "auto-raise", "true")
            self._gsettings("set", "org.gnome.desktop.wm.preferences", "auto-raise-delay", "280")
            self._enabled = True
            return True
        else:
            if self._orig_focus_mode is not None:
                self._gsettings("set", "org.gnome.desktop.wm.preferences", "focus-mode", self._orig_focus_mode.strip("'\""))
            if self._orig_auto_raise is not None:
                self._gsettings("set", "org.gnome.desktop.wm.preferences", "auto-raise", self._orig_auto_raise)
            self._enabled = False
            return True


# ---------------------------------------------------------------------------
# 6. Daemon Loop + HTTP API (:8769) with Live Annotated /preview.jpg
# ---------------------------------------------------------------------------

class SightDaemon:
    def __init__(
        self,
        *,
        camera: int = DEFAULT_CAMERA,
        hand_camera: int | None = None,
        stereo_cameras: list[int] | None = None,
        ghosthand_url: str = DEFAULT_GHOSTHAND_URL,
        workspace: str = "desktop",
        mode: str = "eyes_pinch",
        fps: int = 30,
        gesture_click: bool = False,
        control_cursor: bool = False,
        auto_focus: bool = False,
    ) -> None:
        self.camera = camera
        self.hand_camera = hand_camera
        self.stereo_cameras = [int(c) for c in (stereo_cameras or [])]
        self.ghosthand_url = ghosthand_url
        self.workspace = workspace
        self.fps = max(5, min(int(fps), 90))
        self.gesture_click = gesture_click
        self.control_cursor = control_cursor
        self.auto_focus = bool(auto_focus)
        self.screen_w, self.screen_h = detect_screen_geometry()
        self.screen_aspect = self.screen_w / float(max(1, self.screen_h))
        self.calibrator = GazeCalibrator(path=DEFAULT_CALIBRATION_PATH)
        self.aux_calibrator = GazeCalibrator(path=DEFAULT_AUX_CALIBRATION_PATH)
        self.fusion = SightFusionEngine(
            mode=mode,
            calibrator=self.calibrator,
            aux_calibrator=self.aux_calibrator,
            screen_aspect=self.screen_aspect,
        )
        self.pusher = _PointerPusher(ghosthand_url)
        self.shm = ShmPointerPublisher()
        self.uinput = UinputAbsolutePointer()
        self.keyboard = UinputKeyboard()
        self.mouse_watcher = PhysicalMouseWatcher()
        self.focus_ctl = GnomeFocusController()
        self._dictate_lock = threading.Lock()
        self._last_dictate_xy: tuple[float, float] | None = None
        self._last_dictate_ts: float = 0.0
        self._last_dictate_len: int = 0
        # Speech-Start Gaze Latch + Voice Ring State
        self._voice_state: str = "idle"
        self._voice_state_ts: float = 0.0
        self._latched_xy: tuple[float, float] | None = None
        self._latched_ts: float = 0.0
        # Gaze-to-Focus dwell state (focuses whichever window you look at without clicking!)
        self._focus_anchor_xy: tuple[float, float] | None = None
        self._focus_anchor_since: float = 0.0
        self._last_focused_xy: tuple[float, float] | None = None
        # Async HTTP push queue (1-slot latest payload so HTTP never stalls the 60fps loop!)
        self._push_lock = threading.Lock()
        self._push_pending: dict[str, Any] | None = None
        self._push_event = threading.Event()
        # Lazy on-demand /preview.jpg (only encode when someone actually requests it!)
        self._preview_requested_ts: float = 0.0
        # Live rolling FPS counter
        self._fps_ts_deque: collections.deque[float] = collections.deque(maxlen=90)
        self.live_fps: float = 0.0
        mp_det = MediaPipeTasksSightDetector(run_hands=True)
        self.detector: Any = mp_det if mp_det.available else OpenCvSightDetector()
        # Stereo aux camera only needs FaceLandmarker (run_hands=False halves aux CPU work!)
        self.aux_detector: Any = None
        self._aux_obs_lock = threading.Lock()
        self._aux_obs: RawSightObservation | None = None
        self._aux_frame: np.ndarray | None = None
        if self.hand_camera is not None or len(self.stereo_cameras) >= 2:
            aux_mp = MediaPipeTasksSightDetector(run_hands=(self.hand_camera is not None))
            self.aux_detector = aux_mp if aux_mp.available else OpenCvSightDetector()
        self.backend_name = "mediapipe-tasks" if mp_det.available else "opencv-fallback"
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self._aux_thread: threading.Thread | None = None
        self._push_thread: threading.Thread | None = None
        self._overlay_lock = threading.Lock()
        self._hud_proc: subprocess.Popen[bytes] | None = None
        self._cal_proc: subprocess.Popen[bytes] | None = None
        self._preview_lock = threading.Lock()
        self._last_preview_jpg: bytes | None = None
        self.frames_processed = 0
        self.last_push_ok = False
        self.camera_open = False
        self.camera_res: list[int] | None = None
        self.aux_camera_open = False
        self.aux_camera_res: list[int] | None = None
        self.camera_error: str | None = None

    def start(self) -> None:
        self.mouse_watcher.start()
        if self.auto_focus:
            self.focus_ctl.set_enabled(True)
        self._push_thread = threading.Thread(target=self._push_loop, daemon=True)
        self._push_thread.start()
        self._thread = threading.Thread(target=self._run_loop, daemon=True)
        self._thread.start()
        aux_idx = self.hand_camera if self.hand_camera is not None else (
            self.stereo_cameras[1] if len(self.stereo_cameras) >= 2 else None
        )
        if aux_idx is not None and self.aux_detector is not None:
            self._aux_thread = threading.Thread(target=self._run_aux_loop, args=(aux_idx,), daemon=True)
            self._aux_thread.start()

    def stop(self) -> None:
        self._stop.set()
        self._push_event.set()
        self.mouse_watcher.stop()
        self.focus_ctl.set_enabled(False)
        self.set_hud_overlay(False)
        self._stop_proc(self._cal_proc)
        self.shm.close()
        self.uinput.close()
        self.keyboard.close()
        if self._thread is not None:
            self._thread.join(timeout=2.0)
        if self._aux_thread is not None:
            self._aux_thread.join(timeout=2.0)
        if self._push_thread is not None:
            self._push_thread.join(timeout=1.0)

    def _push_loop(self) -> None:
        while not self._stop.is_set():
            self._push_event.wait(timeout=0.1)
            self._push_event.clear()
            with self._push_lock:
                payload = self._push_pending
                self._push_pending = None
            if payload is not None:
                self.last_push_ok = self.pusher.push(payload)

    def set_auto_focus(self, enabled: bool) -> bool:
        self.auto_focus = bool(enabled)
        self.focus_ctl.set_enabled(self.auto_focus)
        return self.auto_focus

    def set_voice_state(self, state: str, *, latch: bool = False) -> dict[str, Any]:
        st_name = str(state or "idle").strip().lower()
        if st_name not in ("idle", "listening", "wake", "dictated"):
            st_name = "idle"
        now = time.monotonic()
        self._voice_state = st_name
        self._voice_state_ts = now
        if latch or st_name in ("listening", "wake"):
            cur = self.fusion.state
            if cur.confidence >= 0.25 and (now - cur.ts) <= 1.5:
                self._latched_xy = (float(cur.nx), float(cur.ny))
                self._latched_ts = now
        elif st_name == "idle":
            pass
        self.shm.publish(self.fusion.state, voice_state=self._voice_state, auto_focus=self.auto_focus)
        return {
            "ok": True,
            "voice_state": self._voice_state,
            "latched": [round(self._latched_xy[0], 4), round(self._latched_xy[1], 4)] if self._latched_xy else None,
        }

    def get_target_xy(self, nx: float | None = None, ny: float | None = None) -> tuple[float, float, bool]:
        """Return (gx, gy, has_fresh_gaze), preferring Speech-Start Latched target (<6s old)."""
        now = time.monotonic()
        if nx is not None and ny is not None:
            return float(nx), float(ny), True
        if self._latched_xy is not None and (now - self._latched_ts) <= 6.0:
            return self._latched_xy[0], self._latched_xy[1], True
        st = self.fusion.state
        fresh = st.confidence >= 0.25 and (now - st.ts) <= 1.8
        return float(st.nx), float(st.ny), fresh

    @staticmethod
    def _stop_proc(proc: subprocess.Popen[bytes] | None) -> None:
        if proc is not None and proc.poll() is None:
            try:
                proc.terminate()
                proc.wait(timeout=1.5)
            except Exception:
                try:
                    proc.kill()
                except Exception:
                    pass

    def hud_running(self) -> bool:
        with self._overlay_lock:
            return self._hud_proc is not None and self._hud_proc.poll() is None

    def set_hud_overlay(self, enabled: bool) -> dict[str, Any]:
        with self._overlay_lock:
            if not enabled:
                self._stop_proc(self._hud_proc)
                self._hud_proc = None
                return {"ok": True, "hud": False}
            if self._hud_proc is not None and self._hud_proc.poll() is None:
                return {"ok": True, "hud": True, "pid": self._hud_proc.pid}
            env = resolve_graphical_env()
            # Use XWayland (GDK_BACKEND=x11) for the click-through HUD overlay so Mutter
            # supports exact (0,0) override-redirect RGBA compositing without black fullscreen backdrops.
            env["GDK_BACKEND"] = "x11"
            self._hud_proc = subprocess.Popen(
                ["/usr/bin/python3", str(OVERLAY_SCRIPT), "--mode", "hud"],
                env=env,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            return {"ok": True, "hud": True, "pid": self._hud_proc.pid}

    def dictate_at_gaze(
        self,
        text: str,
        *,
        click_to_focus: bool = True,
        auto_enter: bool = False,
        nx: float | None = None,
        ny: float | None = None,
    ) -> dict[str, Any]:
        """Focus the looked-at window/terminal via /dev/uinput and type spoken words natively."""
        raw = str(text or "").strip()
        if not raw:
            return {"ok": False, "error": "empty text"}
        low = raw.lower().strip(" .,!?")
        with self._dictate_lock:
            # Voice undo: "scratch that" / "delete that" erases the previous dictated chunk
            if low in ("scratch that", "undo that", "delete that") and self._last_dictate_len > 0:
                self.keyboard.press_key("backspace", count=self._last_dictate_len)
                erased = self._last_dictate_len
                self._last_dictate_len = 0
                return {"ok": True, "action": "scratch", "erased": erased}

            # Standalone Enter command
            if low in ("press enter", "hit enter", "enter", "send", "run it", "submit"):
                self.keyboard.press_key("enter")
                self._last_dictate_len = 0
                return {"ok": True, "action": "enter", "pressed_enter": True}

            # Strip trailing "press enter" / "hit enter" / "send" / "run it" into an Enter key
            pressed_enter = bool(auto_enter)
            cleaned = raw
            m = re.search(r"(?:[\s,]+)(press enter|hit enter|run it|send it|send)[.!?]*$", cleaned, re.IGNORECASE)
            if m:
                cleaned = cleaned[: m.start()].rstrip(" ,")
                pressed_enter = True
            cleaned = re.sub(r"\bnew line\b", "\n", cleaned, flags=re.IGNORECASE)

            # Look-Away Auto-Mute + Speech-Start Gaze Latch:
            # Never accidentally type room conversation when you turned away from the monitor!
            gx, gy, has_fresh_gaze = self.get_target_xy(nx, ny)
            now = time.monotonic()
            if not has_fresh_gaze and nx is None:
                return {"ok": False, "muted_away": True, "error": "looking away from screen — dictation paused"}

            focused_click = False
            if click_to_focus and has_fresh_gaze:
                need_click = (
                    self._last_dictate_xy is None
                    or (now - self._last_dictate_ts) > 12.0
                    or math.hypot(gx - self._last_dictate_xy[0], gy - self._last_dictate_xy[1]) > 0.075
                )
                if need_click:
                    self.uinput.move(gx, gy, deadzone=0.0)
                    time.sleep(0.015)
                    self.uinput.click("left", 1)
                    time.sleep(0.045)
                    self._last_dictate_xy = (gx, gy)
                    focused_click = True
            self._latched_xy = None
            self._voice_state = "idle"

            # Add leading space if continuing dictation into the same text box within 12s
            to_type = cleaned
            if not focused_click and (now - self._last_dictate_ts) <= 12.0 and self._last_dictate_len > 0 and not cleaned.startswith("\n"):
                to_type = " " + cleaned
            typed = self.keyboard.type_text(to_type)
            if pressed_enter:
                self.keyboard.press_key("enter")
                self._last_dictate_len = 0
            else:
                self._last_dictate_len = typed
            self._last_dictate_ts = time.monotonic()
            return {
                "ok": typed > 0 or pressed_enter,
                "typed": cleaned,
                "chars": typed,
                "pressed_enter": pressed_enter,
                "focused_click": focused_click,
                "nx": round(gx, 4),
                "ny": round(gy, 4),
                "keyboard_error": self.keyboard.error,
            }

    def launch_fullscreen_calibration(self, recenter_only: bool = False) -> dict[str, Any]:
        with self._overlay_lock:
            # Stop the floating HUD reticle during calibration so two overlays never fight!
            self._stop_proc(self._hud_proc)
            self._hud_proc = None
            self._stop_proc(self._cal_proc)
            env = resolve_graphical_env()
            mode = "recenter" if recenter_only else "calibrate"
            self._cal_proc = subprocess.Popen(
                ["/usr/bin/python3", str(OVERLAY_SCRIPT), "--mode", mode],
                env=env,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            return {"ok": True, "pid": self._cal_proc.pid, "mode": mode, "screen": [self.screen_w, self.screen_h]}

    def _run_aux_loop(self, cam_idx: int) -> None:
        if cv2 is None or self.aux_detector is None:
            return
        cap = cv2.VideoCapture(cam_idx, cv2.CAP_V4L2) if hasattr(cv2, "CAP_V4L2") else cv2.VideoCapture(cam_idx)
        if not cap.isOpened():
            cap.release()
            cap = cv2.VideoCapture(cam_idx)
        if not cap.isOpened():
            return
        self.aux_camera_open = True
        if hasattr(cv2, "VideoWriter_fourcc"):
            cap.set(cv2.CAP_PROP_FOURCC, cv2.VideoWriter_fourcc(*"MJPG"))
        cap.set(cv2.CAP_PROP_BUFFERSIZE, 1)
        cap.set(cv2.CAP_PROP_FRAME_WIDTH, 1280)
        cap.set(cv2.CAP_PROP_FRAME_HEIGHT, 720)
        cap.set(cv2.CAP_PROP_FPS, 30)
        self.aux_camera_res = [
            int(cap.get(cv2.CAP_PROP_FRAME_WIDTH) or 0),
            int(cap.get(cv2.CAP_PROP_FRAME_HEIGHT) or 0),
            int(round(cap.get(cv2.CAP_PROP_FPS) or 0)),
        ]
        period = 1.0 / float(self.fps)
        try:
            while not self._stop.is_set():
                t0 = time.monotonic()
                ok, frame = cap.read()
                if ok and frame is not None:
                    obs = self.aux_detector.process(frame)
                    with self._aux_obs_lock:
                        self._aux_obs = obs
                        self._aux_frame = frame
                rem = period - (time.monotonic() - t0)
                if rem > 0.001:
                    time.sleep(rem)
        finally:
            self.aux_camera_open = False
            cap.release()

    def get_preview_jpeg(self) -> bytes | None:
        self._preview_requested_ts = time.monotonic()
        with self._preview_lock:
            return self._last_preview_jpg

    def _annotate_cam(self, frame: np.ndarray, obs: RawSightObservation | None, tag: str) -> np.ndarray:
        small = cv2.resize(frame, (320, 180), interpolation=cv2.INTER_AREA)
        vis = cv2.flip(small, 1)
        h, w = vis.shape[:2]
        if obs is not None:
            for ix, iy in obs.debug_pts.get("irises") or []:
                px, py = int((1.0 - ix) * w), int(iy * h)
                cv2.circle(vis, (px, py), 4, (255, 220, 60), 2)
            hpts = obs.debug_pts.get("hand") or []
            for idx, (hx, hy) in enumerate(hpts):
                px, py = int((1.0 - hx) * w), int(hy * h)
                color = (0, 255, 130) if idx in (4, 8) else (80, 190, 255)
                cv2.circle(vis, (px, py), 4 if idx in (4, 8) else 2, color, -1)
        cv2.putText(vis, tag, (8, 18), cv2.FONT_HERSHEY_SIMPLEX, 0.48, (74, 222, 128), 1, cv2.LINE_AA)
        return vis

    def _render_preview(
        self,
        frame: np.ndarray,
        obs: RawSightObservation,
        st: SightState,
        aux_frame: np.ndarray | None = None,
        aux_obs: RawSightObservation | None = None,
    ) -> None:
        if cv2 is None:
            return
        vis0 = self._annotate_cam(frame, obs, f"CAM {self.camera} | {st.source} ({st.gesture})")
        if aux_frame is not None:
            aux_idx = self.hand_camera if self.hand_camera is not None else (
                self.stereo_cameras[1] if len(self.stereo_cameras) >= 2 else -1
            )
            vis1 = self._annotate_cam(aux_frame, aux_obs, f"CAM {aux_idx} | dual")
            vis = np.hstack([vis0, vis1])
        else:
            vis = vis0
        ok, buf = cv2.imencode(".jpg", vis, [int(cv2.IMWRITE_JPEG_QUALITY), 74])
        if ok:
            with self._preview_lock:
                self._last_preview_jpg = buf.tobytes()

    def _run_loop(self) -> None:
        if cv2 is None:
            self.camera_error = "opencv (cv2) not installed"
            return
        cap = cv2.VideoCapture(self.camera, cv2.CAP_V4L2) if hasattr(cv2, "CAP_V4L2") else cv2.VideoCapture(self.camera)
        if not cap.isOpened():
            cap.release()
            cap = cv2.VideoCapture(self.camera)
        if not cap.isOpened():
            self.camera_error = f"failed to open camera index {self.camera}"
            return
        self.camera_open = True
        self.camera_error = None
        if hasattr(cv2, "VideoWriter_fourcc"):
            cap.set(cv2.CAP_PROP_FOURCC, cv2.VideoWriter_fourcc(*"MJPG"))
        cap.set(cv2.CAP_PROP_BUFFERSIZE, 1)
        # 1280x720 @ 60fps MJPG: rock-solid stationary focal length for MediaPipe VIDEO tracker + full 60Hz!
        cap.set(cv2.CAP_PROP_FRAME_WIDTH, 1280)
        cap.set(cv2.CAP_PROP_FRAME_HEIGHT, 720)
        cap.set(cv2.CAP_PROP_FPS, max(self.fps, 60))
        self.camera_res = [
            int(cap.get(cv2.CAP_PROP_FRAME_WIDTH) or 0),
            int(cap.get(cv2.CAP_PROP_FRAME_HEIGHT) or 0),
            int(round(cap.get(cv2.CAP_PROP_FPS) or 0)),
        ]
        period = 1.0 / float(self.fps)
        try:
            while not self._stop.is_set():
                t0 = time.monotonic()
                ok, frame = cap.read()
                if not ok or frame is None:
                    time.sleep(0.05)
                    continue
                obs = self.detector.process(frame, force_hands=(self.fusion.mode == "hand_ray"))
                with self._aux_obs_lock:
                    aux = self._aux_obs
                    aux_fr = self._aux_frame
                aux_fresh = aux if (aux is not None and (obs.ts - aux.ts) <= 0.18) else None
                if aux_fresh is not None:
                    if self.hand_camera is not None:
                        if aux_fresh.hand_conf > 0.35:
                            obs.hand_nx, obs.hand_ny, obs.hand_conf = aux_fresh.hand_nx, aux_fresh.hand_ny, aux_fresh.hand_conf
                            obs.pinch_strength = aux_fresh.pinch_strength
                            obs.open_palm = aux_fresh.open_palm
                            obs.pointing = aux_fresh.pointing
                    elif aux_fresh.hand_conf > obs.hand_conf:
                        obs.hand_nx, obs.hand_ny, obs.hand_conf = aux_fresh.hand_nx, aux_fresh.hand_ny, aux_fresh.hand_conf
                        obs.pinch_strength = max(obs.pinch_strength, aux_fresh.pinch_strength)
                        obs.open_palm = obs.open_palm or aux_fresh.open_palm
                        obs.pointing = obs.pointing or aux_fresh.pointing
                gaze_aux = aux_fresh if self.hand_camera is None else None
                st = self.fusion.update(obs, aux_obs=gaze_aux)
                self.frames_processed += 1
                now_m = time.monotonic()
                self._fps_ts_deque.append(now_m)
                if len(self._fps_ts_deque) >= 4:
                    dt_win = self._fps_ts_deque[-1] - self._fps_ts_deque[0]
                    if dt_win > 0.05:
                        self.live_fps = round((len(self._fps_ts_deque) - 1) / dt_win, 1)

                # Expire voice ring pulse after 6s if idle not sent
                if self._voice_state != "idle" and (now_m - self._voice_state_ts) > 6.0:
                    self._voice_state = "idle"
                # 1. Lock-free /dev/shm publish on EVERY frame (~0.005 ms -> VSync reticle!)
                self.shm.publish(st, voice_state=self._voice_state, auto_focus=self.auto_focus)

                # 2. Lazy on-demand /preview.jpg (zero wasted JPEG encoding when nobody is viewing preview!)
                if self.frames_processed <= 3 or (now_m - self._preview_requested_ts) <= 2.5:
                    if self.frames_processed % 3 == 0:
                        self._render_preview(frame, obs, st, aux_frame=aux_fr if aux_fresh else None, aux_obs=aux_fresh)

                # 3. Non-blocking async HTTP push to Ghosthand :8767 (never stalls the 60fps loop!)
                if self.frames_processed % 2 == 0 or st.gesture == "pinch_click":
                    payload = st.to_payload()
                    payload["workspace"] = self.workspace
                    payload["gesture_click"] = self.gesture_click
                    with self._push_lock:
                        self._push_pending = payload
                    self._push_event.set()

                # 4. Real OS Wayland/X11 cursor control OR Intentional Double-Blink Window Activation!
                if self.control_cursor and st.confidence >= 0.35:
                    if st.gesture == "open_palm_stop":
                        self.control_cursor = False
                    else:
                        self.uinput.move(st.nx, st.ny, deadzone=0.0025)
                        if self.gesture_click and st.gesture == "pinch_click":
                            self.uinput.click()
                elif self.auto_focus and st.gesture == "double_blink":
                    # Intentional Double-Blink: warp cursor to the exact pre-blink gaze spot (NO CLICK!)
                    # GNOME 'sloppy' focus + auto-raise immediately activates that window!
                    self.uinput.move(st.nx, st.ny, deadzone=0.0)
                    self._last_focused_xy = (st.nx, st.ny)
                    self._last_dictate_xy = (st.nx, st.ny)
                    self._last_dictate_ts = now_m
                rem = period - (time.monotonic() - t0)
                if rem > 0.001:
                    time.sleep(rem)
        finally:
            self.camera_open = False
            self.uinput.close()
            cap.release()


class _ThreadingHTTPServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def _selftest() -> None:
    cal = GazeCalibrator(path=Path("/tmp/ghosthand_sight_selftest_cal.json"))
    cal.reset()
    pts = [
        ([0.2, 0.2, -0.2, -0.2, -0.4, -0.4], 0.1, 0.1),
        ([0.8, 0.2, 0.2, -0.2, 0.4, -0.4], 0.9, 0.1),
        ([0.5, 0.5, 0.0, 0.0, 0.0, 0.0], 0.5, 0.5),
        ([0.2, 0.8, -0.2, 0.2, -0.4, 0.4], 0.1, 0.9),
        ([0.8, 0.8, 0.2, 0.2, 0.4, 0.4], 0.9, 0.9),
    ]
    for feat, sx, sy in pts:
        cal.add_sample(feat, sx, sy)
    sol = cal.solve()
    assert sol["ok"] and sol["rmse_norm"] < 0.03, f"calibration failed: {sol}"

    eng = SightFusionEngine(mode="eyes_pinch", calibrator=cal)
    st1 = eng.update(RawSightObservation(ts=1.0, gaze_feat=[0.8, 0.2, 0.2, -0.2, 0.4, -0.4], gaze_conf=0.94, pinch_strength=0.1))
    assert st1.source == "gaze" and st1.nx > 0.78 and st1.ny < 0.22, st1
    st2 = eng.update(RawSightObservation(ts=1.05, gaze_feat=[0.8, 0.2, 0.2, -0.2, 0.4, -0.4], gaze_conf=0.94, pinch_strength=0.85))
    assert st2.gesture == "pinch_click", st2
    cal.reset()
    mp_det = MediaPipeTasksSightDetector()
    print(json.dumps({"ok": True, "mediapipe_tasks_ready": mp_det.available, "calibration": sol}, indent=2))


def main() -> None:
    ap = argparse.ArgumentParser(description="Ghosthand Sight (MediaPipe Tasks Eye-Gaze + Hand-Pointing)")
    ap.add_argument("--camera", type=int, default=DEFAULT_CAMERA)
    ap.add_argument("--hand-camera", type=int, default=None, help="Optional 2nd dedicated hand-tracking webcam index")
    ap.add_argument("--stereo-cameras", default="", help="Optional comma-separated stereo webcam indices, e.g. 0,2")
    ap.add_argument("--ghosthand-url", default=DEFAULT_GHOSTHAND_URL)
    ap.add_argument("--workspace", choices=["desktop", "ghost"], default="desktop")
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=DEFAULT_PORT)
    ap.add_argument("--mode", choices=["eyes_pinch", "hand_ray", "fused"], default="eyes_pinch")
    ap.add_argument("--fps", type=int, default=30)
    ap.add_argument("--gesture-click", action="store_true")
    ap.add_argument("--selftest", action="store_true")
    args = ap.parse_args()

    if args.selftest:
        _selftest()
        return

    stereo = [int(x.strip()) for x in args.stereo_cameras.split(",") if x.strip().isdigit()]
    daemon = SightDaemon(
        camera=stereo[0] if stereo else args.camera,
        hand_camera=args.hand_camera,
        stereo_cameras=stereo,
        ghosthand_url=args.ghosthand_url,
        workspace=args.workspace,
        mode=args.mode,
        fps=args.fps,
        gesture_click=args.gesture_click,
    )
    daemon.start()

    class Handler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, format: str, *a: Any) -> None:  # noqa: A002
            return

        def _cors(self) -> None:
            self.send_header("Access-Control-Allow-Origin", "*")
            self.send_header("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
            self.send_header("Access-Control-Allow-Headers", "Content-Type")

        def do_OPTIONS(self) -> None:
            self.send_response(204)
            self._cors()
            self.send_header("Content-Length", "0")
            self.end_headers()

        def _json(self, code: int, obj: Any) -> None:
            raw = json.dumps(obj).encode("utf-8")
            self.send_response(code)
            self._cors()
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

        def do_GET(self) -> None:
            p = self.path.split("?", 1)[0]
            if p == "/health":
                self._json(200, {
                    "ok": True,
                    "backend": daemon.backend_name,
                    "mode": daemon.fusion.mode,
                    "calibrated": daemon.calibrator.calibrated,
                    "rmse_norm": daemon.calibrator.rmse,
                    "camera_open": daemon.camera_open,
                    "camera_error": daemon.camera_error,
                    "camera_res": daemon.camera_res,
                    "frames_processed": daemon.frames_processed,
                    "live_fps": daemon.live_fps,
                    "last_push_ok": daemon.last_push_ok,
                    "face_detected": daemon.fusion.state.gaze_conf > 0.2,
                    "face_cam0": daemon.fusion.face_cam0,
                    "face_cam1": daemon.fusion.face_cam1,
                    "hand_detected": daemon.fusion.state.hand_conf > 0.35,
                    "aux_camera_open": daemon.aux_camera_open,
                    "aux_camera_res": daemon.aux_camera_res,
                    "screen": [daemon.screen_w, daemon.screen_h],
                    "hud_running": daemon.hud_running(),
                    "control_cursor": daemon.control_cursor,
                    "auto_focus": daemon.auto_focus,
                    "voice_state": daemon._voice_state,
                    "gesture_click": daemon.gesture_click,
                    "uinput_error": daemon.uinput.error,
                    "raw_gaze_feat": [round(v, 4) for v in daemon.fusion.state.last_gaze_feat]
                    if daemon.fusion.state.last_gaze_feat
                    else None,
                })
                return
            if p == "/pointer":
                self._json(200, {"ok": True, "pointer": daemon.fusion.state.to_payload()})
                return
            if p == "/preview.jpg":
                jpg = daemon.get_preview_jpeg()
                if not jpg:
                    self._json(503, {"ok": False, "error": "no camera frame yet"})
                    return
                self.send_response(200)
                self._cors()
                self.send_header("Content-Type", "image/jpeg")
                self.send_header("Cache-Control", "no-store")
                self.send_header("Content-Length", str(len(jpg)))
                self.end_headers()
                self.wfile.write(jpg)
                return
            if p == "/overlay/hud":
                enabled = not daemon.hud_running()
                self._json(200, daemon.set_hud_overlay(enabled))
                return
            if p == "/overlay/calibrate":
                self._json(200, daemon.launch_fullscreen_calibration(recenter_only=False))
                return
            if p == "/overlay/recenter":
                self._json(200, daemon.launch_fullscreen_calibration(recenter_only=True))
                return
            self._json(404, {"ok": False, "error": "not found"})

        def do_POST(self) -> None:
            p = self.path.split("?", 1)[0]
            cl = int(self.headers.get("Content-Length") or 0)
            body = json.loads(self.rfile.read(cl).decode("utf-8")) if cl > 0 else {}
            if p == "/calibrate/point":
                feat = body.get("feat") or daemon.fusion.get_averaged_gaze_feat(max_age_s=0.35)
                aux_feat = daemon.fusion.get_averaged_aux_gaze_feat(max_age_s=0.35)
                if not feat and not aux_feat:
                    self._json(200, {"ok": False, "error": "No eyes/face detected in either camera — make sure your face is visible and lit."})
                    return
                n0 = daemon.calibrator.add_sample(feat, float(body["nx"]), float(body["ny"])) if feat else 0
                n1 = daemon.aux_calibrator.add_sample(aux_feat, float(body["nx"]), float(body["ny"])) if aux_feat else 0
                self._json(200, {"ok": True, "samples": max(n0, n1), "cam0_samples": n0, "cam1_samples": n1})
                return
            if p == "/calibrate/solve":
                sol0 = daemon.calibrator.solve()
                sol1 = daemon.aux_calibrator.solve()
                if sol0.get("ok") or sol1.get("ok"):
                    rmses = [s["rmse_norm"] for s in (sol0, sol1) if s.get("ok") and s.get("rmse_norm") is not None]
                    self._json(200, {
                        "ok": True,
                        "rmse_norm": round(float(np.mean(rmses)), 4) if rmses else 0.0,
                        "cam0": sol0,
                        "cam1": sol1,
                    })
                else:
                    self._json(200, sol0)
                return
            if p == "/calibrate/reset":
                daemon.calibrator.reset()
                daemon.aux_calibrator.reset()
                self._json(200, {"ok": True})
                return
            if p == "/calibrate/recenter":
                feat = body.get("feat") or daemon.fusion.get_averaged_gaze_feat(max_age_s=0.5)
                aux_feat = daemon.fusion.get_averaged_aux_gaze_feat(max_age_s=0.5)
                tx = float(body.get("nx", 0.5))
                ty = float(body.get("ny", 0.5))
                r0 = daemon.calibrator.recenter(feat, tx, ty) if feat else {"ok": False}
                r1 = daemon.aux_calibrator.recenter(aux_feat, tx, ty) if aux_feat else {"ok": False}
                self._json(200, {"ok": bool(r0.get("ok") or r1.get("ok")), "cam0": r0, "cam1": r1})
                return
            if p == "/uinput/dictate":
                res = daemon.dictate_at_gaze(
                    str(body.get("text") or ""),
                    click_to_focus=bool(body.get("click_to_focus", True)),
                    auto_enter=bool(body.get("auto_enter", False)),
                    nx=body.get("nx"),
                    ny=body.get("ny"),
                )
                self._json(200, res)
                return
            if p == "/uinput/click":
                gx, gy, _ = daemon.get_target_xy(body.get("nx"), body.get("ny"))
                daemon.uinput.move(gx, gy, deadzone=0.0)
                time.sleep(0.015)
                ok = daemon.uinput.click(str(body.get("button") or "left"), int(body.get("count") or 1))
                daemon._latched_xy = None
                self._json(200, {"ok": ok, "nx": round(gx, 4), "ny": round(gy, 4), "error": daemon.uinput.error})
                return
            if p == "/uinput/scroll":
                gx, gy, _ = daemon.get_target_xy(body.get("nx"), body.get("ny"))
                daemon.uinput.move(gx, gy, deadzone=0.0)
                time.sleep(0.015)
                ok = daemon.uinput.scroll(int(body.get("ticks") or -4))
                self._json(200, {"ok": ok, "nx": round(gx, 4), "ny": round(gy, 4)})
                return
            if p == "/voice_state":
                self._json(200, daemon.set_voice_state(str(body.get("state") or "idle"), latch=bool(body.get("latch", False))))
                return
            if p == "/uinput/key":
                ok = daemon.keyboard.press_key(
                    str(body.get("key") or "enter"),
                    count=int(body.get("count") or 1),
                    ctrl=bool(body.get("ctrl", False)),
                )
                self._json(200, {"ok": ok, "error": daemon.keyboard.error})
                return
            if p == "/mode":
                mode = str(body.get("mode") or daemon.fusion.mode or "eyes_pinch")
                if mode not in ("eyes_pinch", "hand_ray", "fused"):
                    self._json(400, {"ok": False, "error": "invalid mode"})
                    return
                daemon.fusion.mode = mode
                if "gesture_click" in body:
                    daemon.gesture_click = bool(body["gesture_click"])
                if "control_cursor" in body:
                    daemon.control_cursor = bool(body["control_cursor"])
                if "auto_focus" in body:
                    daemon.set_auto_focus(bool(body["auto_focus"]))
                self._json(200, {
                    "ok": True,
                    "mode": mode,
                    "gesture_click": daemon.gesture_click,
                    "control_cursor": daemon.control_cursor,
                    "auto_focus": daemon.auto_focus,
                })
                return
            if p == "/overlay/hud":
                enabled = bool(body.get("enabled", not daemon.hud_running()))
                self._json(200, daemon.set_hud_overlay(enabled))
                return
            if p == "/overlay/calibrate":
                self._json(200, daemon.launch_fullscreen_calibration(recenter_only=False))
                return
            if p == "/overlay/recenter":
                self._json(200, daemon.launch_fullscreen_calibration(recenter_only=True))
                return
            self._json(404, {"ok": False, "error": "not found"})

    srv = _ThreadingHTTPServer((args.host, args.port), Handler)
    signal.signal(signal.SIGTERM, lambda *_: threading.Thread(target=srv.shutdown, daemon=True).start())
    signal.signal(signal.SIGINT, lambda *_: threading.Thread(target=srv.shutdown, daemon=True).start())
    print(f"Ghosthand Sight ({daemon.backend_name}) ready on http://{args.host}:{args.port} -> {args.ghosthand_url}", flush=True)
    try:
        srv.serve_forever()
    finally:
        daemon.stop()


if __name__ == "__main__":
    main()
