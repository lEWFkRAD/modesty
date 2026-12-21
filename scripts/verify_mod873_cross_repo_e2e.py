#!/usr/bin/env python3
"""Out-of-process cross-repo E2E driver for MOD-873 (`modesty-ios` <-> `modesty-relay` <-> `modesty`).

Zero cross-repo Cargo linking:
1. Resolves (or builds `--offline`) `modesty-relay` and `modesty` from `worktrees/mod-870-modesty`
   and `relay_e2e_probe` from `worktrees/mod-870-modesty-ios/client-core`.
2. Starts an ephemeral local mock Barbatos server + `modesty-relay` + `modesty serve` configured
   with `tunnel.provider = "self_hosted_relay"`, `peers_enabled = false`, zero `pairing_url`,
   and zero Tailscale/Cloudflare accounts.
3. Fetches `GET /api/pairing` (`modesty://pair?v=2&mode=relay...`) and `GET /api/pairing.svg`,
   verifying strict `<data_dir>/tunnel/` storage isolation from `peers.db`.
4. Invokes `relay_e2e_probe --pair-uri <uri>` out-of-process and asserts full E2E pairing
   (`Hello` -> `HelloAck`), `/api/sessions`, and SSE streaming `/api/chat`.
"""
from __future__ import annotations

import argparse
import http.server
import json
import os
import socket
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_IOS_CORE_DIR = REPO_ROOT.parent / "mod-870-modesty-ios" / "client-core"


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def resolve_or_build_modesty_bin(
    explicit: str | None, package: str, bin_name: str
) -> Path:
    if explicit:
        p = Path(explicit).expanduser().resolve()
        if not p.is_file():
            raise FileNotFoundError(f"explicit binary missing: {p}")
        return p
    proc = subprocess.run(
        [
            "cargo",
            "build",
            "--offline",
            "-p",
            "modesty-relay",
            "-p",
            "modesty-cli",
            "--bin",
            bin_name,
        ],
        cwd=str(REPO_ROOT),
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"failed to build {bin_name} ({package}) offline:\n{proc.stdout}\n{proc.stderr}"
        )
    built = REPO_ROOT / "target" / "debug" / bin_name
    if not built.is_file():
        raise FileNotFoundError(f"built binary missing at {built}")
    return built


def resolve_or_build_ios_probe(ios_core_dir: Path, explicit: str | None) -> Path:
    if explicit:
        p = Path(explicit).expanduser().resolve()
        if not p.is_file():
            raise FileNotFoundError(f"--probe-bin does not exist: {p}")
        return p
    if not (ios_core_dir / "Cargo.toml").is_file():
        raise FileNotFoundError(f"modesty-ios client-core not found at {ios_core_dir}")
    proc = subprocess.run(
        ["cargo", "build", "--offline", "--bin", "relay_e2e_probe"],
        cwd=str(ios_core_dir),
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"failed to build relay_e2e_probe offline:\n{proc.stdout}\n{proc.stderr}"
        )
    built = ios_core_dir / "target" / "debug" / "relay_e2e_probe"
    if not built.is_file():
        raise FileNotFoundError(f"built relay_e2e_probe missing at {built}")
    return built


class ThreadingTCPServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True


def start_mock_barbatos(reply_marker: str) -> tuple[str, ThreadingTCPServer]:
    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, fmt: str, *args: Any) -> None:
            pass

        def do_GET(self) -> None:
            if self.path == "/health":
                body = json.dumps({"ok": True}).encode("utf-8")
            elif self.path == "/v1/models":
                body = json.dumps(
                    {"data": [{"id": "qwen4-35b-a3b", "owned_by": "barbatos"}]}
                ).encode("utf-8")
            elif self.path == "/v1/status":
                body = json.dumps({"loaded": True, "model": "qwen4-35b-a3b"}).encode("utf-8")
            else:
                self.send_response(404)
                self.end_headers()
                return
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_POST(self) -> None:
            length = int(self.headers.get("Content-Length", "0"))
            raw = self.rfile.read(length) if length > 0 else b"{}"
            req = json.loads(raw.decode("utf-8") or "{}")
            model = req.get("model") or "qwen4-35b-a3b"
            if self.path != "/v1/chat/completions":
                self.send_response(404)
                self.end_headers()
                return
            c1 = json.dumps(
                {
                    "id": "chatcmpl-mod873",
                    "object": "chat.completion.chunk",
                    "model": model,
                    "choices": [
                        {
                            "index": 0,
                            "delta": {"role": "assistant", "content": reply_marker},
                            "finish_reason": None,
                        }
                    ],
                }
            )
            c2 = json.dumps(
                {
                    "id": "chatcmpl-mod873",
                    "object": "chat.completion.chunk",
                    "model": model,
                    "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                }
            )
            sse = f"data: {c1}\n\ndata: {c2}\n\ndata: [DONE]\n\n".encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(sse)))
            self.end_headers()
            self.wfile.write(sse)

    srv = ThreadingTCPServer(("127.0.0.1", 0), Handler)
    port = srv.server_address[1]
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return f"http://127.0.0.1:{port}/v1", srv


