#!/usr/bin/env python3
"""Unified cross-repo sleep consolidation wrapper for Modesty + Basalt-TIR-RSI.

Locates `basalt-tir-rsi/rsi/sleep_consolidate.py` (via `--sleep-script`,
`--basalt-tir-rsi-dir`, `BASALT_TIR_RSI_DIR`, or the default sibling repo path),
resolves active endpoints/model via `rsi_endpoints.py`, and delegates execution
while forwarding CLI flags.
"""
from __future__ import annotations

import argparse
import os
import subprocess
import sys
from pathlib import Path
from typing import Any, Mapping, Sequence

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import rsi_endpoints  # noqa: E402

DEFAULT_BASALT_TIR_RSI_DIR = Path("/home/modesty-owner/basalt-tir-rsi")
SLEEP_SCRIPT_RELPATH = Path("rsi") / "sleep_consolidate.py"


def locate_sleep_script(
    *,
    sleep_script: str | Path | None = None,
    repo_dir: str | Path | None = None,
    env: Mapping[str, str] | None = None,
    must_exist: bool = True,
) -> Path:
    """Resolve the path to `sleep_consolidate.py` across repos."""
    env_map = os.environ if env is None else env
    candidates: list[Path] = []

    if sleep_script is not None and str(sleep_script).strip():
        candidates.append(Path(sleep_script).expanduser())
    elif env_map.get("MODESTY_SLEEP_SCRIPT"):
        candidates.append(Path(env_map["MODESTY_SLEEP_SCRIPT"]).expanduser())

    if repo_dir is not None and str(repo_dir).strip():
        candidates.append(Path(repo_dir).expanduser() / SLEEP_SCRIPT_RELPATH)
    elif env_map.get("BASALT_TIR_RSI_DIR"):
        candidates.append(Path(env_map["BASALT_TIR_RSI_DIR"]).expanduser() / SLEEP_SCRIPT_RELPATH)

    # Default locations: explicit /home/modesty-owner/basalt-tir-rsi, then sibling repo, then ~/basalt-tir-rsi
    candidates.append(DEFAULT_BASALT_TIR_RSI_DIR / SLEEP_SCRIPT_RELPATH)
    candidates.append(SCRIPT_DIR.parent.parent / "basalt-tir-rsi" / SLEEP_SCRIPT_RELPATH)
    candidates.append(Path.home() / "basalt-tir-rsi" / SLEEP_SCRIPT_RELPATH)

    deduped: list[Path] = []
    for c in candidates:
        if c not in deduped:
            deduped.append(c)

    for c in deduped:
        if c.is_file():
            return c

    if must_exist:
        searched = ", ".join(str(c) for c in deduped)
        raise FileNotFoundError(f"Could not locate sleep_consolidate.py (searched: {searched})")
    return deduped[0]


def resolve_sleep_endpoints(
    *,
    config_path: Path | str | None = None,
    data_dir: Path | str | None = None,
    basalt_url: str | None = None,
    offline: bool = False,
    timeout: float = rsi_endpoints.DEFAULT_PROBE_TIMEOUT_S,
    env: Mapping[str, str] | None = None,
) -> dict[str, Any]:
    """Resolve active LLM/Barbatos endpoint, model, arch, and decision adapter via `rsi_endpoints`."""
    info = rsi_endpoints.discover_endpoints(
        config_path=config_path,
        data_dir=data_dir,
        base_url=basalt_url,
        offline=offline,
        timeout=timeout,
        env=env,
    )
    # sleep_consolidate.py probes /v1/telemetry (e.g. :8019) via --basalt-url; prefer telemetry_root_url when known.
    preferred_basalt_url = (
        rsi_endpoints.normalize_root_url(basalt_url)
        or info.get("telemetry_root_url")
        or info.get("base_url")
        or rsi_endpoints.DEFAULT_GLIMMER_URL
    )
    return {
        **info,
        "basalt_url": preferred_basalt_url,
    }


def _has_flag(args: Sequence[str], flag: str) -> bool:
    prefix = f"{flag}="
    return any(a == flag or a.startswith(prefix) for a in args)


def build_sleep_command(
    forwarded_args: Sequence[str],
    *,
    sleep_script: Path,
    python_exe: str | None = None,
    resolved_endpoints: Mapping[str, Any] | None = None,
) -> list[str]:
    """Construct the delegated `sleep_consolidate.py` subprocess command."""
    cmd = [python_exe or sys.executable, str(sleep_script), *forwarded_args]
    is_help = any(a in ("-h", "--help") for a in forwarded_args)
    if (
        not is_help
        and resolved_endpoints is not None
        and not _has_flag(forwarded_args, "--basalt-url")
        and resolved_endpoints.get("basalt_url")
    ):
        cmd.extend(["--basalt-url", str(resolved_endpoints["basalt_url"])])
    return cmd


