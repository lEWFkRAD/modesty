#!/usr/bin/env python3
"""Unified endpoint and config discovery for Modesty RSI & Barbatos/Basalt services.

Reads `~/.modesty/config.toml` (with `tomllib` and a resilient fallback parser),
probes `:8010` (OpenAI proxy), `:8019` (Glimmer Barbatos server), `:8012` (Qwen4
Barbatos server), and `:8015` (decision adapter) with short timeouts (<= 1.5s),
and fails soft to config/environment defaults when offline.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import sys
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any, Mapping, Sequence

try:
    import tomllib  # type: ignore[import-not-found]
except ModuleNotFoundError:  # pragma: no cover
    tomllib = None  # type: ignore[assignment]

DEFAULT_PROXY_URL = "http://127.0.0.1:8010"
DEFAULT_GLIMMER_URL = "http://127.0.0.1:8019"
DEFAULT_QWEN4_URL = "http://127.0.0.1:8012"
DEFAULT_DECISION_ADAPTER_URL = "http://127.0.0.1:8015"
DEFAULT_MODEL = "glimmer-1.5-abliterated"
MAX_PROBE_TIMEOUT_S = 1.5
DEFAULT_PROBE_TIMEOUT_S = 1.0


def normalize_root_url(url: str | None) -> str:
    """Normalize a base/OpenAI/endpoint URL down to scheme://host:port (plus optional prefix)."""
    raw = (url or "").strip().rstrip("/")
    if not raw:
        return ""
    for suffix in (
        "/v1/chat/completions",
        "/v1/models",
        "/v1/telemetry",
        "/v1/status",
        "/health",
        "/v1",
    ):
        if raw.lower().endswith(suffix):
            raw = raw[: -len(suffix)].rstrip("/")
            break
    return raw


def infer_arch(model: str | None = None, raw_arch: str | None = None) -> str:
    """Infer architecture identifier (`muse_glimmer`, `qwen4`, or `unknown`)."""
    arch_l = (raw_arch or "").strip().lower()
    if arch_l:
        if "glimmer" in arch_l or arch_l == "muse_glimmer":
            return "muse_glimmer"
        if "qwen4" in arch_l:
            return "qwen4"
    model_l = (model or "").strip().lower()
    if "glimmer" in model_l:
        return "muse_glimmer"
    if "qwen4" in model_l:
        return "qwen4"
    return "unknown"


def _parse_toml_fallback(raw: str) -> dict[str, Any]:
    """Minimal top-level TOML key=value fallback parser when tomllib is absent or input has partial sections."""
    out: dict[str, Any] = {}
    in_section = False
    for line in raw.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        if stripped.startswith("[") and stripped.endswith("]"):
            in_section = True
            continue
        if in_section or "=" not in stripped:
            continue
        key, val = stripped.split("=", 1)
        key = key.strip()
        val = val.strip()
        if not key:
            continue
        if (val.startswith('"') and val.endswith('"')) or (val.startswith("'") and val.endswith("'")):
            out[key] = val[1:-1]
        elif val.lower() in ("true", "false"):
            out[key] = val.lower() == "true"
        else:
            # Strip trailing inline comment for bare scalars
            val_nc = re.split(r"\s+#", val, maxsplit=1)[0].strip()
            out[key] = val_nc.strip("\"'")
    return out


def _read_toml_safe(path: Path) -> dict[str, Any]:
    if not path.is_file():
        return {}
    try:
        raw_bytes = path.read_bytes()
    except OSError:
        return {}
    if tomllib is not None:
        try:
            parsed = tomllib.loads(raw_bytes.decode("utf-8", errors="replace"))
            if isinstance(parsed, dict):
                return parsed
        except Exception:
            pass
    try:
        return _parse_toml_fallback(raw_bytes.decode("utf-8", errors="replace"))
    except Exception:
        return {}