def http_json_request(
    url: str, method: str = "GET", body: dict[str, Any] | None = None, timeout: float = 10.0
) -> bytes:
    data = None if body is None else json.dumps(body).encode("utf-8")
    headers = {"Accept": "application/json"}
    if data is not None:
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(url, data=data, headers=headers, method=method)
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return resp.read()


def wait_for_http_200(
    url: str,
    timeout: float = 20.0,
    proc: subprocess.Popen[str] | None = None,
    proc_label: str = "process",
) -> bytes:
    deadline = time.monotonic() + timeout
    last_err: Exception | None = None
    while time.monotonic() < deadline:
        if proc is not None and proc.poll() is not None:
            stdout = proc.stdout.read() if proc.stdout else ""
            stderr = proc.stderr.read() if proc.stderr else ""
            raise RuntimeError(
                f"{proc_label} exited early with code {proc.returncode}:\n"
                f"stdout:\n{stdout}\nstderr:\n{stderr}"
            )
        try:
            with urllib.request.urlopen(url, timeout=1.5) as resp:
                if resp.status == 200:
                    return resp.read()
        except Exception as exc:
            last_err = exc
        time.sleep(0.1)
    raise TimeoutError(f"timed out waiting for {url} (last error: {last_err})")


def terminate_process(proc: subprocess.Popen[str] | None) -> None:
    if proc is None or proc.poll() is not None:
        return
    proc.terminate()
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=5)


