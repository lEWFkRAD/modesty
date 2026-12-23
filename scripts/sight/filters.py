"""One-Euro adaptive low-pass filters and head-tilt-proof ultrawide gaze calibrator."""
from __future__ import annotations

import copy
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


EYE_CONTACT_MAX_ERROR = 0.06  # side to side, of the screen width
EYE_CONTACT_EDGE = 0.18  # the mouse has to sit in this outer part of the screen


def eye_contact_zone(
    rect: tuple[float, float, float, float], err_x: float | None, err_y: float | None
) -> tuple[float, float, float, float] | None:
    """Where a look counts as looking at the 3D mouse, or None if that can't be told reliably.

    Eye contact replaces the wake word, so a wrong yes sends whatever is said next to Modesty. A webcam
    measures side to side well and up and down poorly, so the mouse must be off to one side, away from
    what the user normally reads.
    """
    if err_x is None or err_y is None or not 0.0 < err_x <= EYE_CONTACT_MAX_ERROR:
        return None
    x0, y0, x1, y1 = rect
    if EYE_CONTACT_EDGE < (x0 + x1) / 2 < 1.0 - EYE_CONTACT_EDGE:
        return None
    mx, my = max(0.02, err_x), min(0.30, max(0.03, 1.5 * err_y))
    return x0 - mx, y0 - my, x1 + mx, y1 + my


