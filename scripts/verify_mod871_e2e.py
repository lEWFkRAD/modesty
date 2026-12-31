#!/usr/bin/env python3
"""Automated E2E verification for MOD-871 (installer first-run, HF pack fetch,
SHA-256 verification, Barbatos launch, and in-flow answering chat session).

Modes:
  --mock   Run against an ephemeral local mock Hugging Face server and mock
           Barbatos server across >= 2 hardware profiles (zero network / GPU
           side effects).
  --live   Fail-closed end-to-end verification against real Hugging Face
           (`lEWFkRAD/Barbatos-Packs`) and a real `barbatos` binary. Never
           falls back to mock when `--live` is requested.
"""
from __future__ import annotations

import argparse
import hashlib
import http.server
import json
import os
import shutil
import socket
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent
DATASET_PATH = (
    REPO_ROOT / "crates/modesty-core/testdata/barbatos-recommendations.json"
)


def load_barbatos_dataset() -> dict[str, Any]:
    """The last list with Barbatos packs, dated so that it wins over the shipped one."""
    dataset = json.loads(DATASET_PATH.read_text(encoding="utf-8"))
    dataset["dataset_version"] = "2099.12.21.1"
    return dataset


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        while True:
            chunk = f.read(65536)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def resolve_modesty_binary(explicit: str | None) -> Path:
    if explicit:
        p = Path(explicit).expanduser().resolve()
        if not p.is_file():
            raise FileNotFoundError(f"--modesty-bin does not exist: {p}")
        return p
    proc = subprocess.run(
        ["cargo", "build", "--offline", "-p", "modesty-cli", "--bin", "modesty"],
        cwd=str(REPO_ROOT),
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"failed to build modesty binary offline:\n{proc.stdout}\n{proc.stderr}"
        )
    built = REPO_ROOT / "target" / "debug" / "modesty"
    if not built.is_file():
        raise FileNotFoundError(f"built modesty binary missing at {built}")
    return built


def resolve_real_barbatos_binary(explicit: str | None) -> Path:
    if explicit:
        p = Path(explicit).expanduser().resolve()
        if not p.is_file() or not os.access(p, os.X_OK):
            raise FileNotFoundError(f"--barbatos-bin is not an executable file: {p}")
        return p
    env_bin = os.environ.get("MODESTY_BARBATOS_BIN", "").strip()
    if env_bin:
        p = Path(env_bin).expanduser().resolve()
        if p.is_file() and os.access(p, os.X_OK):
            return p
    home = Path.home()
    candidates: list[Path] = []
    releases = home / ".local" / "share" / "barbatos" / "releases"
    if releases.is_dir():
        for child in sorted(releases.iterdir()):
            for sub in (child / "barbatos", child / "bin" / "barbatos"):
                if sub.is_file() and os.access(sub, os.X_OK):
                    candidates.append(sub)
    if candidates:
        return candidates[-1]
    for fallback in (
        home / ".local" / "bin" / "barbatos",
        home / "barbatos" / "target" / "release" / "barbatos",
    ):
        if fallback.is_file() and os.access(fallback, os.X_OK):
            return fallback
    which_bin = shutil.which("barbatos")
    if which_bin:
        return Path(which_bin)
    raise FileNotFoundError(
        "real barbatos binary not found (checked --barbatos-bin, MODESTY_BARBATOS_BIN, "
        "~/.local/share/barbatos/releases, ~/.local/bin, ~/barbatos/target/release/barbatos, PATH)"
    )