def load_modesty_config(
    *,
    config_path: Path | str | None = None,
    data_dir: Path | str | None = None,
    env: Mapping[str, str] | None = None,
) -> dict[str, Any]:
    """Load `base_url`, `model`, and `decision_adapter_url` from `~/.modesty/config.toml` + env."""
    env_map = os.environ if env is None else env

    if data_dir is not None:
        resolved_data_dir = Path(data_dir).expanduser()
    elif env_map.get("MODESTY_DATA_DIR"):
        resolved_data_dir = Path(env_map["MODESTY_DATA_DIR"]).expanduser()
    else:
        resolved_data_dir = Path.home() / ".modesty"

    if config_path is not None:
        resolved_config_path = Path(config_path).expanduser()
    elif env_map.get("MODESTY_CONFIG"):
        resolved_config_path = Path(env_map["MODESTY_CONFIG"]).expanduser()
    else:
        resolved_config_path = resolved_data_dir / "config.toml"

    cfg = _read_toml_safe(resolved_config_path)

    cfg_data_dir = cfg.get("data_dir")
    if data_dir is None and not env_map.get("MODESTY_DATA_DIR") and isinstance(cfg_data_dir, str) and cfg_data_dir.strip():
        resolved_data_dir = Path(cfg_data_dir.strip()).expanduser()

    raw_base_url = (
        env_map.get("MODESTY_BASE_URL")
        or env_map.get("BARBATOS_URL")
        or (str(cfg.get("base_url") or "").strip())
        or f"{DEFAULT_PROXY_URL}/v1"
    )
    root_base_url = normalize_root_url(raw_base_url) or DEFAULT_PROXY_URL

    raw_model = (
        env_map.get("MODESTY_MODEL")
        or (str(cfg.get("model") or "").strip())
        or DEFAULT_MODEL
    )

    raw_decision_url = (
        env_map.get("MODESTY_DECISION_ADAPTER_URL")
        or env_map.get("DECISION_ADAPTER_URL")
        or (str(cfg.get("decision_adapter_url") or "").strip())
        or DEFAULT_DECISION_ADAPTER_URL
    )
    decision_root = normalize_root_url(raw_decision_url) or DEFAULT_DECISION_ADAPTER_URL

    return {
        "config_path": str(resolved_config_path),
        "data_dir": str(resolved_data_dir),
        "base_url": root_base_url,
        "openai_base_url": f"{root_base_url}/v1",
        "chat_url": f"{root_base_url}/v1/chat/completions",
        "telemetry_url": f"{root_base_url}/v1/telemetry",
        "model": raw_model,
        "arch": infer_arch(raw_model),
        "decision_adapter_url": decision_root,
    }


def _http_get_json(
    url: str,
    *,
    timeout: float,
    headers: Mapping[str, str] | None = None,
) -> tuple[int | None, Any]:
    req_headers = {"Accept": "application/json"}
    if headers:
        req_headers.update(headers)
    req = urllib.request.Request(url, headers=req_headers, method="GET")
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            status = getattr(resp, "status", None) or resp.getcode()
            raw = resp.read().decode("utf-8", errors="replace")
            if not raw.strip():
                return int(status), {}
            try:
                return int(status), json.loads(raw)
            except json.JSONDecodeError:
                return int(status), raw
    except urllib.error.HTTPError as exc:
        return int(exc.code), None
    except Exception:
        return None, None


def _clamp_timeout(timeout: float) -> float:
    try:
        t = float(timeout)
    except (TypeError, ValueError):
        return DEFAULT_PROBE_TIMEOUT_S
    if t <= 0:
        return 0.1
    return min(t, MAX_PROBE_TIMEOUT_S)


