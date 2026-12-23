#!/usr/bin/env python3
"""Shared stdlib-only helpers for the Ghosthand + Modesty Hologram daemon stack.

Intentionally uses ONLY the Python standard library so it imports cleanly across
all service environments (`ghosthand-sight` venv, `dexter` venv, and system Python).
"""
from __future__ import annotations

import http.client
import json
import os
import select
import socket
import threading
import urllib.parse
from pathlib import Path
from typing import Any, Mapping

DEFAULT_TOKEN_PATH = Path.home() / ".modesty" / "ghosthand_token"
HOLOGRAM_VOICE_FEED_PATH = "/dev/shm/modesty_hologram_voice.json"
_VOICE_CALL_GUARD_TOKENS = ("IN CALL", "SPEAKING", "THINKING", "APPROVAL")


def default_token_path(env: Mapping[str, str] | None = None) -> Path:
    env_map = os.environ if env is None else env
    override = (env_map.get("GHOSTHAND_TOKEN_FILE") or "").strip()
    if override:
        return Path(override).expanduser()
    return DEFAULT_TOKEN_PATH


def load_ghosthand_token(
    env: Mapping[str, str] | None = None,
    token_path: str | os.PathLike[str] | None = None,
) -> str | None:
    """Read the Ghosthand bearer token from env or ~/.modesty/ghosthand_token."""
    env_map = os.environ if env is None else env
    from_env = (env_map.get("GHOSTHAND_AUTH_TOKEN") or "").strip()
    if from_env:
        return from_env
    path = Path(token_path) if token_path is not None else default_token_path(env_map)
    try:
        token = path.read_text(encoding="utf-8").strip()
    except OSError:
        return None
    return token or None


def ghosthand_auth_header(
    env: Mapping[str, str] | None = None,
    token_path: str | os.PathLike[str] | None = None,
) -> str | None:
    token = load_ghosthand_token(env=env, token_path=token_path)
    return f"Bearer {token}" if token else None


def ghosthand_auth_headers(
    env: Mapping[str, str] | None = None,
    token_path: str | os.PathLike[str] | None = None,
) -> dict[str, str]:
    hdr = ghosthand_auth_header(env=env, token_path=token_path)
    return {"Authorization": hdr} if hdr else {}


def _peer_closed(conn: http.client.HTTPConnection) -> bool:
    """True when an idle keep-alive socket was already closed by the server."""
    sock = conn.sock
    if sock is None:
        return True
    try:
        readable, _, _ = select.select([sock], [], [], 0)
    except (OSError, ValueError):
        return True
    # Nothing is outstanding on an idle connection, so readable means EOF or garbage.
    return bool(readable)