def mock_hardware_profile(profile_name: str, target_path: Path) -> tuple[dict[str, Any], str]:
    key = profile_name.strip().lower()
    if key in ("rtxpro6000", "rtx-pro-6000", "blackwell"):
        probe = {
            "os": "linux",
            "arch": "x86_64",
            "cpu": {
                "model": "AMD Ryzen Threadripper 7970X 32-Cores",
                "physical_cores": 32,
                "logical_cores": 64,
            },
            "ram": {"total_mib": 131072, "available_mib": 120000},
            "gpus": [
                {
                    "name": "NVIDIA RTX PRO 6000 Blackwell Workstation Edition",
                    "vendor": "nvidia",
                    "backend": "cuda",
                    "arch_tag": "sm_120",
                    "mac_silicon_tier": None,
                    "vram_total_mib": 97887,
                    "vram_free_mib": 94000,
                    "compute_cap": "12.0",
                    "driver_version": "615.71.09",
                }
            ],
            "disk": {
                "target_path": str(target_path),
                "total_bytes": 1_000_000_000_000,
                "free_bytes": 500_000_000_000,
            },
        }
        return probe, "qwen4-35b-a3b-nvfp4-q8coda"
    if key in ("rtx3090", "3090"):
        probe = {
            "os": "linux",
            "arch": "x86_64",
            "cpu": {
                "model": "AMD Ryzen 9 5950X",
                "physical_cores": 16,
                "logical_cores": 32,
            },
            "ram": {"total_mib": 65536, "available_mib": 56000},
            "gpus": [
                {
                    "name": "NVIDIA GeForce RTX 3090",
                    "vendor": "nvidia",
                    "backend": "cuda",
                    "arch_tag": "sm_86",
                    "mac_silicon_tier": None,
                    "vram_total_mib": 24576,
                    "vram_free_mib": 23000,
                    "compute_cap": "8.6",
                    "driver_version": "560.35.03",
                }
            ],
            "disk": {
                "target_path": str(target_path),
                "total_bytes": 1_000_000_000_000,
                "free_bytes": 400_000_000_000,
            },
        }
        return probe, "muse-glimmer-1.5-30b-nvfp4"
    if key in ("rtx3060-12g", "3060-12g", "rtx3060"):
        probe = {
            "os": "linux",
            "arch": "x86_64",
            "cpu": {
                "model": "Intel Core i5-12400",
                "physical_cores": 6,
                "logical_cores": 12,
            },
            "ram": {"total_mib": 32768, "available_mib": 24000},
            "gpus": [
                {
                    "name": "NVIDIA GeForce RTX 3060",
                    "vendor": "nvidia",
                    "backend": "cuda",
                    "arch_tag": "sm_86",
                    "mac_silicon_tier": None,
                    "vram_total_mib": 12288,
                    "vram_free_mib": 11800,
                    "compute_cap": "8.6",
                    "driver_version": "560.35.03",
                }
            ],
            "disk": {
                "target_path": str(target_path),
                "total_bytes": 500_000_000_000,
                "free_bytes": 180_000_000_000,
            },
        }
        return probe, "qwen4-35b-a3b-compact-nvfp4"
    raise ValueError(
        f"unsupported mock profile '{profile_name}' (supported: rtxpro6000, rtx3060-12g, rtx3090)"
    )


class ThreadingTCPServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True


def start_mock_hf_server(routes: dict[str, bytes]) -> tuple[str, ThreadingTCPServer, threading.Thread]:
    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, fmt: str, *args: Any) -> None:
            pass

        def do_GET(self) -> None:
            payload = routes.get(self.path)
            if payload is None:
                msg = b"Not Found"
                self.send_response(404)
                self.send_header("Content-Length", str(len(msg)))
                self.end_headers()
                self.wfile.write(msg)
                return
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

    srv = ThreadingTCPServer(("127.0.0.1", 0), Handler)
    port = srv.server_address[1]
    t = threading.Thread(target=srv.serve_forever, daemon=True)
    t.start()
    return f"http://127.0.0.1:{port}", srv, t