def run_sleep_consolidation(
    forwarded_args: Sequence[str],
    *,
    sleep_script: str | Path | None = None,
    repo_dir: str | Path | None = None,
    config_path: str | Path | None = None,
    data_dir: str | Path | None = None,
    offline: bool = False,
    timeout: float = rsi_endpoints.DEFAULT_PROBE_TIMEOUT_S,
    python_exe: str | None = None,
    env: Mapping[str, str] | None = None,
) -> int:
    """Locate `sleep_consolidate.py`, resolve endpoints, and run with forwarded CLI arguments."""
    target = locate_sleep_script(sleep_script=sleep_script, repo_dir=repo_dir, env=env, must_exist=True)
    is_help = any(a in ("-h", "--help") for a in forwarded_args)
    resolved = resolve_sleep_endpoints(
        config_path=config_path,
        data_dir=data_dir,
        offline=offline or is_help,
        timeout=timeout,
        env=env,
    )
    cmd = build_sleep_command(
        forwarded_args,
        sleep_script=target,
        python_exe=python_exe,
        resolved_endpoints=resolved,
    )
    child_env = dict(os.environ if env is None else env)
    child_env.setdefault("RSI_ACTIVE_MODEL", str(resolved.get("model") or ""))
    child_env.setdefault("RSI_ACTIVE_ARCH", str(resolved.get("arch") or ""))
    child_env.setdefault("MODESTY_BASE_URL", str(resolved.get("openai_base_url") or ""))
    child_env.setdefault("DECISION_ADAPTER_URL", str(resolved.get("decision_adapter_url") or ""))
    proc = subprocess.run(cmd, env=child_env, check=False)
    return int(proc.returncode)


def _build_wrapper_parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(
        prog="rsi_sleep.py",
        description="Unified cross-repo sleep consolidation wrapper (delegates to basalt-tir-rsi/rsi/sleep_consolidate.py)",
        add_help=False,
    )
    ap.add_argument("--sleep-script", type=Path, default=None, help="Explicit path to sleep_consolidate.py")
    ap.add_argument(
        "--basalt-tir-rsi-dir",
        type=Path,
        default=None,
        help="Path to basalt-tir-rsi repo (overrides BASALT_TIR_RSI_DIR)",
    )
    ap.add_argument("--config", type=Path, default=None, help="Path to Modesty config.toml")
    ap.add_argument("--data-dir", type=Path, default=None, help="Path to Modesty data dir (default ~/.modesty)")
    ap.add_argument("--offline", action="store_true", help="Skip live endpoint probing before delegating")
    ap.add_argument("-h", "--help", action="store_true", help="Show wrapper and sleep_consolidate.py help")
    return ap


def main(argv: list[str] | None = None) -> int:
    ap = _build_wrapper_parser()
    known, remaining = ap.parse_known_args(argv)

    if known.help:
        ap.print_help()
        try:
            target = locate_sleep_script(
                sleep_script=known.sleep_script,
                repo_dir=known.basalt_tir_rsi_dir,
                must_exist=True,
            )
            print(f"\n--- Delegated script: {target} ---")
            proc = subprocess.run(
                [sys.executable, str(target), "--help"],
                capture_output=True,
                text=True,
                check=False,
            )
            if proc.returncode == 0 and proc.stdout.strip():
                print(proc.stdout.rstrip())
            else:
                print(
                    "Forwarded sleep_consolidate.py flags include:\n"
                    "  --dry-run, --force-idle, --auto-promote, --threshold N,\n"
                    "  --max-gpu-util N, --min-idle-minutes F, --min-interval-hours F,\n"
                    "  --basalt-url URL, --modesty-url URL, --notify, --json"
                )
            return 0
        except FileNotFoundError as exc:
            print(f"\n[rsi-sleep] {exc}", file=sys.stderr)
            return 0

    try:
        return run_sleep_consolidation(
            remaining,
            sleep_script=known.sleep_script,
            repo_dir=known.basalt_tir_rsi_dir,
            config_path=known.config,
            data_dir=known.data_dir,
            offline=known.offline,
        )
    except FileNotFoundError as exc:
        print(f"[rsi-sleep] ERROR: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
