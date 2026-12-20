#!/usr/bin/env python3
"""Native GNOME Wayland desktop capture helper (`org.gnome.Mutter.ScreenCast` + PipeWire -> /dev/shm).

Runs under system `/usr/bin/python3` (which has PyGObject `gi` + `Gst` + `pipewiresrc`),
publishes double-buffered native `BGRx` frames into `/dev/shm/ghosthand_wayland_desktop.shm`
with zero `videoconvert` overhead, and auto-exits after `--idle-timeout` seconds of inactivity
so idle CPU and RAM drop to zero.
"""
from __future__ import annotations

import argparse
import ctypes
import mmap
import os
import signal
import struct
import sys
import time
from pathlib import Path

import gi

gi.require_version("Gst", "1.0")
from gi.repository import Gio, GLib, Gst  # noqa: E402

SHM_MAGIC = 0x4748574C  # 'GHWL'
SHM_HEADER_FMT = "<IIIIIIQQ24x"
SHM_HEADER_SIZE = struct.calcsize(SHM_HEADER_FMT)  # 64 bytes
DEFAULT_SHM_PATH = "/dev/shm/ghosthand_wayland_desktop.shm"


def _detect_primary_monitor(bus: Gio.DBusConnection) -> tuple[str | None, int, int]:
    """Query org.gnome.Mutter.DisplayConfig for logical desktop bounding box & primary connector."""
    try:
        res = bus.call_sync(
            "org.gnome.Mutter.DisplayConfig",
            "/org/gnome/Mutter/DisplayConfig",
            "org.gnome.Mutter.DisplayConfig",
            "GetCurrentState",
            None,
            None,
            Gio.DBusCallFlags.NONE,
            2000,
            None,
        ).unpack()
        monitors, logical_monitors = res[1], res[2]
        max_x, max_y = 0, 0
        primary_conn: str | None = None
        for lm in logical_monitors:
            lx, ly, scale, _transform, is_primary, lm_mons, _props = lm
            conn = lm_mons[0][0] if lm_mons else None
            if is_primary and conn:
                primary_conn = str(conn)
            # Find active physical mode for this logical monitor to compute logical extent
            mw, mh = 0, 0
            for mon in monitors:
                spec, modes, _mprops = mon
                if conn and spec[0] == conn:
                    for mode in modes:
                        _mid, pw, ph, _ref, _pref, _sup, mode_props = mode
                        if mode_props.get("is-current"):
                            mw = int(round(pw / float(scale or 1.0)))
                            mh = int(round(ph / float(scale or 1.0)))
                            break
            if mw > 0 and mh > 0:
                max_x = max(max_x, int(lx) + mw)
                max_y = max(max_y, int(ly) + mh)
        if primary_conn is None and monitors:
            primary_conn = str(monitors[0][0][0])
        return primary_conn, max_x, max_y
    except Exception:
        return None, 0, 0


