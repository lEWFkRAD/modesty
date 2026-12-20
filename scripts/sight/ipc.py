"""IPC, shared memory, display geometry, and HTTP pointer push helpers for Ghosthand Sight."""
from __future__ import annotations

import fcntl
import http.client
import json
import mmap
import os
import re
import struct
import subprocess
import sys
import threading
import time
import urllib.parse
from pathlib import Path
from typing import Any

_PARENT_DIR = Path(__file__).resolve().parent.parent
if str(_PARENT_DIR) not in sys.path:
    sys.path.insert(0, str(_PARENT_DIR))

from ghosthand_common import ghosthand_auth_header, load_ghosthand_token  # noqa: E402

DEFAULT_CAMERA = 0
DEFAULT_GHOSTHAND_URL = "http://127.0.0.1:8767"
DEFAULT_PORT = 8769
DEFAULT_CALIBRATION_PATH = Path.home() / ".modesty" / "ghosthand_gaze_cal.json"
DEFAULT_AUX_CALIBRATION_PATH = Path.home() / ".modesty" / "ghosthand_gaze_cal_aux.json"
DEFAULT_HAND_CALIBRATION_PATH = Path.home() / ".modesty" / "ghosthand_hand_cal.json"
DEFAULT_SIGHT_PREFS_PATH = Path.home() / ".modesty" / "ghosthand_sight_prefs.json"
DEFAULT_MODEL_DIR = Path.home() / ".modesty" / "models" / "sight"

SHM_POINTER_PATH = "/dev/shm/ghosthand_sight_ptr"
# Lock-free 40-byte seqlock struct: seq(I), nx(f), ny(f), conf(f), pinch(f), src(B), gest(B), flags(H), ts(d), pub_ts(d)
SHM_POINTER_FMT = "<IffffBBHdd"
SHM_POINTER_SIZE = struct.calcsize(SHM_POINTER_FMT)

SHM_HOLOGRAM_RECT_PATH = "/dev/shm/modesty_hologram_rect"
# Lock-free 32-byte seqlock struct: seq(I), nx0(f), ny0(f), nx1(f), ny1(f), flags(I), pub_ts(d)
SHM_HOLOGRAM_RECT_FMT = "<IffffId"
SHM_HOLOGRAM_RECT_SIZE = struct.calcsize(SHM_HOLOGRAM_RECT_FMT)

HAND_STATE_NAMES = (
    "off", "idle", "gaze_jump", "glide", "freeze",
    "click", "drag", "right_click", "scroll", "clutch", "paused",
)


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
    """Resolve active Wayland/X11 user session environment for overlays & gsettings."""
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


def unlock_v4l2_fps(camera_index: int) -> bool:
    """Disable V4L2 exposure_auto_priority (0x009a0903) so Logitech BRIO runs true 60 FPS indoors."""
    VIDIOC_S_CTRL = 0xC008561C
    V4L2_CID_EXPOSURE_AUTO_PRIORITY = 0x009A0903
    try:
        fd = os.open(f"/dev/video{int(camera_index)}", os.O_RDWR | os.O_NONBLOCK)
        try:
            buf = bytearray(struct.pack("Ii", V4L2_CID_EXPOSURE_AUTO_PRIORITY, 0))
            fcntl.ioctl(fd, VIDIOC_S_CTRL, buf)
            return True
        finally:
            os.close(fd)
    except OSError:
        return False


class PointerPusher:
    """Keep-alive HTTP/1.1 pusher forwarding fused pointer payloads to Ghosthand (:8767)
    and capturing live AT-SPI magnetic snap control targets from the response!"""

    def __init__(self, ghosthand_url: str, auth_token: str | None = None) -> None:
        parsed = urllib.parse.urlsplit(ghosthand_url)
        self.host = parsed.hostname or "127.0.0.1"
        self.port = parsed.port or 8767
        self.auth_token = auth_token if auth_token is not None else load_ghosthand_token()
        self._conn: http.client.HTTPConnection | None = None
        self._lock = threading.Lock()
        self.last_snapped: dict[str, Any] | None = None
        self.last_snapped_ts: float = 0.0

    def _auth_header(self) -> str | None:
        if self.auth_token:
            return f"Bearer {self.auth_token}"
        tok = load_ghosthand_token()
        if tok:
            self.auth_token = tok
            return f"Bearer {tok}"
        return ghosthand_auth_header()

    def push(self, payload: dict[str, Any]) -> bool:
        body = json.dumps(payload).encode("utf-8")
        headers = {"Content-Type": "application/json", "Connection": "keep-alive"}
        auth = self._auth_header()
        if auth:
            headers["Authorization"] = auth
        with self._lock:
            for attempt in range(2):
                try:
                    if self._conn is None:
                        self._conn = http.client.HTTPConnection(self.host, self.port, timeout=0.35)
                    self._conn.request(
                        "POST",
                        "/pointer/update",
                        body=body,
                        headers=headers,
                    )
                    resp = self._conn.getresponse()
                    raw = resp.read()
                    if 200 <= resp.status < 300:
                        try:
                            d = json.loads(raw.decode("utf-8"))
                            sn = (d.get("pointer") or {}).get("snapped")
                            self.last_snapped = sn if isinstance(sn, dict) else None
                            self.last_snapped_ts = time.monotonic()
                        except Exception:
                            pass
                        return True
                    return False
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

    def close(self) -> None:
        with self._lock:
            if self._conn is not None:
                try:
                    self._conn.close()
                except Exception:
                    pass
                self._conn = None


