#!/usr/bin/env python3
"""Wave 3 hardening tests: Ghosthand auth/CORS//launch + client wiring + browser_upload policy."""
from __future__ import annotations

import contextlib
import json
import os
import stat
import sys
import tempfile
import threading
import types
import unittest
from pathlib import Path
from urllib.request import Request, urlopen
from urllib.error import HTTPError

ROOT = Path(__file__).resolve().parent.parent
SCRIPTS = ROOT / "scripts"
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))

# Stub optional heavyweight deps needed only at import time.
if "torch" not in sys.modules:
    torch = types.ModuleType("torch")
    nn = types.ModuleType("torch.nn")
    F = types.ModuleType("torch.nn.functional")
    nn.functional = F
    torch.nn = nn
    sys.modules["torch"] = torch
    sys.modules["torch.nn"] = nn
    sys.modules["torch.nn.functional"] = F
if "html2text" not in sys.modules:
    h = types.ModuleType("html2text")
    h.html2text = lambda s, *a, **k: s
    sys.modules["html2text"] = h

import browser_mcp
import ghosthand_daemon as gd
import ghosthand_sight as gs
import ghosthand_stream as gst


class _FakeRuntime:
    def __init__(self):
        self.launched = []
        self.ghost_display = ":99"
        self.width = 1920
        self.height = 1080
        self.last_capture_ms = 0.1
        self.ghost_shm = object()
        self.vision = types.SimpleNamespace(loaded=False)
        self.atspi = types.SimpleNamespace(available=False)

    def list_windows(self, workspace):
        return []

    def action_scope(self, caller_gone=None, *, must_name_window=False):
        return contextlib.nullcontext()

    def update_pointer(self, body):
        return {"ok": True, "pointer": {"snapped": None}}

    def launch_app(self, command, args=None, workspace="ghost"):
        self.launched.append((command, args, workspace))
        return {"ok": True, "pid": 123, "cmd": [command], "workspace": workspace}

    def mcp_call_tool(self, name, args):
        if name == "cua_observe":
            return {"content": [{"type": "text", "text": json.dumps({"ok": True, "tool": name})}]}
        return {"content": [{"type": "text", "text": json.dumps({"ok": True, "tool": name, "args": args})}]}


def _request(url, *, method="GET", headers=None, data=None):
    body = json.dumps(data).encode() if data is not None else None
    req = Request(url, data=body, method=method, headers=headers or {})
    if body is not None:
        req.add_header("Content-Type", "application/json")
    try:
        with urlopen(req, timeout=5) as resp:
            raw = resp.read()
            return resp.status, dict(resp.headers), raw
    except HTTPError as exc:
        try:
            return exc.code, dict(exc.headers), exc.read()
        finally:
            exc.close()


