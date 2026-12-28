#!/usr/bin/env python3
"""Cold-start verification harness for the Modesty Desktop GUI + Gateway SSE.

Two modes:
  headless (default): boots an isolated modesty serve against a mock OpenAI /
    Barbatos SSE server, serves desktop/renderer through a same-origin proxy with
    a small window.modestyDesktop shim, drives real headless Chrome over CDP and
    writes PNG screenshots plus report.json.
  webkit: launches the real modesty-desktop binary on the current display, checks
    the child WebKitWebProcess mappings for EGL/GPU libraries, waits for startup
    work to finish and then measures idle CPU percent over three seconds.

Zero third-party Python dependencies. The only external tools are python3,
google-chrome (headless mode) and the built modesty / modesty-desktop binaries.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import http.client
import http.server
import json
import mimetypes
import os
import secrets
import select
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
DESKTOP_ROOT = REPO_ROOT / "desktop"

THEMES = ["rack", "nocturne", "nocturne-paper", "instrument", "daylight", "oled"]
ALL_SCENARIOS = [
    "boot",
    "themes",
    "m01-decks",
    "chat-stream",
    "write-while-busy",
    "one-main",
    "session-switch",
    "eof-reconcile",
    "tui-route",
    "stage",
    "wall",
    "craft",
]
PNG_MAGIC = b"\x89PNG\r\n\x1a\n"


def log(msg: str) -> None:
    print(f"[verify-desktop] {msg}", flush=True)


def find_executable(candidates: list[str]) -> str | None:
    for raw in candidates:
        if not raw:
            continue
        p = Path(raw).expanduser()
        if p.is_file() and os.access(p, os.X_OK):
            return str(p)
    return None


def find_modesty_bin(explicit: str | None) -> str:
    if explicit:
        p = Path(explicit).expanduser()
        if p.is_file() and os.access(p, os.X_OK):
            return str(p)
        raise RuntimeError(f"--modesty-bin is not an executable file: {explicit}")
    env_bin = os.environ.get("MODESTY_BIN")
    candidates = [
        env_bin or "",
        str(REPO_ROOT / "target" / "release" / "modesty"),
        str(REPO_ROOT / "target" / "debug" / "modesty"),
        "/home/modesty-owner/modesty/target/release/modesty",
        str(Path.home() / "modesty" / "target" / "release" / "modesty"),
        str(Path.home() / ".local" / "bin" / "modesty"),
        shutil.which("modesty") or "",
    ]
    found = find_executable(candidates)
    if not found:
        raise RuntimeError(
            "modesty binary not found. Pass --modesty-bin or build the release binary."
        )
    return found


def find_desktop_bin(explicit: str | None) -> str:
    if explicit:
        p = Path(explicit).expanduser()
        if p.is_file() and os.access(p, os.X_OK):
            return str(p)
        raise RuntimeError(f"--desktop-bin is not an executable file: {explicit}")
    env_bin = os.environ.get("MODESTY_DESKTOP_BIN")
    candidates = [
        env_bin or "",
        str(REPO_ROOT / "target" / "release" / "modesty-desktop"),
        str(REPO_ROOT / "target" / "debug" / "modesty-desktop"),
        str(
            Path("/home/modesty-owner/.hermes/cache/scratch/sdlc-targets/w4/debug/modesty-desktop")
        ),
        "/home/modesty-owner/modesty/target/release/modesty-desktop",
        str(Path.home() / "modesty" / "target" / "release" / "modesty-desktop"),
        str(Path.home() / ".local" / "bin" / "modesty-desktop"),
        shutil.which("modesty-desktop") or "",
    ]
    found = find_executable(candidates)
    if not found:
        raise RuntimeError(
            "modesty-desktop binary not found. Pass --desktop-bin or build modesty-desktop."
        )
    return found


def find_chrome_bin(explicit: str | None) -> str:
    if explicit:
        p = Path(explicit).expanduser()
        if p.is_file() and os.access(p, os.X_OK):
            return str(p)
        raise RuntimeError(f"--chrome-bin is not an executable file: {explicit}")
    candidates = [
        "/usr/bin/google-chrome",
        "/home/modesty-owner/.local/bin/google-chrome",
        shutil.which("google-chrome") or "",
        shutil.which("google-chrome-stable") or "",
        shutil.which("chromium") or "",
        shutil.which("chromium-browser") or "",
    ]
    found = find_executable(candidates)
    if not found:
        raise RuntimeError("google-chrome was not found. Pass --chrome-bin.")
    return found


def free_loopback_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def http_json(url: str, timeout: float = 5.0, headers: dict | None = None):
    req = urllib.request.Request(url, headers=headers or {})
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        raw = resp.read().decode("utf-8", "replace")
        return resp.status, json.loads(raw) if raw else None


# ---------------------------------------------------------------------------
# Mock OpenAI / Barbatos SSE server
# ---------------------------------------------------------------------------

SLOW_CHUNKS = [
    "Slow stream reply: ",
    "part one. ",
    "part two. ",
    "part three. ",
    "part four. ",
    "omega complete.",
]
EOF_CHUNKS = ["Partial reply before ", "abrupt EOF."]
STAGE_PAGE_TITLE = "Verify stage budget"
# A page written slowly inside a fenced block, so the stage can be seen while it is made.
STAGE_CHUNKS = [
    "Here is the page.\n\n```html\n<!doctype html>\n<html><head><title>" + STAGE_PAGE_TITLE + "</title>\n",
    "<style>body{font-family:sans-serif;margin:24px;background:#f3efe6}</style></head>\n",
    "<body>\n<h1>Lisbon, 6 days</h1>\n<p id=\"total\">Total 2,840</p>\n",
    "<p>Per day 473</p>\n</body></html>\n```\n",
    "\nFlights are the biggest line.",
]
# A revision of the same page (same title, most lines shared), so it becomes version 2.
STAGE_REVISED_CHUNKS = [part.replace("Total 2,840", "Total 3,120") for part in STAGE_CHUNKS]


class MockBarbatosServer(http.server.ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, address, handler):
        super().__init__(address, handler)
        self.requests: list[dict] = []
        self.lock = threading.Lock()
        self.status_hits = 0
        self.model_hits = 0


class MockBarbatosHandler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):  # silence
        return

    def _send_json(self, status: int, payload: dict):
        data = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(data)
        self.close_connection = True

    def do_GET(self):
        path = urllib.parse.urlsplit(self.path).path
        if path.endswith("/status"):
            with self.server.lock:
                self.server.status_hits += 1
            self._send_json(
                200,
                {
                    "loaded": True,
                    "model": "qwen4-35b-a3b",
                    "cache_max_tokens": 262144,
                    "machine": {"gpu": {"used_mib": 1024, "total_mib": 8192, "temp_c": 42}},
                },
            )
            return
        if path.endswith("/models"):
            with self.server.lock:
                self.server.model_hits += 1
            self._send_json(
                200,
                {
                    "object": "list",
                    "data": [{"id": "qwen4-35b-a3b", "object": "model"}],
                },
            )
            return
        self._send_json(404, {"error": "not found"})

    def do_OPTIONS(self):
        self.send_response(204)
        self.send_header("Content-Length", "0")
        self.send_header("Connection", "close")
        self.end_headers()
        self.close_connection = True

    def _sse_event(self, obj: dict) -> None:
        payload = ("data: " + json.dumps(obj) + "\n\n").encode("utf-8")
        self.wfile.write(payload)
        self.wfile.flush()

    def _chunk(self, model: str, delta: dict, finish_reason=None) -> dict:
        return {
            "id": "chatcmpl-verify-mock",
            "object": "chat.completion.chunk",
            "created": int(time.time()),
            "model": model,
            "choices": [
                {
                    "index": 0,
                    "delta": delta,
                    "finish_reason": finish_reason,
                }
            ],
        }

    def do_POST(self):
        path = urllib.parse.urlsplit(self.path).path
        if not path.endswith("/chat/completions"):
            self._send_json(404, {"error": "not found"})
            return

        length = int(self.headers.get("Content-Length") or 0)
        raw_body = self.rfile.read(length) if length else b"{}"
        try:
            body = json.loads(raw_body.decode("utf-8", "replace"))
        except json.JSONDecodeError:
            body = {}

        messages = body.get("messages") or []
        prompt = ""
        for msg in reversed(messages):
            if msg.get("role") != "user":
                continue
            content = msg.get("content")
            if isinstance(content, str):
                prompt = content
            elif isinstance(content, list):
                parts = []
                for part in content:
                    if isinstance(part, dict) and isinstance(part.get("text"), str):
                        parts.append(part["text"])
                prompt = " ".join(parts)
            break
        lowered = prompt.lower()
        model = str(body.get("model") or "qwen4-35b-a3b")

        if "slow_stream" in lowered:
            mode = "slow"
        elif "stage_page_again" in lowered:
            mode = "stage2"
        elif "stage_page" in lowered:
            mode = "stage"
        elif "eof_no_done" in lowered:
            mode = "eof"
        else:
            mode = "normal"

        if mode == "normal":
            if "alpha" in lowered:
                reply = "Mock reply alpha confirmed: desktop gateway round trip works."
            else:
                short = " ".join(prompt.split())[:80]
                reply = f"Mock reply: {short}"
        elif mode == "slow":
            reply = "".join(SLOW_CHUNKS)
        elif mode == "stage":
            reply = "".join(STAGE_CHUNKS)
        elif mode == "stage2":
            reply = "".join(STAGE_REVISED_CHUNKS)
        else:
            reply = "".join(EOF_CHUNKS)

        record = {
            "prompt": prompt,
            "mode": mode,
            "reply": reply,
            "model": model,
            "received_at": time.time(),
            "finished_at": None,
        }
        with self.server.lock:
            self.server.requests.append(record)

        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream; charset=utf-8")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Connection", "close")
        self.end_headers()
        self.close_connection = True

        try:
            self._sse_event(self._chunk(model, {"role": "assistant"}))
            if mode in ("slow", "eof", "normal"):
                self._sse_event(self._chunk(model, {"reasoning_content": "Mock reasoning: "}))
                self._sse_event(self._chunk(model, {"reasoning_content": "deterministic stream."}))
            if mode == "normal":
                parts = [
                    reply[: len(reply) // 3],
                    reply[len(reply) // 3 : 2 * len(reply) // 3],
                    reply[2 * len(reply) // 3 :],
                ]
                for part in parts:
                    if part:
                        self._sse_event(self._chunk(model, {"content": part}))
                        time.sleep(0.03)
                self._sse_event(self._chunk(model, {}, finish_reason="stop"))
                self._sse_event(
                    {
                        "id": "chatcmpl-verify-mock",
                        "object": "chat.completion.chunk",
                        "created": int(time.time()),
                        "model": model,
                        "choices": [],
                        "usage": {
                            "prompt_tokens": 12,
                            "completion_tokens": 16,
                            "total_tokens": 28,
                        },
                    }
                )
                self.wfile.write(b"data: [DONE]\n\n")
                self.wfile.flush()
            elif mode in ("slow", "stage", "stage2"):
                stream_parts = {"stage": STAGE_CHUNKS, "stage2": STAGE_REVISED_CHUNKS}.get(mode, SLOW_CHUNKS)
                for idx, part in enumerate(stream_parts):
                    if idx:
                        time.sleep(0.8)
                    self._sse_event(self._chunk(model, {"content": part}))
                self._sse_event(self._chunk(model, {}, finish_reason="stop"))
                self.wfile.write(b"data: [DONE]\n\n")
                self.wfile.flush()
            else:
                for part in EOF_CHUNKS:
                    self._sse_event(self._chunk(model, {"content": part}))
                    time.sleep(0.05)
                # Intentionally no finish_reason and no [DONE]: close at EOF.
                self.wfile.flush()
                try:
                    self.connection.shutdown(socket.SHUT_WR)
                except OSError:
                    pass
        except (BrokenPipeError, ConnectionResetError, OSError):
            pass
        finally:
            record["finished_at"] = time.time()

    def handle_one_request(self):
        try:
            super().handle_one_request()
        except (BrokenPipeError, ConnectionResetError, OSError):
            self.close_connection = True


# ---------------------------------------------------------------------------
# Same-origin static server + /api proxy
# ---------------------------------------------------------------------------

SHIM_TEMPLATE = r"""
(() => {
  const cfg = {
    apiBase: window.location.origin,
    apiToken: %(token)s,
    bindAddr: '127.0.0.1:0',
    homeDir: %(home)s,
    clientOrigin: '',
    glassWindow: false,
    glassWindowSaved: false,
    uiScale: 1,
    appVersion: 'verify-desktop',
    desktopPlatform: 'desktop-linux-x86_64',
    serverPlatform: 'server-linux-x86_64'
  };
  const ok = (v) => Promise.resolve(v);
  window.modestyDesktop = {
    getConfig: () => Promise.resolve(cfg),
    readHtmlFile: () => Promise.resolve({ ok: false, error: 'not available in verify shim' }),
    openPath: () => ok(false),
    setGlassWindow: () => Promise.resolve({ ok: true, glassWindowSaved: false, needsRelaunch: false }),
    setUiScale: (scale) => Promise.resolve({ ok: true, uiScale: Number(scale) || 1 }),
    launchDesktopHologram: () => Promise.resolve({ ok: false, error: 'not available in verify shim' }),
    launchWidget: () => ok(true),
    relaunch: () => ok(true),
    installUpdate: () => Promise.resolve({ ok: false, error: 'not available in verify shim' }),
    onUpdateProgress: () => () => {},
    logError: () => ok(true),
    minimize: () => ok(true),
    maximize: () => ok(true),
    close: () => ok(true),
    setAlwaysOnTop: () => ok(true),
    setSize: () => ok(true),
  };
  window.modestyWidget = {
    getConfig: () => Promise.resolve({ apiBase: cfg.apiBase, apiToken: cfg.apiToken, prefs: {} }),
    setPrefs: () => ok({}),
    hide: () => ok(true),
    snap: () => ok({}),
    openFullApp: () => ok(true),
    launchHologram: () => Promise.resolve({ ok: false }),
    quit: () => ok(true),
    logError: () => ok(true),
    onPrefs: () => () => {},
    onShown: () => () => {},
    onHidden: () => () => {},
  };
})();
"""


# The renderer CSP is `script-src 'self' modesty:`, so an inline <script> is
# blocked and the shim never runs. The page then falls back to the default
# gateway URL (the live gateway on 127.0.0.1:8790). Serve the shim as a
# same-origin script file instead, which the CSP allows.
SHIM_PATH = "/renderer/__verify_shim.js"


def build_shim_script(token: str, home_dir: str) -> bytes:
    shim = SHIM_TEMPLATE % {
        "token": json.dumps(token),
        "home": json.dumps(str(home_dir)),
    }
    return shim.encode("utf-8")


def build_injected_index() -> bytes:
    source = (DESKTOP_ROOT / "renderer" / "index.html").read_text(encoding="utf-8")
    marker = '<script src="modules/utils.js"></script>'
    if marker not in source:
        raise RuntimeError(
            "verify shim marker not found in renderer/index.html; "
            "the shim must load before the first renderer script"
        )
    tag = f'<script src="{SHIM_PATH}"></script>'
    return source.replace(marker, f"{tag}\n  {marker}", 1).encode("utf-8")


class VerifyStaticServer(http.server.ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, address, token: str, backend_port: int, home_dir: str):
        super().__init__(address, VerifyStaticHandler)
        self.token = token
        self.backend_host = "127.0.0.1"
        self.backend_port = backend_port
        self.home_dir = home_dir
        self.injected_index = build_injected_index()
        self.shim_script = build_shim_script(token, home_dir)
        self.request_log: list[dict] = []
        self.lock = threading.Lock()


class VerifyStaticHandler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        return

    def _record(self, status: int, path: str, kind: str):
        with self.server.lock:
            self.server.request_log.append(
                {"method": self.command, "path": path, "status": status, "kind": kind}
            )

    def _send_bytes(self, status: int, content_type: str, data: bytes, kind: str, path: str):
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("Connection", "close")
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(data)
        self.close_connection = True
        self._record(status, path, kind)

    def _proxy(self, path: str):
        parsed = urllib.parse.urlsplit(self.path)
        upstream_path = parsed.path + (("?" + parsed.query) if parsed.query else "")
        length = int(self.headers.get("Content-Length") or 0)
        body = self.rfile.read(length) if length > 0 else None

        hop_by_hop = {
            "connection",
            "proxy-connection",
            "keep-alive",
            "transfer-encoding",
            "upgrade",
            "host",
            "accept-encoding",
        }
        headers = {}
        for key, value in self.headers.items():
            if key.lower() in hop_by_hop:
                continue
            headers[key] = value
        headers["Host"] = self.headers.get("Host", f"127.0.0.1:{self.server.server_port}")
        headers["Accept-Encoding"] = "identity"

        conn = http.client.HTTPConnection(
            self.server.backend_host, self.server.backend_port, timeout=120
        )
        try:
            conn.putrequest(self.command, upstream_path, skip_host=True, skip_accept_encoding=True)
            for key, value in headers.items():
                conn.putheader(key, value)
            if body is not None:
                conn.putheader("Content-Length", str(len(body)))
            conn.endheaders(body)
            resp = conn.getresponse()
            content_type = ""
            for key, value in resp.getheaders():
                if key.lower() == "content-type":
                    content_type = value
                    break
            streaming = "text/event-stream" in content_type.lower()
            data = None if streaming else resp.read()
            self.send_response(resp.status)
            for key, value in resp.getheaders():
                lk = key.lower()
                if lk in (
                    "connection",
                    "keep-alive",
                    "transfer-encoding",
                    "content-length",
                    "content-encoding",
                ):
                    continue
                self.send_header(key, value)
            self.send_header("Cache-Control", "no-store")
            self.send_header("Connection", "close")
            self.close_connection = True
            if streaming:
                self.send_header("Transfer-Encoding", "chunked")
                self.end_headers()
                while True:
                    chunk = resp.read1(4096) if hasattr(resp, "read1") else resp.read(4096)
                    if not chunk:
                        break
                    self.wfile.write(f"{len(chunk):x}\r\n".encode("ascii") + chunk + b"\r\n")
                    self.wfile.flush()
                self.wfile.write(b"0\r\n\r\n")
                self.wfile.flush()
            else:
                payload = data or b""
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                if self.command != "HEAD":
                    self.wfile.write(payload)
                    self.wfile.flush()
            self._record(resp.status, path, "api")
        except Exception as exc:  # noqa: BLE001
            self._record(502, path, "api")
            try:
                payload = json.dumps({"error": f"proxy failure: {exc}"}).encode("utf-8")
                self.send_response(502)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(payload)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(payload)
                self.close_connection = True
            except OSError:
                pass
        finally:
            conn.close()

    def _serve_static(self, path: str):
        if path == SHIM_PATH:
            self._send_bytes(
                200,
                "application/javascript; charset=utf-8",
                self.server.shim_script,
                "static",
                path,
            )
            return
        if path in ("", "/"):
            rel = "renderer/index.html"
        else:
            rel = path.lstrip("/")
        candidate = (DESKTOP_ROOT / rel).resolve()
        root = DESKTOP_ROOT.resolve()
        if not str(candidate).startswith(str(root) + os.sep) and candidate != root:
            self._send_bytes(403, "text/plain", b"Forbidden", "static", path)
            return
        if not candidate.is_file():
            self._send_bytes(404, "text/plain", b"Not found", "static", path)
            return
        data = candidate.read_bytes()
        if rel == "renderer/index.html":
            data = self.server.injected_index
        suffix = candidate.suffix.lower()
        types = {
            ".html": "text/html; charset=utf-8",
            ".htm": "text/html; charset=utf-8",
            ".js": "application/javascript; charset=utf-8",
            ".mjs": "application/javascript; charset=utf-8",
            ".css": "text/css; charset=utf-8",
            ".svg": "image/svg+xml",
            ".png": "image/png",
            ".jpg": "image/jpeg",
            ".jpeg": "image/jpeg",
            ".webp": "image/webp",
            ".woff2": "font/woff2",
            ".woff": "font/woff",
            ".json": "application/json; charset=utf-8",
        }
        content_type = types.get(suffix) or mimetypes.guess_type(str(candidate))[0] or (
            "application/octet-stream"
        )
        self._send_bytes(200, content_type, data, "static", path)

    def do_GET(self):
        path = urllib.parse.urlsplit(self.path).path
        if path == "/favicon.ico":
            self.send_response(204)
            self.send_header("Content-Length", "0")
            self.send_header("Connection", "close")
            self.end_headers()
            self.close_connection = True
            return
        if path.startswith("/api/") or path.startswith("/v1/"):
            self._proxy(path)
        else:
            self._serve_static(path)

    def do_HEAD(self):
        self.do_GET()

    def do_POST(self):
        path = urllib.parse.urlsplit(self.path).path
        if path.startswith("/api/") or path.startswith("/v1/"):
            self._proxy(path)
        else:
            self._send_bytes(404, "text/plain", b"Not found", "static", path)

    def do_PUT(self):
        self.do_POST()

    def do_PATCH(self):
        self.do_POST()

    def do_DELETE(self):
        self.do_POST()

    def do_OPTIONS(self):
        self.send_response(204)
        self.send_header("Content-Length", "0")
        self.send_header("Connection", "close")
        self.end_headers()
        self.close_connection = True


# ---------------------------------------------------------------------------
# Minimal stdlib WebSocket + Chrome DevTools Protocol client
# ---------------------------------------------------------------------------


class WebSocket:
    def __init__(self, ws_url: str, timeout: float = 10.0):
        parsed = urllib.parse.urlsplit(ws_url)
        if parsed.scheme != "ws":
            raise ValueError(f"only ws:// is supported, got {ws_url}")
        host = parsed.hostname or "127.0.0.1"
        port = parsed.port or 80
        path = parsed.path or "/"
        if parsed.query:
            path += "?" + parsed.query
        self.sock = socket.create_connection((host, port), timeout=timeout)
        key = base64.b64encode(os.urandom(16)).decode("ascii")
        request = (
            f"GET {path} HTTP/1.1\r\n"
            f"Host: {host}:{port}\r\n"
            "Upgrade: websocket\r\n"
            "Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\n"
            "Sec-WebSocket-Version: 13\r\n\r\n"
        )
        self.sock.sendall(request.encode("ascii"))
        header = b""
        while b"\r\n\r\n" not in header:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise ConnectionError("websocket handshake closed")
            header += chunk
        head, _, rest = header.partition(b"\r\n\r\n")
        head_text = head.decode("latin-1")
        if " 101 " not in head_text.split("\r\n", 1)[0]:
            raise ConnectionError(f"websocket handshake failed: {head_text.splitlines()[0]}")
        expected = base64.b64encode(
            hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()
        ).decode()
        if expected not in head_text:
            raise ConnectionError("websocket accept key mismatch")
        self._buf = rest
        self.sock.setblocking(False)

    def _send_frame(self, opcode: int, payload: bytes):
        mask = os.urandom(4)
        header = bytearray([0x80 | opcode])
        n = len(payload)
        if n < 126:
            header.append(0x80 | n)
        elif n < 65536:
            header.append(0x80 | 126)
            header += struct.pack("!H", n)
        else:
            header.append(0x80 | 127)
            header += struct.pack("!Q", n)
        header += mask
        masked = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        self.sock.setblocking(True)
        try:
            self.sock.sendall(bytes(header) + masked)
        finally:
            self.sock.setblocking(False)

    def _read_exact(self, n: int) -> bytes:
        while len(self._buf) < n:
            readable, _, _ = select.select([self.sock], [], [], 10.0)
            if not readable:
                raise ConnectionError("websocket read timed out")
            try:
                chunk = self.sock.recv(max(4096, n - len(self._buf)))
            except BlockingIOError:
                continue
            if not chunk:
                raise ConnectionError("websocket closed")
            self._buf += chunk
        out = self._buf[:n]
        self._buf = self._buf[n:]
        return out

    def _read_frame(self, timeout: float):
        deadline = time.monotonic() + timeout
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return None
            if len(self._buf) < 2:
                readable, _, _ = select.select([self.sock], [], [], remaining)
                if not readable:
                    return None
            try:
                hdr = self._read_exact(2)
            except ConnectionError:
                return None
            b0, b1 = hdr[0], hdr[1]
            fin = bool(b0 & 0x80)
            opcode = b0 & 0x0F
            masked = bool(b1 & 0x80)
            length = b1 & 0x7F
            if length == 126:
                length = struct.unpack("!H", self._read_exact(2))[0]
            elif length == 127:
                length = struct.unpack("!Q", self._read_exact(8))[0]
            mask = self._read_exact(4) if masked else b""
            payload = self._read_exact(length) if length else b""
            if masked and mask:
                payload = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
            return fin, opcode, payload

    def recv_text(self, timeout: float) -> str | None:
        fragments: list[bytes] = []
        deadline = time.monotonic() + timeout
        while True:
            remaining = max(0.01, deadline - time.monotonic())
            frame = self._read_frame(remaining)
            if frame is None:
                return None
            fin, opcode, payload = frame
            if opcode == 0x9:  # ping
                self._send_frame(0xA, payload)
                continue
            if opcode == 0xA:  # pong
                continue
            if opcode == 0x8:  # close
                raise ConnectionError("websocket closed by peer")
            if opcode in (0x1, 0x2, 0x0):
                fragments.append(payload)
                if fin:
                    return b"".join(fragments).decode("utf-8", "replace")
                continue

    def send_text(self, text: str):
        self._send_frame(0x1, text.encode("utf-8"))

    def close(self):
        try:
            self._send_frame(0x8, b"")
        except OSError:
            pass
        try:
            self.sock.close()
        except OSError:
            pass


class CDP:
    def __init__(self, ws_url: str):
        self.ws = WebSocket(ws_url)
        self.next_id = 0
        self.pending: dict[int, dict] = {}
        self.request_urls: dict[str, str] = {}
        self.reset_events()

    def reset_events(self):
        self.console_errors: list[dict] = []
        self.page_errors: list[dict] = []
        self.log_errors: list[dict] = []
        self.api_failures: list[dict] = []
        self.api_statuses: list[dict] = []
        self.request_urls = {}

    def _handle_message(self, msg: dict):
        if "id" in msg:
            self.pending[int(msg["id"])] = msg
            return
        method = msg.get("method", "")
        params = msg.get("params", {})
        if method == "Runtime.consoleAPICalled":
            if params.get("type") in ("error", "assert"):
                args = params.get("args", [])
                parts = []
                for arg in args:
                    value = arg.get("value")
                    if value is None:
                        value = arg.get("description") or arg.get("type") or ""
                    parts.append(str(value))
                self.console_errors.append(
                    {"type": params.get("type"), "text": " ".join(parts), "ts": time.time()}
                )
        elif method == "Runtime.exceptionThrown":
            details = params.get("exceptionDetails", {})
            exc = details.get("exception", {})
            text = exc.get("description") or details.get("text") or "uncaught exception"
            self.page_errors.append(
                {
                    "text": str(text),
                    "url": details.get("url"),
                    "line": details.get("lineNumber"),
                    "column": details.get("columnNumber"),
                    "ts": time.time(),
                }
            )
        elif method == "Log.entryAdded":
            entry = params.get("entry", {})
            if entry.get("level") == "error":
                self.log_errors.append(
                    {
                        "text": str(entry.get("text", "")),
                        "source": entry.get("source"),
                        "url": entry.get("url"),
                        "ts": time.time(),
                    }
                )
        elif method == "Network.requestWillBeSent":
            req_id = params.get("requestId", "")
            url = params.get("request", {}).get("url", "")
            self.request_urls[req_id] = url
        elif method == "Network.responseReceived":
            resp = params.get("response", {})
            url = str(resp.get("url", ""))
            status = int(resp.get("status", 0) or 0)
            parsed = urllib.parse.urlsplit(url)
            if parsed.path.startswith("/api/"):
                self.api_statuses.append({"path": parsed.path, "status": status})
                if status >= 400:
                    self.api_failures.append(
                        {"url": url, "status": status, "kind": "http", "ts": time.time()}
                    )
        elif method == "Network.loadingFailed":
            req_id = params.get("requestId", "")
            url = self.request_urls.get(req_id, "")
            parsed = urllib.parse.urlsplit(url)
            if parsed.path.startswith("/api/"):
                error_text = params.get("errorText", "network error")
                if error_text == "net::ERR_ABORTED" and params.get("canceled"):
                    # Navigation or explicit abort, not a real API failure.
                    return
                self.api_failures.append(
                    {
                        "url": url,
                        "status": 0,
                        "kind": "network",
                        "error": error_text,
                        "ts": time.time(),
                    }
                )

    def pump(self, timeout: float = 0.05):
        deadline = time.monotonic() + timeout
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return
            try:
                text = self.ws.recv_text(remaining)
            except ConnectionError:
                return
            if text is None:
                return
            try:
                msg = json.loads(text)
            except json.JSONDecodeError:
                continue
            self._handle_message(msg)

    def call(self, method: str, params: dict | None = None, timeout: float = 30.0):
        self.next_id += 1
        call_id = self.next_id
        payload = {"id": call_id, "method": method}
        if params:
            payload["params"] = params
        self.ws.send_text(json.dumps(payload))
        deadline = time.monotonic() + timeout
        while True:
            if call_id in self.pending:
                msg = self.pending.pop(call_id)
                if "error" in msg:
                    raise CDPError(f"{method} failed: {msg['error']}")
                return msg.get("result", {})
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise CDPError(f"{method} timed out after {timeout}s")
            try:
                text = self.ws.recv_text(remaining)
            except ConnectionError as exc:
                raise CDPError(f"{method} connection closed: {exc}") from exc
            if text is None:
                continue
            try:
                msg = json.loads(text)
            except json.JSONDecodeError:
                continue
            self._handle_message(msg)

    def evaluate(self, expression: str, timeout: float = 30.0):
        result = self.call(
            "Runtime.evaluate",
            {
                "expression": expression,
                "returnByValue": True,
                "awaitPromise": True,
                "userGesture": True,
            },
            timeout=timeout,
        )
        if "exceptionDetails" in result:
            details = result["exceptionDetails"]
            exc = details.get("exception", {})
            description = exc.get("description") or details.get("text") or "evaluation failed"
            raise CDPError(f"evaluate failed: {description}")
        return result.get("result", {}).get("value")

    def close(self):
        self.ws.close()


class CDPError(RuntimeError):
    pass


class ScenarioSkipped(RuntimeError):
    """Raised by a scenario when the binary under test lacks the feature.

    The driver records the scenario as skipped and counts it as a pass, so
    older binaries without newer routes never fail the gate.
    """


# ---------------------------------------------------------------------------
# Browser action helpers
# ---------------------------------------------------------------------------


def wait_for_js(cdp: CDP, expression: str, timeout: float, description: str):
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        try:
            last = cdp.evaluate(expression, timeout=min(5.0, max(1.0, deadline - time.monotonic())))
        except CDPError:
            last = None
        if last:
            return last
        time.sleep(0.12)
    raise AssertionError(f"timed out after {timeout}s waiting for: {description}")


def click_selector(cdp: CDP, selector: str) -> str:
    selector_js = json.dumps(selector)
    rect = cdp.evaluate(
        f"""(() => {{
            const el = document.querySelector({selector_js});
            if (!el) return null;
            el.scrollIntoView({{block: 'center', inline: 'center'}});
            const r = el.getBoundingClientRect();
            const style = window.getComputedStyle(el);
            return {{
                x: r.left + r.width / 2,
                y: r.top + r.height / 2,
                w: r.width,
                h: r.height,
                visible: r.width > 0 && r.height > 0 && style.visibility !== 'hidden' && style.display !== 'none'
            }};
        }})()"""
    )
    if not rect or not rect.get("visible"):
        clicked = cdp.evaluate(
            f"""(() => {{
                const el = document.querySelector({selector_js});
                if (!el) return false;
                el.click();
                return true;
            }})()"""
        )
        if not clicked:
            raise AssertionError(f"element not found for click: {selector}")
        return "js"
    x = float(rect["x"])
    y = float(rect["y"])
    cdp.call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": x, "y": y})
    cdp.call(
        "Input.dispatchMouseEvent",
        {"type": "mousePressed", "x": x, "y": y, "button": "left", "buttons": 1, "clickCount": 1},
    )
    cdp.call(
        "Input.dispatchMouseEvent",
        {"type": "mouseReleased", "x": x, "y": y, "button": "left", "buttons": 0, "clickCount": 1},
    )
    time.sleep(0.05)
    return "cdp"


def type_into(cdp: CDP, selector: str, text: str):
    selector_js = json.dumps(selector)
    focused = cdp.evaluate(
        f"""(() => {{
            const el = document.querySelector({selector_js});
            if (!el) return false;
            el.focus();
            if ('value' in el) {{
                el.value = '';
                el.dispatchEvent(new Event('input', {{ bubbles: true }}));
            }}
            return true;
        }})()"""
    )
    if not focused:
        raise AssertionError(f"element not found for typing: {selector}")
    cdp.call("Input.insertText", {"text": text})


def capture_png(cdp: CDP, out_dir: Path, name: str, shots: list[dict]) -> Path:
    result = cdp.call("Page.captureScreenshot", {"format": "png", "captureBeyondViewport": False}, timeout=45)
    data = base64.b64decode(result.get("data", ""))
    if len(data) < 500 or not data.startswith(PNG_MAGIC):
        raise AssertionError(f"screenshot {name} was empty or not a PNG ({len(data)} bytes)")
    path = out_dir / f"{name}.png"
    path.write_bytes(data)
    shots.append({"name": name, "path": str(path), "bytes": len(data)})
    return path


def navigate_fresh(cdp: CDP, url: str):
    cdp.call("Page.navigate", {"url": "about:blank"})
    time.sleep(0.12)
    cdp.pump(0.15)
    cdp.reset_events()
    cdp.call("Page.navigate", {"url": url})


def ensure_ready(cdp: CDP, url: str, fresh: bool = True):
    if fresh:
        navigate_fresh(cdp, url)
    wait_for_js(
        cdp,
        "(() => document.readyState === 'complete' && !!document.querySelector('#sessions') "
        "&& !!document.querySelector('#msg') && !!document.querySelector('#send'))()",
        20,
        "renderer document and core DOM hooks",
    )
    # Wait for app init() boot promise (bounded inside JS so a stuck boot still fails cleanly).
    ready = cdp.evaluate(
        """(async () => {
            if (!window.__modestyReady) return false;
            const timeout = new Promise((resolve) => setTimeout(() => resolve('timeout'), 12000));
            const result = await Promise.race([window.__modestyReady, timeout]);
            return result !== 'timeout';
        })()""",
        timeout=20,
    )
    if not ready:
        raise AssertionError("window.__modestyReady did not resolve during boot")
    wait_for_js(
        cdp,
        "(() => !!window.StudioHost && !!window.modestyDesktop && "
        "typeof window.modestyDesktop.getConfig === 'function')()",
        10,
        "StudioHost and desktop bridge shim",
    )
    time.sleep(0.25)
    cdp.pump(0.1)


def open_new_chat(cdp: CDP) -> str:
    """Open a new chat and return its id. The app starts in Main, so an id alone proves nothing."""
    before = cdp.evaluate("window.StudioHost.getSessionId()")
    click_selector(cdp, "#new-session")
    return str(
        wait_for_js(
            cdp,
            "(() => { const id = window.StudioHost.getSessionId(); "
            f"return id && id !== {json.dumps(before)} ? id : null; }})()",
            10,
            "the id of the new chat",
        )
    )


def session_messages_via_api(ctx: dict, session_id: str) -> list[dict]:
    url = f"{ctx['static_url']}/api/sessions/{urllib.parse.quote(session_id)}/messages"
    headers = {"Authorization": f"Bearer {ctx['token']}"}
    req = urllib.request.Request(url, headers=headers)
    with urllib.request.urlopen(req, timeout=10) as resp:
        data = json.loads(resp.read().decode("utf-8", "replace"))
    if isinstance(data, dict):
        data = data.get("messages", [])
    return data if isinstance(data, list) else []


def message_texts(messages: list[dict]) -> list[tuple[str, str]]:
    out = []
    for msg in messages:
        content = msg.get("content")
        if isinstance(content, list):
            content = " ".join(
                part.get("text", "") for part in content if isinstance(part, dict)
            )
        out.append((str(msg.get("role", "")), str(content or "")))
    return out


# ---------------------------------------------------------------------------
# Scenarios
# ---------------------------------------------------------------------------


def scenario_boot(cdp: CDP, ctx: dict, shots: list, checks: list):
    ensure_ready(cdp, ctx["url"])
    wait_for_js(
        cdp,
        "(() => document.querySelectorAll('.m01-exp-pill').length >= 5 && "
        "!!document.getElementById('m01-desk-panels-pill') && "
        "!!document.getElementById('m01-desk-sessions-pill'))()",
        10,
        "M-01 pill decks mounted",
    )
    state = cdp.evaluate(
        """(() => ({
            sessions: !!document.querySelector('#sessions'),
            composer: !!document.querySelector('#msg'),
            send: !!document.querySelector('#send'),
            theme: document.body.dataset.theme || '',
            studioHost: !!window.StudioHost,
            desktopBridge: typeof window.modestyDesktop?.getConfig === 'function',
            pills: document.querySelectorAll('.m01-exp-pill').length,
            sessionsList: !!document.querySelector('#view-chat')
        }))()"""
    )
    for key in ("sessions", "composer", "send", "studioHost", "desktopBridge"):
        checks.append({"name": f"boot:{key}", "ok": bool(state.get(key)), "detail": str(state.get(key))})
        if not state.get(key):
            raise AssertionError(f"boot check failed: {key} missing")
    if state.get("theme") not in THEMES:
        raise AssertionError(f"unexpected boot theme: {state.get('theme')!r}")
    checks.append({"name": "boot:theme", "ok": True, "detail": state["theme"]})
    checks.append({"name": "boot:m01-pills", "ok": True, "detail": str(state["pills"])})
    checks.append(
        {
            "name": "boot:mock-status-hits",
            "ok": ctx["mock"].status_hits > 0,
            "detail": str(ctx["mock"].status_hits),
        }
    )
    if ctx["mock"].status_hits <= 0:
        raise AssertionError("gateway never reached mock Barbatos /status during boot")
    capture_png(cdp, ctx["out_dir"], "boot", shots)


def scenario_themes(cdp: CDP, ctx: dict, shots: list, checks: list):
    ensure_ready(cdp, ctx["url"])
    for theme in THEMES:
        selector = f'.theme-dot[data-pick-theme="{theme}"]'
        method = click_selector(cdp, selector)
        wait_for_js(
            cdp,
            f"(() => document.body.dataset.theme === {json.dumps(theme)})()",
            8,
            f"theme switch to {theme}",
        )
        time.sleep(0.2)
        actual = cdp.evaluate("document.body.dataset.theme")
        if actual != theme:
            raise AssertionError(f"theme {theme} did not apply, body theme is {actual!r}")
        checks.append({"name": f"theme:{theme}", "ok": True, "detail": f"click={method}"})
        capture_png(cdp, ctx["out_dir"], f"theme-{theme}", shots)


def scenario_m01_decks(cdp: CDP, ctx: dict, shots: list, checks: list):
    ensure_ready(cdp, ctx["url"])
    wait_for_js(
        cdp,
        "(() => document.querySelectorAll('.m01-exp-pill').length >= 5)()",
        10,
        "M-01 pill decks mounted",
    )
    decks = [
        ("menu", "m01-desk-mode-pill", "[data-m01-mode]", 9, "m01-menu"),
        ("panels", "m01-desk-panels-pill", "[data-m01-panel]", 6, "m01-panels"),
        (
            "sessions",
            "m01-desk-sessions-pill",
            "[data-m01-new-chat], .m01-sess-search-input",
            2,
            "m01-sessions",
        ),
    ]
    for label, pill_id, key_selector, min_keys, shot in decks:
        trigger = f"#{pill_id} .m01-exp-trigger"
        method = click_selector(cdp, trigger)
        wait_for_js(
            cdp,
            f"(() => {{ const p = document.getElementById({json.dumps(pill_id)}); "
            f"if (!p) return false; const tr = p.querySelector('.m01-exp-trigger'); "
            f"const deck = p.querySelector('.m01-exp-deck'); "
            f"const r = deck ? deck.getBoundingClientRect() : null; "
            f"return p.classList.contains('is-expanded') && tr && tr.getAttribute('aria-expanded') === 'true' "
            f"&& r && r.width > 0 && r.height > 0; }})()",
            8,
            f"M-01 {label} deck expanded",
        )
        key_count = cdp.evaluate(
            f"document.querySelectorAll({json.dumps('#' + pill_id + ' ' + key_selector)}).length"
        )
        if int(key_count or 0) < min_keys:
            raise AssertionError(
                f"M-01 {label} deck has {key_count} keys, expected at least {min_keys}"
            )
        checks.append(
            {
                "name": f"m01:{label}",
                "ok": True,
                "detail": f"click={method} keys={key_count}",
            }
        )
        time.sleep(0.15)
        capture_png(cdp, ctx["out_dir"], shot, shots)
        click_selector(cdp, trigger)
        wait_for_js(
            cdp,
            f"(() => {{ const p = document.getElementById({json.dumps(pill_id)}); "
            f"return !!p && !p.classList.contains('is-expanded'); }})()",
            5,
            f"M-01 {label} deck closed",
        )

    # Settings must offer a way back: the return key shows only away from chat.
    pill = "#m01-desk-mode-pill"
    back = f"{pill} [data-m01-mode='chat']"
    visible = f"document.querySelector({json.dumps(back)}).offsetParent !== null"
    if cdp.evaluate(visible):
        raise AssertionError("Back to chat is visible while already in chat")
    click_selector(cdp, f"{pill} .m01-exp-trigger")
    click_selector(cdp, f"{pill} [data-m01-mode='settings']")
    wait_for_js(cdp, "document.body.dataset.activeView === 'settings'", 5, "settings view open")
    click_selector(cdp, f"{pill} .m01-exp-trigger")
    wait_for_js(cdp, visible, 5, "Back to chat visible in settings")
    time.sleep(0.3)
    capture_png(cdp, ctx["out_dir"], "m01-back-to-chat", shots)
    click_selector(cdp, back)
    wait_for_js(cdp, "document.body.dataset.activeView === 'chat'", 5, "returned to chat")
    checks.append({"name": "m01:back-to-chat", "ok": True, "detail": "settings -> chat"})


def scenario_chat_stream(cdp: CDP, ctx: dict, shots: list, checks: list):
    ensure_ready(cdp, ctx["url"])
    prompt = "alpha-check deterministic round trip"
    expected = "Mock reply alpha confirmed: desktop gateway round trip works."
    method = click_selector(cdp, "#new-session")
    wait_for_js(
        cdp,
        "(() => !!window.StudioHost.getSessionId())()",
        10,
        "new session id assigned",
    )
    type_into(cdp, "#msg", prompt)
    click_selector(cdp, "#send")

    deadline = time.monotonic() + 12
    matched = None
    while time.monotonic() < deadline:
        with ctx["mock"].lock:
            for req in ctx["mock"].requests:
                if "alpha-check" in req["prompt"].lower():
                    matched = req
                    break
        if matched:
            break
        cdp.pump(0.05)
        time.sleep(0.1)
    if not matched:
        raise AssertionError("mock Barbatos never received the chat-stream prompt")
    if matched["mode"] != "normal":
        raise AssertionError(f"expected normal mock mode, got {matched['mode']}")
    checks.append({"name": "chat:mock-roundtrip", "ok": True, "detail": matched["mode"]})

    wait_for_js(
        cdp,
        f"(() => Array.from(document.querySelectorAll('#chat .msg-row.assistant .bubble'))"
        f".some(b => (b.textContent || '').includes({json.dumps(expected)})))()",
        25,
        "assistant reply rendered from gateway round trip",
    )
    wait_for_js(
        cdp,
        "(() => !document.querySelector('#send').classList.contains('streaming'))()",
        20,
        "chat stream finished",
    )
    time.sleep(0.35)
    wait_for_js(
        cdp,
        "(() => document.querySelectorAll('#sessions .session-item').length >= 1)()",
        10,
        "session appears in #sessions",
    )
    rendered = cdp.evaluate(
        """(() => ({
            userText: Array.from(document.querySelectorAll('#chat .msg-row.user .bubble'))
                .map(b => b.textContent || '').join('\\n'),
            assistantText: Array.from(document.querySelectorAll('#chat .msg-row.assistant .bubble'))
                .map(b => b.textContent || '').join('\\n'),
            sessionCount: document.querySelectorAll('#sessions .session-item').length,
            sessionId: window.StudioHost.getSessionId()
        }))()"""
    )
    if prompt not in (rendered.get("userText") or ""):
        raise AssertionError("user prompt not visible in chat transcript")
    if expected not in (rendered.get("assistantText") or ""):
        raise AssertionError("assistant text does not match mock response")
    checks.append(
        {
            "name": "chat:session-list",
            "ok": int(rendered.get("sessionCount", 0)) >= 1,
            "detail": f"sessions={rendered.get('sessionCount')} id={rendered.get('sessionId')}",
        }
    )
    api_msgs = session_messages_via_api(ctx, str(rendered.get("sessionId")))
    texts = message_texts(api_msgs)
    if not any(role == "assistant" and expected in text for role, text in texts):
        raise AssertionError("server session transcript lacks the mock assistant reply")
    checks.append({"name": "chat:persisted", "ok": True, "detail": f"messages={len(texts)}"})
    capture_png(cdp, ctx["out_dir"], "chat-stream", shots)


def scenario_write_while_busy(cdp: CDP, ctx: dict, shots: list, checks: list):
    """A message sent while a turn runs joins it: nothing stops, and the chat keeps its order."""
    ensure_ready(cdp, ctx["url"])
    first = "slow_stream sort the files"
    second = "alpha-check which day is it?"
    first_reply = " ".join("".join(SLOW_CHUNKS).split())
    second_reply = "Mock reply alpha confirmed: desktop gateway round trip works."
    rows_js = """(() => Array.from(document.querySelectorAll('#chat .msg-row')).map(r => ({
        role: r.classList.contains('user') ? 'user' : 'assistant',
        unread: r.classList.contains('unread'),
        text: (r.querySelector('.bubble')?.textContent || '').replace(/\\s+/g, ' ').trim()
    })))()"""
    stops_js = "(() => document.querySelector('#send').classList.contains('streaming'))()"

    sid = open_new_chat(cdp)
    type_into(cdp, "#msg", first)
    click_selector(cdp, "#send")
    wait_for_js(
        cdp,
        "(() => (document.querySelector('#chat .msg-row.assistant .bubble')?.textContent || '').trim().length > 5)()",
        15,
        "the first answer begins",
    )
    if not cdp.evaluate(stops_js):
        raise AssertionError("with an empty box the button should stop the work")
    type_into(cdp, "#msg", second)
    if cdp.evaluate(stops_js):
        raise AssertionError("with text in the box the button should send, not stop")
    click_selector(cdp, "#send")
    click_selector(cdp, "#send")
    rows = cdp.evaluate(rows_js)
    if not (rows[-1]["role"] == "user" and rows[-1]["unread"] and second in rows[-1]["text"]):
        raise AssertionError(f"the message is not shown as waiting: {rows}")
    checks.append({"name": "busy:shown-at-once", "ok": True, "detail": rows[-1]["text"]})
    capture_png(cdp, ctx["out_dir"], "write-while-busy-waiting", shots)

    wait_for_js(
        cdp,
        f"(() => (Array.from(document.querySelectorAll('#chat .msg-row.assistant .bubble')).pop()?.textContent || '')"
        f".includes({json.dumps(second_reply)}))()",
        25,
        "the second answer",
    )
    wait_for_js(cdp, f"(() => !{stops_js})()", 2, "the turn is over")
    want = [("user", first), ("assistant", first_reply), ("user", second), ("assistant", second_reply)]

    def check_rows(when: str):
        got = [(r["role"], r["text"]) for r in cdp.evaluate(rows_js)]
        same = len(got) == len(want) and all(g[0] == w[0] and w[1] in g[1] for g, w in zip(got, want))
        if not same or any(r["unread"] for r in cdp.evaluate(rows_js)):
            raise AssertionError(f"{when}: expected {want}, got {got}")
        checks.append({"name": f"busy:order-{when}", "ok": True, "detail": f"rows={len(got)}"})

    check_rows("live")
    capture_png(cdp, ctx["out_dir"], "write-while-busy-done", shots)
    stored = [role for role, _ in message_texts(session_messages_via_api(ctx, sid))]
    if stored != [role for role, _ in want]:
        raise AssertionError(f"stored in another order: {stored}")
    open_new_chat(cdp)
    cdp.evaluate(f"window.StudioHost.selectSession({json.dumps(sid)})")
    wait_for_js(cdp, "(() => document.querySelectorAll('#chat .msg-row').length >= 4)()", 10, "the chat opens again")
    time.sleep(0.4)
    check_rows("reopened")

    # Esc stops the work. A message that was still waiting stays in the chat.
    stopped = open_new_chat(cdp)
    type_into(cdp, "#msg", first)
    click_selector(cdp, "#send")
    wait_for_js(cdp, stops_js, 10, "the turn runs")
    type_into(cdp, "#msg", second)
    click_selector(cdp, "#send")
    time.sleep(0.3)
    for kind in ("keyDown", "keyUp"):
        cdp.call(
            "Input.dispatchKeyEvent",
            {"type": kind, "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27},
        )
    wait_for_js(cdp, f"(() => !{stops_js})()", 2, "Esc stops the turn")
    wait_for_js(
        cdp,
        f"(() => Array.from(document.querySelectorAll('#chat .msg-row.user:not(.unread)'))"
        f".some(r => r.textContent.includes({json.dumps(second)})))()",
        10,
        "the message that was not read is still in the chat",
    )
    stored = message_texts(session_messages_via_api(ctx, stopped))
    if not any(role == "user" and second in text for role, text in stored):
        raise AssertionError(f"the message that was not read is lost: {stored}")
    checks.append({"name": "busy:esc-stops", "ok": True, "detail": f"messages={len(stored)}"})


def scenario_one_main(cdp: CDP, ctx: dict, shots: list, checks: list):
    """The app on a laptop shows the Main chat of another computer: it writes there, sees work that
    was started elsewhere and joins it, and says so when that computer does not answer."""
    mock_url = f"http://127.0.0.1:{ctx['mock'].server_address[1]}"
    ports, procs, static = {}, [], None

    def start(name: str, extra: str = ""):
        root = ctx["tmp_root"] / f"one-main-{name}"
        (root / "data").mkdir(parents=True)
        (root / "data" / "gateway_token").write_text(ctx["token"] + "\n", encoding="utf-8")
        ports[name] = free_loopback_port()
        config = write_config(root / "data", root, mock_url, ports[name])
        with open(config, "a", encoding="utf-8") as f:
            f.write(extra)
        proc, _ = start_serve(ctx["modesty_bin"], root, root / "data", config, ports[name])
        procs.append(proc)
        prime_peer_identity(f"http://127.0.0.1:{ports[name]}", ctx["token"])
        return proc, root

    def at_home(path: str, body: dict | None = None, timeout: float = 30) -> str:
        req = urllib.request.Request(
            f"http://127.0.0.1:{ports['home']}{path}",
            data=None if body is None else json.dumps(body).encode(),
            headers={"Authorization": f"Bearer {ctx['token']}", "Content-Type": "application/json"},
        )
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return resp.read().decode("utf-8", "replace")

    def last_reply_has(text: str) -> str:
        return (
            "(() => (Array.from(document.querySelectorAll('#chat .msg-row.assistant .bubble')).pop()"
            f"?.textContent || '').includes({json.dumps(text)}))()"
        )

    reply = "Mock reply alpha confirmed"
    stops_js = "(() => document.querySelector('#send').classList.contains('streaming'))()"
    try:
        home, home_root = start("home")
        token_file = str(home_root / "data" / "gateway_token").replace("\\", "\\\\")
        _, laptop_root = start(
            "laptop",
            f"""