class GazeCalibrator:
    """Head-tilt & parallax-proof ultrawide standardized Ridge + smooth Gaussian RBF calibrator.

    Maps 9D gaze+orientation+head-translation features:
      [iris_x, iris_y, yaw, pitch, blend_lr, blend_ud, face_cx, face_cy, iod] -> screen (nx, ny)
    (Backwards-compatible with 6D inputs and legacy v4 calibration files.)
    Physical `MIN_STD` floors prevent low-variance head axes from exploding when you shift,
    tilt, or nod your head differently after calibration.
    """

    FEAT_DIM = 9
    PHI_DIM = 10
    MIN_STD = np.array([0.06, 0.04, 0.12, 0.12, 0.20, 0.12, 0.12, 0.10, 0.05], dtype=np.float64)
    RBF_MASK = np.array([1.0, 1.0, 1.0, 0.0, 1.0, 1.0, 0.5, 0.5, 0.3], dtype=np.float64)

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
        self._last_bias_save_ts: float = 0.0
        self._saved_bias: tuple[float, float] = (0.0, 0.0)
        self.adapt_count: int = 0
        self.rmse: float | None = None  # on the dots it learned from, so it looks better than it is
        self.err_x: float | None = None  # on dots left out of the fit
        self.err_y: float | None = None
        self.load()

    @classmethod
    def _pad_feat(cls, feat: list[float]) -> list[float]:
        out = [float(v) for v in feat[: cls.FEAT_DIM]]
        defaults = [0.5, 0.5, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5, 0.14]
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
        self.rmse = self.err_x = self.err_y = None
        try:
            if self.path.exists():
                self.path.unlink()
        except OSError:
            pass

    def start_over(self) -> None:
        """Begin a new set of dots. The current fit stays in use until the new one is solved."""
        self._samples = []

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

    def adapt_bias(
        self,
        feat: list[float],
        target_nx: float,
        target_ny: float,
        *,
        alpha: float = 0.08,
        max_err: float = 0.22,
    ) -> dict[str, Any]:
        """Zero-effort online drift adaptation from implicit ground-truth clicks.

        Only nudges bias when the click is inside the interior of the screen and the current
        gaze prediction is reasonably near the click (<= max_err), preventing corruption when
        clicking blindly while looking at another window.
        """
        if not self.calibrated:
            return {"ok": False, "reason": "not calibrated"}
        tx, ty = float(target_nx), float(target_ny)
        if not (0.03 <= tx <= 0.97 and 0.03 <= ty <= 0.97):
            return {"ok": False, "reason": "edge click ignored"}
        px, py = self.predict(feat)
        ex = tx - px
        ey = ty - py
        err = math.hypot(ex, ey)
        if err > max_err:
            return {"ok": False, "reason": "gaze-click mismatch", "err": round(err, 4)}
        a = max(0.01, min(0.25, float(alpha)))
        self.bias_x = max(-0.25, min(0.25, self.bias_x + ex * a))
        self.bias_y = max(-0.25, min(0.25, self.bias_y + ey * a))
        self.adapt_count += 1
        now = time.monotonic()
        if (now - self._last_bias_save_ts) >= 15.0 and (
            abs(self.bias_x - self._saved_bias[0]) >= 0.004 or abs(self.bias_y - self._saved_bias[1]) >= 0.004
        ):
            self.save()
        return {
            "ok": True,
            "err": round(err, 4),
            "bias_x": round(self.bias_x, 4),
            "bias_y": round(self.bias_y, 4),
            "adapt_count": self.adapt_count,
        }

    def solve(self) -> dict[str, Any]:
        res = self._fit()
        if res.get("ok"):
            self.err_x, self.err_y = self._left_out_error()
            self.save()
            res["err_x"], res["err_y"] = self.err_x, self.err_y
        return res

    def _fit(self) -> dict[str, Any]:
        if len(self._samples) < 4:
            return {"ok": False, "error": f"need at least 4 calibration points (have {len(self._samples)})"}
        F_real = np.asarray([f for f, _ in self._samples], dtype=np.float64)
        yx_real = np.array([pt[0] for _, pt in self._samples], dtype=np.float64)
        yy_real = np.array([pt[1] for _, pt in self._samples], dtype=np.float64)

        mean = F_real.mean(axis=0)
        std_raw = F_real.std(axis=0)
        std = np.where(std_raw > 1e-4, np.maximum(std_raw, self.MIN_STD), 1.0)
        Z_real = (F_real - mean) / std
        Z_real[:, std_raw <= 1e-4] = 0.0

        # Physical Vestibulo-Ocular Reflex (VOR) head-tilt invariance augmentation:
        # When head pitch/yaw had small variance during calibration, synthesize balanced ±0.20 rad
        # head-nod / head-turn pairs where the eyeballs counter-rotate to hold the SAME screen target.
        aug_F: list[np.ndarray] = []
        aug_yx: list[float] = []
        aug_yy: list[float] = []
        if len(self._samples) >= 9:
            # Pick representative interior samples near center to anchor VOR pitch/yaw cancellation
            order = np.argsort(np.hypot(yx_real - 0.5, yy_real - 0.5))[: min(3, len(self._samples))]
            for idx in order:
                base_f = F_real[idx]
                bx, by = float(yx_real[idx]), float(yy_real[idx])
                if std_raw[3] < 0.10:  # Pitch VOR: chin up (+dp) -> eyes look down (+iris_y, +bud)
                    for dp in (-0.20, 0.20):
                        f_p = base_f.copy()
                        f_p[3] += dp
                        f_p[1] += 0.22 * dp
                        f_p[5] += 0.65 * dp
                        aug_F.append(f_p)
                        aug_yx.append(bx)
                        aug_yy.append(by)
                if std_raw[2] < 0.10:  # Yaw VOR: head left (+dy) -> eyes look right (-iris_x, +blr)
                    for dy in (-0.20, 0.20):
                        f_y = base_f.copy()
                        f_y[2] += dy
                        f_y[0] -= 0.20 * dy
                        f_y[4] += 0.65 * dy
                        aug_F.append(f_y)
                        aug_yx.append(bx)
                        aug_yy.append(by)

        if aug_F:
            F_aug = np.vstack(aug_F)
            Z_aug = (F_aug - mean) / std
            Z_aug[:, std_raw <= 1e-4] = 0.0
            # Keep pitch/yaw active in Z_aug even when real calibration variance was tiny
            if std_raw[3] < 0.10:
                Z_aug[:, 3] = (F_aug[:, 3] - mean[3]) / self.MIN_STD[3]
                Z_real[:, 3] = (F_real[:, 3] - mean[3]) / self.MIN_STD[3]
            if std_raw[2] < 0.10:
                Z_aug[:, 2] = (F_aug[:, 2] - mean[2]) / self.MIN_STD[2]
                Z_real[:, 2] = (F_real[:, 2] - mean[2]) / self.MIN_STD[2]
            Z_fit = np.vstack([Z_real, Z_aug])
            yx_fit = np.concatenate([yx_real, np.asarray(aug_yx, dtype=np.float64)])
            yy_fit = np.concatenate([yy_real, np.asarray(aug_yy, dtype=np.float64)])
            # Real points get weight 1.0, physical VOR anchors get weight 0.35 (strong enough to cancel tilt!)
            w_rows = np.concatenate([np.ones(len(Z_real)), np.full(len(Z_aug), 0.35)])
        else:
            Z_fit, yx_fit, yy_fit = Z_real, yx_real, yy_real
            w_rows = np.ones(len(Z_real))

        X_fit = np.hstack([np.ones((len(Z_fit), 1), dtype=np.float64), Z_fit])
        X_real = np.hstack([np.ones((len(Z_real), 1), dtype=np.float64), Z_real])
        reg_diag = np.full(X_fit.shape[1], self.ridge_lambda, dtype=np.float64)
        reg_diag[0] = 0.0
        for i in range(self.FEAT_DIM):
            if std_raw[i] < self.MIN_STD[i] and not (aug_F and i in (2, 3)):
                reg_diag[i + 1] = self.ridge_lambda * 4.0
        W_mat = X_fit.T * w_rows
        A = W_mat @ X_fit + np.diag(reg_diag)
        wx = np.linalg.solve(A, W_mat @ yx_fit)
        wy = np.linalg.solve(A, W_mat @ yy_fit)

        pred_x = X_real @ wx
        pred_y = X_real @ wy

        rbf_z = None
        rbf_wx = None
        rbf_wy = None
        rbf_sigma = 1.5
        if len(self._samples) >= 9:
            Zm = Z_real * self.RBF_MASK
            diff = Zm[:, None, :] - Zm[None, :, :]
            d2 = np.sum(diff * diff, axis=2)
            pos_d = np.sqrt(d2[d2 > 1e-8])
            rbf_sigma = float(max(1.2, float(np.median(pos_d)) * 0.95)) if pos_d.size else 1.5
            K = np.exp(-0.5 * d2 / (rbf_sigma ** 2))
            K_reg = K + np.eye(len(self._samples), dtype=np.float64) * 0.45
            rbf_wx = np.linalg.solve(K_reg, yx_real - pred_x)
            rbf_wy = np.linalg.solve(K_reg, yy_real - pred_y)
            rbf_z = Zm
            pred_x = pred_x + K @ rbf_wx
            pred_y = pred_y + K @ rbf_wy

        self._mean = mean
        eff_std = np.where(std_raw > 1e-4, np.maximum(std_raw, self.MIN_STD), 1e9)
        if aug_F:
            if std_raw[3] < 0.10:
                eff_std[3] = self.MIN_STD[3]
            if std_raw[2] < 0.10:
                eff_std[2] = self.MIN_STD[2]
        self._std = eff_std
        self._wx = wx
        self._wy = wy
        self._rbf_z = rbf_z
        self._rbf_wx = rbf_wx
        self._rbf_wy = rbf_wy
        self._rbf_sigma = rbf_sigma
        self.bias_x = 0.0
        self.bias_y = 0.0

        err = np.sqrt((pred_x - yx_real) ** 2 + (pred_y - yy_real) ** 2)
        self.rmse = float(np.sqrt(np.mean(err ** 2)))
        return {"ok": True, "samples": len(self._samples), "rmse_norm": round(self.rmse, 4)}

    def _left_out_error(self) -> tuple[float | None, float | None]:
        """Typical error (x, y) on a dot the fit has not seen: refit without each one in turn."""
        n = len(self._samples)
        if n < 6:
            return None, None
        errs = []
        for i, (feat, (tx, ty)) in enumerate(self._samples):
            other = copy.copy(self)
            other._samples = self._samples[:i] + self._samples[i + 1 :]
            if not other._fit().get("ok"):
                return None, None
            px, py = other.predict_raw(feat)
            errs.append((px - tx, py - ty))
        ex, ey = np.sqrt(np.mean(np.square(errs), axis=0))
        return float(ex), float(ey)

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
        ix, iy, yaw, pitch, blr, bud = self._pad_feat(feat)[:6]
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
                "v": 5,
                "mean": self._mean.tolist(),
                "std": self._std.tolist(),
                "wx": self._wx.tolist(),
                "wy": self._wy.tolist(),
                "bias_x": self.bias_x,
                "bias_y": self.bias_y,
                "rmse": self.rmse,
                "samples": len(self._samples),
                "err_x": self.err_x,
                "err_y": self.err_y,
                # Eye position numbers per dot, no images: lets a better fit be tried without redoing the dots.
                "raw": [[*f, *pt] for f, pt in self._samples],
            }
            if self._rbf_z is not None and self._rbf_wx is not None and self._rbf_wy is not None:
                payload["rbf_z"] = self._rbf_z.tolist()
                payload["rbf_wx"] = self._rbf_wx.tolist()
                payload["rbf_wy"] = self._rbf_wy.tolist()
                payload["rbf_sigma"] = self._rbf_sigma
            self.path.write_text(json.dumps(payload, indent=2), encoding="utf-8")
            self._last_bias_save_ts = time.monotonic()
            self._saved_bias = (self.bias_x, self.bias_y)
        except OSError:
            pass

    def load(self) -> None:
        try:
            if not self.path.exists():
                return
            data = json.loads(self.path.read_text(encoding="utf-8"))
            ver = data.get("v")
            if ver not in (4, 5):
                return
            mean = np.array(data["mean"], dtype=np.float64)
            std = np.array(data["std"], dtype=np.float64)
            wx = np.array(data["wx"], dtype=np.float64)
            wy = np.array(data["wy"], dtype=np.float64)
            # Gracefully upgrade legacy v4 (6D) calibration into 9D by zero-padding translation weights
            if ver == 4 and mean.shape == (6,) and std.shape == (6,) and wx.shape == (7,) and wy.shape == (7,):
                mean = np.concatenate([mean, np.array([0.5, 0.5, 0.14], dtype=np.float64)])
                std = np.concatenate([std, self.MIN_STD[6:]])
                wx = np.concatenate([wx, np.zeros(3, dtype=np.float64)])
                wy = np.concatenate([wy, np.zeros(3, dtype=np.float64)])
            if mean.shape == (self.FEAT_DIM,) and std.shape == (self.FEAT_DIM,) and wx.shape == (self.PHI_DIM,) and wy.shape == (self.PHI_DIM,):
                self._mean = mean
                self._std = np.maximum(std, self.MIN_STD)
                self._wx = wx
                self._wy = wy
                self.bias_x = float(data.get("bias_x") or 0.0)
                self.bias_y = float(data.get("bias_y") or 0.0)
                self._saved_bias = (self.bias_x, self.bias_y)
                self.rmse = float(data.get("rmse") or 0.0)
                self.err_x, self.err_y = data.get("err_x"), data.get("err_y")
                k = self.FEAT_DIM
                self._samples = [(r[:k], (r[k], r[k + 1])) for r in data.get("raw") or [] if len(r) == k + 2]
                if "rbf_z" in data and "rbf_wx" in data and "rbf_wy" in data:
                    rz = np.array(data["rbf_z"], dtype=np.float64)
                    if rz.ndim == 2 and rz.shape[1] == 6:
                        rz = np.hstack([rz, np.zeros((rz.shape[0], 3), dtype=np.float64)])
                    if rz.ndim == 2 and rz.shape[1] == self.FEAT_DIM:
                        self._rbf_z = rz * self.RBF_MASK
                        self._rbf_wx = np.array(data["rbf_wx"], dtype=np.float64)
                        self._rbf_wy = np.array(data["rbf_wy"], dtype=np.float64)
                        self._rbf_sigma = float(data.get("rbf_sigma") or 1.5)
        except Exception:
            pass