class GhosthandAuthCorsLaunchTests(unittest.TestCase):
    def setUp(self):
        self.rt = _FakeRuntime()
        self.token = "test-secret-token-abc"
        self.server = gd._ThreadingHTTPServer(
            ("127.0.0.1", 0),
            gd.make_handler(self.rt, auth_token=self.token, require_auth=True, allow_launch=False),
        )
        self.port = self.server.server_address[1]
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        self.base = f"http://127.0.0.1:{self.port}"

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=2.0)

    def test_auth_required_on_get_and_post(self):
        code, headers, body = _request(self.base + "/health")
        self.assertEqual(code, 401)
        self.assertIn("Bearer", headers.get("WWW-Authenticate", ""))
        self.assertNotIn("Access-Control-Allow-Origin", headers)
        code, _, _ = _request(
            self.base + "/mcp",
            method="POST",
            data={"jsonrpc": "2.0", "id": 1, "method": "initialize"},
        )
        self.assertEqual(code, 401)
        code, _, _ = _request(
            self.base + "/mcp",
            method="POST",
            headers={"Authorization": "Bearer wrong"},
            data={"jsonrpc": "2.0", "id": 1, "method": "initialize"},
        )
        self.assertEqual(code, 401)
        code, _, raw = _request(
            self.base + "/mcp",
            method="POST",
            headers={"Authorization": f"Bearer {self.token}"},
            data={"jsonrpc": "2.0", "id": 1, "method": "initialize"},
        )
        self.assertEqual(code, 200)
        self.assertIn("cua-ghosthand", raw.decode())
        # GET /frame.jpg also auth-gated before touching capture.
        code, _, _ = _request(self.base + "/frame.jpg")
        self.assertEqual(code, 401)

    def test_cors_only_echoes_loopback_origins(self):
        # /mcp without auth still returns 401; check headers on allowed origin.
        for origin in (
            "http://127.0.0.1:5173",
            "http://localhost:3000",
            "modesty://localhost",
        ):
            code, headers, _ = _request(
                self.base + "/health",
                headers={"Authorization": f"Bearer {self.token}", "Origin": origin},
            )
            self.assertEqual(code, 200, origin)
            self.assertEqual(headers.get("Access-Control-Allow-Origin"), origin)
            self.assertEqual(headers.get("Vary"), "Origin")

        for origin in ("https://evil.example", "http://localhost.evil.com", "http://127.0.0.1.evil.com"):
            code, headers, _ = _request(
                self.base + "/health",
                headers={"Authorization": f"Bearer {self.token}", "Origin": origin},
            )
            self.assertEqual(code, 200, origin)
            self.assertNotIn("Access-Control-Allow-Origin", headers)
            self.assertIsNone(gd.allowed_cors_origin(origin))

        # Preflight for loopback allowed; evil gets no ACAO.
        code, headers, _ = _request(
            self.base + "/mcp",
            method="OPTIONS",
            headers={"Origin": "http://127.0.0.1:4444"},
        )
        self.assertEqual(code, 204)
        self.assertEqual(headers.get("Access-Control-Allow-Origin"), "http://127.0.0.1:4444")
        code, headers, _ = _request(
            self.base + "/mcp",
            method="OPTIONS",
            headers={"Origin": "https://evil.example"},
        )
        self.assertEqual(code, 204)
        self.assertNotIn("Access-Control-Allow-Origin", headers)

    def test_launch_denied_by_default_with_auth(self):
        code, _, raw = _request(
            self.base + "/launch",
            method="POST",
            headers={"Authorization": f"Bearer {self.token}"},
            data={"command": "xterm"},
        )
        self.assertEqual(code, 403)
        self.assertIn(b"GHOSTHAND_ALLOW_LAUNCH", raw)
        self.assertEqual(self.rt.launched, [])

    def test_launch_with_env_allowlist_and_auth(self):
        with tempfile.TemporaryDirectory() as td:
            fake_xterm = Path(td) / "xterm"
            fake_xterm.write_text("#!/bin/sh\nexit 0\n")
            fake_xterm.chmod(0o755)
            server = gd._ThreadingHTTPServer(
                ("127.0.0.1", 0),
                gd.make_handler(self.rt, auth_token=self.token, require_auth=True, allow_launch=True),
            )
            port = server.server_address[1]
            t = threading.Thread(target=server.serve_forever, daemon=True)
            t.start()
            base = f"http://127.0.0.1:{port}"
            try:
                # Without bearer auth -> 401 even when allow_launch is on.
                code, _, _ = _request(base + "/launch", method="POST", data={"command": str(fake_xterm)})
                self.assertEqual(code, 401)
                # Non-allowlisted executable -> 403.
                code, _, _ = _request(
                    base + "/launch",
                    method="POST",
                    headers={"Authorization": f"Bearer {self.token}"},
                    data={"command": "/bin/sh"},
                )
                self.assertEqual(code, 403)
                # Shell/command-execution attempts via args -> 403.
                for args in (["-e", "sh"], ["--", "rm", "-rf", "/"], ["--execute=sh"]):
                    code, _, _ = _request(
                        base + "/launch",
                        method="POST",
                        headers={"Authorization": f"Bearer {self.token}"},
                        data={"command": str(fake_xterm), "args": args},
                    )
                    self.assertEqual(code, 403, args)
                # Command string with extra args/spaces -> 403.
                code, _, _ = _request(
                    base + "/launch",
                    method="POST",
                    headers={"Authorization": f"Bearer {self.token}"},
                    data={"command": "xterm -e sh"},
                )
                self.assertEqual(code, 403)
                # Allowlisted absolute executable with auth -> 200.
                code, _, raw = _request(
                    base + "/launch",
                    method="POST",
                    headers={"Authorization": f"Bearer {self.token}"},
                    data={"command": str(fake_xterm), "args": ["-title", "ghost"]},
                )
                self.assertEqual(code, 200, raw)
                self.assertEqual(len(self.rt.launched), 1)
            finally:
                server.shutdown()
                server.server_close()
                t.join(timeout=2.0)

    def test_token_file_creation_0600_and_env_override(self):
        with tempfile.TemporaryDirectory() as td:
            path = Path(td) / ".modesty" / "ghosthand_token"
            tok = gd.load_or_create_auth_token(env={}, token_path=path)
            self.assertTrue(tok)
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
            self.assertEqual(path.read_text().strip(), tok)
            self.assertEqual(gd.load_ghosthand_auth_token(env={}, token_path=path), tok)
            self.assertEqual(gd.load_ghosthand_auth_token(env={"GHOSTHAND_AUTH_TOKEN": "from-env"}, token_path=path), "from-env")

    def test_default_host_is_loopback(self):
        self.assertEqual(gd.DEFAULT_HOST, "127.0.0.1")