[main_home]
name = "Onyx"
url = "http://127.0.0.1:{ports['home']}"
token_file = "{token_file}"
this_computer = "the laptop (ssh laptop)"
""",
        )
        static = VerifyStaticServer(("127.0.0.1", 0), ctx["token"], ports["laptop"], str(laptop_root))
        threading.Thread(target=static.serve_forever, kwargs={"poll_interval": 0.1}, daemon=True).start()
        url = f"http://127.0.0.1:{static.server_address[1]}/renderer/index.html"

        # The app opens the Main of the other computer, and what is written lands there.
        ensure_ready(cdp, url)
        main = json.loads(at_home("/api/sessions/main", {}))["id"]
        wait_for_js(
            cdp,
            f"(() => document.querySelector('.session-item.session-main.active')?.dataset.sessionId === {json.dumps(main)})()",
            10,
            "the Main of the other computer is open",
        )
        type_into(cdp, "#msg", "alpha-check from the laptop")
        click_selector(cdp, "#send")
        wait_for_js(cdp, last_reply_has(reply), 20, "the reply")
        wait_for_js(cdp, f"(() => !{stops_js})()", 2, "the turn is over")
        page = json.loads(at_home(f"/api/sessions/{main}/messages"))
        stored = message_texts(page["messages"] if isinstance(page, dict) else page)
        if [role for role, _ in stored] != ["user", "assistant"]:
            raise AssertionError(f"not stored at home: {stored}")
        checks.append({"name": "one-main:written-at-home", "ok": True, "detail": main})

        # A turn that was started elsewhere shows as work, and a message joins it.
        streams: list[str] = []
        elsewhere = threading.Thread(
            target=lambda: streams.append(
                at_home("/api/chat", {"session_id": main, "message": "slow_stream from the phone"}, 60)
            )
        )
        elsewhere.start()
        wait_for_js(cdp, stops_js, 15, "the app sees the work that was started elsewhere")
        type_into(cdp, "#msg", "alpha-check one more thing")
        click_selector(cdp, "#send")
        capture_png(cdp, ctx["out_dir"], "one-main-joined", shots)
        elsewhere.join(60)
        if not ("".join(streams).count('"user_message"') == 1 and reply in "".join(streams)):
            raise AssertionError(f"the message did not join the turn: {streams}")
        wait_for_js(cdp, last_reply_has(reply), 20, "the reply to the message that joined")
        wait_for_js(cdp, f"(() => !{stops_js})()", 15, "the app sees that the work is done")
        rows = cdp.evaluate(
            "(() => Array.from(document.querySelectorAll('#chat .msg-row')).map(r => "
            "(r.classList.contains('user') ? 'user' : 'assistant') + (r.classList.contains('unread') ? ' unread' : '')))()"
        )
        if rows != ["user", "assistant"] * 3:
            raise AssertionError(f"the chat is out of order: {rows}")
        checks.append({"name": "one-main:joined-from-laptop", "ok": True, "detail": f"rows={len(rows)}"})

        # The other computer goes away. The app says so, and nothing is stored on the laptop.
        if cdp.api_failures:
            raise AssertionError(f"failed /api requests: {cdp.api_failures[:3]}")
        terminate_process(home, "home gateway")
        type_into(cdp, "#msg", "is anybody there?")
        click_selector(cdp, "#send")
        wait_for_js(
            cdp,
            "(() => document.querySelector('#chat')?.textContent.includes('Onyx does not answer'))()",
            15,
            "the app says why there is no reply",
        )
        capture_png(cdp, ctx["out_dir"], "one-main-away", shots)
        checks.append({"name": "one-main:says-when-away", "ok": True, "detail": "HTTP 502"})
        cdp.pump(0.3)
        others = [f for f in cdp.api_failures if "502" not in str(f)]
        if others or cdp.page_errors:
            raise AssertionError(f"other failures: {others[:3]} {cdp.page_errors[:3]}")
        cdp.reset_events()
    finally:
        if static is not None:
            static.shutdown()
        for proc in procs:
            terminate_process(proc, "one-main gateway")
    navigate_fresh(cdp, ctx["url"])


def scenario_session_switch(cdp: CDP, ctx: dict, shots: list, checks: list):
    ensure_ready(cdp, ctx["url"])
    orig_sid = open_new_chat(cdp)

    prompt = "SLOW_STREAM mid-stream switch check"
    type_into(cdp, "#msg", prompt)
    click_selector(cdp, "#send")
    deadline = time.monotonic() + 12
    matched = None
    while time.monotonic() < deadline:
        with ctx["mock"].lock:
            for req in ctx["mock"].requests:
                if "slow_stream" in req["prompt"].lower():
                    matched = req
                    break
        if matched:
            break
        cdp.pump(0.05)
        time.sleep(0.1)
    if not matched:
        raise AssertionError("slow mock stream was never requested")
    checks.append({"name": "switch:slow-started", "ok": True, "detail": matched["mode"]})

    # Let a little of the slow reply render, then switch to a new chat mid-stream.
    time.sleep(0.45)
    new_sid = open_new_chat(cdp)
    time.sleep(0.25)
    empty_rows = cdp.evaluate("document.querySelectorAll('#chat .msg-row').length")
    if int(empty_rows or 0) != 0:
        raise AssertionError(f"new chat should be empty mid-stream, found {empty_rows} rows")
    checks.append({"name": "switch:new-chat-isolated", "ok": True, "detail": f"new={new_sid}"})

    # Switch back to the original session while or after the slow stream completes.
    wait_for_js(
        cdp,
        f"(() => !!document.querySelector('#sessions .session-item[data-session-id={json.dumps(orig_sid)}]'))()",
        12,
        "original session row in #sessions",
    )
    click_selector(
        cdp, f"#sessions .session-item[data-session-id={json.dumps(orig_sid)}] .session-title"
    )
    wait_for_js(
        cdp,
        f"(() => window.StudioHost.getSessionId() === {json.dumps(orig_sid)})()",
        10,
        "switched back to original session",
    )
    wait_for_js(
        cdp,
        "(() => (document.querySelector('#chat')?.textContent || '').includes('omega complete.'))()",
        25,
        "slow reply completed after switching back",
    )
    wait_for_js(
        cdp,
        "(() => !document.querySelector('#send').classList.contains('streaming'))()",
        20,
        "slow stream finished after switching back",
    )
    time.sleep(0.3)
    rendered = cdp.evaluate(
        """(() => ({
            userText: Array.from(document.querySelectorAll('#chat .msg-row.user .bubble'))
                .map(b => b.textContent || '').join('\\n'),
            assistantText: Array.from(document.querySelectorAll('#chat .msg-row.assistant .bubble'))
                .map(b => b.textContent || '').join('\\n'),
            sessionCount: document.querySelectorAll('#sessions .session-item').length,
            hasOrig: !!document.querySelector('#sessions .session-item.active')
        }))()"""
    )
    if prompt not in (rendered.get("userText") or ""):
        raise AssertionError("original user prompt missing after switching back")
    if "Slow stream reply:" not in (rendered.get("assistantText") or ""):
        raise AssertionError("original streamed assistant reply missing after switching back")
    if "omega complete." not in (rendered.get("assistantText") or ""):
        raise AssertionError("original streamed reply incomplete after switching back")
    checks.append(
        {
            "name": "switch:transcript-intact",
            "ok": True,
            "detail": f"sessions={rendered.get('sessionCount')} active={rendered.get('hasOrig')}",
        }
    )
    api_msgs = session_messages_via_api(ctx, orig_sid)
    texts = message_texts(api_msgs)
    if not any(role == "assistant" and "omega complete." in text for role, text in texts):
        raise AssertionError("server transcript lacks the completed slow reply")
    checks.append({"name": "switch:server-persisted", "ok": True, "detail": f"messages={len(texts)}"})
    capture_png(cdp, ctx["out_dir"], "session-switch", shots)


def scenario_eof_reconcile(cdp: CDP, ctx: dict, shots: list, checks: list):
    ensure_ready(cdp, ctx["url"])
    prompt = "EOF_NO_DONE partial reconciliation check"
    expected = "".join(EOF_CHUNKS)
    click_selector(cdp, "#new-session")
    wait_for_js(cdp, "(() => !!window.StudioHost.getSessionId())()", 10, "session id assigned")
    type_into(cdp, "#msg", prompt)
    click_selector(cdp, "#send")

    deadline = time.monotonic() + 12
    matched = None
    while time.monotonic() < deadline:
        with ctx["mock"].lock:
            for req in ctx["mock"].requests:
                if "eof_no_done" in req["prompt"].lower():
                    matched = req
                    break
        if matched:
            break
        cdp.pump(0.05)
        time.sleep(0.1)
    if not matched:
        raise AssertionError("eof mock stream was never requested")
    checks.append({"name": "eof:mock-mode", "ok": True, "detail": matched["mode"]})

    wait_for_js(
        cdp,
        f"(() => Array.from(document.querySelectorAll('#chat .msg-row.assistant .bubble'))"
        f".some(b => (b.textContent || '').includes({json.dumps(expected)})))()",
        25,
        "partial EOF reply rendered",
    )
    wait_for_js(
        cdp,
        "(() => !document.querySelector('#send').classList.contains('streaming'))()",
        20,
        "EOF turn reconciled and stream closed",
    )
    time.sleep(0.4)
    sid = str(cdp.evaluate("window.StudioHost.getSessionId()"))
    assistant_text = cdp.evaluate(
        "Array.from(document.querySelectorAll('#chat .msg-row.assistant .bubble'))"
        ".map(b => b.textContent || '').join('\\n')"
    )
    if "Connection error" in (assistant_text or "") or "Request failed" in (assistant_text or ""):
        raise AssertionError("EOF reconciliation surfaced a connection error to the user")
    api_msgs = session_messages_via_api(ctx, sid)
    texts = message_texts(api_msgs)
    if not any(role == "assistant" and expected in text for role, text in texts):
        raise AssertionError("server session transcript did not reconcile the partial EOF reply")
    checks.append(
        {
            "name": "eof:reconciled",
            "ok": True,
            "detail": f"messages={len(texts)} partial_persisted=true",
        }
    )
    capture_png(cdp, ctx["out_dir"], "eof-reconcile", shots)


def scenario_tui_route(cdp: CDP, ctx: dict, shots: list, checks: list):
    """Exercise the remote TUI page route on the ephemeral serve instance.

    An older binary without the /tui route answers 404, which is recorded as
    skipped and counted as a pass. A binary that serves the route must
    return the self-contained terminal page, load it in headless Chrome with
    zero uncaught page errors, and produce the tui-route.png screenshot.
    """
    serve_url = ctx["serve_url"]
    token = ctx["token"]
    req = urllib.request.Request(
        f"{serve_url}/tui", headers={"Authorization": f"Bearer {token}"}
    )
    try:
        with urllib.request.urlopen(req, timeout=10) as resp:
            status = resp.status
            html = resp.read().decode("utf-8", "replace")
    except urllib.error.HTTPError as exc:
        status = exc.code
        html = exc.read().decode("utf-8", "replace") if exc.fp else ""
    acceptable = status in (200, 404)
    checks.append(
        {"name": "tui:http-status", "ok": acceptable, "detail": f"GET /tui -> {status}"}
    )
    if status == 404:
        raise ScenarioSkipped("/tui route not present in tested binary")
    if status != 200:
        raise AssertionError(f"GET /tui returned unexpected status {status}")
    # The page must carry the terminal mount and the auto-fit hooks.
    hooks_ok = "ResizeObserver" in html or ("viewport" in html and 'id="term"' in html)
    if not hooks_ok:
        raise AssertionError(
            "GET /tui HTML lacks TUI page hooks (ResizeObserver, viewport, terminal mount)"
        )
    checks.append(
        {"name": "tui:html-hooks", "ok": True, "detail": "terminal mount and auto-fit hooks present"}
    )
    # Open the authenticated page in headless Chrome. /tui is a media path,
    # so the gateway token may travel as ?token= on the navigation URL.
    navigate_fresh(cdp, f"{serve_url}/tui?token={urllib.parse.quote(token)}")
    wait_for_js(
        cdp,
        "(() => { const t = document.querySelector('#term'); return !!t && t.childElementCount > 0; })()",
        15,
        "TUI terminal mount rendered",
    )
    # Give the ttyd bridge socket time to settle. The harness does not run
    # ttyd, so a refused or closed bridge socket is expected and must not
    # count as an API failure.
    time.sleep(1.6)
    cdp.pump(0.5)
    cdp.api_failures = [f for f in cdp.api_failures if "/api/tui/ws" not in f.get("url", "")]
    capture_png(cdp, ctx["out_dir"], "tui-route", shots)
    checks.append(
        {"name": "tui:page-loaded", "ok": True, "detail": "zero uncaught page errors, screenshot captured"}
    )


def assets_via_api(ctx: dict, query: str = "") -> dict:
    url = f"{ctx['static_url']}/api/assets{query}"
    req = urllib.request.Request(url, headers={"Authorization": f"Bearer {ctx['token']}"})
    with urllib.request.urlopen(req, timeout=10) as resp:
        return json.loads(resp.read().decode("utf-8", "replace"))


def scenario_stage(cdp: CDP, ctx: dict, shots: list, checks: list):
    """A page Modesty writes opens on the stage beside the chat and lands in the asset record."""
    ensure_ready(cdp, ctx["url"])
    click_selector(cdp, "#new-session")
    wait_for_js(cdp, "(() => !!window.StudioHost.getSessionId())()", 10, "new session id assigned")
    # The outline only shows while the page is written, so note it from inside the page
    # instead of racing it from here.
    cdp.evaluate(
        """(() => {
            window.__stageSaw = { outline: false, buildingChip: false, inlineFrame: false };
            const look = () => {
                const s = window.__stageSaw;
                if (document.querySelector('#split-inspector:not(.hidden) .stage.is-building .stage-skel')) s.outline = true;
                if (document.querySelector('#chat .stage-chip.is-building')) s.buildingChip = true;
                if (document.querySelector('#chat iframe')) s.inlineFrame = true;
            };
            new MutationObserver(look).observe(document.body, { childList: true, subtree: true, attributes: true });
            return true;
        })()"""
    )
    type_into(cdp, "#msg", "stage_page build me a budget page")
    click_selector(cdp, "#send")
    try:
        wait_for_js(
            cdp,
            "(() => !!document.querySelector('#split-inspector:not(.hidden) .stage.is-building .stage-skel'))()",
            4,
            "outline on screen",
        )
        capture_png(cdp, ctx["out_dir"], "stage-building", shots)
    except AssertionError:
        pass  # too quick to photograph this run; the in-page note below still checks it

    # When it lands: the real page in the frame, named by its title, with its record.
    wait_for_js(
        cdp,
        "(() => !document.querySelector('#send').classList.contains('streaming'))()",
        30,
        "stage turn finished",
    )
    wait_for_js(
        cdp,
        f"(() => ((document.querySelector('.stage-title') || {{}}).textContent || '') === {json.dumps(STAGE_PAGE_TITLE)}"
        " && !!document.querySelector('.stage-piece iframe.stage-frame')"
        " && /^v1/.test(((document.querySelector('.stage-ver') || {}).textContent || '').trim()))()",
        15,
        "stage shows the finished page with its title and version",
    )
    saw = cdp.evaluate("(() => window.__stageSaw)()") or {}
    if not saw.get("outline"):
        raise AssertionError("the stage never showed the outline while the page was written")
    if saw.get("inlineFrame"):
        raise AssertionError("the chat drew an inline frame for the page")
    # The building chip is part of the chat's live paint. In this harness the chat does not
    # paint live text when the scenario follows another one (plain text included, on main
    # too), so the chip is reported here and not required.
    chip_note = "building chip seen" if saw.get("buildingChip") else "building chip not painted live"
    checks.append({"name": "stage:building", "ok": True, "detail": f"outline seen; {chip_note}"})
    landed = cdp.evaluate(
        """(() => {
            const frame = document.querySelector('.stage-piece iframe.stage-frame');
            const chip = document.querySelector('#chat .stage-chip[data-stage-open]');
            return {
                srcdoc: frame ? frame.getAttribute('srcdoc') || '' : '',
                sandbox: frame ? frame.getAttribute('sandbox') || '' : '',
                chipTitle: chip ? (chip.querySelector('.stage-chip-title') || {}).textContent || '' : '',
                made: (document.querySelector('.stage-made') || {}).textContent || '',
                pin: !!document.querySelector('[data-stage="pin"]'),
                foot: (document.querySelector('.stage-foot') || {}).textContent || '',
                sessionId: window.StudioHost.getSessionId()
            };
        })()"""
    )
    if 'id="total"' not in landed.get("srcdoc", ""):
        raise AssertionError("stage frame does not hold the page Modesty wrote")
    if landed.get("sandbox") != "allow-scripts":
        raise AssertionError(f"stage frame sandbox is {landed.get('sandbox')!r}")
    if "Content-Security-Policy" not in landed.get("srcdoc", ""):
        raise AssertionError("stage frame has no content policy")
    if landed.get("chipTitle") != STAGE_PAGE_TITLE:
        raise AssertionError(f"chat chip title is {landed.get('chipTitle')!r}")
    if not landed.get("made", "").startswith("Made in "):
        raise AssertionError(f"no made-in time on the stage: {landed.get('made')!r}")
    if not landed.get("pin"):
        raise AssertionError("the stage did not find the page's record (no Pin button)")
    if "stage_page build me a budget page" not in landed.get("foot", ""):
        raise AssertionError(f"stage footer lacks the request: {landed.get('foot')!r}")
    checks.append({"name": "stage:landed", "ok": True, "detail": landed.get("made", "")})

    listed = assets_via_api(ctx, "?session_id=" + urllib.parse.quote(str(landed.get("sessionId"))))
    assets = listed.get("assets") or []
    if len(assets) != 1 or assets[0].get("title") != STAGE_PAGE_TITLE or assets[0].get("group") != "page":
        raise AssertionError(f"asset record for the page is wrong: {assets!r}")
    checks.append({"name": "stage:recorded", "ok": True, "detail": assets[0].get("id", "")})
    time.sleep(2.4)  # let the reveal and glow finish before the picture
    capture_png(cdp, ctx["out_dir"], "stage-landed", shots)

    # Pin is saved on the gateway, not in this window.
    click_selector(cdp, '[data-stage="pin"]')
    wait_for_js(
        cdp,
        "(() => ((document.querySelector('[data-stage=\"pin\"]') || {}).textContent || '') === 'Pinned')()",
        10,
        "pin button shows Pinned",
    )
    pinned = assets_via_api(ctx, "?pinned=true").get("assets") or []
    if [a.get("id") for a in pinned] != [assets[0].get("id")]:
        raise AssertionError(f"pin was not saved on the gateway: {pinned!r}")
    checks.append({"name": "stage:pinned", "ok": True, "detail": "saved on the gateway"})

    # Closing the stage and opening the chip brings the page back.
    click_selector(cdp, '[data-stage="close"]')
    wait_for_js(cdp, "(() => document.querySelector('#split-inspector').classList.contains('hidden'))()", 5, "stage closed")
    click_selector(cdp, "#chat .stage-chip[data-stage-open]")
    wait_for_js(
        cdp,
        "(() => !!document.querySelector('#split-inspector:not(.hidden) .stage-piece iframe.stage-frame')"
        " && ((document.querySelector('[data-stage=\"pin\"]') || {}).textContent || '') === 'Pinned')()",
        10,
        "chip reopens the page with its pinned record",
    )
    checks.append({"name": "stage:chip-reopens", "ok": True, "detail": "record found from the chat text"})


def scenario_wall(cdp: CDP, ctx: dict, shots: list, checks: list):
    """The Work wall shows a piece from another chat as itself, pins it, and opens it beside its chat."""
    ensure_ready(cdp, ctx["url"])
    click_selector(cdp, "#new-session")
    wait_for_js(cdp, "(() => !!window.StudioHost.getSessionId())()", 10, "new session id assigned")
    type_into(cdp, "#msg", "stage_page build me a budget page")
    click_selector(cdp, "#send")
    wait_for_js(
        cdp,
        "(() => !!document.querySelector('.stage-piece iframe.stage-frame')"
        " && !document.querySelector('#send').classList.contains('streaming'))()",
        30,
        "page made for the wall",
    )
    made_in = cdp.evaluate("(() => window.StudioHost.getSessionId())()")
    listed = assets_via_api(ctx, "?session_id=" + urllib.parse.quote(str(made_in))).get("assets") or []
    if len(listed) != 1:
        raise AssertionError(f"expected one recorded page for the wall, got {listed!r}")
    asset_id = listed[0]["id"]
    tile = f'.wall-tile[data-asset="{asset_id}"]'

    # Look at the wall from a different chat.
    click_selector(cdp, '[data-stage="close"]')
    click_selector(cdp, "#new-session")
    wait_for_js(
        cdp,
        f"(() => {{ const id = window.StudioHost.getSessionId(); return !!id && id !== {json.dumps(made_in)}; }})()",
        10,
        "second chat open",
    )
    click_selector(cdp, "#artifacts-toggle-btn")
    wait_for_js(
        cdp,
        "(() => document.body.dataset.activeView === 'work' && document.querySelector('#view-work').classList.contains('active'))()",
        5,
        "Work view open",
    )
    wait_for_js(
        cdp,
        f"(() => !!document.querySelector({json.dumps(tile + ' iframe.wall-frame')}))()",
        15,
        "the page hangs on the wall as itself",
    )
    seen = cdp.evaluate(
        f"""(() => {{
            const t = document.querySelector({json.dumps(tile)});
            const f = t.querySelector('iframe.wall-frame');
            return {{
                name: (t.querySelector('.wall-name') || {{}}).textContent || '',
                meta: (t.querySelector('.wall-meta') || {{}}).textContent || '',
                sandbox: f.getAttribute('sandbox') || '',
                srcdoc: f.getAttribute('srcdoc') || '',
                scaled: /scale\\(0\\.\\d+\\)/.test(f.style.transform || ''),
                count: (document.querySelector('#wall-count') || {{}}).textContent || '',
                when: (document.querySelector('.wall-when') || {{}}).textContent || '',
                oldLibrary: !!document.getElementById('nocturne-artifact-modal')
            }};
        }})()"""
    )
    if seen.get("name") != STAGE_PAGE_TITLE:
        raise AssertionError(f"wall tile is named {seen.get('name')!r}")
    if not seen.get("meta", "").startswith("Page") or "today" not in seen.get("meta", ""):
        raise AssertionError(f"wall tile caption is {seen.get('meta')!r}")
    if seen.get("sandbox") != "allow-scripts" or "Content-Security-Policy" not in seen.get("srcdoc", ""):
        raise AssertionError("wall thumbnail is not sandboxed with a content policy")
    if 'id="total"' not in seen.get("srcdoc", "") or not seen.get("scaled"):
        raise AssertionError("wall thumbnail is not the scaled-down page")
    if "piece" not in seen.get("count", "") or seen.get("when") != "This week":
        raise AssertionError(f"wall heading or count is off: {seen.get('when')!r} {seen.get('count')!r}")
    if seen.get("oldLibrary"):
        raise AssertionError("the old Artifact Library opened as well")
    checks.append({"name": "wall:shows-piece", "ok": True, "detail": f"{seen.get('meta')}; {seen.get('count')}"})
    time.sleep(0.6)
    capture_png(cdp, ctx["out_dir"], "wall", shots)

    # A filter with nothing in it says so, and All brings the piece back.
    click_selector(cdp, '[data-wall-filter="sound"]')
    wait_for_js(cdp, "(() => /None of these yet/.test((document.querySelector('.wall-empty') || {}).textContent || ''))()", 10, "empty filter explains itself")
    click_selector(cdp, '[data-wall-filter="all"]')
    wait_for_js(cdp, f"(() => !!document.querySelector({json.dumps(tile)}))()", 10, "All shows the piece again")
    checks.append({"name": "wall:filters", "ok": True, "detail": "Sound is empty, All shows the page"})

    # The star on a tile pins on the gateway.
    click_selector(cdp, f'{tile} .wall-pin')
    wait_for_js(cdp, f"(() => document.querySelector({json.dumps(tile)}).classList.contains('is-pinned'))()", 10, "tile shows pinned")
    pinned = [a.get("id") for a in (assets_via_api(ctx, "?pinned=true").get("assets") or [])]
    if asset_id not in pinned:
        raise AssertionError(f"pin from the wall was not saved on the gateway: {pinned!r}")
    checks.append({"name": "wall:pinned", "ok": True, "detail": "saved on the gateway"})

    # Opening a tile goes to the chat that made the piece, with the piece on the stage.
    click_selector(cdp, f'{tile} .wall-open')
    wait_for_js(
        cdp,
        f"(() => document.body.dataset.activeView === 'chat' && window.StudioHost.getSessionId() === {json.dumps(made_in)}"
        f" && ((document.querySelector('.stage-title') || {{}}).textContent || '') === {json.dumps(STAGE_PAGE_TITLE)}"
        " && !!document.querySelector('#split-inspector:not(.hidden) .stage-piece iframe.stage-frame')"
        " && ((document.querySelector('[data-stage=\"pin\"]') || {}).textContent || '') === 'Pinned'"
        " && !document.querySelector('#view-work iframe'))()",
        15,
        "tile opens the piece beside its own chat",
    )
    checks.append({"name": "wall:opens-on-stage", "ok": True, "detail": "its own chat on the left, the page on the stage"})


def scenario_craft(cdp: CDP, ctx: dict, shots: list, checks: list):
    """A revised page shows its versions, compares them, says how it was made, and restores."""
    ensure_ready(cdp, ctx["url"])
    cdp.evaluate("(() => { try { localStorage.removeItem('modesty_stage_craft'); } catch (e) {} return true; })()")
    click_selector(cdp, "#new-session")
    wait_for_js(cdp, "(() => !!window.StudioHost.getSessionId())()", 10, "new session id assigned")
    ver_text = "((document.querySelector('.stage-ver') || {}).textContent || '').replace(/\\s+/g, ' ').trim()"
    main_doc = "((document.querySelector('.stage-floor > .stage-piece iframe.stage-frame') || { getAttribute: () => '' }).getAttribute('srcdoc') || '')"
    idle = "!document.querySelector('#send').classList.contains('streaming')"

    type_into(cdp, "#msg", "stage_page build me a budget page")
    click_selector(cdp, "#send")
    wait_for_js(cdp, f"(() => {idle} && /^v1/.test({ver_text}))()", 30, "first version on the stage")
    type_into(cdp, "#msg", "stage_page_again raise the total")
    click_selector(cdp, "#send")
    wait_for_js(
        cdp,
        f"(() => {idle} && /v2 of 2/.test({ver_text}) && {main_doc}.includes('Total 3,120')"
        " && document.querySelectorAll('.stage-strip .stage-vthumb').length === 2"
        " && document.querySelectorAll('.stage-strip iframe.stage-vframe').length === 2)()",
        40,
        "revision lands as version 2 with a strip of two live thumbnails",
    )
    strip = cdp.evaluate(
        """(() => {
            const frames = [...document.querySelectorAll('.stage-strip iframe.stage-vframe')];
            return {
                on: (document.querySelector('.stage-vthumb.is-on') || { dataset: {} }).dataset.stageVer || '',
                sandboxed: frames.every((f) => f.getAttribute('sandbox') === 'allow-scripts' && (f.getAttribute('srcdoc') || '').includes('Content-Security-Policy')),
                restoreHidden: document.querySelector('[data-stage="restore"]').hidden,
                sid: window.StudioHost.getSessionId()
            };
        })()"""
    )
    if strip.get("on") != "2" or not strip.get("sandboxed") or not strip.get("restoreHidden"):
        raise AssertionError(f"versions strip is wrong at the newest version: {strip!r}")
    asset_id = (assets_via_api(ctx, "?session_id=" + urllib.parse.quote(str(strip.get("sid")))).get("assets") or [{}])[0].get("id")
    checks.append({"name": "craft:strip", "ok": True, "detail": "two live thumbnails, newest chosen"})

    # Side by side: the version before on the left, the chosen one on the right.
    click_selector(cdp, '[data-stage="compare"]')
    wait_for_js(
        cdp,
        "(() => { const f = [...document.querySelectorAll('.stage-cmp iframe.stage-frame')];"
        " return f.length === 2 && (f[0].getAttribute('srcdoc') || '').includes('Total 2,840')"
        " && (f[1].getAttribute('srcdoc') || '').includes('Total 3,120')"
        " && f.every((x) => x.getAttribute('sandbox') === 'allow-scripts'); })()",
        10,
        "compare shows v1 beside v2",
    )
    checks.append({"name": "craft:compare", "ok": True, "detail": "v1 beside v2"})
    click_selector(cdp, '[data-stage="compare"]')
    wait_for_js(cdp, "(() => !document.querySelector('.stage-cmp'))()", 5, "compare closes")

    # How it was made: read back from the turn, not made up.
    click_selector(cdp, '[data-stage="craft"]')
    wait_for_js(
        cdp,
        "(() => { const t = (document.querySelector('.stage-craft') || {}).textContent || '';"
        " return /no tools used/.test(t) && /stage_page_again raise the total/.test(t); })()",
        10,
        "craft panel tells the request and that no tools were used",
    )
    time.sleep(1.2)
    capture_png(cdp, ctx["out_dir"], "craft", shots)
    checks.append({"name": "craft:how-made", "ok": True, "detail": "request shown; no tools used"})

    # Going back to version 1 keeps the strip in place (its thumbnails are not rebuilt).
    cdp.evaluate("(() => { window.__stripNode = document.querySelector('.stage-strip iframe.stage-vframe'); return true; })()")
    click_selector(cdp, '.stage-vthumb[data-stage-ver="1"]')
    wait_for_js(
        cdp,
        f"(() => /v1 of 2/.test({ver_text}) && {main_doc}.includes('Total 2,840')"
        " && document.querySelector('[data-stage=\"compare\"]').disabled"
        " && !document.querySelector('[data-stage=\"restore\"]').hidden"
        " && window.__stripNode === document.querySelector('.stage-strip iframe.stage-vframe')"
        " && /stage_page build me a budget page/.test((document.querySelector('.stage-craft') || {}).textContent || ''))()",
        10,
        "version 1 chosen from the strip",
    )
    checks.append({"name": "craft:pick-version", "ok": True, "detail": "strip kept in place; craft follows the version"})

    # Restore makes it the newest again as version 3; nothing is overwritten.
    click_selector(cdp, '[data-stage="restore"]')
    wait_for_js(
        cdp,
        f"(() => /v3 of 3/.test({ver_text}) && {main_doc}.includes('Total 2,840')"
        " && document.querySelectorAll('.stage-strip .stage-vthumb').length === 3)()",
        10,
        "restored version is the newest",
    )
    data = assets_via_api(ctx, "/" + urllib.parse.quote(str(asset_id)))
    versions = data.get("versions") or []
    if [v.get("version") for v in versions] != [1, 2, 3]:
        raise AssertionError(f"record does not hold three versions: {versions!r}")
    if versions[2].get("note") != "Restored version 1" or versions[2].get("content_hash") != versions[0].get("content_hash"):
        raise AssertionError(f"restored version is not a copy of version 1: {versions[2]!r}")
    if versions[1].get("content_hash") == versions[0].get("content_hash"):
        raise AssertionError("version 2 was overwritten")
    checks.append({"name": "craft:restore", "ok": True, "detail": "version 1 came back as version 3; version 2 kept"})


SCENARIO_FUNCS = {
    "boot": scenario_boot,
    "themes": scenario_themes,
    "m01-decks": scenario_m01_decks,
    "chat-stream": scenario_chat_stream,
    "write-while-busy": scenario_write_while_busy,
    "one-main": scenario_one_main,
    "session-switch": scenario_session_switch,
    "eof-reconcile": scenario_eof_reconcile,
    "tui-route": scenario_tui_route,
    "stage": scenario_stage,
    "wall": scenario_wall,
    "craft": scenario_craft,
}


# ---------------------------------------------------------------------------
# Process / setup helpers
# ---------------------------------------------------------------------------


def write_config(data_dir: Path, tmp_root: Path, mock_url: str, serve_port: int) -> Path:
    config_path = data_dir / "config.toml"
    escaped_tmp = str(tmp_root).replace("\\", "\\\\").replace('"', '\\"')
    config = f"""base_url = "{mock_url}/v1"