def run_cross_repo_e2e(args: argparse.Namespace) -> dict[str, Any]:
    relay_bin = resolve_or_build_modesty_bin(
        args.relay_bin, "modesty-relay", "modesty-relay"
    )
    modesty_bin = resolve_or_build_modesty_bin(
        args.modesty_bin, "modesty-cli", "modesty"
    )
    probe_bin = resolve_or_build_ios_probe(Path(args.ios_core_dir), args.probe_bin)

    reply_marker = "MOD873_CROSS_REPO_RELAY_OK"
    barbatos_v1_url, barbatos_srv = start_mock_barbatos(reply_marker)

    tmp_obj = tempfile.TemporaryDirectory(prefix="mod873-cross-e2e-")
    tmp = Path(tmp_obj.name)
    relay_proc: subprocess.Popen[str] | None = None
    gw_proc: subprocess.Popen[str] | None = None
    try:
        relay_port = free_port()
        relay_bind = f"127.0.0.1:{relay_port}"
        relay_url = f"http://{relay_bind}"
        relay_db = tmp / "relay.db"

        relay_proc = subprocess.Popen(
            [
                str(relay_bin),
                "--bind",
                relay_bind,
                "--db",
                str(relay_db),
                "--public-host",
                "127.0.0.1",
                "--rate-limit",
                "600",
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        wait_for_http_200(
            f"{relay_url}/healthz",
            timeout=15.0,
            proc=relay_proc,
            proc_label="modesty-relay",
        )

        data_dir = tmp / "gateway-data"
        cwd_dir = tmp / "workspace"
        data_dir.mkdir(parents=True, exist_ok=True)
        cwd_dir.mkdir(parents=True, exist_ok=True)

        # Generate a complete default config.toml via `modesty portable`, then patch
        # tunnel + extension_controls (`peers_enabled = false`) for this isolated test.
        seed_dir = tmp / "portable-seed"
        seed_dir.mkdir(parents=True, exist_ok=True)
        seed_proc = subprocess.run(
            [
                str(modesty_bin),
                "portable",
                str(seed_dir),
                "--base-url",
                barbatos_v1_url,
            ],
            capture_output=True,
            text=True,
            timeout=15,
        )
        if seed_proc.returncode != 0:
            raise RuntimeError(
                f"failed to generate base config.toml via `modesty portable`:\n"
                f"{seed_proc.stdout}\n{seed_proc.stderr}"
            )
        base_cfg = (seed_dir / "data" / "config.toml").read_text(encoding="utf-8")
        lines: list[str] = []
        section = ""
        for line in base_cfg.splitlines():
            stripped = line.strip()
            if stripped.startswith("[") and stripped.endswith("]"):
                section = stripped
                lines.append(line)
                continue
            if section == "" and stripped.startswith("model = "):
                lines.append('model = "qwen4-35b-a3b"')
            elif section == "" and stripped.startswith("tir_mode = "):
                lines.append('tir_mode = "off"')
            elif section == "" and stripped.startswith("cwd = "):
                lines.append(f"cwd = {json.dumps(str(cwd_dir))}")
            elif section == "" and stripped.startswith("data_dir = "):
                lines.append(f"data_dir = {json.dumps(str(data_dir))}")
            elif section == "[tunnel]" and stripped.startswith("provider = "):
                lines.append('provider = "self_hosted_relay"')
            elif section == "[tunnel]" and stripped.startswith("relay_url = "):
                lines.append(f"relay_url = {json.dumps(relay_url)}")
            elif section == "[extension_controls]" and stripped.startswith("peers_enabled = "):
                lines.append("peers_enabled = false")
            else:
                lines.append(line)
        (data_dir / "config.toml").write_text("\n".join(lines) + "\n", encoding="utf-8")

        # Intentionally NO pairing_url file, peers_enabled = false, zero Tailscale/Cloudflare.
        (data_dir / "gateway_token").write_text("mod873-internal-gw-token\n", encoding="utf-8")
        (data_dir / "pairing_name").write_text("CrossRepo Studio\n", encoding="utf-8")

        gw_port = free_port()
        gw_bind = f"127.0.0.1:{gw_port}"
        gw_base = f"http://{gw_bind}"

        gw_env = os.environ.copy()
        gw_env.pop("MODESTY_OFFLINE", None)
        gw_env["MODESTY_TUNNEL_PROVIDER"] = "self_hosted_relay"
        gw_env["MODESTY_RELAY_URL"] = relay_url

        gw_proc = subprocess.Popen(
            [str(modesty_bin), "--data-dir", str(data_dir), "serve", "--bind", gw_bind],
            env=gw_env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )

        # Fetch signed v2 relay pairing URI + SVG even with no pairing_url & peers_enabled = false.
        pair_raw = wait_for_http_200(
            f"{gw_base}/api/pairing",
            timeout=20.0,
            proc=gw_proc,
            proc_label="modesty serve",
        )
        pair_json = json.loads(pair_raw.decode("utf-8"))
        assert pair_json["ok"] is True
        assert pair_json["mode"] == "relay"
        pair_uri = pair_json["payload"]
        assert pair_uri.startswith("modesty://pair?v=2&mode=relay&"), f"unexpected uri: {pair_uri}"

        svg_raw = wait_for_http_200(f"{gw_base}/api/pairing.svg", timeout=10.0)
        assert b"<svg" in svg_raw

        # Verify strict storage isolation between tunnel/ and peers.db.
        assert (data_dir / "tunnel" / "identity.key").is_file()
        assert (data_dir / "tunnel" / "paired_devices.db").is_file()
        assert not (data_dir / "peers.db").exists()
        assert not (data_dir / "peers" / "identity.key").exists()

        # Seed enough sessions via local HTTP so `GET /api/sessions` exceeds
        # `MAX_RPC_RESPONSE_RAW_BYTES` (128 KiB), forcing non-SSE `RpcStreamChunk`
        # + `RpcStreamEnd` reassembly in `RelayTunnelTransport` (> 200 KiB payload).
        seeded_sessions = 28
        long_title_suffix = "S" * 8000
        for idx in range(seeded_sessions):
            created = json.loads(
                http_json_request(
                    f"{gw_base}/api/sessions",
                    method="POST",
                    body={"origin": "ios"},
                ).decode("utf-8")
            )
            sid = created["id"]
            http_json_request(
                f"{gw_base}/api/sessions/{sid}",
                method="PATCH",
                body={"title": f"mod873-chunked-session-{idx:02d}-{long_title_suffix}"},
            )
        sessions_raw = http_json_request(f"{gw_base}/api/sessions")
        assert len(sessions_raw) >= 200 * 1024, (
            f"expected >= 200 KiB /api/sessions payload to trigger chunking, got {len(sessions_raw)} bytes"
        )
        sessions_list = json.loads(sessions_raw.decode("utf-8"))
        assert len(sessions_list) == seeded_sessions

        # Give background tunnel worker a short window to establish SSE mailbox stream.
        time.sleep(0.3)

        chat_prompt = "Cross-repo MOD-873 E2E ping"
        probe_env = os.environ.copy()
        probe_env["MODESTY_ALLOW_HTTP_LOCAL"] = "1"
        probe_proc = subprocess.run(
            [
                str(probe_bin),
                "--pair-uri",
                pair_uri,
                "--allow-http-local",
                "--chat-message",
                chat_prompt,
                "--timeout-secs",
                "30",
            ],
            env=probe_env,
            capture_output=True,
            text=True,
            timeout=45,
        )
        if probe_proc.returncode != 0:
            gw_stderr = ""
            if gw_proc.poll() is not None and gw_proc.stderr is not None:
                gw_stderr = gw_proc.stderr.read()
            raise AssertionError(
                f"relay_e2e_probe failed (exit={probe_proc.returncode}):\n"
                f"stdout:\n{probe_proc.stdout}\nstderr:\n{probe_proc.stderr}\n"
                f"gw_stderr:\n{gw_stderr}"
            )

        summary = json.loads(probe_proc.stdout)
        assert summary["ok"] is True, f"probe not ok: {summary}"
        assert summary["sessions_count"] == seeded_sessions, (
            f"expected {seeded_sessions} chunked sessions over relay, got {summary['sessions_count']}"
        )
        assert summary["stream_terminal"] == "done", f"unexpected terminal: {summary}"
        assert summary["chat_events_count"] >= 2, f"expected >=2 chat events: {summary}"
        assert reply_marker in summary["chat_text"], (
            f"expected reply marker '{reply_marker}' in '{summary['chat_text']}'"
        )
        assert summary["gateway_peer_id"] != summary["phone_peer_id"]

        # Verify relay DB never contains plaintext chat prompt or reply marker.
        relay_db_bytes = relay_db.read_bytes()
        assert chat_prompt.encode("utf-8") not in relay_db_bytes
        assert reply_marker.encode("utf-8") not in relay_db_bytes

        return {
            "ok": True,
            "relay_url": relay_url,
            "gateway_bind": gw_bind,
            "pairing_mode": pair_json["mode"],
            "sessions_payload_bytes": len(sessions_raw),
            "relay_db_opaque": True,
            "probe_summary": summary,
        }
    finally:
        terminate_process(gw_proc)
        terminate_process(relay_proc)
        barbatos_srv.shutdown()
        barbatos_srv.server_close()
        if args.keep_tmp:
            print(f"[keep-tmp] preserved {tmp}", file=sys.stderr)
        else:
            tmp_obj.cleanup()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--relay-bin", help="Path to modesty-relay executable")
    parser.add_argument("--modesty-bin", help="Path to modesty executable")
    parser.add_argument("--probe-bin", help="Path to relay_e2e_probe executable")
    parser.add_argument(
        "--ios-core-dir",
        default=str(DEFAULT_IOS_CORE_DIR),
        help="Path to modesty-ios/client-core directory",
    )
    parser.add_argument("--keep-tmp", action="store_true", help="Keep temporary files")
    args = parser.parse_args()

    try:
        res = run_cross_repo_e2e(args)
        print(json.dumps(res, indent=2))
        return 0
    except Exception as exc:
        print(json.dumps({"ok": False, "error": str(exc)}, indent=2), file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
