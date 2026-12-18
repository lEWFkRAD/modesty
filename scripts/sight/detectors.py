"""Vision detectors: MediaPipe Tasks (Face+Iris+Blendshapes+Hand) & OpenCV fallback."""
from __future__ import annotations

import math
import os
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

import numpy as np

from .ipc import DEFAULT_MODEL_DIR

try:
    import cv2  # type: ignore
except Exception:
    cv2 = None


@dataclass
class RawSightObservation:
    ts: float = 0.0
    gaze_feat: list[float] | None = None  # [iris_x, iris_y, yaw, pitch, blend_lr, blend_ud, face_cx, face_cy, iod]
    gaze_conf: float = 0.0
    blink_score: float = 0.0
    face_box: tuple[float, float, float, float] | None = None  # mirrored (fx0, fy0, fx1, fy1) matching hand_nx/ny
    hand_nx: float | None = None
    hand_ny: float | None = None
    hand_conf: float = 0.0
    pinch_strength: float = 0.0
    mid_pinch_strength: float = 0.0
    pinch_dist: float = 0.0
    mid_pinch_dist: float = 0.0
    palm_scale: float = 0.14
    two_finger_scroll: bool = False
    fist_clutch: bool = False
    open_palm: bool = False
    pointing: bool = False
    palm_facing: bool = True
    backend: str = "mediapipe-tasks"
    debug_pts: dict[str, Any] = field(default_factory=dict, repr=False)