def probe_llm_endpoint(
    base_url: str,
    *,
    timeout: float = DEFAULT_PROBE_TIMEOUT_S,
    headers: Mapping[str, str] | None = None,
) -> dict[str, Any]:
    """Probe a single LLM / Barbatos endpoint via `/v1/telemetry`, `/v1/models`, `/v1/status`, `/health`."""
    root = normalize_root_url(base_url)
    t = _clamp_timeout(timeout)
    result: dict[str, Any] = {
        "reachable": False,
        "root_url": root,
        "chat_url": f"{root}/v1/chat/completions" if root else "",
        "telemetry_url": f"{root}/v1/telemetry" if root else "",
        "has_telemetry": False,
        "model": None,
        "arch": "unknown",
        "via": None,
        "status_code": None,
        "telemetry": None,
    }
    if not root:
        return result

    # 1. /v1/telemetry (Barbatos Glimmer / modern Barbatos)
    code, payload = _http_get_json(f"{root}/v1/telemetry", timeout=t, headers=headers)
    if code is not None and 200 <= code < 300 and isinstance(payload, dict):
        model = str(payload.get("model") or "").strip() or None
        raw_arch = str(payload.get("arch") or "").strip() or None
        result.update(
            {
                "reachable": True,
                "has_telemetry": True,
                "model": model,
                "arch": infer_arch(model, raw_arch),
                "via": "/v1/telemetry",
                "status_code": code,
                "telemetry": payload,
            }
        )
        return result

    # 2. /v1/models (OpenAI proxy :8010 or Barbatos OpenAI router)
    code_m, payload_m = _http_get_json(f"{root}/v1/models", timeout=t, headers=headers)
    if code_m is not None and 200 <= code_m < 300 and isinstance(payload_m, dict):
        model = None
        data_list = payload_m.get("data")
        if isinstance(data_list, list):
            for entry in data_list:
                if isinstance(entry, dict) and isinstance(entry.get("id"), str) and entry["id"].strip():
                    cand_id = entry["id"].strip()
                    if cand_id.lower() not in ("dual-motor", "dual-barycenter", "dual-verify", "cosd-collab"):
                        model = cand_id
                        break
            if model is None and data_list and isinstance(data_list[0], dict):
                model = str(data_list[0].get("id") or "").strip() or None
        result.update(
            {
                "reachable": True,
                "model": model,
                "arch": infer_arch(model),
                "via": "/v1/models",
                "status_code": code_m,
            }
        )
        return result

    # 3. /v1/status (legacy Barbatos / Basalt)
    code_s, payload_s = _http_get_json(f"{root}/v1/status", timeout=t, headers=headers)
    if code_s is not None and 200 <= code_s < 300 and isinstance(payload_s, dict):
        model = str(payload_s.get("model") or "").strip() or None
        raw_arch = str(payload_s.get("arch") or "").strip() or None
        result.update(
            {
                "reachable": True,
                "model": model,
                "arch": infer_arch(model, raw_arch),
                "via": "/v1/status",
                "status_code": code_s,
            }
        )
        return result

    # 4. /health
    code_h, payload_h = _http_get_json(f"{root}/health", timeout=t, headers=headers)
    if code_h is not None and 200 <= code_h < 300:
        model = None
        raw_arch = None
        if isinstance(payload_h, dict):
            model = str(payload_h.get("model") or "").strip() or None
            raw_arch = str(payload_h.get("arch") or "").strip() or None
        result.update(
            {
                "reachable": True,
                "model": model,
                "arch": infer_arch(model, raw_arch),
                "via": "/health",
                "status_code": code_h,
            }
        )
        return result

    return result


def probe_decision_adapter(
    url: str,
    *,
    timeout: float = DEFAULT_PROBE_TIMEOUT_S,
    headers: Mapping[str, str] | None = None,
) -> dict[str, Any]:
    """Probe the decision adapter (`:8015`) via `/health` or `/v1/models`."""
    root = normalize_root_url(url)
    t = _clamp_timeout(timeout)
    if not root:
        return {"reachable": False, "url": "", "status_code": None, "info": None}
    for path in ("/health", "/v1/models"):
        code, payload = _http_get_json(f"{root}{path}", timeout=t, headers=headers)
        if code is not None and 200 <= code < 300:
            return {
                "reachable": True,
                "url": root,
                "status_code": code,
                "via": path,
                "info": payload if isinstance(payload, dict) else None,
            }
    return {"reachable": False, "url": root, "status_code": None, "info": None}