class ShmPointerPublisher:
    """Lock-free POSIX /dev/shm seqlock publisher (~0.005 ms) for VSync reticle & gesture pill."""

    _SRC_IDS = {"none": 0, "gaze": 1, "hand": 2, "fused": 3}
    _GEST_IDS = {
        "idle": 0, "pointing": 1, "pinch_hold": 2, "pinch_click": 3,
        "open_palm": 4, "open_palm_stop": 5, "double_blink": 6,
    }
    _HAND_STATE_IDS = {name: i for i, name in enumerate(HAND_STATE_NAMES)}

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

    def publish(
        self,
        st: Any,
        *,
        voice_state: str = "idle",
        auto_focus: bool = False,
        hand_state: str = "off",
        snap_locked: bool = False,
        looking_at_hologram: bool = False,
    ) -> None:
        if self._mm is None:
            return
        src_id = self._SRC_IDS.get(st.source, 0)
        gest_id = self._GEST_IDS.get(st.gesture, 0)
        hs_id = self._HAND_STATE_IDS.get(hand_state, 0) & 0x0F
        flags = hs_id << 8
        if st.confidence >= 0.25:
            flags |= 1
        if voice_state == "listening":
            flags |= 2
        elif voice_state == "wake":
            flags |= 4
        if auto_focus:
            flags |= 8
        if snap_locked:
            flags |= 16
        if looking_at_hologram:
            flags |= 32
        self._seq = (self._seq + 1) & 0x7FFFFFFE
        odd = self._seq | 1
        even = (odd + 1) & 0x7FFFFFFE
        self._seq = even
        try:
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


class HologramBoundsReader:
    """Lock-free POSIX /dev/shm reader for live 3D holographic mouse screen bounds."""

    def __init__(self, path: str = SHM_HOLOGRAM_RECT_PATH) -> None:
        self.path = path
        self._fd: int | None = None
        self._mm: mmap.mmap | None = None
        self._last_retry: float = 0.0

    def _ensure_open(self, now: float) -> bool:
        if self._mm is not None:
            return True
        if (now - self._last_retry) < 1.0:
            return False
        self._last_retry = now
        try:
            if not os.path.exists(self.path):
                return False
            fd = os.open(self.path, os.O_RDONLY)
            if os.fstat(fd).st_size < SHM_HOLOGRAM_RECT_SIZE:
                os.close(fd)
                return False
            self._fd = fd
            self._mm = mmap.mmap(fd, SHM_HOLOGRAM_RECT_SIZE, access=mmap.ACCESS_READ)
            return True
        except OSError:
            self._fd = None
            self._mm = None
            return False

    def read_rect(self, max_age_s: float = 1.5) -> tuple[float, float, float, float] | None:
        now = time.monotonic()
        if not self._ensure_open(now) or self._mm is None:
            return None
        for _ in range(3):
            try:
                raw = self._mm[:SHM_HOLOGRAM_RECT_SIZE]
                seq1, nx0, ny0, nx1, ny1, flags, pub_ts = struct.unpack(SHM_HOLOGRAM_RECT_FMT, raw)
                if seq1 & 1:
                    continue
                seq2 = struct.unpack("<I", self._mm[0:4])[0]
                if seq1 != seq2:
                    continue
                if not (flags & 1):  # visible bit
                    return None
                if abs(now - pub_ts) > max_age_s:
                    return None
                if nx1 <= nx0 or ny1 <= ny0:
                    return None
                return (float(nx0), float(ny0), float(nx1), float(ny1))
            except Exception:
                return None
        return None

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