def write_mock_barbatos(bin_path: Path, log_path: Path, reply_tag: str) -> None:
    script = f"""#!/usr/bin/env python3
import http.server
import json
import sys

args = sys.argv[1:]
with open({str(log_path)!r}, "a", encoding="utf-8") as f:
    f.write("LAUNCH " + " ".join(args) + "\\n")

bind = "127.0.0.1:8012"
served_model = "qwen4-35b-a3b"
for i, a in enumerate(args):
    if a == "--bind" and i + 1 < len(args):
        bind = args[i + 1]
    elif a == "--model" and i + 1 < len(args):
        mp = args[i + 1]
        if "Glimmer" in mp:
            served_model = "glimmer-1.5-abliterated"

host, port_s = bind.rsplit(":", 1)

class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_GET(self):
        with open({str(log_path)!r}, "a", encoding="utf-8") as f:
            f.write("GET " + self.path + "\\n")
        if self.path == "/health":
            body = json.dumps({{"ok": True}}).encode("utf-8")
        elif self.path == "/v1/models":
            body = json.dumps({{"data": [{{"id": served_model, "owned_by": "barbatos"}}]}}).encode("utf-8")
        elif self.path == "/v1/status":
            body = json.dumps({{"loaded": True, "model": served_model}}).encode("utf-8")
        else:
            self.send_response(404)
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        n = int(self.headers.get("Content-Length", "0"))
        raw = self.rfile.read(n) if n > 0 else b"{{}}"
        req = json.loads(raw.decode("utf-8") or "{{}}")
        req_model = req.get("model") or served_model
        with open({str(log_path)!r}, "a", encoding="utf-8") as f:
            f.write("POST " + self.path + " model=" + str(req_model) + "\\n")
        if self.path != "/v1/chat/completions":
            self.send_response(404)
            self.end_headers()
            return
        c1 = json.dumps({{
            "id": "chatcmpl-mod871",
            "object": "chat.completion.chunk",
            "model": req_model,
            "choices": [{{"index": 0, "delta": {{"role": "assistant", "content": {reply_tag!r} + " [" + req_model + "]"}}, "finish_reason": None}}],
        }})
        c2 = json.dumps({{
            "id": "chatcmpl-mod871",
            "object": "chat.completion.chunk",
            "model": req_model,
            "choices": [{{"index": 0, "delta": {{}}, "finish_reason": "stop"}}],
        }})
        sse = f"data: {{c1}}\\n\\ndata: {{c2}}\\n\\ndata: [DONE]\\n\\n".encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(sse)))
        self.end_headers()
        self.wfile.write(sse)

http.server.ThreadingHTTPServer((host, int(port_s)), H).serve_forever()
"""
    bin_path.write_text(script, encoding="utf-8")
    bin_path.chmod(0o755)


def http_json(url: str, method: str = "GET", body: dict[str, Any] | None = None, timeout: float = 15.0) -> dict[str, Any]:
    data = None if body is None else json.dumps(body).encode("utf-8")
    headers = {"Accept": "application/json"}
    if data is not None:
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(url, data=data, headers=headers, method=method)
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return json.loads(resp.read().decode("utf-8"))


