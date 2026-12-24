#!/usr/bin/env python3
"""M3 — Bounded Offline RSI Triage & Fast-Loop Cadence Runner (stdlib-only).

Runs sequentially under a non-blocking advisory lock (`<data_dir>/rsi_cadence.lock`):
  1. coevolution_router.py  (read-only rsi.db/audit.db -> proposals/ + frontier + drafter)
  2. rsi_fast_loop.py       (offline preflight by default; --live-eval strictly opt-in)
  3. triage_loop.py ingest  (read-only 7-day anomaly clustering, skipped if rsi.db absent)
  4. triage_loop.py digest  (read-only Morning Desk top-5 digest)

Safety invariants:
  - Non-blocking fcntl.flock(LOCK_EX | LOCK_NB); returns exit 0 with
    status="skipped_lock_busy" on contention.
  - Fails closed on malformed scopes.toml (or malformed config.toml) without
    running any downstream steps.
  - Custom --data-dir derives and forwards all sub-paths explicitly so live
    ~/.modesty/ is never read or written.
  - NEVER mutates skills/, ORDERS.md, ~/modesty/, or restarts services.
  - Writes a bounded JSON summary atomically to <data_dir>/rsi_cadence_report.json.
"""
from __future__ import annotations

import argparse
import errno
import fcntl
import json
import os
import subprocess
import sys
import tempfile
import time
import tomllib
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

SCRIPT_DIR = Path(__file__).resolve().parent
DEFAULT_DATA_DIR = Path.home() / ".modesty"
DEFAULT_BASE_URL = "http://127.0.0.1:8010"
DEFAULT_MODEL = "glimmer-1.5-abliterated"
DEFAULT_TIR_MODE = "kernel_merge"