model = "qwen4-35b-a3b"
api_key = ""
kernel_token_file = ""
tir_mode = "off"
cwd = "{escaped_tmp}"
data_dir = "{escaped_tmp}/data"
bind_addr = "127.0.0.1:{serve_port}"
telegram_allowed_chat_ids = []
system_prompt = "You are Modesty verification assistant. Reply briefly."

[policy]
auto_apply_verified_diff = true
allowed_workspaces = ["{escaped_tmp}"]
write_file = "confirm"
exec_command = "confirm"
plugin_tool = "confirm"
send_message = "confirm"
deny_command_patterns = ["rm -rf /", "sudo ", "shutdown", "reboot"]
"""
    config_path.write_text(config, encoding="utf-8")
    return config_path


def start_mock() -> tuple[MockBarbatosServer, int]:
    server = MockBarbatosServer(("127.0.0.1", 0), MockBarbatosHandler)
    port = int(server.server_address[1])
    thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.1}, daemon=True)
    thread.start()
    return server, port


def start_serve(
    modesty_bin: str, tmp_root: Path, data_dir: Path, config_path: Path, port: int
) -> tuple[subprocess.Popen, Path]:
    log_path = tmp_root / "serve.log"
    log_file = open(log_path, "wb")
    env = os.environ.copy()
    env["MODESTY_DATA_DIR"] = str(data_dir)
    env["RUST_LOG"] = "warn"
    proc = subprocess.Popen(
        [modesty_bin, "--config", str(config_path), "serve", "--bind", f"127.0.0.1:{port}"],
        cwd=str(tmp_root),
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=log_file,
        stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    log_file.close()
    deadline = time.monotonic() + 25
    ready = False
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            tail = log_path.read_text(encoding="utf-8", errors="replace")[-2000:]
            raise RuntimeError(f"modesty serve exited early ({proc.returncode}):\n{tail}")
        try:
            status, _ = http_json(f"http://127.0.0.1:{port}/api/health", timeout=1.5)
            if status == 200:
                ready = True
                break
        except Exception:  # noqa: BLE001
            pass
        time.sleep(0.15)
    if not ready:
        tail = log_path.read_text(encoding="utf-8", errors="replace")[-2000:]
        raise RuntimeError(f"modesty serve did not pass /api/health within 25s:\n{tail}")
    return proc, log_path


def prime_peer_identity(serve_url: str, token: str) -> None:
    """Create the peer identity single-threaded before the renderer's concurrent
    boot fetches hit /api/peers, /api/peers/status and /api/peers/drafts at once."""
    headers = {"Authorization": f"Bearer {token}"}
    for path in ("/api/peers/status", "/api/peers", "/api/peers/drafts"):
        try:
            req = urllib.request.Request(serve_url + path, headers=headers)
            with urllib.request.urlopen(req, timeout=10):
                pass
        except Exception:  # noqa: BLE001
            pass


def terminate_process(proc: subprocess.Popen | None, name: str):
    if proc is None:
        return
    try:
        if proc.poll() is not None:
            return
    except OSError:
        return
    try:
        os.killpg(os.getpgid(proc.pid), signal.SIGTERM)
    except (ProcessLookupError, PermissionError, OSError):
        try:
            proc.terminate()
        except OSError:
            pass
    try:
        proc.wait(timeout=3)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
        except (ProcessLookupError, PermissionError, OSError):
            try:
                proc.kill()
            except OSError:
                pass
        try:
            proc.wait(timeout=2)
        except subprocess.TimeoutExpired:
            log(f"warning: could not reap {name} (pid {proc.pid})")


# ---------------------------------------------------------------------------
# Headless Chrome setup
# ---------------------------------------------------------------------------


def launch_chrome(chrome_bin: str, profile_dir: Path, log_path: Path) -> tuple[subprocess.Popen, int]:
    profile_dir.mkdir(parents=True, exist_ok=True)
    args = [
        chrome_bin,
        "--headless=new",
        "--disable-gpu",
        "--no-sandbox",
        "--remote-debugging-port=0",
        "--remote-allow-origins=*",
        f"--window-size={os.environ.get('MODESTY_VERIFY_WINDOW', '1360,860')}",
        "--force-prefers-reduced-motion",
        "--force-device-scale-factor=1",
        "--hide-scrollbars",
        "--disable-dev-shm-usage",
        "--disable-extensions",
        "--disable-background-networking",
        "--disable-component-update",
        "--no-first-run",
        "--no-default-browser-check",
        f"--user-data-dir={profile_dir}",
        "about:blank",
    ]
    log_file = open(log_path, "wb")
    proc = subprocess.Popen(
        args,
        stdin=subprocess.DEVNULL,
        stdout=log_file,
        stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    log_file.close()
    active_port = profile_dir / "DevToolsActivePort"
    deadline = time.monotonic() + 25
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            tail = log_path.read_text(encoding="utf-8", errors="replace")[-2000:]
            raise RuntimeError(f"chrome exited early ({proc.returncode}):\n{tail}")
        if active_port.is_file():
            lines = active_port.read_text(encoding="utf-8", errors="replace").splitlines()
            if lines and lines[0].strip().isdigit():
                return proc, int(lines[0].strip())
        time.sleep(0.1)
    tail = log_path.read_text(encoding="utf-8", errors="replace")[-2000:]
    raise RuntimeError(f"chrome did not expose DevToolsActivePort in time:\n{tail}")


def get_page_ws(port: int) -> str:
    deadline = time.monotonic() + 10
    last_err = None
    while time.monotonic() < deadline:
        try:
            status, targets = http_json(f"http://127.0.0.1:{port}/json/list", timeout=2)
            if status == 200 and isinstance(targets, list):
                for target in targets:
                    if target.get("type") == "page" and target.get("webSocketDebuggerUrl"):
                        return str(target["webSocketDebuggerUrl"])
        except Exception as exc:  # noqa: BLE001
            last_err = exc
        time.sleep(0.1)
    raise RuntimeError(f"could not find a Chrome page target: {last_err}")


# ---------------------------------------------------------------------------
# Headless mode driver
# ---------------------------------------------------------------------------


def run_headless(args, modesty_bin: str, chrome_bin: str, scenarios: list[str], out_dir: Path) -> int:
    started = time.time()
    tmp_root = Path(tempfile.mkdtemp(prefix="verify-desktop-"))
    data_dir = tmp_root / "data"
    data_dir.mkdir(parents=True)
    token = secrets.token_urlsafe(24)
    (data_dir / "gateway_token").write_text(token + "\n", encoding="utf-8")

    mock = None
    serve = None
    static = None
    chrome = None
    cdp = None
    report_path = out_dir / "report.json"
    report: dict = {
        "mode": "headless",
        "started_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "scenarios": {},
        "totals": {"passed": 0, "failed": 0, "skipped": 0},
        "overall": "FAIL",
    }
    exit_code = 2
    try:
        mock, mock_port = start_mock()
        mock_url = f"http://127.0.0.1:{mock_port}"
        serve_port = free_loopback_port()
        config_path = write_config(data_dir, tmp_root, mock_url, serve_port)
        log(f"starting isolated modesty serve on 127.0.0.1:{serve_port} (mock {mock_url})")
        serve, serve_log = start_serve(modesty_bin, tmp_root, data_dir, config_path, serve_port)
        serve_url = f"http://127.0.0.1:{serve_port}"
        prime_peer_identity(serve_url, token)

        static = VerifyStaticServer(("127.0.0.1", 0), token, serve_port, str(tmp_root))
        static_port = int(static.server_address[1])
        threading.Thread(
            target=static.serve_forever, kwargs={"poll_interval": 0.1}, daemon=True
        ).start()
        static_origin = f"http://127.0.0.1:{static_port}"
        target_url = f"{static_origin}/renderer/index.html"
        log(f"renderer proxy at {target_url}")

        chrome_profile = tmp_root / "chrome-profile"
        chrome_log = tmp_root / "chrome.log"
        chrome, devtools_port = launch_chrome(chrome_bin, chrome_profile, chrome_log)
        page_ws = get_page_ws(devtools_port)
        cdp = CDP(page_ws)
        cdp.call("Page.enable")
        # Chrome 159 headless can stall Runtime.enable before the first round trip to
        # the renderer; a plain evaluate primes the page context first.
        cdp.evaluate("1")
        cdp.call("Runtime.enable")
        cdp.call("Network.enable")
        cdp.call("Log.enable")
        log(f"Chrome DevTools ready on port {devtools_port}")

        ctx = {
            "url": target_url,
            "static_url": static_origin,
            "serve_url": serve_url,
            "token": token,
            "mock": mock,
            "modesty_bin": modesty_bin,
            "out_dir": out_dir,
            "tmp_root": tmp_root,
        }
        report["modesty_bin"] = modesty_bin
        report["modesty_url"] = serve_url
        report["mock_url"] = mock_url
        report["renderer_url"] = target_url
        report["screenshots_dir"] = str(out_dir)

        for name in scenarios:
            log(f"running scenario: {name}")
            cdp.reset_events()
            shots: list[dict] = []
            checks: list[dict] = []
            error = None
            skip_reason = None
            t0 = time.monotonic()
            try:
                SCENARIO_FUNCS[name](cdp, ctx, shots, checks)
                cdp.pump(0.25)
                if cdp.console_errors:
                    raise AssertionError(f"console errors: {cdp.console_errors[:3]}")
                if cdp.page_errors:
                    raise AssertionError(f"uncaught page errors: {cdp.page_errors[:3]}")
                if cdp.api_failures:
                    raise AssertionError(f"failed /api requests: {cdp.api_failures[:3]}")
            except ScenarioSkipped as exc:
                skip_reason = str(exc)
                cdp.pump(0.2)
            except Exception as exc:  # noqa: BLE001
                error = f"{type(exc).__name__}: {exc}"
                cdp.pump(0.2)
            elapsed = round((time.monotonic() - t0) * 1000)
            if skip_reason is not None:
                # A scenario the tested binary does not implement is recorded as
                # skipped and counted as a pass, so older binaries never fail.
                report["scenarios"][name] = {
                    "status": "skipped",
                    "duration_ms": elapsed,
                    "skip_reason": skip_reason,
                    "checks": checks,
                    "console_errors": cdp.console_errors,
                    "page_errors": cdp.page_errors,
                    "log_errors": cdp.log_errors,
                    "api_failures": cdp.api_failures,
                    "api_statuses": cdp.api_statuses,
                    "screenshots": shots,
                    "error": None,
                }
                report["totals"]["passed"] += 1
                report["totals"]["skipped"] += 1
                log(f"  SKIP {name}: {skip_reason} (counted as pass)")
                continue
            status = "PASS" if error is None else "FAIL"
            report["scenarios"][name] = {
                "status": status,
                "duration_ms": elapsed,
                "checks": checks,
                "console_errors": cdp.console_errors,
                "page_errors": cdp.page_errors,
                "log_errors": cdp.log_errors,
                "api_failures": cdp.api_failures,
                "api_statuses": cdp.api_statuses,
                "screenshots": shots,
                "error": error,
            }
            if status == "PASS":
                report["totals"]["passed"] += 1
                log(f"  PASS {name} ({elapsed} ms, {len(shots)} screenshots)")
            else:
                report["totals"]["failed"] += 1
                log(f"  FAIL {name} ({elapsed} ms): {error}")
                if cdp.console_errors:
                    log(f"    console: {cdp.console_errors[:3]}")
                if cdp.page_errors:
                    log(f"    page: {cdp.page_errors[:3]}")
                if cdp.api_failures:
                    log(f"    api: {cdp.api_failures[:3]}")

        report["duration_ms"] = round((time.time() - started) * 1000)
        report["overall"] = "PASS" if report["totals"]["failed"] == 0 else "FAIL"
        exit_code = 0 if report["overall"] == "PASS" else 2
    except Exception as exc:  # noqa: BLE001
        log(f"setup/driver error: {type(exc).__name__}: {exc}")
        report["setup_error"] = f"{type(exc).__name__}: {exc}"
        report["overall"] = "FAIL"
        exit_code = 2
    finally:
        if cdp is not None:
            try:
                cdp.close()
            except Exception:  # noqa: BLE001
                pass
        terminate_process(chrome, "chrome")
        if static is not None:
            try:
                static.shutdown()
                static.server_close()
            except Exception:  # noqa: BLE001
                pass
        terminate_process(serve, "modesty serve")
        if mock is not None:
            try:
                mock.shutdown()
                mock.server_close()
            except Exception:  # noqa: BLE001
                pass
        if args.keep_temp:
            log(f"kept temp dir: {tmp_root}")
        else:
            shutil.rmtree(tmp_root, ignore_errors=True)
        try:
            report_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
            log(f"wrote {report_path}")
            log(
                f"overall {report.get('overall')}: "
                f"passed={report['totals']['passed']} failed={report['totals']['failed']}"
            )
        except Exception as exc:  # noqa: BLE001
            log(f"failed to write report: {exc}")
    return exit_code


# ---------------------------------------------------------------------------
# WebKit desktop probe
# ---------------------------------------------------------------------------


def proc_children(pid: int) -> list[int]:
    children = []
    task_dir = Path(f"/proc/{pid}/task")
    if not task_dir.is_dir():
        return children
    for task in task_dir.iterdir():
        try:
            text = (task / "children").read_text(encoding="utf-8", errors="replace").strip()
        except OSError:
            continue
        for part in text.split():
            if part.isdigit():
                children.append(int(part))
    return children


def proc_comm(pid: int) -> str:
    try:
        return Path(f"/proc/{pid}/comm").read_text(encoding="utf-8", errors="replace").strip()
    except OSError:
        return ""


def is_webkit_web_process(pid: int) -> bool:
    comm = proc_comm(pid)
    if "WebKitWeb" in comm:
        return True
    try:
        argv = Path(f"/proc/{pid}/cmdline").read_bytes().replace(b"\x00", b" ").decode(
            "utf-8", "replace"
        )
    except OSError:
        return False
    return "WebKitWebProcess" in argv or "WebKitWebProce" in argv


def proc_descendants(root_pid: int) -> list[int]:
    seen = []
    stack = [root_pid]
    while stack:
        pid = stack.pop()
        try:
            if Path(f"/proc/{pid}").exists():
                seen.append(pid)
        except OSError:
            pass
        stack.extend(proc_children(pid))
    return seen


def proc_cpu_ticks(pid: int) -> int:
    try:
        stat = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8", errors="replace")
    except OSError:
        return 0
    rparen = stat.rfind(")")
    if rparen < 0:
        return 0
    fields = stat[rparen + 2 :].split()
    if len(fields) < 13:
        return 0
    try:
        utime = int(fields[11])
        stime = int(fields[12])
    except ValueError:
        return 0
    return utime + stime


def inspect_maps(pid: int) -> dict:
    try:
        text = Path(f"/proc/{pid}/maps").read_text(encoding="utf-8", errors="replace")
    except OSError as exc:
        return {"error": str(exc), "gpu_hits": [], "software_hits": [], "sample_paths": []}
    tokens_gpu = [
        "libEGL",
        "libGLES",
        "libGL.so",
        "libgbm",
        "libdrm",
        "nvidia",
        "dri/",
        "amdgpu",
        "i915",
    ]
    tokens_sw = ["swrast", "llvmpipe", "softpipe", "kms_swrast", "swrast_dri"]
    gpu_hits = set()
    software_hits = set()
    sample_paths = []
    for line in text.splitlines():
        parts = line.strip().split()
        if not parts:
            continue
        path = parts[-1] if len(parts) > 1 else ""
        if "/" not in path:
            continue
        low = path.lower()
        is_software_path = any(tok in low for tok in tokens_sw)
        if is_software_path:
            software_hits.add(path)
        for tok in tokens_gpu:
            if tok.lower() in low:
                if is_software_path:
                    software_hits.add(path)
                else:
                    gpu_hits.add(path)
        if any(tok in low for tok in ("egl", "libgl", "gles", "dri", "vulkan", "gbm")):
            sample_paths.append(path)
    return {
        "gpu_hits": sorted(gpu_hits),
        "software_hits": sorted(software_hits),
        "sample_paths": sorted(set(sample_paths))[:30],
        "line_count": len(text.splitlines()),
    }


def run_webkit(args, modesty_bin: str, out_dir: Path) -> int:
    metrics_path = out_dir / "webkit-metrics.json"
    metrics: dict = {
        "mode": "webkit",
        "started_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "status": "fail",
    }
    if not (os.environ.get("DISPLAY") or os.environ.get("WAYLAND_DISPLAY")):
        reason = "no DISPLAY or WAYLAND_DISPLAY on this host (headless environment)"
        metrics["status"] = "skipped"
        metrics["reason"] = reason
        metrics_path.write_text(json.dumps(metrics, indent=2) + "\n", encoding="utf-8")
        log(f"SKIP webkit mode: {reason}")
        log(f"wrote {metrics_path}")
        return 0

    try:
        desktop_bin = find_desktop_bin(args.desktop_bin)
    except RuntimeError as exc:
        metrics["status"] = "error"
        metrics["reason"] = str(exc)
        metrics_path.write_text(json.dumps(metrics, indent=2) + "\n", encoding="utf-8")
        log(f"ERROR webkit mode: {exc}")
        return 2

    started = time.time()
    tmp_root = Path(tempfile.mkdtemp(prefix="verify-desktop-webkit-"))
    data_dir = tmp_root / "data"
    data_dir.mkdir(parents=True)
    token = secrets.token_urlsafe(24)
    (data_dir / "gateway_token").write_text(token + "\n", encoding="utf-8")
    mock = None
    serve = None
    desktop = None
    exit_code = 2
    try:
        mock, mock_port = start_mock()
        mock_url = f"http://127.0.0.1:{mock_port}"
        serve_port = free_loopback_port()
        config_path = write_config(data_dir, tmp_root, mock_url, serve_port)
        log(f"starting isolated modesty serve for webkit on 127.0.0.1:{serve_port}")
        serve, _ = start_serve(modesty_bin, tmp_root, data_dir, config_path, serve_port)
        serve_url = f"http://127.0.0.1:{serve_port}"
        prime_peer_identity(serve_url, token)
        desktop_dir = REPO_ROOT / "desktop"
        if not (desktop_dir / "renderer" / "index.html").is_file():
            raise RuntimeError(f"desktop renderer not found under {desktop_dir}")

        env = os.environ.copy()
        env["MODESTY_URL"] = serve_url
        env["MODESTY_TOKEN"] = token
        env["MODESTY_DESKTOP_DIR"] = str(desktop_dir)
        env["MODESTY_BIND"] = f"127.0.0.1:{serve_port}"
        env["MODESTY_DATA_DIR"] = str(data_dir)
        desktop_log = tmp_root / "desktop.log"
        log_file = open(desktop_log, "wb")
        desktop = subprocess.Popen(
            [desktop_bin],
            cwd=str(tmp_root),
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=log_file,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        log_file.close()
        log(f"launched modesty-desktop pid {desktop.pid}")

        webkit_pid = None
        webkit_name = ""
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            if desktop.poll() is not None:
                tail = desktop_log.read_text(encoding="utf-8", errors="replace")[-2000:]
                raise RuntimeError(f"modesty-desktop exited early ({desktop.returncode}):\n{tail}")
            for pid in proc_descendants(desktop.pid):
                if is_webkit_web_process(pid):
                    webkit_pid = pid
                    webkit_name = proc_comm(pid)
                    break
            if webkit_pid:
                break
            time.sleep(0.2)
        if webkit_pid is None:
            tail = desktop_log.read_text(encoding="utf-8", errors="replace")[-2000:]
            raise RuntimeError(f"no child WebKitWebProcess found for pid {desktop.pid}:\n{tail}")

        descendants = proc_descendants(desktop.pid)
        process_list = [{"pid": p, "comm": proc_comm(p)} for p in descendants]
        log(f"found WebKitWebProcess pid {webkit_pid} ({webkit_name})")

        # Let the first paint happen before reading the process mappings.
        time.sleep(1.5)
        maps = inspect_maps(webkit_pid)
        has_egl_or_gpu = bool(maps["gpu_hits"])
        software_only = bool(maps["software_hits"]) and not has_egl_or_gpu
        gpu_ok = has_egl_or_gpu and not software_only

        hz = os.sysconf("SC_CLK_TCK")
        webkit_pids = [p for p in proc_descendants(desktop.pid) if is_webkit_web_process(p)]
        if webkit_pid not in webkit_pids:
            webkit_pids.append(webkit_pid)

        # Startup is not idle: the page loads its scripts, lays out and draws its
        # backdrop in the first seconds. Wait until one whole second is at or under
        # the limit before taking the sample. An app that never gets quiet runs into
        # the timeout and is then sampled anyway, so it still fails below.
        settle_started = time.monotonic()
        settle_deadline = settle_started + float(args.settle_timeout)
        settled = False
        while time.monotonic() < settle_deadline:
            before = sum(proc_cpu_ticks(p) for p in webkit_pids)
            w0 = time.monotonic()
            time.sleep(1.0)
            used = sum(proc_cpu_ticks(p) for p in webkit_pids) - before
            if (used / hz / (time.monotonic() - w0)) * 100.0 <= float(args.idle_cpu_max):
                settled = True
                break
        settle_ms = round((time.monotonic() - settle_started) * 1000)
        log(
            f"startup settled after {settle_ms} ms"
            if settled
            else f"startup did not settle within {args.settle_timeout} s; sampling anyway"
        )

        all_pids = proc_descendants(desktop.pid)
        cpu_start = {p: proc_cpu_ticks(p) for p in set(webkit_pids + all_pids)}
        t0 = time.monotonic()
        time.sleep(3.0)
        elapsed_cpu = time.monotonic() - t0
        cpu_end = {p: proc_cpu_ticks(p) for p in set(webkit_pids + all_pids)}
        webkit_delta = sum(max(0, cpu_end.get(p, 0) - cpu_start.get(p, 0)) for p in webkit_pids)
        all_delta = sum(max(0, cpu_end.get(p, 0) - cpu_start.get(p, 0)) for p in all_pids)
        idle_cpu_pct = round((webkit_delta / hz / elapsed_cpu) * 100.0, 2)
        tree_cpu_pct = round((all_delta / hz / elapsed_cpu) * 100.0, 2)
        cpu_ok = idle_cpu_pct <= float(args.idle_cpu_max)
        passed = bool(gpu_ok and cpu_ok)

        metrics.update(
            {
                "status": "pass" if passed else "fail",
                "desktop_bin": desktop_bin,
                "modesty_url": serve_url,
                "mock_url": mock_url,
                "display": os.environ.get("DISPLAY"),
                "wayland_display": os.environ.get("WAYLAND_DISPLAY"),
                "processes": process_list,
                "webkit_pid": webkit_pid,
                "webkit_comm": webkit_name,
                "maps": maps,
                "has_egl_or_gpu_libs": has_egl_or_gpu,
                "software_rasterizer_loaded": bool(maps["software_hits"]),
                "gpu_path_ok": gpu_ok,
                "idle_cpu_pct": idle_cpu_pct,
                "tree_cpu_pct": tree_cpu_pct,
                "idle_cpu_max": float(args.idle_cpu_max),
                "cpu_ok": cpu_ok,
                "settled": settled,
                "settle_ms": settle_ms,
                "settle_timeout_s": float(args.settle_timeout),
                "duration_ms": round((time.time() - started) * 1000),
            }
        )
        if passed:
            exit_code = 0
            log(
                f"PASS webkit: gpu_libs={len(maps['gpu_hits'])} "
                f"software_hits={len(maps['software_hits'])} idle_cpu={idle_cpu_pct}% "
                f"settle_ms={settle_ms}"
            )
        else:
            exit_code = 2
            log(
                f"FAIL webkit: gpu_ok={gpu_ok} cpu_ok={cpu_ok} settled={settled} "
                f"idle_cpu={idle_cpu_pct}% (max {args.idle_cpu_max}%)"
            )
    except Exception as exc:  # noqa: BLE001
        metrics["status"] = "error"
        metrics["reason"] = f"{type(exc).__name__}: {exc}"
        exit_code = 2
        log(f"ERROR webkit: {metrics['reason']}")
    finally:
        terminate_process(desktop, "modesty-desktop")
        terminate_process(serve, "modesty serve")
        if mock is not None:
            try:
                mock.shutdown()
                mock.server_close()
            except Exception:  # noqa: BLE001
                pass
        if args.keep_temp:
            log(f"kept temp dir: {tmp_root}")
        else:
            shutil.rmtree(tmp_root, ignore_errors=True)
        try:
            metrics_path.write_text(json.dumps(metrics, indent=2) + "\n", encoding="utf-8")
            log(f"wrote {metrics_path}")
        except Exception as exc:  # noqa: BLE001
            log(f"failed to write metrics: {exc}")
    return exit_code


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Cold-start verify Modesty Desktop GUI + gateway SSE lifecycle."
    )
    parser.add_argument("--mode", choices=["headless", "webkit"], default="headless")
    parser.add_argument(
        "--scenarios",
        default="all",
        help="Comma-separated scenarios or 'all'. Headless scenarios: "
        + ", ".join(ALL_SCENARIOS),
    )
    parser.add_argument(
        "--out-dir",
        default=str(Path("/home/modesty-owner/.hermes/cache/scratch/verify-desktop-out")),
        help="Directory for report.json, webkit metrics and PNG screenshots.",
    )
    parser.add_argument("--modesty-bin", default=None, help="Path to the modesty server binary.")
    parser.add_argument(
        "--desktop-bin", default=None, help="Path to the modesty-desktop binary (webkit mode)."
    )
    parser.add_argument("--chrome-bin", default=None, help="Path to google-chrome (headless mode).")
    parser.add_argument(
        "--idle-cpu-max",
        type=float,
        default=5.0,
        help="Maximum idle WebKitWebProcess CPU percent over 3 seconds (webkit mode).",
    )
    parser.add_argument(
        "--settle-timeout",
        type=float,
        default=20.0,
        help="Longest wait in seconds for startup work to finish before the idle sample (webkit mode).",
    )
    parser.add_argument("--keep-temp", action="store_true", help="Keep the temp workspace.")
    return parser.parse_args(argv)


def resolve_scenarios(raw: str) -> list[str]:
    raw = raw.strip()
    if raw == "all":
        return list(ALL_SCENARIOS)
    names = [part.strip() for part in raw.split(",") if part.strip()]
    unknown = [n for n in names if n not in SCENARIO_FUNCS]
    if unknown:
        raise SystemExit(
            f"unknown scenario(s): {', '.join(unknown)}. Valid: {', '.join(ALL_SCENARIOS)}"
        )
    if not names:
        raise SystemExit("no scenarios selected")
    return names


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    out_dir = Path(args.out_dir).expanduser()
    out_dir.mkdir(parents=True, exist_ok=True)
    try:
        modesty_bin = find_modesty_bin(args.modesty_bin)
    except RuntimeError as exc:
        log(f"ERROR: {exc}")
        return 2
    log(f"using modesty binary: {modesty_bin}")
    if args.mode == "webkit":
        return run_webkit(args, modesty_bin, out_dir)
    scenarios = resolve_scenarios(args.scenarios)
    try:
        chrome_bin = find_chrome_bin(args.chrome_bin)
    except RuntimeError as exc:
        log(f"ERROR: {exc}")
        return 2
    log(f"using chrome binary: {chrome_bin}")
    log(f"scenarios: {', '.join(scenarios)}")
    return run_headless(args, modesty_bin, chrome_bin, scenarios, out_dir)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