class ClientWiringTests(unittest.TestCase):
    def test_stream_and_sight_load_headers_from_env_and_file(self):
        with tempfile.TemporaryDirectory() as td:
            path = Path(td) / "tok"
            path.write_text("file-token\n")
            self.assertEqual(
                gst.ghosthand_auth_headers(env={}, token_path=path),
                {"Authorization": "Bearer file-token"},
            )
            self.assertEqual(
                gs.ghosthand_auth_headers(env={}, token_path=path),
                {"Authorization": "Bearer file-token"},
            )
            self.assertEqual(
                gst.ghosthand_auth_headers(env={"GHOSTHAND_AUTH_TOKEN": "env-token"}, token_path=path),
                {"Authorization": "Bearer env-token"},
            )
            self.assertEqual(gs.ghosthand_auth_headers(env={"GHOSTHAND_AUTH_TOKEN": "env-token"}), {"Authorization": "Bearer env-token"})
            self.assertEqual(gst.ghosthand_auth_headers(env={}, token_path=Path(td) / "missing"), {})
            self.assertEqual(gs.ghosthand_auth_headers(env={}, token_path=Path(td) / "missing"), {})

    def test_pusher_sends_bearer_header_to_daemon(self):
        rt = _FakeRuntime()
        token = "pusher-token"
        srv = gd._ThreadingHTTPServer(
            ("127.0.0.1", 0),
            gd.make_handler(rt, auth_token=token, require_auth=True, allow_launch=False),
        )
        port = srv.server_address[1]
        t = threading.Thread(target=srv.serve_forever, daemon=True)
        t.start()
        pusher = gs.AuthenticatedPointerPusher(f"http://127.0.0.1:{port}", auth_token=token)
        bad = gs.AuthenticatedPointerPusher(f"http://127.0.0.1:{port}", auth_token="wrong")
        try:
            self.assertTrue(pusher.push({"nx": 0.5, "ny": 0.5}))
            self.assertFalse(bad.push({"nx": 0.5, "ny": 0.5}))
        finally:
            pusher.close()
            bad.close()
            srv.shutdown()
            srv.server_close()
            t.join(timeout=2.0)

    def test_stream_execute_action_sends_bearer(self):
        rt = _FakeRuntime()
        token = "stream-token"
        srv = gd._ThreadingHTTPServer(
            ("127.0.0.1", 0),
            gd.make_handler(rt, auth_token=token, require_auth=True, allow_launch=False),
        )
        port = srv.server_address[1]
        t = threading.Thread(target=srv.serve_forever, daemon=True)
        t.start()
        old = os.environ.get("GHOSTHAND_AUTH_TOKEN")
        os.environ["GHOSTHAND_AUTH_TOKEN"] = token
        try:
            res = gst.execute_action(f"http://127.0.0.1:{port}", {"action": "sleep", "ms": 1})
            self.assertEqual(res["status"], 200)
            os.environ["GHOSTHAND_AUTH_TOKEN"] = "wrong"
            res = gst.execute_action(f"http://127.0.0.1:{port}", {"action": "sleep", "ms": 1})
            self.assertEqual(res["status"], 401)
        finally:
            if old is None:
                os.environ.pop("GHOSTHAND_AUTH_TOKEN", None)
            else:
                os.environ["GHOSTHAND_AUTH_TOKEN"] = old
            srv.shutdown()
            srv.server_close()
            t.join(timeout=2.0)