def _start_screencast(
    bus: Gio.DBusConnection,
    width: int,
    height: int,
    cursor_mode: int = 1,
) -> tuple[str, int]:
    """Create and start a Mutter ScreenCast session covering the full logical desktop."""
    sess_path = bus.call_sync(
        "org.gnome.Mutter.ScreenCast",
        "/org/gnome/Mutter/ScreenCast",
        "org.gnome.Mutter.ScreenCast",
        "CreateSession",
        GLib.Variant("(a{sv})", ({},)),
        None,
        Gio.DBusCallFlags.NONE,
        3000,
        None,
    ).unpack()[0]

    primary_conn, det_w, det_h = _detect_primary_monitor(bus)
    rec_w = width if width > 0 else (det_w if det_w > 0 else 1920)
    rec_h = height if height > 0 else (det_h if det_h > 0 else 1080)

    props = {"cursor-mode": GLib.Variant("u", int(cursor_mode))}
    stream_path: str | None = None
    try:
        stream_path = bus.call_sync(
            "org.gnome.Mutter.ScreenCast",
            sess_path,
            "org.gnome.Mutter.ScreenCast.Session",
            "RecordArea",
            GLib.Variant("(iiiia{sv})", (0, 0, int(rec_w), int(rec_h), props)),
            None,
            Gio.DBusCallFlags.NONE,
            3000,
            None,
        ).unpack()[0]
    except Exception:
        if not primary_conn:
            raise
        stream_path = bus.call_sync(
            "org.gnome.Mutter.ScreenCast",
            sess_path,
            "org.gnome.Mutter.ScreenCast.Session",
            "RecordMonitor",
            GLib.Variant("(sa{sv})", (primary_conn, props)),
            None,
            Gio.DBusCallFlags.NONE,
            3000,
            None,
        ).unpack()[0]

    loop = GLib.MainLoop()
    node_holder: list[int | None] = [None]

    def _on_added(_conn, _sender, _path, _iface, _sig, params):
        node_holder[0] = int(params.unpack()[0])
        loop.quit()

    sub = bus.signal_subscribe(
        "org.gnome.Mutter.ScreenCast",
        "org.gnome.Mutter.ScreenCast.Stream",
        "PipeWireStreamAdded",
        stream_path,
        None,
        Gio.DBusSignalFlags.NO_MATCH_RULE,
        _on_added,
    )
    try:
        bus.call_sync(
            "org.gnome.Mutter.ScreenCast",
            sess_path,
            "org.gnome.Mutter.ScreenCast.Session",
            "Start",
            None,
            None,
            Gio.DBusCallFlags.NONE,
            3000,
            None,
        )
        GLib.timeout_add(3000, loop.quit)
        loop.run()
    finally:
        bus.signal_unsubscribe(sub)

    if node_holder[0] is None:
        try:
            bus.call_sync(
                "org.gnome.Mutter.ScreenCast",
                sess_path,
                "org.gnome.Mutter.ScreenCast.Session",
                "Stop",
                None,
                None,
                Gio.DBusCallFlags.NONE,
                2000,
                None,
            )
        except Exception:
            pass
        raise RuntimeError("Mutter ScreenCast did not emit PipeWireStreamAdded")
    return str(sess_path), int(node_holder[0])


class _ShmFrameWriter:
    """Double-buffered /dev/shm writer for raw BGRx compositor frames."""

    def __init__(self, path: str) -> None:
        self.path = path
        self._fd: int | None = None
        self._mm: mmap.mmap | None = None
        self._slot_bytes: int = 0
        self._seq: int = 0
        self._active_slot: int = 0

    def _ensure_capacity(self, frame_bytes: int) -> None:
        if self._mm is not None and frame_bytes <= self._slot_bytes:
            return
        self.close()
        slot_bytes = max(frame_bytes, 4096)
        total = SHM_HEADER_SIZE + slot_bytes * 2
        fd = os.open(self.path, os.O_CREAT | os.O_RDWR, 0o600)
        os.ftruncate(fd, total)
        mm = mmap.mmap(fd, total)
        now_ns = time.monotonic_ns()
        mm[0:SHM_HEADER_SIZE] = struct.pack(SHM_HEADER_FMT, SHM_MAGIC, 0, 0, 0, 0, 0, 0, now_ns)
        self._fd = fd
        self._mm = mm
        self._slot_bytes = slot_bytes
        self._seq = 0
        self._active_slot = 0

    def read_client_touch_ns(self) -> int:
        if self._mm is None:
            return 0
        try:
            return struct.unpack_from("<Q", self._mm, 32)[0]
        except Exception:
            return 0

    def publish(self, raw_bytes: bytes, width: int, height: int, stride: int) -> None:
        nbytes = len(raw_bytes)
        self._ensure_capacity(nbytes)
        assert self._mm is not None
        next_slot = 1 - self._active_slot
        offset = SHM_HEADER_SIZE + next_slot * self._slot_bytes
        self._mm[offset : offset + nbytes] = raw_bytes
        ts_ns = time.monotonic_ns()
        touch_ns = self.read_client_touch_ns()
        self._seq = (self._seq + 2) & 0x7FFF_FFFE
        self._active_slot = next_slot
        hdr = struct.pack(
            SHM_HEADER_FMT,
            SHM_MAGIC,
            self._seq,
            int(width),
            int(height),
            int(stride),
            int(next_slot),
            int(ts_ns),
            int(touch_ns),
        )
        self._mm[0:SHM_HEADER_SIZE] = hdr

    def close(self) -> None:
        if self._mm is not None:
            try:
                self._mm.close()
            except Exception:
                pass
            self._mm = None
        if self._fd is not None:
            try:
                os.close(self._fd)
            except Exception:
                pass
            self._fd = None