def http_post_sse(url: str, body: dict[str, Any], timeout: float = 20.0) -> str:
    data = json.dumps(body).encode("utf-8")
    req = urllib.request.Request(
        url,
        data=data,
        headers={
            "Content-Type": "application/json",
            "Accept": "text/event-stream",
        },
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return resp.read().decode("utf-8", errors="replace")


def wait_for_http_ok(url: str, timeout: float = 20.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            with urllib.request.urlopen(url, timeout=1.5) as resp:
                if resp.status == 200:
                    return
        except Exception:
            pass
        time.sleep(0.1)
    raise TimeoutError(f"timed out waiting for {url}")


def terminate_process(proc: subprocess.Popen[str]) -> None:
    if proc.poll() is not None:
        return
    proc.terminate()
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=5)


def run_mock_profile(modesty_bin: Path, profile_name: str, keep_tmp: bool) -> dict[str, Any]:
    tmp_obj = tempfile.TemporaryDirectory(prefix=f"mod871-{profile_name}-")
    tmp = Path(tmp_obj.name)
    try:
        data_dir = tmp / "data"
        packs_dir = tmp / "packs"
        barbatos_cfg = tmp / "barbatos-cfg"
        data_dir.mkdir(parents=True, exist_ok=True)
        packs_dir.mkdir(parents=True, exist_ok=True)
        launch_log = tmp / "barbatos_launch.log"
        mock_barbatos = tmp / "mock_barbatos"
        reply_tag = f"MOD871_MOCK_ANSWER_{profile_name.upper()}"
        write_mock_barbatos(mock_barbatos, launch_log, reply_tag)

        probe, pack_id = mock_hardware_profile(profile_name, packs_dir)
        dataset = load_barbatos_dataset()
        dataset["dataset_version"] = "2099.12.21.1"
        pack_entry = next(p for p in dataset["packs"] if p["pack_id"] == pack_id)
        pack_bytes = f"BASALTMF-MOCK-{profile_name}-{pack_id}".encode("utf-8")
        valid_sha = hashlib.sha256(pack_bytes).hexdigest()

        hf_routes = {
            f"/lEWFkRAD/Barbatos-Packs/resolve/main/{pack_entry['hf_subpath']}": pack_bytes,
        }
        hf_base, hf_srv, _ = start_mock_hf_server(hf_routes)
        try:
            env = os.environ.copy()
            env["MODESTY_MOCK_HARDWARE_JSON"] = json.dumps(probe)
            env["MODESTY_HF_BASE_URL"] = hf_base
            env["MODESTY_ALLOW_LOCAL_HF"] = "1"
            env["MODESTY_BARBATOS_BIN"] = str(mock_barbatos)
            env["MODESTY_BARBATOS_CONFIG_DIR"] = str(barbatos_cfg)
            env["MODESTY_PACKS_DIR"] = str(packs_dir)
            env["MODESTY_OFFLINE"] = "1"

            (data_dir / "model-recommendations.json").write_text(
                json.dumps(dataset, indent=2), encoding="utf-8"
            )

            # 1. Verify hardware inspection + dataset filtering via `modesty setup --list-only --json`.
            list_proc = subprocess.run(
                [str(modesty_bin), "--data-dir", str(data_dir), "setup", "--list-only", "--json"],
                env=env,
                capture_output=True,
                text=True,
                timeout=20,
            )
            if list_proc.returncode != 0:
                raise AssertionError(
                    f"[{profile_name}] setup --list-only failed:\n{list_proc.stdout}\n{list_proc.stderr}"
                )
            list_json = json.loads(list_proc.stdout)
            assert list_json["ok"] is True
            assert list_json["hardware"]["gpus"][0]["name"] == probe["gpus"][0]["name"]
            assert list_json["hardware"]["gpus"][0]["vram_total_mib"] == probe["gpus"][0]["vram_total_mib"]
            assert list_json["hardware"]["ram"]["total_mib"] == probe["ram"]["total_mib"]
            assert list_json["hardware"]["cpu"]["logical_cores"] == probe["cpu"]["logical_cores"]
            assert list_json["hardware"]["disk"]["free_bytes"] == probe["disk"]["free_bytes"]
            families = {p["pack"]["family"] for p in list_json["packs"]}
            assert "muse_glimmer" in families and "qwen4" in families

            # 2. Verify fail-closed SHA-256 tamper rejection via `modesty setup --non-interactive`.
            tampered_ds = json.loads(json.dumps(dataset))
            for p in tampered_ds["packs"]:
                if p["pack_id"] == pack_id:
                    p["sha256"] = "0" * 64
                    p["size_bytes"] = len(pack_bytes)
                    p["status"] = "verified"
            (data_dir / "model-recommendations.json").write_text(
                json.dumps(tampered_ds, indent=2), encoding="utf-8"
            )
            tamper_proc = subprocess.run(
                [
                    str(modesty_bin),
                    "--data-dir",
                    str(data_dir),
                    "setup",
                    "--non-interactive",
                    "--pack",
                    pack_id,
                    "--port",
                    "0",
                ],
                env=env,
                capture_output=True,
                text=True,
                timeout=30,
            )
            assert tamper_proc.returncode != 0, f"[{profile_name}] tampered pack unexpectedly succeeded"
            assert "SHA-256" in (tamper_proc.stderr + tamper_proc.stdout)
            target_file = packs_dir / pack_entry["filename"]
            part_file = packs_dir / f"{pack_entry['filename']}.part"
            assert not part_file.exists(), f"[{profile_name}] .part file left behind on tamper"
            assert not target_file.exists(), f"[{profile_name}] target pack created on tamper"
            assert not launch_log.exists(), f"[{profile_name}] barbatos launched on tamper"

            # 3. Seed valid SHA-256 in external dataset and run full in-flow gateway wizard.
            valid_ds = json.loads(json.dumps(dataset))
            for p in valid_ds["packs"]:
                if p["pack_id"] == pack_id:
                    p["sha256"] = valid_sha
                    p["size_bytes"] = len(pack_bytes)
                    p["status"] = "verified"
            (data_dir / "model-recommendations.json").write_text(
                json.dumps(valid_ds, indent=2), encoding="utf-8"
            )

            gw_port = free_port()
            gw_bind = f"127.0.0.1:{gw_port}"
            gw_base = f"http://{gw_bind}"
            gw_proc = subprocess.Popen(
                [str(modesty_bin), "--data-dir", str(data_dir), "serve", "--bind", gw_bind],
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            try:
                wait_for_http_ok(f"{gw_base}/api/setup/status", timeout=20.0)
                st0 = http_json(f"{gw_base}/api/setup/status")
                assert st0["first_run_needed"] is True

                hw = http_json(f"{gw_base}/api/setup/hardware")
                assert hw["hardware"]["gpus"][0]["name"] == probe["gpus"][0]["name"]

                recs = http_json(f"{gw_base}/api/setup/recommendations?refresh=0")
                assert any(
                    r["pack"]["pack_id"] == pack_id and r["compatible"] for r in recs["packs"]
                )

                inst = http_json(
                    f"{gw_base}/api/setup/install",
                    method="POST",
                    body={"pack_id": pack_id, "port": 0, "launch_engine": True},
                )
                job_id = inst["job_id"]
                final_job: dict[str, Any] | None = None
                for _ in range(120):
                    prog = http_json(f"{gw_base}/api/setup/progress/{job_id}")
                    if prog["job"]["done"]:
                        final_job = prog["job"]
                        break
                    time.sleep(0.05)
                assert final_job is not None and final_job["stage"] == "ready", (
                    f"[{profile_name}] setup install failed: {final_job}"
                )
                assert final_job["result"]["engine_launched"] is True
                assert target_file.is_file()
                assert sha256_file(target_file) == valid_sha
                assert (barbatos_cfg / "active-profile.json").is_file()

                st1 = http_json(f"{gw_base}/api/setup/status")
                assert st1["first_run_needed"] is False
                assert st1["engine_running"] is True

                comp = http_json(
                    f"{gw_base}/api/setup/complete",
                    method="POST",
                    body={"pack_id": pack_id},
                )
                assert comp["first_run_state"]["completed"] is True

                # In-flow answering chat turn on the same running gateway!
                sess = http_json(
                    f"{gw_base}/api/sessions",
                    method="POST",
                    body={"origin": "desktop"},
                )
                sid = sess["id"]
                sse_out = http_post_sse(
                    f"{gw_base}/api/chat",
                    {
                        "session_id": sid,
                        "message": "Verify answering session after setup.",
                        "thinking_level": "off",
                    },
                )
                assert reply_tag in sse_out, f"[{profile_name}] missing reply tag in SSE: {sse_out}"
                assert '"event":"done"' in sse_out, f"[{profile_name}] missing done event in SSE"

                log_text = launch_log.read_text(encoding="utf-8")
                assert "GET /health" in log_text
                assert "GET /v1/models" in log_text

                return {
                    "profile": profile_name,
                    "gpu": probe["gpus"][0]["name"],
                    "pack_id": pack_id,
                    "sha256": valid_sha,
                    "tamper_rejected": True,
                    "engine_launched": True,
                    "chat_answered": True,
                }
            finally:
                terminate_process(gw_proc)
        finally:
            hf_srv.shutdown()
            hf_srv.server_close()
    finally:
        if keep_tmp:
            print(f"[keep-tmp] preserved {tmp}", file=sys.stderr)
        else:
            tmp_obj.cleanup()


def run_live(modesty_bin: Path, barbatos_bin: Path, pack_id: str | None) -> dict[str, Any]:
    if os.environ.get("MODESTY_OFFLINE", "").strip().lower() in ("1", "true", "yes"):
        raise RuntimeError(
            "--live mode refuses to run while MODESTY_OFFLINE is enabled (no mock fallback allowed)"
        )
    env = os.environ.copy()
    for mock_key in (
        "MODESTY_HF_BASE_URL",
        "MODESTY_ALLOW_LOCAL_HF",
        "MODESTY_MOCK_HARDWARE_JSON",
    ):
        env.pop(mock_key, None)
    env["MODESTY_BARBATOS_BIN"] = str(barbatos_bin)

    with tempfile.TemporaryDirectory(prefix="mod871-live-") as td:
        tmp = Path(td)
        data_dir = Path(env.get("MODESTY_DATA_DIR") or (tmp / "data"))
        packs_dir = Path(env.get("MODESTY_PACKS_DIR") or (tmp / "packs"))
        data_dir.mkdir(parents=True, exist_ok=True)
        packs_dir.mkdir(parents=True, exist_ok=True)
        env["MODESTY_DATA_DIR"] = str(data_dir)
        env["MODESTY_PACKS_DIR"] = str(packs_dir)
        cached_list = data_dir / "model-recommendations.json"
        if not cached_list.exists():
            cached_list.write_text(json.dumps(load_barbatos_dataset(), indent=2), encoding="utf-8")
        env.setdefault("MODESTY_BARBATOS_CONFIG_DIR", str(tmp / "barbatos-cfg"))

        list_proc = subprocess.run(
            [str(modesty_bin), "--data-dir", str(data_dir), "setup", "--list-only", "--json"],
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
        )
        if list_proc.returncode != 0:
            raise RuntimeError(
                f"--live setup --list-only failed:\n{list_proc.stdout}\n{list_proc.stderr}"
            )

        cmd = [
            str(modesty_bin),
            "--data-dir",
            str(data_dir),
            "setup",
            "--non-interactive",
            "--verify-chat",
            "--port",
            "0",
            "--json",
        ]
        if pack_id:
            cmd.extend(["--pack", pack_id])
        proc = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=3600)
        if proc.returncode != 0:
            raise RuntimeError(
                f"--live setup failed closed (no mock fallback):\n{proc.stdout}\n{proc.stderr}"
            )
        summary = json.loads(proc.stdout)
        reply = (summary.get("verification_reply") or "").strip()
        if not reply:
            raise RuntimeError("--live setup finished without a non-empty verification_reply")
        return {
            "mode": "live",
            "pack_id": summary["pack"]["pack_id"],
            "installed_path": summary["installed"]["path"],
            "sha256": summary["installed"]["sha256"],
            "verification_reply": reply,
        }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    mode_grp = parser.add_mutually_exclusive_group(required=True)
    mode_grp.add_argument("--mock", action="store_true", help="Run deterministic mock E2E")
    mode_grp.add_argument(
        "--live",
        action="store_true",
        help="Run fail-closed live E2E against real lEWFkRAD/Barbatos-Packs and real barbatos",
    )
    parser.add_argument(
        "--profiles",
        default="rtxpro6000,rtx3060-12g",
        help="Comma-separated hardware profiles for --mock (default: rtxpro6000,rtx3060-12g)",
    )
    parser.add_argument("--pack", help="Explicit pack_id for --live mode")
    parser.add_argument("--modesty-bin", help="Path to modesty executable")
    parser.add_argument("--barbatos-bin", help="Path to real barbatos executable (--live)")
    parser.add_argument("--keep-tmp", action="store_true", help="Keep temp directories in --mock")
    args = parser.parse_args()

    try:
        modesty_bin = resolve_modesty_binary(args.modesty_bin)
        if args.mock:
            profiles = [p.strip() for p in args.profiles.split(",") if p.strip()]
            if len(profiles) < 2:
                raise ValueError("--mock requires at least 2 profiles in --profiles")
            results = [run_mock_profile(modesty_bin, prof, args.keep_tmp) for prof in profiles]
            print(json.dumps({"ok": True, "mode": "mock", "results": results}, indent=2))
            return 0
        barbatos_bin = resolve_real_barbatos_binary(args.barbatos_bin)
        live_res = run_live(modesty_bin, barbatos_bin, args.pack)
        print(json.dumps({"ok": True, **live_res}, indent=2))
        return 0
    except Exception as exc:
        print(json.dumps({"ok": False, "error": str(exc)}, indent=2), file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
