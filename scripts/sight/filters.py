"""One-Euro adaptive low-pass filters and head-tilt-proof ultrawide gaze calibrator."""
from __future__ import annotations

import json
import math
import time
from pathlib import Path
from typing import Any

import numpy as np

from .ipc import DEFAULT_CALIBRATION_PATH


class OneEuroFilter1D:
    """Adaptive speed-dependent low-pass filter (Casiez et al., CHI 2012)."""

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
            self._x_prev = x
            self._t_prev = now
            return x
        dt = max(1e-3, min(0.25, now - self._t_prev))
        dx = (x - self._x_prev) / dt
        a_d = self._alpha(self.d_cutoff, dt)
        dx_hat = a_d * dx + (1.0 - a_d) * self._dx_prev
        cutoff = self.min_cutoff + self.beta * abs(dx_hat)
        a = self._alpha(cutoff, dt)
        x_hat = a * x + (1.0 - a) * self._x_prev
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


class GazeCalibrator:
    """Head-tilt-proof ultrawide standardized Ridge + smooth Gaussian RBF calibrator.

    Maps translation-invariant 6D gaze+orientation features:
      [iris_x, iris_y, yaw, pitch, blend_lr, blend_ud] -> screen (nx, ny)
    Physical `MIN_STD` floors prevent low-variance head axes (especially pitch) from
    exploding when you tilt or nod your head differently after calibration.
    """

    FEAT_DIM = 6
    PHI_DIM = 7
    MIN_STD = np.array([0.06, 0.04, 0.12, 0.12, 0.20, 0.12], dtype=np.float64)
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
            rbf_wx = np.linalg.solve(K_reg, yx - pred_x)
            rbf_wy = np.linalg.solve(K_reg, yy - pred_y)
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
        """Return UNCLAMPED (nx, ny) so off-screen/keyboard glances can be detected."""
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
            return nx + self.bias_x, ny + self.bias_y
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