def main() -> int:
    ap = argparse.ArgumentParser(description="Native Wayland Mutter ScreenCast -> /dev/shm frame helper")
    ap.add_argument("--shm", default=DEFAULT_SHM_PATH)
    ap.add_argument("--width", type=int, default=0, help="Logical desktop width (0 = auto-detect)")
    ap.add_argument("--height", type=int, default=0, help="Logical desktop height (0 = auto-detect)")
    ap.add_argument("--max-fps", type=float, default=30.0)
    ap.add_argument("--idle-timeout", type=float, default=30.0, help="Exit cleanly after N idle seconds")
    ap.add_argument("--oneshot", action="store_true", help="Capture 1 frame, write SHM, and exit")
    args = ap.parse_args()

    Gst.init(None)
    bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    sess_path, node_id = _start_screencast(bus, args.width, args.height, cursor_mode=1)

    running = True

    def _handle_sig(_signum, _frame):
        nonlocal running
        running = False

    signal.signal(signal.SIGTERM, _handle_sig)
    signal.signal(signal.SIGINT, _handle_sig)

    pipe_str = (
        f"pipewiresrc path={node_id} do-timestamp=true ! "
        "video/x-raw,format=BGRx ! "
        "appsink name=sink max-buffers=1 drop=true sync=false"
    )
    pipe = Gst.parse_launch(pipe_str)
    sink = pipe.get_by_name("sink")
    writer = _ShmFrameWriter(args.shm)
    min_interval = 1.0 / max(1.0, float(args.max_fps))
    last_pub_ts = 0.0
    start_ns = time.monotonic_ns()
    frames_published = 0

    pipe.set_state(Gst.State.PLAYING)
    try:
        while running:
            sample = sink.emit("try-pull-sample", int(0.5 * Gst.SECOND))
            now = time.monotonic()
            if sample is not None:
                if frames_published == 0 or (now - last_pub_ts) >= min_interval:
                    buf = sample.get_buffer()
                    caps = sample.get_caps().get_structure(0)
                    w = int(caps.get_int("width").value)
                    h = int(caps.get_int("height").value)
                    ok, mapinfo = buf.map(Gst.MapFlags.READ)
                    if ok:
                        try:
                            raw = bytes(mapinfo.data)
                            stride = len(raw) // max(1, h)
                            if w > 0 and h > 0 and stride >= w * 4:
                                writer.publish(raw, w, h, stride)
                                last_pub_ts = now
                                frames_published += 1
                                if frames_published == 1:
                                    print(
                                        f"[wayland-cap] live {w}x{h} BGRx node={node_id} shm={args.shm}",
                                        flush=True,
                                    )
                        finally:
                            buf.unmap(mapinfo)
                if args.oneshot and frames_published >= 1:
                    break

            if not args.oneshot and args.idle_timeout > 0 and frames_published >= 1:
                touch_ns = writer.read_client_touch_ns()
                ref_ns = max(touch_ns, start_ns)
                idle_s = (time.monotonic_ns() - ref_ns) / 1e9
                if idle_s >= args.idle_timeout:
                    print(f"[wayland-cap] idle {idle_s:.1f}s -> stopping ScreenCast cleanly", flush=True)
                    break
    finally:
        pipe.set_state(Gst.State.NULL)
        writer.close()
        try:
            bus.call_sync(
                "org.gnome.Mutter.ScreenCast",
                sess_path,
                "org.gnome.Mutter.ScreenCast.Session",
                "Stop",
                None,
                None,
                Gio.DBusCallFlags.NONE,
                2000,
                None,
            )
        except Exception:
            pass
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