class MediaPipeTasksSightDetector:
    """Stationary-frame FaceLandmarker (478+iris+blendshapes+roll derotation) +
    adaptive-rate downscaled HandLandmarker (21 joints, orientation-invariant gestures)."""

    def __init__(self, model_dir: Path = DEFAULT_MODEL_DIR, *, run_hands: bool = True) -> None:
        self.available = False
        self.run_hands = bool(run_hands)
        self._face_lm: Any = None
        self._hand_lm: Any = None
        self._mp: Any = None
        self._ts_ms = 0
        self._hand_frame_idx = 0
        self._last_hand_seen_ts = 0.0
        self._last_hand_obs: tuple[Any, ...] | None = None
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

        # 1) Stationary downscaled FaceLandmarker (640x360 cuts pixel bandwidth 4x with identical normalized coords!)
        if fw > 640:
            face_w = 640
            face_h = max(180, int(round(fh * (face_w / float(fw)))))
            face_bgr = cv2.resize(bgr, (face_w, face_h), interpolation=cv2.INTER_LINEAR)
        else:
            face_bgr = bgr
            face_w, face_h = fw, fh
        face_rgb = cv2.cvtColor(face_bgr, cv2.COLOR_BGR2RGB)
        face_mp_img = self._mp.Image(image_format=self._mp.ImageFormat.SRGB, data=face_rgb)
        fres = self._face_lm.detect_for_video(face_mp_img, self._ts_ms)
        if fres.face_landmarks:
            lm = fres.face_landmarks[0]
            if len(lm) >= 478:
                aspect = float(face_w) / float(max(1, face_h))

                def eye_ratio_isotropic(inner: int, outer: int, iris: int) -> tuple[float, float]:
                    """Compute iris offset in isotropic eye-width units using the rigid skull eye-corner frame.

                    Returns isotropic (dx, dy) offsets centered at 0.0 so head-roll derotation is exact
                    (no anisotropic X/Y warping when tilting head!).
                    """
                    ix0, iy0 = lm[inner].x * aspect, lm[inner].y
                    ox0, oy0 = lm[outer].x * aspect, lm[outer].y
                    px, py = lm[iris].x * aspect, lm[iris].y
                    ex, ey = ox0 - ix0, oy0 - iy0
                    elen = max(1e-4, math.hypot(ex, ey))
                    ux, uy = ex / elen, ey / elen
                    # Exact 90-degree downward perpendicular in image coordinates (+X right, +Y down)
                    vx, vy = -uy, ux
                    if vy < 0.0:
                        vx, vy = -vx, -vy
                    mx, my = 0.5 * (ix0 + ox0), 0.5 * (iy0 + oy0)
                    dx_iso = ((px - mx) * ux + (py - my) * uy) / elen
                    dy_iso = ((px - mx) * vx + (py - my) * vy) / elen
                    return dx_iso, dy_iso

                ldx, ldy = eye_ratio_isotropic(33, 133, 468)
                rdx, rdy = eye_ratio_isotropic(362, 263, 473)
                dix_iso = (ldx + rdx) * 0.5
                diy_iso = (ldy + rdy) * 0.5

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

                # Exact isotropic world-space head-roll compensation BEFORE vertical 0.45 scaling
                # so ear-to-shoulder head tilts stay locked without diagonal X/Y warping!
                roll = math.atan2(
                    (lm[263].y - lm[33].y) * float(face_h),
                    max(1e-5, (lm[263].x - lm[33].x) * float(face_w)),
                )
                if 0.02 < abs(roll) < 0.95:
                    cr_r, sr_r = math.cos(roll), math.sin(roll)
                    rx_iso = dix_iso * cr_r - diy_iso * sr_r
                    ry_iso = dix_iso * sr_r + diy_iso * cr_r
                    dix_iso, diy_iso = rx_iso, ry_iso
                    # blr has opposite X sign to unmirrored image X (+blr = subject right = -image X)
                    blr_w = blr * cr_r + bud * sr_r
                    bud_w = -blr * sr_r + bud * cr_r
                    blr, bud = blr_w, bud_w

                iris_x = max(-0.2, min(1.2, 0.5 + dix_iso))
                iris_y = max(-0.2, min(1.2, 0.5 + diy_iso / 0.45))

                # Normalized head-translation & depth features for ultrawide parallax compensation:
                # leaning left/right (face_cx), slouching (face_cy), or closer/further (iod)
                face_cx = max(0.0, min(1.0, 1.0 - 0.5 * (lm[234].x + lm[454].x)))
                face_cy = max(0.0, min(1.0, 0.5 * (lm[10].y + lm[152].y)))
                iod = max(0.02, min(0.8, math.hypot((lm[263].x - lm[33].x) * aspect, lm[263].y - lm[33].y)))

                obs.gaze_feat = [iris_x, iris_y, yaw, pitch, blr, bud, face_cx, face_cy, iod]
                obs.gaze_conf = 0.94
                obs.blink_score = blink_score
                # Mirrored normalized face bounding box matching hand_nx/hand_ny (used by beard/face-touch guard)
                m_xs = (1.0 - lm[234].x, 1.0 - lm[454].x, 1.0 - lm[10].x, 1.0 - lm[152].x)
                f_ys = (lm[10].y, lm[152].y, lm[234].y, lm[454].y)
                obs.face_box = (
                    max(0.0, min(m_xs)),
                    max(0.0, min(f_ys)),
                    min(1.0, max(m_xs)),
                    min(1.0, max(f_ys)),
                )
                obs.debug_pts["irises"] = [(lm[468].x, lm[468].y), (lm[473].x, lm[473].y)]
                # Export padded normalized eye boxes for BRIO 850nm IR PCCR pupil-glint fusion!
                def _eye_box(c1: int, c2: int, top: int, bot: int) -> tuple[float, float, float, float]:
                    ex0, ex1 = min(lm[c1].x, lm[c2].x), max(lm[c1].x, lm[c2].x)
                    ey0, ey1 = min(lm[top].y, lm[bot].y), max(lm[top].y, lm[bot].y)
                    pad_x = max(0.012, (ex1 - ex0) * 0.45)
                    pad_y = max(0.015, (ey1 - ey0) * 1.15)
                    return (
                        max(0.0, ex0 - pad_x), max(0.0, ey0 - pad_y),
                        min(1.0, ex1 + pad_x), min(1.0, ey1 + pad_y),
                    )
                obs.debug_pts["eye_boxes"] = [_eye_box(33, 133, 159, 145), _eye_box(362, 263, 386, 374)]

        # 2) Adaptive-rate downscaled HandLandmarker (10Hz idle -> full FPS when hand enters)
        if self.run_hands and self._hand_lm is not None:
            self._hand_frame_idx += 1
            hand_active = force_hands or ((obs.ts - self._last_hand_seen_ts) <= 1.2)
            if hand_active or (self._hand_frame_idx % 3 == 0):
                hw = 512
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
                    ring_mcp, ring_pip, ring_tip = hlm[13], hlm[14], hlm[16]
                    pinky_mcp, pinky_pip, pinky_tip = hlm[17], hlm[18], hlm[20]

                    aspect = float(hw) / float(max(1, hh))
                    def _dist(a: Any, b: Any) -> float:
                        return math.hypot((a.x - b.x) * aspect, a.y - b.y)

                    palm_scale = max(0.03, _dist(mid_mcp, wrist))
                    obs.palm_scale = palm_scale

                    pinch_dist = _dist(thumb_tip, idx_tip) / palm_scale
                    mid_pinch_dist = _dist(thumb_tip, mid_tip) / palm_scale
                    obs.pinch_dist = pinch_dist
                    obs.mid_pinch_dist = mid_pinch_dist
                    obs.pinch_strength = max(0.0, min(1.0, (0.46 - pinch_dist) / 0.24))
                    obs.mid_pinch_strength = max(0.0, min(1.0, (0.44 - mid_pinch_dist) / 0.22))

                    def _extended(mcp: Any, pip: Any, tip: Any) -> bool:
                        return _dist(tip, wrist) > _dist(pip, wrist) * 1.12 and _dist(tip, wrist) > _dist(mcp, wrist) * 1.24

                    def _curled(pip: Any, tip: Any) -> bool:
                        return _dist(tip, wrist) < _dist(pip, wrist) * 0.96

                    ext_index = _extended(idx_mcp, idx_pip, idx_tip)
                    ext_mid = _extended(mid_mcp, mid_pip, mid_tip)
                    ext_ring = _extended(ring_mcp, ring_pip, ring_tip)
                    ext_pinky = _extended(pinky_mcp, pinky_pip, pinky_tip)
                    curled_index = _curled(idx_pip, idx_tip)
                    curled_mid = _curled(mid_pip, mid_tip)
                    curled_ring = _curled(ring_pip, ring_tip)
                    curled_pinky = _curled(pinky_pip, pinky_tip)

                    obs.open_palm = (
                        ext_index and ext_mid and ext_ring and ext_pinky
                        and pinch_dist > 0.36 and mid_pinch_dist > 0.36
                    )
                    obs.two_finger_scroll = (
                        ext_index and ext_mid and curled_ring and curled_pinky
                        and pinch_dist > 0.38 and mid_pinch_dist > 0.38
                    )
                    obs.fist_clutch = (
                        curled_index and curled_mid and curled_ring and curled_pinky
                    )
                    obs.pointing = (not obs.open_palm) and (not obs.fist_clutch)

                    # Palm-facing + upright intent gate: rejects hands flat over keyboard or edge-on passing frame
                    vx1, vy1 = (idx_mcp.x - wrist.x) * aspect, idx_mcp.y - wrist.y
                    vx2, vy2 = (pinky_mcp.x - wrist.x) * aspect, pinky_mcp.y - wrist.y
                    palm_area_ratio = abs(vx1 * vy2 - vy1 * vx2) / max(1e-4, palm_scale * palm_scale)
                    upright = wrist.y >= (idx_mcp.y + mid_mcp.y) * 0.5 - 0.08
                    obs.palm_facing = bool(upright and palm_area_ratio >= 0.12)

                    anchor_x = 1.0 - (idx_mcp.x * 0.45 + mid_mcp.x * 0.40 + wrist.x * 0.15)
                    anchor_y = idx_mcp.y * 0.45 + mid_mcp.y * 0.40 + wrist.y * 0.15
                    obs.hand_nx = max(0.0, min(1.0, anchor_x))
                    obs.hand_ny = max(0.0, min(1.0, anchor_y))
                    obs.hand_conf = 0.96
                    obs.debug_pts["hand"] = [(p.x, p.y) for p in hlm]
                    self._last_hand_obs = (
                        obs.hand_nx, obs.hand_ny, obs.hand_conf, obs.pinch_strength,
                        obs.mid_pinch_strength, obs.pinch_dist, obs.mid_pinch_dist,
                        obs.palm_scale, obs.two_finger_scroll,
                        obs.fist_clutch, obs.open_palm, obs.pointing, obs.palm_facing, obs.debug_pts["hand"],
                    )
                else:
                    self._last_hand_obs = None
            elif self._last_hand_obs is not None and (obs.ts - self._last_hand_seen_ts) <= 0.18:
                (
                    obs.hand_nx, obs.hand_ny, obs.hand_conf, obs.pinch_strength,
                    obs.mid_pinch_strength, obs.pinch_dist, obs.mid_pinch_dist,
                    obs.palm_scale, obs.two_finger_scroll,
                    obs.fist_clutch, obs.open_palm, obs.pointing, obs.palm_facing, hpts,
                ) = self._last_hand_obs
                obs.debug_pts["hand"] = hpts

        return obs