class BrowserUploadHardeningTests(unittest.TestCase):
    def _touch(self, path: Path, content="x"):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content)

    def test_sensitive_home_and_system_paths_blocked(self):
        # Use a temp dir under /tmp (an allowed root) so no real $HOME files are touched.
        with tempfile.TemporaryDirectory(dir="/tmp") as td:
            root = Path(td)
            rels = [
                ".ssh/id_rsa",
                ".aws/credentials",
                ".gnupg/secring.gpg",
                ".modesty/vault.enc",
                ".hermes/config.yaml",
                ".config/google-chrome/Default/Cookies",
                ".local/share/keyrings/login.keyring",
                ".env",
                ".env.local",
                "my.pem",
                "server.key",
                "api_token.txt",
                "db_secret.json",
                "credentials.json",
                ".git-credentials",
                ".netrc",
            ]
            for rel in rels:
                p = root / rel
                self._touch(p)
                with self.assertRaises(ValueError, msg=rel) as ctx:
                    browser_mcp._validate_upload_paths([str(p)])
                self.assertIn("blocked by security policy", str(ctx.exception), rel)
        for bad in ("/etc/shadow", "/proc/self/environ", "/sys/kernel/notes", "/dev/null"):
            with self.assertRaises(ValueError, msg=bad) as ctx:
                browser_mcp._validate_upload_paths([bad])
            self.assertIn("blocked by security policy", str(ctx.exception), bad)

    def test_symlink_to_sensitive_path_blocked(self):
        with tempfile.TemporaryDirectory(dir="/tmp") as td:
            root = Path(td)
            secret = root / "w3-real-secret-token.txt"
            innocent = root / "w3-innocent.txt"
            self._touch(secret, "TOPSECRET")
            innocent.symlink_to(secret)
            with self.assertRaises(ValueError) as ctx:
                browser_mcp._validate_upload_paths([str(innocent)])
            self.assertIn("blocked by security policy", str(ctx.exception))

            # symlink from an allowed /tmp dir to /etc/shadow also blocked
            link = root / "benign.txt"
            link.symlink_to("/etc/shadow")
            with self.assertRaises(ValueError) as ctx:
                browser_mcp._validate_upload_paths([str(link)])
            self.assertIn("blocked by security policy", str(ctx.exception))

    def test_normal_home_file_still_allowed(self):
        with tempfile.TemporaryDirectory(dir="/tmp") as td:
            p = Path(td) / "normal-upload-ok.txt"
            self._touch(p, "hello")
            out = browser_mcp._validate_upload_paths([str(p)])
            self.assertEqual(out, [str(p.resolve())])

    def test_timeout_ceiling_below_mcp_cap(self):
        self.assertLessEqual(browser_mcp.MAX_ACTION_TIMEOUT_S, 25.0)
        import inspect
        sig = inspect.signature(browser_mcp.BrowserDaemon.request)
        self.assertLessEqual(sig.parameters["timeout_s"].default, 25.0)


if __name__ == "__main__":
    unittest.main(verbosity=2)