class LocalHttpPool:
    """Thread-safe stdlib HTTP/1.1 TCP_NODELAY keep-alive pool for sub-ms local calls.

    Two rules keep GUI control safe:
      - A POST is sent at most once. A click that timed out may still have landed,
        so resending it would click twice.
      - Callers never share a connection, so "stop" is not queued behind the action
        it is meant to stop.
    """

    MAX_IDLE_PER_HOST = 8

    def __init__(self) -> None:
        self._idle: dict[tuple[str, int], list[http.client.HTTPConnection]] = {}
        self._lock = threading.Lock()

    def _checkout(self, key: tuple[str, int]) -> http.client.HTTPConnection | None:
        while True:
            with self._lock:
                idle = self._idle.get(key)
                conn = idle.pop() if idle else None
            if conn is None:
                return None
            if not _peer_closed(conn):
                return conn
            conn.close()

    def _checkin(self, key: tuple[str, int], conn: http.client.HTTPConnection) -> None:
        with self._lock:
            idle = self._idle.setdefault(key, [])
            if len(idle) < self.MAX_IDLE_PER_HOST:
                idle.append(conn)
                return
        conn.close()

    def request(
        self,
        method: str,
        url: str,
        raw: bytes | None = None,
        content_type: str | None = None,
        timeout: float = 2.0,
        extra_headers: dict[str, str] | None = None,
    ) -> bytes | None:
        parsed = urllib.parse.urlsplit(url)
        if parsed.scheme != "http" or not parsed.hostname:
            return None
        key = (parsed.hostname, parsed.port or 80)
        path = (parsed.path or "/") + (f"?{parsed.query}" if parsed.query else "")
        headers = {"Connection": "keep-alive"}
        if content_type:
            headers["Content-Type"] = content_type
        if extra_headers:
            headers.update(extra_headers)
        conn = self._checkout(key)
        try:
            if conn is None:
                conn = http.client.HTTPConnection(key[0], key[1], timeout=timeout)
                conn.connect()
                conn.sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            else:
                conn.timeout = timeout
                conn.sock.settimeout(timeout)
            conn.request(method, path, body=raw, headers=headers)
            resp = conn.getresponse()
            data = resp.read()
        except (OSError, http.client.HTTPException):
            if conn is not None:
                conn.close()
            return None
        if resp.will_close:
            conn.close()
        else:
            self._checkin(key, conn)
        return data if 200 <= resp.status < 300 else None

    def post(
        self,
        url: str,
        raw: bytes,
        content_type: str,
        timeout: float = 2.0,
        extra_headers: dict[str, str] | None = None,
    ) -> bytes | None:
        return self.request("POST", url, raw=raw, content_type=content_type, timeout=timeout, extra_headers=extra_headers)

    def get(
        self,
        url: str,
        timeout: float = 1.0,
        extra_headers: dict[str, str] | None = None,
    ) -> bytes | None:
        return self.request("GET", url, raw=None, content_type=None, timeout=timeout, extra_headers=extra_headers)

    def close_all(self) -> None:
        with self._lock:
            conns = [c for idle in self._idle.values() for c in idle]
            self._idle.clear()
        for conn in conns:
            conn.close()


HTTP_POOL = LocalHttpPool()


def _auto_auth_headers(url: str, extra_headers: dict[str, str] | None = None) -> dict[str, str]:
    headers = dict(extra_headers) if extra_headers else {}
    if ":8767" in url and "Authorization" not in headers:
        hdr = ghosthand_auth_header()
        if hdr:
            headers["Authorization"] = hdr
    return headers


def http_get_json(
    url: str,
    timeout: float = 1.0,
    extra_headers: dict[str, str] | None = None,
) -> dict[str, Any] | None:
    try:
        headers = _auto_auth_headers(url, extra_headers)
        data = HTTP_POOL.get(url, timeout=timeout, extra_headers=headers)
        return json.loads(data.decode("utf-8")) if data is not None else None
    except Exception:
        return None


def http_post_json(
    url: str,
    body: dict[str, Any],
    timeout: float = 2.0,
    extra_headers: dict[str, str] | None = None,
) -> dict[str, Any] | None:
    try:
        raw = json.dumps(body).encode("utf-8")
        headers = _auto_auth_headers(url, extra_headers)
        data = HTTP_POOL.post(url, raw, "application/json", timeout=timeout, extra_headers=headers)
        return json.loads(data.decode("utf-8")) if data is not None else None
    except Exception:
        return None


def write_hologram_feed(
    mode: str,
    status: str = "",
    reply: str = "",
    celebrate: bool = False,
    energy: float = 0.0,
    *,
    respect_active_call: bool = False,
    feed_path: str = HOLOGRAM_VOICE_FEED_PATH,
    reply_limit: int = 420,
) -> bool:
    """Atomically publish live Voice/Reflex state to the 3D Obsidian Mouse via /dev/shm."""
    try:
        p = Path(feed_path)
        if respect_active_call and p.is_file():
            cur = json.loads(p.read_text(encoding="utf-8"))
            cur_st = str(cur.get("status") or "").upper()
            if any(tok in cur_st for tok in _VOICE_CALL_GUARD_TOKENS):
                return False
        payload = json.dumps(
            {
                "mode": mode,
                "status": (status or "")[:48],
                "reply": (reply or "")[-reply_limit:] if reply_limit > 0 else "",
                "celebrate": bool(celebrate),
                "energy": round(max(0.0, min(1.4, float(energy))), 3),
            },
            ensure_ascii=False,
        )
        tmp = f"{feed_path}.{os.getpid()}.{threading.get_ident()}.tmp"
        Path(tmp).write_text(payload, encoding="utf-8")
        os.replace(tmp, feed_path)
        return True
    except Exception:
        return False