class OpenCvSightDetector:
    """Minimal fallback detector when MediaPipe Tasks models are absent."""

    def __init__(self) -> None:
        self.available = cv2 is not None
        self._face_cascade = None
        if cv2 is not None:
            haar_root = getattr(cv2, "data", None)
            base = getattr(haar_root, "haarcascades", "") if haar_root else ""
            face_xml = os.path.join(base, "haarcascade_frontalface_default.xml")
            if os.path.isfile(face_xml):
                self._face_cascade = cv2.CascadeClassifier(face_xml)

    def process(self, bgr: np.ndarray, *, force_hands: bool = False) -> RawSightObservation:
        obs = RawSightObservation(ts=time.monotonic(), backend="opencv-fallback")
        if cv2 is None or bgr is None or bgr.size == 0 or self._face_cascade is None:
            return obs
        h, w = bgr.shape[:2]
        gray = cv2.cvtColor(bgr, cv2.COLOR_BGR2GRAY)
        faces = self._face_cascade.detectMultiScale(gray, 1.15, 4, minSize=(48, 48))
        if len(faces) > 0:
            fx, fy, fw, fh = max(faces, key=lambda r: int(r[2]) * int(r[3]))
            hx = (fx + fw * 0.5) / float(max(1, w))
            hy = (fy + fh * 0.5) / float(max(1, h))
            obs.gaze_feat = [hx, hy, 0.5 - hx, 0.5 - hy, 0.0, 0.0]
            obs.gaze_conf = 0.45
        return obs