def discover_endpoints(
    *,
    config_path: Path | str | None = None,
    data_dir: Path | str | None = None,
    base_url: str | None = None,
    model: str | None = None,
    decision_adapter_url: str | None = None,
    probe_urls: Sequence[str] | None = None,
    timeout: float = DEFAULT_PROBE_TIMEOUT_S,
    offline: bool = False,
    env: Mapping[str, str] | None = None,
) -> dict[str, Any]:
    """Discover active LLM chat/telemetry endpoints and decision adapter with safe offline fallback."""
    cfg = load_modesty_config(config_path=config_path, data_dir=data_dir, env=env)

    explicit_root = normalize_root_url(base_url) if base_url else ""
    cfg_root = cfg["base_url"]
    resolved_model = (model or "").strip() or cfg["model"]
    resolved_decision_url = normalize_root_url(decision_adapter_url) or cfg["decision_adapter_url"]

    if probe_urls is not None:
        candidates = [normalize_root_url(u) for u in probe_urls if normalize_root_url(u)]
    else:
        raw_candidates = [
            explicit_root,
            cfg_root,
            DEFAULT_PROXY_URL,
            DEFAULT_GLIMMER_URL,
            DEFAULT_QWEN4_URL,
        ]
        candidates = []
        for c in raw_candidates:
            if c and c not in candidates:
                candidates.append(c)

    if offline:
        active_root = explicit_root or cfg_root
        return {
            "offline": True,
            "reachable": False,
            "base_url": active_root,
            "openai_base_url": f"{active_root}/v1",
            "chat_url": f"{active_root}/v1/chat/completions",
            "telemetry_url": f"{active_root}/v1/telemetry",
            "telemetry_root_url": active_root,
            "model": resolved_model,
            "arch": infer_arch(resolved_model),
            "decision_adapter_url": resolved_decision_url,
            "decision_adapter_reachable": False,
            "config_path": cfg["config_path"],
            "data_dir": cfg["data_dir"],
            "probed": [],
        }

    probed: list[dict[str, Any]] = []
    first_reachable: dict[str, Any] | None = None
    first_telemetry: dict[str, Any] | None = None

    for cand in candidates:
        res = probe_llm_endpoint(cand, timeout=timeout)
        probed.append(res)
        if res["reachable"]:
            if first_reachable is None:
                first_reachable = res
            if res.get("has_telemetry") and first_telemetry is None:
                first_telemetry = res

    if first_reachable is not None:
        active_root = first_reachable["root_url"]
        active_chat_url = first_reachable["chat_url"]
        telemetry_source = first_telemetry or first_reachable
        active_telemetry_url = telemetry_source["telemetry_url"]
        active_telemetry_root = telemetry_source["root_url"]
        active_model = (
            (model or "").strip()
            or first_reachable.get("model")
            or (first_telemetry.get("model") if first_telemetry else None)
            or resolved_model
        )
        raw_arch = (
            first_reachable.get("arch")
            if first_reachable.get("arch") != "unknown"
            else (first_telemetry.get("arch") if first_telemetry else None)
        )
        active_arch = infer_arch(active_model, raw_arch)
        reachable = True
    else:
        active_root = explicit_root or cfg_root
        active_chat_url = f"{active_root}/v1/chat/completions"
        active_telemetry_url = f"{active_root}/v1/telemetry"
        active_telemetry_root = active_root
        active_model = resolved_model
        active_arch = infer_arch(active_model)
        reachable = False

    da_probe = probe_decision_adapter(resolved_decision_url, timeout=timeout)

    return {
        "offline": False,
        "reachable": reachable,
        "base_url": active_root,
        "openai_base_url": f"{active_root}/v1",
        "chat_url": active_chat_url,
        "telemetry_url": active_telemetry_url,
        "telemetry_root_url": active_telemetry_root,
        "model": active_model,
        "arch": active_arch,
        "decision_adapter_url": resolved_decision_url,
        "decision_adapter_reachable": bool(da_probe["reachable"]),
        "decision_adapter_probe": da_probe,
        "config_path": cfg["config_path"],
        "data_dir": cfg["data_dir"],
        "probed": probed,
    }


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Modesty RSI unified endpoint & config discovery")
    ap.add_argument("--config", type=Path, default=None, help="Path to config.toml (default ~/.modesty/config.toml)")
    ap.add_argument("--data-dir", type=Path, default=None, help="Path to Modesty data dir (default ~/.modesty)")
    ap.add_argument("--base-url", default=None, help="Explicit LLM endpoint override")
    ap.add_argument("--model", default=None, help="Explicit model override")
    ap.add_argument("--decision-adapter-url", default=None, help="Explicit decision adapter URL override")
    ap.add_argument("--timeout", type=float, default=DEFAULT_PROBE_TIMEOUT_S, help="Per-probe HTTP timeout <= 1.5s")
    ap.add_argument("--offline", action="store_true", help="Skip HTTP probing and return config/env defaults")
    ap.add_argument("--json", action="store_true", help="Print JSON output")
    args = ap.parse_args(argv)

    info = discover_endpoints(
        config_path=args.config,
        data_dir=args.data_dir,
        base_url=args.base_url,
        model=args.model,
        decision_adapter_url=args.decision_adapter_url,
        timeout=args.timeout,
        offline=args.offline,
    )
    if args.json:
        print(json.dumps(info, indent=2))
    else:
        print(
            f"[rsi-endpoints] reachable={info['reachable']} chat_url={info['chat_url']} "
            f"telemetry_url={info['telemetry_url']} model={info['model']} arch={info['arch']} "
            f"decision_adapter={info['decision_adapter_url']} (up={info['decision_adapter_reachable']})"
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