def utc_now_iso() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def _atomic_write_json(path: Path, payload: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    text = json.dumps(payload, indent=2, ensure_ascii=False) + "\n"
    fd, tmp_name = tempfile.mkstemp(prefix=f".{path.name}.", suffix=".tmp", dir=str(path.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(text)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(tmp_name, path)
    except Exception:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise


def _script_supports_flag(script_path: Path, flag: str) -> bool:
    try:
        return flag in script_path.read_text(encoding="utf-8", errors="ignore")
    except OSError:
        return False


def _validate_scopes_toml(scopes_path: Path) -> tuple[bool, str | None]:
    """Fail-closed validation of scopes.toml when present."""
    if not scopes_path.exists():
        return True, None
    try:
        with scopes_path.open("rb") as f:
            data = tomllib.load(f)
    except (OSError, tomllib.TOMLDecodeError) as exc:
        return False, f"scopes.toml parse error: {type(exc).__name__}"
    if not isinstance(data, dict):
        return False, "scopes.toml root must be a TOML table"
    scopes = data.get("scopes", {})
    if not isinstance(scopes, dict):
        return False, "scopes.toml [scopes] section must be a table"
    for name, cfg in scopes.items():
        if not isinstance(cfg, dict):
            return False, f"scopes.toml [scopes.{name}] must be a table"
    return True, None


def _load_safe_runtime_config(config_path: Path) -> tuple[bool, dict[str, str], str | None]:
    """Read only non-secret endpoint/model/tir_mode fields from config.toml."""
    defaults = {
        "base_url": DEFAULT_BASE_URL,
        "model": DEFAULT_MODEL,
        "tir_mode": DEFAULT_TIR_MODE,
    }
    if not config_path.exists():
        return True, defaults, None
    try:
        with config_path.open("rb") as f:
            data = tomllib.load(f)
    except (OSError, tomllib.TOMLDecodeError) as exc:
        return False, defaults, f"config.toml parse error: {type(exc).__name__}"
    if not isinstance(data, dict):
        return False, defaults, "config.toml root must be a TOML table"

    raw_url = data.get("base_url")
    if isinstance(raw_url, str) and raw_url.strip():
        cleaned = raw_url.strip().rstrip("/")
        if cleaned.endswith("/v1"):
            cleaned = cleaned[:-3].rstrip("/")
        if cleaned:
            defaults["base_url"] = cleaned

    raw_model = data.get("model")
    if isinstance(raw_model, str) and raw_model.strip():
        defaults["model"] = raw_model.strip()

    raw_tir = data.get("tir_mode")
    if isinstance(raw_tir, str) and raw_tir.strip():
        defaults["tir_mode"] = raw_tir.strip()
    elif isinstance(raw_tir, bool):
        defaults["tir_mode"] = "true" if raw_tir else "false"

    return True, defaults, None


def _bound_str(raw: str | None, limit: int = 320) -> str:
    text = (raw or "").strip()
    if len(text) <= limit:
        return text
    return text[: limit - 3] + "..."


def _run_step(
    name: str,
    cmd: list[str],
    *,
    timeout_secs: int,
) -> tuple[bool, dict[str, Any], dict[str, Any] | None]:
    started = time.monotonic()
    try:
        proc = subprocess.run(
            cmd,
            cwd=str(SCRIPT_DIR),
            capture_output=True,
            text=True,
            timeout=timeout_secs,
            check=False,
        )
    except subprocess.TimeoutExpired:
        dur_ms = int((time.monotonic() - started) * 1000)
        return (
            False,
            {
                "status": "timeout",
                "exit_code": 124,
                "duration_ms": dur_ms,
                "error": f"{name} timed out after {timeout_secs}s",
            },
            None,
        )
    except OSError as exc:
        dur_ms = int((time.monotonic() - started) * 1000)
        return (
            False,
            {
                "status": "spawn_error",
                "exit_code": 127,
                "duration_ms": dur_ms,
                "error": _bound_str(f"{type(exc).__name__}: {exc}"),
            },
            None,
        )

    dur_ms = int((time.monotonic() - started) * 1000)
    parsed: dict[str, Any] | None = None
    stdout = (proc.stdout or "").strip()
    if stdout:
        try:
            obj = json.loads(stdout)
            if isinstance(obj, dict):
                parsed = obj
        except json.JSONDecodeError:
            parsed = None

    ok = proc.returncode == 0
    step_meta: dict[str, Any] = {
        "status": "ok" if ok else "failed",
        "exit_code": proc.returncode,
        "duration_ms": dur_ms,
    }
    if not ok:
        err_text = (proc.stderr or "").strip() or stdout
        if err_text:
            step_meta["error"] = _bound_str(err_text)
    return ok, step_meta, parsed


def _summarize_router(parsed: dict[str, Any] | None, meta: dict[str, Any]) -> dict[str, Any]:
    out = dict(meta)
    if not isinstance(parsed, dict):
        return out
    scanned = parsed.get("scanned") if isinstance(parsed.get("scanned"), dict) else {}
    queues = parsed.get("queues") if isinstance(parsed.get("queues"), dict) else {}
    hp = queues.get("harness_proposals") if isinstance(queues.get("harness_proposals"), dict) else {}
    rf = queues.get("rlvr_frontier") if isinstance(queues.get("rlvr_frontier"), dict) else {}
    sd = queues.get("speculative_drafter") if isinstance(queues.get("speculative_drafter"), dict) else {}
    out.update(
        {
            "traces_scanned": int(scanned.get("traces") or 0),
            "skipped_pii_rows": int(scanned.get("skipped_pii_rows") or 0),
            "proposals_count": int(hp.get("count") or 0),
            "frontier_count": int(rf.get("count") or 0),
            "drafter_needs_refresh": bool(sd.get("needs_bng_refresh")),
        }
    )
    return out


def _summarize_fast_loop(parsed: dict[str, Any] | None, meta: dict[str, Any]) -> dict[str, Any]:
    out = dict(meta)
    if not isinstance(parsed, dict):
        return out
    gate = parsed.get("gate") if isinstance(parsed.get("gate"), dict) else {}
    out.update(
        {
            "proposals_scanned": int(parsed.get("proposals_scanned") or 0),
            "targeted_count": len(parsed.get("targeted_proposals") or []),
            "has_candidate_patch": bool(parsed.get("has_candidate_patch")),
            "gate_mode": str(gate.get("mode") or "offline_preflight"),
            "gate_accepted": bool(gate.get("accepted")),
            "gate_reason": str(gate.get("reason") or ""),
        }
    )
    return out


def _summarize_triage_ingest(parsed: dict[str, Any] | None, meta: dict[str, Any]) -> dict[str, Any]:
    out = dict(meta)
    if not isinstance(parsed, dict):
        return out
    clusters = parsed.get("clusters") if isinstance(parsed.get("clusters"), list) else []
    out.update(
        {
            "days": int(parsed.get("days") or 7),
            "cluster_count": int(parsed.get("cluster_count") or len(clusters)),
            "top_tags": [
                {"tag": str(c.get("tag") or ""), "count": int(c.get("count") or 0)}
                for c in clusters[:5]
                if isinstance(c, dict)
            ],
        }
    )
    return out


def _summarize_triage_digest(parsed: dict[str, Any] | None, meta: dict[str, Any]) -> dict[str, Any]:
    out = dict(meta)
    if not isinstance(parsed, dict):
        return out
    stale = parsed.get("stale_or_applied") if isinstance(parsed.get("stale_or_applied"), dict) else {}
    out.update(
        {
            "files_scanned": int(parsed.get("files_scanned") or 0),
            "human_proposals_count": len(parsed.get("actionable_human_proposals") or []),
            "error_cluster_total": int(parsed.get("error_cluster_total") or 0),
            "stale_or_applied_count": int(stale.get("count") or 0),
        }
    )
    return out


def run_cadence(
    *,
    data_dir: Path,
    config_toml: Path | None = None,
    scopes_toml: Path | None = None,
    live_eval: bool = False,
    dry_run: bool = False,
    days: int = 7,
    top: int = 5,
    step_timeout: int = 120,
) -> tuple[int, dict[str, Any]]:
    resolved_data_dir = Path(os.path.expanduser(str(data_dir))).resolve()
    resolved_scopes = (
        Path(os.path.expanduser(str(scopes_toml))).resolve()
        if scopes_toml is not None
        else (resolved_data_dir / "scopes.toml")
    )
    resolved_config = (
        Path(os.path.expanduser(str(config_toml))).resolve()
        if config_toml is not None
        else (resolved_data_dir / "config.toml")
    )

    resolved_data_dir.mkdir(parents=True, exist_ok=True)
    lock_path = resolved_data_dir / "rsi_cadence.lock"
    report_path = resolved_data_dir / "rsi_cadence_report.json"

    lock_fd = os.open(str(lock_path), os.O_CREAT | os.O_RDWR, 0o600)
    try:
        try:
            fcntl.flock(lock_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError as exc:
            if exc.errno in (errno.EAGAIN, errno.EACCES, errno.EWOULDBLOCK):
                return 0, {
                    "status": "skipped_lock_busy",
                    "timestamp": utc_now_iso(),
                    "dry_run": dry_run,
                    "live_eval": live_eval,
                    "data_dir": str(resolved_data_dir),
                    "lock_path": str(lock_path),
                    "steps": {},
                }
            raise

        now_iso = utc_now_iso()

        # Fail-closed validation of scopes.toml & config.toml before touching any pipeline step.
        scopes_ok, scopes_err = _validate_scopes_toml(resolved_scopes)
        if not scopes_ok:
            report = {
                "status": "fail_closed",
                "timestamp": now_iso,
                "dry_run": dry_run,
                "live_eval": live_eval,
                "data_dir": str(resolved_data_dir),
                "scopes_toml": str(resolved_scopes),
                "error": scopes_err,
                "steps": {},
            }
            if not dry_run:
                _atomic_write_json(report_path, report)
            return 2, report

        cfg_ok, runtime_cfg, cfg_err = _load_safe_runtime_config(resolved_config)
        if not cfg_ok:
            report = {
                "status": "fail_closed",
                "timestamp": now_iso,
                "dry_run": dry_run,
                "live_eval": live_eval,
                "data_dir": str(resolved_data_dir),
                "config_toml": str(resolved_config),
                "error": cfg_err,
                "steps": {},
            }
            if not dry_run:
                _atomic_write_json(report_path, report)
            return 2, report

        # Derive ALL pipeline paths explicitly from data_dir so custom --data-dir never touches ~/.modesty/
        rsi_db = resolved_data_dir / "rsi.db"
        audit_db = resolved_data_dir / "audit.db"
        dream_journal = resolved_data_dir / "dream-journal.md"
        melange_dir = resolved_data_dir / "melange"
        out_dir = resolved_data_dir
        frontier_path = resolved_data_dir / "rsi_frontier_queue.jsonl"
        proposals_dir = resolved_data_dir / "proposals"
        suite_path = resolved_data_dir / "rsi_eval_suite.jsonl"
        skill_target = resolved_data_dir / "skills" / "rsi-learned-routing.md"
        fast_report_path = resolved_data_dir / "fast_loop_report.json"

        router_script = SCRIPT_DIR / "coevolution_router.py"
        fast_loop_script = SCRIPT_DIR / "rsi_fast_loop.py"
        triage_script = SCRIPT_DIR / "triage_loop.py"

        steps: dict[str, Any] = {}
        all_ok = True

        # Step 1: Co-evolution router
        router_cmd = [
            sys.executable,
            str(router_script),
            "--rsi-db",
            str(rsi_db),
            "--audit-db",
            str(audit_db),
            "--dream-journal",
            str(dream_journal),
            "--melange-dir",
            str(melange_dir),
            "--scopes-toml",
            str(resolved_scopes),
            "--out-dir",
            str(out_dir),
            "--json",
        ]
        if _script_supports_flag(router_script, "--config-toml"):
            router_cmd.extend(["--config-toml", str(resolved_config)])
        elif _script_supports_flag(router_script, '"--config"'):
            # Without this the script falls back to the live ~/.modesty/config.toml.
            router_cmd.extend(["--config", str(resolved_config)])
        if _script_supports_flag(router_script, "--tir-mode"):
            router_cmd.extend(["--tir-mode", runtime_cfg["tir_mode"]])
        if dry_run:
            router_cmd.append("--dry-run")

        ok1, meta1, parsed1 = _run_step("coevolution_router", router_cmd, timeout_secs=step_timeout)
        steps["coevolution_router"] = _summarize_router(parsed1, meta1)
        if not ok1:
            all_ok = False

        # Step 2: Fast loop (offline preflight by default; --live-eval strictly opt-in)
        fast_cmd = [
            sys.executable,
            str(fast_loop_script),
            "--frontier",
            str(frontier_path),
            "--proposals-dir",
            str(proposals_dir),
            "--suite",
            str(suite_path),
            "--scopes-toml",
            str(resolved_scopes),
            "--skill-target",
            str(skill_target),
            "--report",
            str(fast_report_path),
            "--base-url",
            runtime_cfg["base_url"],
            "--model",
            runtime_cfg["model"],
            "--json",
        ]
        if _script_supports_flag(fast_loop_script, "--config-toml"):
            fast_cmd.extend(["--config-toml", str(resolved_config)])
        elif _script_supports_flag(fast_loop_script, '"--config"'):
            # Without this the script falls back to the live ~/.modesty/config.toml.
            fast_cmd.extend(["--config", str(resolved_config)])
        if _script_supports_flag(fast_loop_script, "--tir-mode"):
            fast_cmd.extend(["--tir-mode", runtime_cfg["tir_mode"]])
        if live_eval:
            fast_cmd.append("--live-eval")
        if dry_run:
            fast_cmd.append("--dry-run")

        ok2, meta2, parsed2 = _run_step("rsi_fast_loop", fast_cmd, timeout_secs=step_timeout)
        steps["rsi_fast_loop"] = _summarize_fast_loop(parsed2, meta2)
        if not ok2:
            all_ok = False

        # Step 3a: Triage ingest (read-only against rsi.db; gracefully skipped if rsi.db does not exist)
        if rsi_db.is_file():
            ingest_cmd = [
                sys.executable,
                str(triage_script),
                "ingest",
                "--rsi-db",
                str(rsi_db),
                "--days",
                str(days),
                "--json",
            ]
            if _script_supports_flag(triage_script, "--scopes-toml"):
                ingest_cmd.extend(["--scopes-toml", str(resolved_scopes)])
            if _script_supports_flag(triage_script, "--config-toml"):
                ingest_cmd.extend(["--config-toml", str(resolved_config)])
            if _script_supports_flag(triage_script, "--tir-mode"):
                ingest_cmd.extend(["--tir-mode", runtime_cfg["tir_mode"]])
            ok3, meta3, parsed3 = _run_step("triage_ingest", ingest_cmd, timeout_secs=step_timeout)
            steps["triage_ingest"] = _summarize_triage_ingest(parsed3, meta3)
            if not ok3:
                all_ok = False
        else:
            steps["triage_ingest"] = {
                "status": "skipped_missing_rsi_db",
                "exit_code": 0,
                "duration_ms": 0,
                "days": days,
                "cluster_count": 0,
                "top_tags": [],
            }

        # Step 3b: Triage digest (read-only against proposals_dir)
        digest_cmd = [
            sys.executable,
            str(triage_script),
            "digest",
            "--proposals-dir",
            str(proposals_dir),
            "--top",
            str(top),
            "--json",
        ]
        if _script_supports_flag(triage_script, "--scopes-toml"):
            digest_cmd.extend(["--scopes-toml", str(resolved_scopes)])
        ok4, meta4, parsed4 = _run_step("triage_digest", digest_cmd, timeout_secs=step_timeout)
        steps["triage_digest"] = _summarize_triage_digest(parsed4, meta4)
        if not ok4:
            all_ok = False

        report = {
            "status": "ok" if all_ok else "error",
            "timestamp": utc_now_iso(),
            "dry_run": dry_run,
            "live_eval": live_eval,
            "tir_mode": runtime_cfg["tir_mode"],
            "data_dir": str(resolved_data_dir),
            "paths": {
                "rsi_db": str(rsi_db),
                "audit_db": str(audit_db),
                "dream_journal": str(dream_journal),
                "melange_dir": str(melange_dir),
                "out_dir": str(out_dir),
                "frontier": str(frontier_path),
                "proposals_dir": str(proposals_dir),
                "suite": str(suite_path),
                "skill_target": str(skill_target),
                "fast_report": str(fast_report_path),
                "scopes_toml": str(resolved_scopes),
                "config_toml": str(resolved_config),
            },
            "steps": steps,
        }
        if not dry_run:
            _atomic_write_json(report_path, report)
        return (0 if all_ok else 1), report
    finally:
        try:
            fcntl.flock(lock_fd, fcntl.LOCK_UN)
        except OSError:
            pass
        os.close(lock_fd)


def build_parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(description="Modesty RSI Triage & Fast-Loop Cadence Runner")
    ap.add_argument("--data-dir", type=Path, default=DEFAULT_DATA_DIR, help="Modesty data directory (default ~/.modesty)")
    ap.add_argument("--config-toml", type=Path, default=None, help="Override path to config.toml (default <data-dir>/config.toml)")
    ap.add_argument("--scopes-toml", type=Path, default=None, help="Override path to scopes.toml (default <data-dir>/scopes.toml)")
    ap.add_argument("--live-eval", action="store_true", help="Enable live Barbatos A/B eval inside rsi_fast_loop (default OFF)")
    ap.add_argument("--dry-run", action="store_true", help="Run without writing queues, reports, or eval suites")
    ap.add_argument("--days", type=int, default=7, help="Lookback days for triage_loop ingest (default 7)")
    ap.add_argument("--top", type=int, default=5, help="Top error clusters for triage_loop digest (default 5)")
    ap.add_argument("--step-timeout", type=int, default=120, help="Per-step subprocess timeout in seconds (default 120)")
    ap.add_argument("--json", action="store_true", help="Print JSON summary to stdout")
    return ap


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    exit_code, report = run_cadence(
        data_dir=args.data_dir,
        config_toml=args.config_toml,
        scopes_toml=args.scopes_toml,
        live_eval=args.live_eval,
        dry_run=args.dry_run,
        days=args.days,
        top=args.top,
        step_timeout=args.step_timeout,
    )
    if args.json:
        print(json.dumps(report, indent=2, ensure_ascii=False))
    else:
        print(
            f"[rsi-cadence] status={report.get('status')} data_dir={report.get('data_dir')} "
            f"dry_run={report.get('dry_run')} live_eval={report.get('live_eval')}"
        )
        if report.get("error"):
            print(f"  error: {report['error']}", file=sys.stderr)
    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
